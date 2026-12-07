//! The worker: one session, one provider, one agent, and the extension image.
//!
//! The Unix socket server and the TUI are both thin clients over this type.

pub mod serve;
pub mod subagent;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use serde_json::{Value, json};
use tokio::sync::broadcast;

use intron_agent::{Agent, RunOutcome};
use intron_core::agent::RunEndReason;
use intron_core::auth::AuthStore;
use intron_core::config;
use intron_core::error::{Error, Result};
use intron_core::event::AgentEvent;
use intron_core::hooks::{AgentHooks, FinishTurn};
use intron_core::message::Message;
use intron_core::plugin::{TextGenerator, generate_request};
use intron_core::project::ProjectRegistry;
use intron_core::prompt::PromptSections;
use intron_core::provider::{Provider, ProviderRequest};
use intron_core::recap::RecapFacts;
use intron_core::selection::{
    FALLBACK_EFFORTS, ModelChoice, ModelSelection, choice_effort, effort_is_advertised,
};
use intron_core::session::{History, Session};
use intron_core::session_index::SessionIndex;
use intron_core::settings::Settings;
use intron_core::skill::SkillSet;
use intron_core::table::TableBorderStyle;
use intron_core::tool::{ToolContext, ToolRegistry, ToolResult};
use intron_provider::{MockProvider, OpenCodeProvider, ProviderRegistry};
use intron_scheme::hooks::SchemeHooks;
use intron_scheme::kernel::{ReplResult, SchemeKernel};
use intron_scheme::tool::register_eval;
use intron_tools::SkillTools;
use intron_tools::runtime::{Focus, RuntimeState};

#[derive(Debug, Clone, Default)]
pub struct WorkerOptions {
    pub cwd: Option<PathBuf>,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub mock_script: Option<PathBuf>,
    pub no_init: bool,
    pub max_turns: Option<u32>,
    pub no_skills: bool,
}

#[derive(Debug, Clone)]
pub enum PromptResult {
    Queued,
    Ran(Box<RunOutcome>),
}

pub struct Worker {
    inner: Arc<Inner>,
}

impl Clone for Worker {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

struct Inner {
    session: Arc<Mutex<Session>>,
    session_index: Arc<Mutex<SessionIndex>>,
    runtime: RuntimeState,
    project_id: String,
    cwd: PathBuf,
    settings: Mutex<Settings>,
    provider: RwLock<Arc<dyn Provider>>,
    provider_registry: ProviderRegistry,
    mock_script: Option<PathBuf>,
    tools: ToolRegistry,
    scheme: Arc<SchemeKernel>,
    skills: SkillTools,
    prompt: PromptSections,
    events: broadcast::Sender<AgentEvent>,
    busy: AtomicBool,
    abort: Arc<AtomicBool>,
    /// Serializes history flushes so two drainers cannot interleave session
    /// appends and live events in different orders.
    history_flush: Mutex<()>,
    /// A `!` line owns its abort flag, separate from the model run.
    shell_abort: Arc<AtomicBool>,
    steering: Arc<Mutex<Vec<Message>>>,
    follow_up: Arc<Mutex<Vec<Message>>>,
    reads: Arc<Mutex<std::collections::HashMap<PathBuf, std::time::SystemTime>>>,
    /// The selected model's context window, when the provider advertises one.
    context_window: RwLock<Option<u64>>,
    /// The provider's model metadata, including reasoning-effort levels.
    model_metadata: RwLock<Vec<ModelChoice>>,
    /// The background child manager. It is installed after `Inner` exists
    /// because it holds a weak reference back to this struct.
    subagents: OnceLock<Arc<subagent::SubagentManager>>,
}

impl Worker {
    pub async fn new(options: WorkerOptions) -> Result<Self> {
        tracing::info!("worker: ensure layout");
        config::ensure_layout()?;
        let cwd = options
            .cwd
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        tracing::info!("worker: load projects");
        let projects = std::sync::Arc::new(Mutex::new(ProjectRegistry::load()?));
        let project_id = projects
            .lock()
            .map_err(|_| Error::message("project registry poisoned"))?
            .discover(&cwd)
            .map(|project| project.id.clone())
            .unwrap_or_else(|| "scratchpad".to_string());
        let session_index = std::sync::Arc::new(Mutex::new(SessionIndex::load()?));
        let session_id = options.session_id.clone().unwrap_or_else(|| {
            session_index
                .lock()
                .map(|mut index| index.create(project_id.clone(), cwd.clone()).id)
                .unwrap_or_else(|_| intron_core::util::new_session_id())
        });
        let path = SessionIndex::path_for(&session_id);
        let session = if path.is_file() {
            Session::open(&path)?
        } else {
            Session::create(&path, session_id.clone(), cwd.display().to_string())?
        };
        if let Ok(index) = session_index.lock() {
            let _ = index.save();
        }

        // Persisted /model and /provider choices win over the built-in defaults;
        // explicit CLI flags still override them for this run.
        let mut settings = Settings::load();
        let selection = ModelSelection::resolve(
            options.provider.as_deref(),
            options.model.as_deref(),
            &settings.provider,
            &settings.model,
        )?;
        settings.provider = selection.provider;
        settings.model = selection.model;
        if let Some(max_turns) = options.max_turns {
            settings.max_turns = max_turns;
        }

        let tools = ToolRegistry::new();
        let skills = intron_tools::register_defaults(&tools, &cwd);
        let runtime = RuntimeState::new(
            projects,
            session_index.clone(),
            Focus {
                project_id: project_id.clone(),
                session_id: session_id.clone(),
            },
            cwd.clone(),
        );
        intron_tools::runtime::register(&tools, runtime.clone());

        tracing::info!("worker: boot scheme");
        let scheme = SchemeKernel::boot(
            "worker",
            cwd.clone(),
            session_id.clone(),
            project_id.clone(),
            settings.clone(),
            tools.clone(),
        )?;
        tracing::info!("worker: initialize scheme");
        if options.no_init {
            scheme.initialize_bare().await?;
        } else {
            scheme.initialize().await?;
        }
        tracing::info!("worker: register eval");
        register_eval(&tools, scheme.clone());
        tracing::info!("worker: load plugins");
        for (path, error) in scheme.load_plugins().await {
            tracing::warn!(path = %path.display(), %error, "plugin file failed");
        }
        scheme.run_plugins().await;

        tracing::info!("worker: provider");
        let provider_registry = ProviderRegistry::new();
        let provider = build_provider(&settings.provider, options.mock_script.as_deref())?;
        provider_registry.register(provider.clone());

        tracing::info!("worker: prompt");
        let mut prompt = PromptSections::default_sections();
        if !options.no_skills {
            let skill_prompt = skills
                .skills
                .read()
                .map(|skills| skills.prompt_text())
                .unwrap_or_default();
            if !skill_prompt.is_empty() {
                prompt.set("skills", 70, skill_prompt);
            }
        }
        prompt.set(
            "project_context",
            80,
            // The session root is the directory intron was started in. A
            // registered project is an optional overlay, not a prerequisite.
            format!("root: {}\nsession: {session_id}", cwd.display()),
        );
        prompt.set("cwd", 90, cwd.display().to_string());

        tracing::info!("worker: broadcast");
        let (events, _) = broadcast::channel(512);
        let worker = Self {
            inner: Arc::new(Inner {
                session: Arc::new(Mutex::new(session)),
                session_index,
                runtime,
                project_id,
                cwd,
                settings: Mutex::new(settings),
                provider: RwLock::new(provider),
                provider_registry,
                mock_script: options.mock_script.clone(),
                tools,
                scheme,
                skills,
                prompt,
                events,
                busy: AtomicBool::new(false),
                abort: Arc::new(AtomicBool::new(false)),
                history_flush: Mutex::new(()),
                shell_abort: Arc::new(AtomicBool::new(false)),
                steering: Arc::new(Mutex::new(Vec::new())),
                follow_up: Arc::new(Mutex::new(Vec::new())),
                reads: Arc::new(Mutex::new(std::collections::HashMap::new())),
                context_window: RwLock::new(None),
                model_metadata: RwLock::new(Vec::new()),
                subagents: OnceLock::new(),
            }),
        };
        // The manager needs a weak edge back to the worker: installing it after
        // `Inner` exists avoids an `Arc` cycle and keeps a child from pinning a
        // dead parent.
        let manager = Arc::new(subagent::SubagentManager::new(Arc::downgrade(
            &worker.inner,
        )));
        let _ = worker.inner.subagents.set(manager);
        // Plugins observe the same event stream as the TUI, on a task of their
        // own: a slow event procedure must not delay a turn or the keyboard.
        worker
            .inner
            .scheme
            .host
            .set_generator(Arc::new(WorkerGenerator {
                worker: worker.clone(),
            }));
        let after_dispatch: Arc<dyn Fn() + Send + Sync> = {
            // A weak edge keeps the event loop from pinning its own worker
            // after the TUI or RPC client drops it.
            let inner = Arc::downgrade(&worker.inner);
            Arc::new(move || {
                if let Some(inner) = inner.upgrade() {
                    Worker { inner }.flush_history();
                }
            })
        };
        intron_scheme::plugin::run_event_loop(
            worker.inner.scheme.clone(),
            worker.inner.events.subscribe(),
            after_dispatch,
        );
        worker.refresh_context_window(worker.model());
        worker.refresh_model_metadata();
        // An init.scm or plugin setup can append a history note before any UI
        // or run exists; persist it now. The UI replay picks it up from the
        // session, so the boot event does not need a receiver.
        worker.flush_history();
        Ok(worker)
    }

    /// The cached context window for the selected model, for the status row.
    pub fn context_window(&self) -> Option<u64> {
        self.inner
            .context_window
            .read()
            .ok()
            .and_then(|window| *window)
    }

    /// Ask the provider for the selected model's context window in the
    /// background. Startup and `/model` must not wait on a second request.
    fn refresh_context_window(&self, model: String) {
        let worker = self.clone();
        tokio::spawn(async move {
            let provider = worker
                .inner
                .provider
                .read()
                .ok()
                .map(|provider| provider.clone());
            let Some(provider) = provider else {
                return;
            };
            let window = provider.context_window(&model).await;
            // A fast model switch may have overtaken this request.
            if worker.model() == model
                && let Ok(mut slot) = worker.inner.context_window.write()
            {
                *slot = window;
            }
        });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AgentEvent> {
        self.inner.events.subscribe()
    }

    pub fn session_id(&self) -> String {
        self.inner
            .session
            .lock()
            .map(|session| session.header.id.clone())
            .unwrap_or_default()
    }

    pub fn session_file(&self) -> Option<PathBuf> {
        self.inner
            .session
            .lock()
            .ok()
            .and_then(|session| session.file().map(PathBuf::from))
    }

    pub fn is_busy(&self) -> bool {
        self.inner.busy.load(Ordering::Relaxed)
    }

    pub fn abort(&self) {
        self.inner.abort.store(true, Ordering::Relaxed);
        // Cancelling the parent's tree is the only sensible policy: a result
        // from a child the user just aborted must not start a fresh parent run.
        if let Some(manager) = self.inner.subagents.get() {
            manager.cancel_tree(&self.session_id());
        }
    }

    /// The context a tool invocation gets: the focused project root, never the
    /// process cwd. A `!` line runs through the same `bash` tool, so a shell
    /// command from the composer and a shell command from the model agree.
    fn tool_context(&self) -> ToolContext {
        ToolContext {
            cwd: self.inner.cwd.clone(),
            session_id: self.session_id(),
            project_id: self.inner.project_id.clone(),
            abort: self.inner.abort.clone(),
            reads: self.inner.reads.clone(),
            cwd_override: Some(self.inner.runtime.cwd_override()),
            subagents: self
                .inner
                .subagents
                .get()
                .map(|manager| manager.clone() as Arc<dyn intron_core::subagent::SubagentHost>),
            subagent_depth: 0,
            agent_id: self.session_id(),
        }
    }

    /// The directory a `!` line runs in, for notes and tests.
    pub fn focus_root(&self) -> PathBuf {
        self.inner.runtime.current_dir()
    }

    /// Run a shell command in the focused project root and return what the
    /// `bash` tool would have returned. This is what shell mode submits: the
    /// command is not part of the transcript the model sees, and it costs no
    /// tokens.
    pub async fn run_shell(&self, command: &str) -> ToolResult {
        let command = command.trim();
        if command.is_empty() {
            return ToolResult::error("! needs a command");
        }
        let Some(tool) = self.inner.tools.get("bash") else {
            return ToolResult::error("! shell: no bash tool is registered");
        };
        // `!` lines own their abort flag, so a ^C aimed at a shell line is not
        // a ^C aimed at the model, and a stale abort from the previous line
        // does not poison the next one.
        self.inner.shell_abort.store(false, Ordering::Relaxed);
        let mut context = self.tool_context();
        context.abort = self.inner.shell_abort.clone();
        let args = serde_json::json!({ "command": command });
        tool.execute(&context, "shell", args).await
    }

    /// Abort a running `!` line without touching a model run.
    pub fn abort_shell(&self) {
        self.inner.shell_abort.store(true, Ordering::Relaxed);
    }

    pub fn steer(&self, text: String) -> PromptResult {
        if self.is_busy() {
            if let Ok(mut queue) = self.inner.steering.lock() {
                queue.push(Message::user(text));
            }
            PromptResult::Queued
        } else {
            PromptResult::Queued
        }
    }

    pub fn follow_up(&self, text: String) -> PromptResult {
        if let Ok(mut queue) = self.inner.follow_up.lock() {
            queue.push(Message::user(text));
        }
        PromptResult::Queued
    }

    pub async fn prompt(&self, text: String) -> Result<PromptResult> {
        let title = text.clone();
        self.run_user(Message::user(text), Some(title)).await
    }

    /// Deliver a synthetic background result and run the parent. The message is
    /// appended once and its title is not rewritten: an envelope is not a user
    /// prompt. If the parent is busy, it joins the existing steering queue,
    /// which already appends on consumption, so it is not duplicated. If the
    /// busy run finishes before it drains that queue, [`drain_steering`] starts
    /// the run the envelope needs instead of losing it.
    pub async fn deliver_background(&self, text: String) -> Result<PromptResult> {
        if self
            .inner
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            if let Ok(mut queue) = self.inner.steering.lock() {
                queue.push(Message::user(text));
            }
            return Ok(PromptResult::Queued);
        }
        self.inner.abort.store(false, Ordering::Relaxed);
        self.inner.scheme.begin_turn();
        let outcome = self.run(Some(Message::user(text)), None).await;
        self.inner.scheme.end_turn().await;
        self.inner.busy.store(false, Ordering::Relaxed);
        self.drain_steering().await;
        outcome.map(|outcome| PromptResult::Ran(Box::new(outcome)))
    }

    async fn run_user(&self, user: Message, title: Option<String>) -> Result<PromptResult> {
        if self
            .inner
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            if let Ok(mut queue) = self.inner.steering.lock() {
                queue.push(user);
            }
            return Ok(PromptResult::Queued);
        }
        self.inner.abort.store(false, Ordering::Relaxed);
        // Everything the model's `eval` tool registers belongs to this run and
        // is removed when it ends, including on an error or an abort.
        self.inner.scheme.begin_turn();
        let outcome = self.run(Some(user), title.as_deref()).await;
        self.inner.scheme.end_turn().await;
        self.inner.busy.store(false, Ordering::Relaxed);
        self.drain_steering().await;
        outcome.map(|outcome| PromptResult::Ran(Box::new(outcome)))
    }

    /// Run whatever arrived after the agent's last steering check. A run owns
    /// the queue while it is active; only the transition from busy to idle may
    /// claim these leftovers. Appending happens here, exactly once, so a
    /// background result cannot be silently dropped at the end of a run.
    async fn drain_steering(&self) {
        loop {
            let messages = match self.inner.steering.lock() {
                Ok(mut queue) if !queue.is_empty() => std::mem::take(&mut *queue),
                _ => return,
            };
            if self
                .inner
                .busy
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                // Another run already owns the queue and will consume it.
                if let Ok(mut queue) = self.inner.steering.lock() {
                    let mut restored = messages;
                    restored.append(&mut *queue);
                    *queue = restored;
                }
                return;
            }
            self.inner.abort.store(false, Ordering::Relaxed);
            self.inner.scheme.begin_turn();
            for message in &messages {
                if let Ok(mut session) = self.inner.session.lock() {
                    let _ = session.append_message(message.clone());
                }
            }
            if let Ok(mut index) = self.inner.session_index.lock() {
                index.touch(&self.session_id(), None);
                let _ = index.save();
            }
            let outcome = self.run(None, None).await;
            self.inner.scheme.end_turn().await;
            self.inner.busy.store(false, Ordering::Relaxed);
            if let Err(error) = outcome {
                tracing::warn!(%error, "a queued steering run failed");
            }
        }
    }

    async fn run(&self, user: Option<Message>, title: Option<&str>) -> Result<RunOutcome> {
        tracing::info!("worker: run start");
        if let Some(user) = user {
            {
                let mut session = self
                    .inner
                    .session
                    .lock()
                    .map_err(|_| Error::message("session poisoned"))?;
                session.append_message(user)?;
            }
            if let Some(title) = title {
                let mut index = self
                    .inner
                    .session_index
                    .lock()
                    .map_err(|_| Error::message("session index poisoned"))?;
                index.touch(&self.session_id(), Some(title));
                let _ = index.save();
            }
        }
        let messages = self
            .inner
            .session
            .lock()
            .map_err(|_| Error::message("session poisoned"))?
            .context_messages();
        let settings = self
            .inner
            .settings
            .lock()
            .map_err(|_| Error::message("settings poisoned"))?
            .clone();
        let tool_context = self.tool_context();
        let hooks = Arc::new(WorkerHooks {
            scheme: SchemeHooks::new(self.inner.scheme.host.clone()),
            steering: self.inner.steering.clone(),
            follow_up: self.inner.follow_up.clone(),
            abort: self.inner.abort.clone(),
        });

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let events = self.inner.events.clone();
        let forwarder = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let _ = events.send(event);
            }
        });

        let session = self.inner.session.clone();
        let session_index = self.inner.session_index.clone();
        let id = self.session_id();
        let on_message: Arc<dyn Fn(&Message) + Send + Sync> = Arc::new(move |message: &Message| {
            if let Ok(mut session) = session.lock() {
                let _ = session.append_message(message.clone());
            }
            if let Ok(mut index) = session_index.lock() {
                index.touch(&id, None);
            }
        });
        let session = self.inner.session.clone();
        let on_run_end: Arc<dyn Fn(RunEndReason, u32) + Send + Sync> =
            Arc::new(move |reason: RunEndReason, turns: u32| {
                if let Ok(mut session) = session.lock() {
                    let _ = session.append_run_end(reason.as_str(), turns);
                }
            });

        let provider = self
            .inner
            .provider
            .read()
            .map_err(|_| Error::message("provider poisoned"))?
            .clone();
        let mut agent = Agent {
            provider,
            tools: self.inner.tools.clone(),
            hooks,
            settings,
            session_id: self.session_id(),
            model: self.model(),
            effort: self.effort(),
            messages,
            prompt: self.build_prompt(),
            tool_context,
            abort: self.inner.abort.clone(),
            events: tx,
            on_message,
            on_run_end,
        };
        tracing::info!("worker: agent run");
        let outcome = agent.run().await;
        tracing::info!("worker: agent done");
        drop(agent);
        let _ = forwarder.await;
        self.record_recap();
        // The run-end event dispatch is asynchronous; a note it queued after
        // this point is flushed by the event loop callback. This catches notes
        // queued during the run itself when no UI sampler is running.
        self.flush_history();
        Ok(outcome)
    }

    fn build_prompt(&self) -> PromptSections {
        let mut prompt = self.inner.prompt.clone();
        if let Ok(sections) = self.inner.scheme.host.prompt_sections.read() {
            for section in sections.iter() {
                prompt.set(section.name.clone(), section.order, section.body.clone());
            }
        }
        prompt
    }

    pub fn model(&self) -> String {
        self.inner
            .settings
            .lock()
            .map(|settings| settings.model.clone())
            .unwrap_or_else(|_| "unknown".to_string())
    }

    pub fn provider_name(&self) -> String {
        self.inner
            .settings
            .lock()
            .map(|settings| settings.provider.clone())
            .unwrap_or_else(|_| "unknown".to_string())
    }

    pub fn selection(&self) -> Result<ModelSelection> {
        let settings = self
            .inner
            .settings
            .lock()
            .map_err(|_| Error::message("settings poisoned"))?;
        settings.selection()
    }

    /// Set a bare model or a `provider/model` reference. A provider prefix
    /// switches the provider; a bare model keeps the current one.
    pub fn select_model(&self, value: &str) -> Result<ModelSelection> {
        let current = self.selection()?;
        let mut selection =
            ModelSelection::resolve(None, Some(value), &current.provider, &current.model)?;
        selection.effort = self.resolve_effort(&selection.model);
        self.install_selection(&selection)?;
        Ok(selection)
    }

    /// Switch provider, optionally with a `provider/model` reference, and use
    /// that provider's default model when no model is given.
    pub fn select_provider(&self, value: &str) -> Result<ModelSelection> {
        let current = self.selection()?;
        let mut selection =
            ModelSelection::resolve(Some(value), None, &current.provider, &current.model)?;
        selection.effort = self.resolve_effort(&selection.model);
        self.install_selection(&selection)?;
        Ok(selection)
    }

    /// One-shot text generation for plugins. Like OpenCode's `generate.text`,
    /// it uses the provider and credentials already configured, creates no
    /// session, and appends nothing to the conversation.
    pub async fn generate_text(&self, prompt: &str, model: Option<&str>) -> Result<String> {
        let provider = self
            .inner
            .provider
            .read()
            .map_err(|_| Error::message("provider poisoned"))?
            .clone();
        let model = model.map(str::to_string).unwrap_or_else(|| self.model());
        let request = generate_request(&model, &self.session_id(), prompt);
        let future = intron_core::plugin::collect_text(provider.as_ref(), request);
        tokio::time::timeout(std::time::Duration::from_secs(60), future)
            .await
            .map_err(|_| Error::message("plugin generation timed out after 60 s"))?
    }

    /// List the current provider's models and mark the selected one. The TUI
    /// model picker will render this; it is not a transcript listing. Each
    /// choice carries the provider's advertised effort levels and the
    /// effective level for that model.
    pub async fn list_models(&self) -> Result<Vec<ModelChoice>> {
        let provider = self
            .inner
            .provider
            .read()
            .map_err(|_| Error::message("provider poisoned"))?
            .clone();
        let current = self.model();
        let mut models = provider.model_choices().await?;
        for model in &mut models {
            model.current = model.id == current;
            model.effort = choice_effort(self.stored_effort(&model.id).as_deref(), model);
        }
        if let Ok(mut slot) = self.inner.model_metadata.write() {
            *slot = models.clone();
        }
        Ok(models)
    }

    /// Ask the provider for model metadata in the background so `/model`
    /// argument completion and the status row have effort levels without
    /// blocking boot.
    fn refresh_model_metadata(&self) {
        let worker = self.clone();
        tokio::spawn(async move {
            let provider = worker
                .inner
                .provider
                .read()
                .ok()
                .map(|provider| provider.clone());
            let Some(provider) = provider else {
                return;
            };
            match provider.model_choices().await {
                Ok(models) => {
                    if let Ok(mut slot) = worker.inner.model_metadata.write() {
                        *slot = models;
                    }
                    worker.adopt_advertised_effort();
                }
                Err(error) => tracing::debug!(%error, "could not fetch model effort metadata"),
            }
        });
    }

    /// A model that was selected before its metadata arrived starts at its
    /// advertised default. Existing stored levels are left alone.
    fn adopt_advertised_effort(&self) {
        let model = self.model();
        if self.stored_effort(&model).is_some() {
            return;
        }
        if let Some(effort) = self.resolve_effort(&model) {
            self.persist_effort(&model, &effort);
        }
    }

    /// The stored level, preferring the Scheme host copy so a live `,set
    /// modelEffort` is visible without a restart.
    fn stored_effort(&self, model: &str) -> Option<String> {
        self.inner
            .scheme
            .host
            .settings
            .read()
            .ok()
            .and_then(|settings| settings.effort_for(model).map(str::to_string))
            .or_else(|| {
                self.inner
                    .settings
                    .lock()
                    .ok()
                    .and_then(|settings| settings.effort_for(model).map(str::to_string))
            })
    }

    /// The effective effort for a model: a stored level only when the model
    /// advertises it, otherwise its advertised default or middle level. A
    /// model that advertises no levels has no effort to send.
    fn resolve_effort(&self, model: &str) -> Option<String> {
        let stored = self.stored_effort(model);
        let metadata = self.inner.model_metadata.read().ok()?;
        match metadata.iter().find(|choice| choice.id == model) {
            Some(choice) if choice.efforts.is_empty() => None,
            Some(choice) => choice_effort(stored.as_deref(), choice),
            None => stored,
        }
    }

    /// The effort the status row and the next request should use.
    pub fn effort(&self) -> Option<String> {
        self.resolve_effort(&self.model())
    }

    /// The active agent label. This is display state for now: agent profiles
    /// arrive with the subagent work, which can replace this with a session's
    /// own agent id.
    pub fn agent(&self) -> String {
        self.inner
            .scheme
            .host
            .settings
            .read()
            .ok()
            .map(|settings| settings.agent.clone())
            .or_else(|| {
                self.inner
                    .settings
                    .lock()
                    .ok()
                    .map(|settings| settings.agent.clone())
            })
            .unwrap_or_else(|| intron_core::settings::DEFAULT_AGENT.to_string())
    }

    /// The agent catalog, defaults first and configured extras after them.
    pub fn agents(&self) -> Vec<String> {
        self.inner
            .scheme
            .host
            .settings
            .read()
            .ok()
            .map(|settings| settings.agent_catalog())
            .or_else(|| {
                self.inner
                    .settings
                    .lock()
                    .ok()
                    .map(|settings| settings.agent_catalog())
            })
            .unwrap_or_default()
    }

    /// Choose the active agent and persist it to settings.json. The catalog is
    /// the display-only seam the subagent work will extend; an unknown name is
    /// rejected so a typo cannot silently stick.
    pub fn select_agent(&self, name: &str) -> Result<String> {
        let selected = {
            let mut settings = self
                .inner
                .settings
                .lock()
                .map_err(|_| Error::message("settings poisoned"))?;
            settings.set_agent(name)?
        };
        // Persist the agent against the settings on disk. The runtime copy may
        // carry one-run CLI provider/model overrides; saving it here would make
        // those overrides permanent (e.g. a screenshot run with `--provider
        // mock` would erase the user's real provider).
        let mut persisted = Settings::load();
        if let Err(error) = persisted.set_agent(&selected) {
            tracing::warn!(%error, "could not persist the agent selection");
        } else if let Err(error) = persisted.save() {
            tracing::warn!(%error, "could not persist the agent selection");
        }
        if let Ok(mut settings) = self.inner.scheme.host.settings.write() {
            settings.agent = selected.clone();
            settings.agents = settings.agent_catalog();
        }
        Ok(selected)
    }

    fn persist_effort(&self, model: &str, effort: &str) {
        if self.stored_effort(model).as_deref() == Some(effort) {
            return;
        }
        match self.inner.settings.lock() {
            Ok(mut settings) => settings.set_effort(model, effort),
            Err(_) => return,
        }
        if let Ok(mut settings) = self.inner.scheme.host.settings.write() {
            settings.set_effort(model, effort);
        }
        self.save_effort_to_disk(model, effort);
    }

    /// Persist one effort against the on-disk settings, preserving provider,
    /// model and every other file field. The runtime settings may contain
    /// one-run CLI overrides and must not be the source for this write.
    fn save_effort_to_disk(&self, model: &str, effort: &str) {
        let mut persisted = Settings::load();
        persisted.set_effort(model, effort);
        if let Err(error) = persisted.save() {
            tracing::warn!(%error, "could not persist the model effort");
        }
    }

    /// Set the reasoning effort for the current model. The level must be in the
    /// model's advertised list; when metadata is unavailable, the conservative
    /// fallback list keeps a typo from being persisted.
    pub fn select_effort(&self, level: &str) -> Result<ModelSelection> {
        let level = level.trim();
        if level.is_empty() {
            return Err(Error::message("effort needs a level, e.g. /effort high"));
        }
        let mut selection = self.selection()?;
        let advertised = self
            .inner
            .model_metadata
            .read()
            .map_err(|_| Error::message("model metadata poisoned"))?
            .iter()
            .find(|choice| choice.id == selection.model)
            .cloned();
        match advertised {
            Some(choice) if choice.efforts.is_empty() => {
                return Err(Error::message(format!(
                    "model {} does not advertise reasoning effort",
                    selection.model
                )));
            }
            Some(choice) if !effort_is_advertised(level, &choice.efforts) => {
                return Err(Error::message(format!(
                    "`{level}` is not an advertised effort for {}; choose one of: {}",
                    selection.model,
                    choice.efforts.join(", ")
                )));
            }
            None if !FALLBACK_EFFORTS.contains(&level) => {
                return Err(Error::message(format!(
                    "metadata for {} is unavailable; choose one of: {}",
                    selection.model,
                    FALLBACK_EFFORTS.join(", ")
                )));
            }
            _ => {}
        }
        {
            let mut settings = self
                .inner
                .settings
                .lock()
                .map_err(|_| Error::message("settings poisoned"))?;
            settings.set_effort(&selection.model, level);
        }
        if let Ok(mut settings) = self.inner.scheme.host.settings.write() {
            settings.set_effort(&selection.model, level);
        }
        self.save_effort_to_disk(&selection.model, level);
        selection.effort = Some(level.to_string());
        Ok(selection)
    }

    /// Apply a model and, optionally, an effort in one user action.
    pub fn select_model_with_effort(
        &self,
        model: &str,
        effort: Option<&str>,
    ) -> Result<ModelSelection> {
        let mut selection = self.select_model(model)?;
        if let Some(effort) = effort.filter(|effort| !effort.trim().is_empty()) {
            selection = self.select_effort(effort)?;
        }
        Ok(selection)
    }

    fn install_selection(&self, selection: &ModelSelection) -> Result<()> {
        if self.provider_name() != selection.provider {
            let provider = build_provider(&selection.provider, self.inner.mock_script.as_deref())?;
            self.inner.provider_registry.register(provider.clone());
            *self
                .inner
                .provider
                .write()
                .map_err(|_| Error::message("provider poisoned"))? = provider;
            self.refresh_model_metadata();
        }
        {
            let mut settings = self
                .inner
                .settings
                .lock()
                .map_err(|_| Error::message("settings poisoned"))?;
            settings.provider = selection.provider.clone();
            settings.model = selection.model.clone();
            if let Some(effort) = &selection.effort {
                settings.set_effort(&selection.model, effort);
            }
            if let Err(error) = settings.save() {
                tracing::warn!(%error, "could not persist the model selection");
            }
        }
        if let Ok(mut current) = self.inner.scheme.host.model.write() {
            *current = selection.model.clone();
        }
        if let Ok(mut settings) = self.inner.scheme.host.settings.write() {
            settings.provider = selection.provider.clone();
            settings.model = selection.model.clone();
            if let Some(effort) = &selection.effort {
                settings.set_effort(&selection.model, effort);
            }
        }
        self.refresh_context_window(selection.model.clone());
        Ok(())
    }

    /// Append every note queued by `(history/append! ...)` to the current
    /// session and announce each one live. The queue is taken under one lock,
    /// and `history_flush` serializes concurrent drainers, so a note is
    /// persisted and announced exactly once. Returns how many were appended.
    pub fn flush_history(&self) -> usize {
        let _guard = self
            .inner
            .history_flush
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let pending = self.inner.scheme.host.take_pending_history();
        let mut appended = 0;
        for history in pending {
            match self.append_history_unlocked(history) {
                Ok(_) => appended += 1,
                Err(error) => tracing::warn!(%error, "could not append a history note"),
            }
        }
        appended
    }

    /// Append one note and announce it live. The public entry point serializes
    /// with [`flush_history`](Self::flush_history) so two producers cannot
    /// interleave session order and event order.
    pub fn append_history(&self, history: History) -> Result<intron_core::session::Entry> {
        let _guard = self
            .inner
            .history_flush
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.append_history_unlocked(history)
    }

    fn append_history_unlocked(&self, history: History) -> Result<intron_core::session::Entry> {
        let entry = {
            let mut session = self
                .inner
                .session
                .lock()
                .map_err(|_| Error::message("session poisoned"))?;
            session.append_history(history.clone())?
        };
        if let Ok(mut index) = self.inner.session_index.lock() {
            index.touch(&self.session_id(), None);
            let _ = index.save();
        }
        let _ = self.inner.events.send(AgentEvent::History {
            entry_id: entry.id.clone(),
            history,
        });
        Ok(entry)
    }

    /// Persisted notes on the current path, in transcript order.
    pub fn history_entries(&self) -> Vec<intron_core::session::Entry> {
        self.inner
            .session
            .lock()
            .map(|session| session.history_entries().into_iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The whole session path in order, for transcript replay. `run_end` and
    /// `recap` entries stay in the file for the agent; a replay helper picks
    /// the messages and history notes it understands.
    pub fn session_entries(&self) -> Vec<intron_core::session::Entry> {
        self.inner
            .session
            .lock()
            .map(|session| session.path_entries())
            .unwrap_or_default()
    }

    pub fn messages(&self) -> Vec<Message> {
        self.inner
            .session
            .lock()
            .map(|session| session.context_messages())
            .unwrap_or_default()
    }

    pub fn entries_json(&self) -> Value {
        self.inner
            .session
            .lock()
            .map(|session| serde_json::to_value(session.path_entries()).unwrap_or(Value::Null))
            .unwrap_or(Value::Null)
    }

    pub fn state_json(&self) -> Value {
        // `,set` and `(host/set-setting! ...)` write the Scheme host copy, so
        // state reports that copy. Reading the older worker copy here would
        // show a stale tableStyle after a live settings change.
        let (settings, table_style) = match self.inner.scheme.host.settings.read() {
            Ok(settings) => (settings.as_json(), settings.table_style),
            Err(_) => (Value::Null, TableBorderStyle::default()),
        };
        json!({
            "model": self.model(),
            "effort": self.effort(),
            "provider": self.provider_name(),
            "busy": self.is_busy(),
            "sessionId": self.session_id(),
            "sessionFile": self.session_file().map(|path| path.display().to_string()),
            "cwd": self.inner.cwd.display().to_string(),
            "projectId": self.inner.project_id,
            "subagentsRunning": self
                .inner
                .subagents
                .get()
                .map(|manager| manager.running())
                .unwrap_or(0),
            "tableStyle": table_style.as_str(),
            "contextWindow": self.context_window(),
            "tools": self.inner.tools.names(),
            "invalidTools": self
                .inner
                .tools
                .invalid_tools()
                .into_iter()
                .map(|(name, problem)| json!({
                    "name": name,
                    "path": problem.path(),
                    "reason": problem.reason,
                }))
                .collect::<Vec<_>>(),
            "toolSchemaWarnings": self
                .inner
                .tools
                .schema_warnings()
                .into_iter()
                .map(|(name, warning)| json!({
                    "name": name,
                    "path": warning.path(),
                    "reason": warning.reason,
                }))
                .collect::<Vec<_>>(),
            "toolsGeneration": self.inner.tools.generation(),
            "schemeGeneration": self.inner.scheme.host.generation(),
            "providers": self.inner.provider_registry.names(),
            "settings": settings,
        })
    }

    pub async fn eval(&self, source: &str) -> ReplResult {
        let result = self.inner.scheme.run_comma(source).await;
        // A REPL call can append a history note; persist it before returning
        // so a headless caller sees the same session the TUI sampled.
        self.flush_history();
        result
    }

    pub fn scheme(&self) -> Arc<SchemeKernel> {
        self.inner.scheme.clone()
    }

    pub fn tools(&self) -> ToolRegistry {
        self.inner.tools.clone()
    }

    /// Install an already-built provider. The CLI's `build_provider` is the
    /// normal path; tests use this to supply a deterministic, session-aware
    /// provider without a CLI flag.
    pub fn install_provider(&self, provider: Arc<dyn Provider>) {
        self.inner.provider_registry.register(provider.clone());
        if let Ok(mut slot) = self.inner.provider.write() {
            *slot = provider;
        }
    }

    pub fn skills(&self) -> SkillSet {
        self.inner
            .skills
            .skills
            .read()
            .map(|skills| skills.clone())
            .unwrap_or_default()
    }
}

/// The provider-backed [`TextGenerator`] a plugin sees.
struct WorkerGenerator {
    worker: Worker,
}

#[async_trait::async_trait]
impl TextGenerator for WorkerGenerator {
    async fn generate_text(&self, prompt: &str, model: Option<&str>) -> Result<String> {
        self.worker.generate_text(prompt, model).await
    }
}

struct WorkerHooks {
    scheme: SchemeHooks,
    steering: Arc<Mutex<Vec<Message>>>,
    follow_up: Arc<Mutex<Vec<Message>>>,
    abort: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl AgentHooks for WorkerHooks {
    async fn prepare_request(&self, request: &mut ProviderRequest) {
        self.scheme.prepare_request(request).await;
    }

    async fn finish_turn(&self, message: &Message) -> FinishTurn {
        if self.abort.load(Ordering::Relaxed) {
            return FinishTurn::Stop("aborted".to_string());
        }
        self.scheme.finish_turn(message).await
    }

    async fn before_tool_call(&self, name: &str, arguments: &Value) -> Option<(bool, String)> {
        self.scheme.before_tool_call(name, arguments).await
    }

    async fn after_tool_call(&self, name: &str, arguments: &Value, result: &mut ToolResult) {
        self.scheme.after_tool_call(name, arguments, result).await;
    }

    async fn steering_messages(&self) -> Vec<Message> {
        let mut messages = self
            .steering
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default();
        messages.extend(self.scheme.steering_messages().await);
        messages
    }

    async fn follow_up_messages(&self) -> Vec<Message> {
        let mut messages = self
            .follow_up
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default();
        messages.extend(self.scheme.follow_up_messages().await);
        messages
    }
}

fn build_provider(name: &str, mock_script: Option<&Path>) -> Result<Arc<dyn Provider>> {
    match name {
        "mock" => {
            let turns = match mock_script {
                Some(path) => {
                    let text = std::fs::read_to_string(path)?;
                    MockProvider::from_json(&text)?
                }
                None => default_mock(),
            };
            Ok(Arc::new(turns))
        }
        "opencode-go" => {
            let key = AuthStore::new().require_key(name, None)?;
            Ok(Arc::new(OpenCodeProvider::new(Some(key))))
        }
        other => Err(Error::message(format!(
            "unknown provider `{other}`; available providers: mock, opencode-go"
        ))),
    }
}

fn default_mock() -> MockProvider {
    let mut turns = Vec::new();
    for index in 0..256 {
        turns.push(MockProvider::say(format!(
            "mock provider ({index}): this is a scripted reply. Use /model or --provider opencode-go for a real model."
        )));
    }
    MockProvider::new(turns)
}

impl Worker {
    fn record_recap(&self) {
        let Ok(mut session) = self.inner.session.lock() else {
            return;
        };
        let path = session.path_entries();
        let mut facts = RecapFacts::from_path(&path);
        if let Some(last) = path.iter().rev().find(|entry| entry.kind == "run_end") {
            facts.apply_run_end(last);
        }
        let key = path
            .iter()
            .rev()
            .find(|entry| entry.kind != "recap")
            .map(|entry| entry.id.clone())
            .unwrap_or_default();
        let _ = session.append_recap(key, facts.sentence());
    }

    /// The one-sentence recap for the current session, written or computed.
    pub fn recap_text(&self) -> String {
        let Ok(session) = self.inner.session.lock() else {
            return "session unavailable".to_string();
        };
        if let Some(recap) = session.last_recap()
            && let Some(summary) = &recap.summary
        {
            return summary.clone();
        }
        let path = session.path_entries();
        let mut facts = RecapFacts::from_path(&path);
        if let Some(last) = path.iter().rev().find(|entry| entry.kind == "run_end") {
            facts.apply_run_end(last);
        }
        facts.sentence()
    }
}
