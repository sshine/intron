//! The worker: one session, one provider, one agent, and the extension image.
//!
//! The Unix socket server and the TUI are both thin clients over this type.

pub mod serve;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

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
use intron_core::selection::{ModelChoice, ModelSelection};
use intron_core::session::Session;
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
    /// A `!` line owns its abort flag, separate from the model run.
    shell_abort: Arc<AtomicBool>,
    steering: Arc<Mutex<Vec<Message>>>,
    follow_up: Arc<Mutex<Vec<Message>>>,
    reads: Arc<Mutex<std::collections::HashMap<PathBuf, std::time::SystemTime>>>,
    /// The selected model's context window, when the provider advertises one.
    context_window: RwLock<Option<u64>>,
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
                shell_abort: Arc::new(AtomicBool::new(false)),
                steering: Arc::new(Mutex::new(Vec::new())),
                follow_up: Arc::new(Mutex::new(Vec::new())),
                reads: Arc::new(Mutex::new(std::collections::HashMap::new())),
                context_window: RwLock::new(None),
            }),
        };
        // Plugins observe the same event stream as the TUI, on a task of their
        // own: a slow event procedure must not delay a turn or the keyboard.
        worker
            .inner
            .scheme
            .host
            .set_generator(Arc::new(WorkerGenerator {
                worker: worker.clone(),
            }));
        intron_scheme::plugin::run_event_loop(
            worker.inner.scheme.clone(),
            worker.inner.events.subscribe(),
        );
        worker.refresh_context_window(worker.model());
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
        // Everything the model's `eval` tool registers belongs to this run and
        // is removed when it ends, including on an error or an abort.
        self.inner.scheme.begin_turn();
        let outcome = self.run(text).await;
        self.inner.scheme.end_turn().await;
        self.inner.busy.store(false, Ordering::Relaxed);
        outcome.map(|outcome| PromptResult::Ran(Box::new(outcome)))
    }

    async fn run(&self, text: String) -> Result<RunOutcome> {
        tracing::info!("worker: run start");
        let user = Message::user(text.clone());
        {
            let mut session = self
                .inner
                .session
                .lock()
                .map_err(|_| Error::message("session poisoned"))?;
            session.append_message(user.clone())?;
        }
        {
            let mut index = self
                .inner
                .session_index
                .lock()
                .map_err(|_| Error::message("session index poisoned"))?;
            index.touch(&self.session_id(), Some(&text));
            let _ = index.save();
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
        let selection =
            ModelSelection::resolve(None, Some(value), &current.provider, &current.model)?;
        self.install_selection(&selection)?;
        Ok(selection)
    }

    /// Switch provider, optionally with a `provider/model` reference, and use
    /// that provider's default model when no model is given.
    pub fn select_provider(&self, value: &str) -> Result<ModelSelection> {
        let current = self.selection()?;
        let selection =
            ModelSelection::resolve(Some(value), None, &current.provider, &current.model)?;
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
    /// model picker will render this; it is not a transcript listing.
    pub async fn list_models(&self) -> Result<Vec<ModelChoice>> {
        let provider = self
            .inner
            .provider
            .read()
            .map_err(|_| Error::message("provider poisoned"))?
            .clone();
        let current = self.model();
        let models = provider.list_models().await?;
        Ok(models
            .into_iter()
            .map(|id| ModelChoice {
                current: id == current,
                id,
            })
            .collect())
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
        }
        {
            let mut settings = self
                .inner
                .settings
                .lock()
                .map_err(|_| Error::message("settings poisoned"))?;
            settings.provider = selection.provider.clone();
            settings.model = selection.model.clone();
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
        }
        self.refresh_context_window(selection.model.clone());
        Ok(())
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
            "provider": self.provider_name(),
            "busy": self.is_busy(),
            "sessionId": self.session_id(),
            "sessionFile": self.session_file().map(|path| path.display().to_string()),
            "cwd": self.inner.cwd.display().to_string(),
            "projectId": self.inner.project_id,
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
        self.inner.scheme.run_comma(source).await
    }

    pub fn scheme(&self) -> Arc<SchemeKernel> {
        self.inner.scheme.clone()
    }

    pub fn tools(&self) -> ToolRegistry {
        self.inner.tools.clone()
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
