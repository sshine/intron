use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use scheme_rs::proc::Procedure;
use serde_json::Value as Json;

use intron_core::plugin::{
    ComposerAction, ComposerSnapshot, PluginInfo, SpinnerSpec, TextGenerator,
};
use intron_core::provider::ProviderSpec;
use intron_core::session::History;
use intron_core::settings::Settings;
use intron_core::tool::ToolRegistry;

use crate::output::OutputCapture;
use crate::registry::{CommandEntry, KeyEntry, PaneEntry, PromptEntry, StatusEntry};
use crate::runtime::SchemeRuntime;
use crate::scope::Scope;

/// A history note queued for a particular session. The host outlives a session
/// switch, so the session id is captured at queue time and the worker drops a
/// note that belongs to another transcript instead of appending it late.
#[derive(Debug, Clone)]
pub struct PendingHistory {
    pub session_id: String,
    pub history: History,
}

/// A Scheme procedure subscribed to an agent event.
pub struct EventEntry {
    pub plugin: String,
    pub scope: Scope,
    pub event: String,
    pub procedure: Procedure,
}

/// A Scheme procedure contributing lines to a named TUI region.
pub struct SlotEntry {
    pub plugin: String,
    pub scope: Scope,
    pub name: String,
    /// `footer` or `composer`. Status segments and panes keep their own
    /// registries for compatibility.
    pub region: String,
    pub procedure: Procedure,
}

/// Process-global extension state. scheme-rs bridge functions are free
/// functions, so the host they act on is a single process-wide value. One
/// process has one interpreter by design.
pub struct HostState {
    pub runtime: Arc<SchemeRuntime>,
    pub mode: String,
    pub cwd: RwLock<PathBuf>,
    pub session_id: RwLock<String>,
    pub project_id: RwLock<String>,
    pub model: RwLock<String>,
    pub settings: RwLock<Settings>,
    pub tools: ToolRegistry,
    pub hooks: RwLock<HashMap<String, (Scope, Procedure)>>,
    pub commands: RwLock<Vec<CommandEntry>>,
    pub keys: RwLock<Vec<KeyEntry>>,
    pub status: RwLock<Vec<StatusEntry>>,
    pub panes: RwLock<Vec<PaneEntry>>,
    pub prompt_sections: RwLock<Vec<PromptEntry>>,
    pub providers: RwLock<Vec<(Scope, ProviderSpec)>>,
    /// The owner of each registered tool, so a scope can remove it.
    pub tool_scopes: RwLock<HashMap<String, Scope>>,
    /// Event subscriptions from Scheme plugins. Hooks are one-per-name and
    /// shape the agent; events are many-per-name and observe it.
    pub events: RwLock<Vec<EventEntry>>,
    /// TUI regions contributed by plugins.
    pub slots: RwLock<Vec<SlotEntry>>,
    /// Plugins and their setup/teardown procedures, in file order.
    pub plugin_setups: RwLock<Vec<(String, Procedure)>>,
    pub plugin_teardowns: RwLock<HashMap<String, Procedure>>,
    /// Serializes plugin-scoped Scheme calls so `current_plugin` cannot leak
    /// between two tasks. Taken before the interpreter lock, never the other
    /// way around.
    pub plugin_scope: tokio::sync::Mutex<()>,
    /// The active plugin, used by `plugin/...` bridges. scheme-rs is one
    /// interpreter serialized by the runtime lock, so a process-global
    /// "current plugin" is unambiguous while `plugin_scope` is held.
    pub current_plugin: RwLock<Option<String>>,
    /// The owner recorded on a registration. `init.scm` runs in `Init`, plugin
    /// setup in `Plugin(id)`, a REPL eval in `Agent(id)` and an agent eval in
    /// `Turn`.
    pub current_scope: RwLock<Scope>,
    /// The active agent run, if any. `eval` from the loop can then register
    /// into a `Turn` scope that is cleared when the run ends.
    pub current_turn: RwLock<Option<u64>>,
    turn_counter: AtomicU64,
    /// Depth of the model's `eval` tool. `history/append!` is for init.scm and
    /// plugins, not for an eval inside an agent run; a guard around the tool's
    /// execution blocks it even when `persist: true` puts the eval in `Init`.
    eval_tool_depth: AtomicUsize,
    /// `plugins.json`: `{ "plugin-id": { ...options... } }`.
    pub plugin_options: RwLock<Json>,
    /// Per-plugin persisted state, cached and written on demand.
    pub plugin_state: Mutex<HashMap<String, Json>>,
    /// The loaded plugin list, for `/plugins`.
    pub plugins: RwLock<Vec<PluginInfo>>,
    pub spinner: RwLock<SpinnerSpec>,
    pub composer: RwLock<ComposerSnapshot>,
    pub composer_actions: Mutex<Vec<ComposerAction>>,
    /// Notices a plugin wants in the transcript, drained by the UI.
    pub notes: Mutex<Vec<String>>,
    /// Persisted transcript notes queued by `(history/append! ...)`. The host
    /// has no session handle; the worker drains this and appends to the
    /// session after an event dispatch, a run, or an eval. Each note keeps the
    /// session id it was queued for so a late note cannot land elsewhere.
    pub pending_history: Mutex<Vec<PendingHistory>>,
    /// Local image paths queued by `(image/preview! ...)`. The TUI drains
    /// these on the next wake and appends inline preview boxes to the
    /// transcript. This is presentation only, never session content.
    pub pending_image_previews: Mutex<Vec<String>>,
    /// Scheme `display`, `write` and `newline` write here instead of the
    /// process stdout, which would corrupt the TUI frame. An active eval takes
    /// the buffer as `ReplResult.output`; output outside an eval becomes a
    /// note.
    pub output: Mutex<OutputCapture>,
    /// A terminal title a plugin asked for, applied by the UI on the next frame.
    pub terminal_title: Mutex<Option<String>>,
    pub generator: RwLock<Option<Arc<dyn TextGenerator>>>,
    /// The last time a streaming delta was delivered to plugins. Deltas can
    /// arrive thousands of times a second; a plugin that wants every token can
    /// read the session instead.
    pub last_delta: AtomicU64,
    generation: AtomicU64,
}

impl HostState {
    pub fn new(
        runtime: Arc<SchemeRuntime>,
        mode: impl Into<String>,
        cwd: PathBuf,
        session_id: impl Into<String>,
        project_id: impl Into<String>,
        settings: Settings,
        tools: ToolRegistry,
    ) -> Self {
        let model = settings.model.clone();
        Self {
            runtime,
            mode: mode.into(),
            cwd: RwLock::new(cwd),
            session_id: RwLock::new(session_id.into()),
            project_id: RwLock::new(project_id.into()),
            model: RwLock::new(model),
            settings: RwLock::new(settings),
            tools,
            hooks: RwLock::new(HashMap::new()),
            commands: RwLock::new(Vec::new()),
            keys: RwLock::new(Vec::new()),
            status: RwLock::new(Vec::new()),
            panes: RwLock::new(Vec::new()),
            prompt_sections: RwLock::new(Vec::new()),
            providers: RwLock::new(Vec::new()),
            tool_scopes: RwLock::new(HashMap::new()),
            events: RwLock::new(Vec::new()),
            slots: RwLock::new(Vec::new()),
            plugin_setups: RwLock::new(Vec::new()),
            plugin_teardowns: RwLock::new(HashMap::new()),
            plugin_scope: tokio::sync::Mutex::new(()),
            current_plugin: RwLock::new(None),
            current_scope: RwLock::new(Scope::init()),
            current_turn: RwLock::new(None),
            turn_counter: AtomicU64::new(0),
            eval_tool_depth: AtomicUsize::new(0),
            plugin_options: RwLock::new(
                intron_core::config::read_json(&intron_core::config::plugin_options_file())
                    .unwrap_or(Json::Null),
            ),
            plugin_state: Mutex::new(HashMap::new()),
            plugins: RwLock::new(Vec::new()),
            spinner: RwLock::new(SpinnerSpec::default()),
            composer: RwLock::new(ComposerSnapshot::default()),
            composer_actions: Mutex::new(Vec::new()),
            notes: Mutex::new(Vec::new()),
            pending_history: Mutex::new(Vec::new()),
            pending_image_previews: Mutex::new(Vec::new()),
            output: Mutex::new(OutputCapture::default()),
            terminal_title: Mutex::new(None),
            generator: RwLock::new(None),
            last_delta: AtomicU64::new(0),
            generation: AtomicU64::new(0),
        }
    }

    pub fn current_plugin(&self) -> Option<String> {
        self.current_plugin.read().ok().and_then(|id| id.clone())
    }

    /// The owner recorded on a registration. `init.scm` registrations are
    /// owned by `init` and survive a plugin reload.
    pub fn current_plugin_name(&self) -> String {
        self.current_plugin().unwrap_or_else(|| "init".to_string())
    }

    /// The scope new registrations are recorded in.
    pub fn current_scope(&self) -> Scope {
        match self.current_scope.read() {
            Ok(scope) => scope.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    pub fn set_scope(&self, scope: Scope) {
        match self.current_scope.write() {
            Ok(mut current) => *current = scope,
            Err(poisoned) => *poisoned.into_inner() = scope,
        }
    }

    /// Replace the current scope and return the previous one.
    pub fn swap_scope(&self, scope: Scope) -> Scope {
        match self.current_scope.write() {
            Ok(mut current) => std::mem::replace(&mut *current, scope),
            Err(poisoned) => std::mem::replace(&mut *poisoned.into_inner(), scope),
        }
    }

    /// Run a call in `scope`, restoring the previous scope on drop.
    pub fn enter_scope(&self, scope: Scope) -> ScopeReset<'_> {
        let previous = self.swap_scope(scope);
        ScopeReset {
            host: self,
            previous,
        }
    }

    /// The root conversation agent's scope. A child agent uses its own id.
    pub fn agent_scope(&self) -> Scope {
        Scope::agent(self.session_id())
    }

    /// The active turn, or `None` outside an agent run.
    pub fn active_turn(&self) -> Option<u64> {
        match self.current_turn.read() {
            Ok(turn) => *turn,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// The scope an agent eval should register into: its turn when a run is
    /// active, otherwise the agent.
    pub fn turn_scope(&self) -> Scope {
        match self.active_turn() {
            Some(turn) => Scope::turn(self.session_id(), turn),
            None => self.agent_scope(),
        }
    }

    /// Open a turn. The caller must `take_turn` and clear its scope when the
    /// run ends, on every exit path.
    pub fn begin_turn(&self) -> u64 {
        let turn = self.turn_counter.fetch_add(1, Ordering::Relaxed) + 1;
        match self.current_turn.write() {
            Ok(mut current) => *current = Some(turn),
            Err(poisoned) => *poisoned.into_inner() = Some(turn),
        }
        turn
    }

    pub fn take_turn(&self) -> Option<u64> {
        match self.current_turn.write() {
            Ok(mut current) => current.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        }
    }

    /// Mark the model's `eval` tool as active for as long as the guard lives.
    /// History appends are rejected while it is held.
    pub fn begin_eval_tool(self: &Arc<Self>) -> EvalToolGuard {
        self.eval_tool_depth.fetch_add(1, Ordering::SeqCst);
        EvalToolGuard { host: self.clone() }
    }

    pub fn eval_tool_active(&self) -> bool {
        self.eval_tool_depth.load(Ordering::SeqCst) > 0
    }

    /// Remove every registration `scope` owns, including its descendants.
    /// Returns the number removed. `Init` is never removable from Scheme.
    pub fn clear_scope_tree(&self, scope: &Scope) -> usize {
        if scope.is_init() {
            return 0;
        }
        let mut removed = 0;
        macro_rules! clear_entries {
            ($field:ident) => {{
                if let Ok(mut entries) = self.$field.write() {
                    let before = entries.len();
                    entries.retain(|entry| !scope.owns(&entry.scope));
                    removed += before - entries.len();
                }
            }};
        }
        clear_entries!(commands);
        clear_entries!(keys);
        clear_entries!(status);
        clear_entries!(panes);
        clear_entries!(events);
        clear_entries!(slots);
        clear_entries!(prompt_sections);
        if let Ok(mut providers) = self.providers.write() {
            let before = providers.len();
            providers.retain(|(owner, _)| !scope.owns(owner));
            removed += before - providers.len();
        }
        if let Ok(mut hooks) = self.hooks.write() {
            let before = hooks.len();
            hooks.retain(|_, (owner, _)| !scope.owns(owner));
            removed += before - hooks.len();
        }
        if let Ok(mut tool_scopes) = self.tool_scopes.write() {
            let names: Vec<String> = tool_scopes
                .iter()
                .filter(|(_, owner)| scope.owns(owner))
                .map(|(name, _)| name.clone())
                .collect();
            for name in &names {
                self.tools.unregister(name);
                tool_scopes.remove(name);
            }
            removed += names.len();
        }
        if removed > 0 {
            self.bump();
        }
        removed
    }

    /// Registration counts keyed by scope tag, for `,scope`.
    pub fn scope_counts(&self) -> Vec<(String, usize)> {
        fn add(counts: &mut HashMap<String, usize>, scope: &Scope) {
            *counts.entry(scope.to_string()).or_default() += 1;
        }
        let mut counts = HashMap::new();
        macro_rules! count_entries {
            ($field:ident) => {
                if let Ok(entries) = self.$field.read() {
                    for entry in entries.iter() {
                        add(&mut counts, &entry.scope);
                    }
                }
            };
        }
        count_entries!(commands);
        count_entries!(keys);
        count_entries!(status);
        count_entries!(panes);
        count_entries!(events);
        count_entries!(slots);
        count_entries!(prompt_sections);
        if let Ok(providers) = self.providers.read() {
            for (owner, _) in providers.iter() {
                add(&mut counts, owner);
            }
        }
        if let Ok(hooks) = self.hooks.read() {
            for (owner, _) in hooks.values() {
                add(&mut counts, owner);
            }
        }
        if let Ok(tool_scopes) = self.tool_scopes.read() {
            for owner in tool_scopes.values() {
                add(&mut counts, owner);
            }
        }
        let mut out: Vec<(String, usize)> = counts.into_iter().collect();
        out.sort();
        out
    }

    pub fn set_generator(&self, generator: Arc<dyn TextGenerator>) {
        if let Ok(mut slot) = self.generator.write() {
            *slot = Some(generator);
        }
    }

    pub fn take_notes(&self) -> Vec<String> {
        self.notes
            .lock()
            .map(|mut notes| std::mem::take(&mut *notes))
            .unwrap_or_default()
    }

    /// Queue a note for the transcript. A dynamic boundary uses this when a
    /// repair must be visible to the user, not only to the log.
    pub fn push_note(&self, note: impl Into<String>) {
        if let Ok(mut notes) = self.notes.lock() {
            notes.push(note.into());
        }
    }

    /// Queue a persisted transcript note for the current session. The worker
    /// owns the session and takes the whole batch, so every queued note is
    /// appended exactly once.
    pub fn push_history(&self, history: History) {
        self.push_history_for(self.session_id(), history);
    }

    /// Queue a note for an explicit session. A caller that captured a session
    /// id before an await uses this to keep the note attached to that session.
    pub fn push_history_for(&self, session_id: impl Into<String>, history: History) {
        if let Ok(mut pending) = self.pending_history.lock() {
            pending.push(PendingHistory {
                session_id: session_id.into(),
                history,
            });
        }
    }

    pub fn take_pending_history(&self) -> Vec<PendingHistory> {
        self.pending_history
            .lock()
            .map(|mut pending| std::mem::take(&mut *pending))
            .unwrap_or_default()
    }

    /// Queue an inline image preview for the TUI. Relative paths are resolved
    /// by the UI against the focused project root.
    pub fn push_image_preview(&self, path: impl Into<String>) {
        if let Ok(mut pending) = self.pending_image_previews.lock() {
            pending.push(path.into());
        }
    }

    pub fn take_image_previews(&self) -> Vec<String> {
        self.pending_image_previews
            .lock()
            .map(|mut pending| std::mem::take(&mut *pending))
            .unwrap_or_default()
    }

    /// Scheme output is captured instead of written to stdout.
    /// `SchemeRuntime::eval_captured` brackets each REPL eval with
    /// `begin_output_capture` and `finish_output_capture` so the text lands in
    /// `ReplResult.output`.
    pub fn begin_output_capture(&self) {
        if let Ok(mut output) = self.output.lock() {
            output.begin();
        }
    }

    pub fn finish_output_capture(&self) -> String {
        self.output
            .lock()
            .map(|mut output| output.finish())
            .unwrap_or_default()
    }

    /// Append output produced by Scheme. Outside an eval there is no result to
    /// attach it to, so it becomes a transcript note; it is never written to
    /// the terminal, where it would leave ghost text across the ratatui frame.
    pub fn append_output(&self, text: &str) {
        let captured = self
            .output
            .lock()
            .map(|mut output| output.push(text))
            .unwrap_or(false);
        if captured {
            return;
        }
        let note = text.trim_end();
        if note.is_empty() {
            return;
        }
        if let Ok(mut notes) = self.notes.lock() {
            notes.push(note.to_string());
        }
    }

    pub fn take_terminal_title(&self) -> Option<String> {
        self.terminal_title
            .lock()
            .ok()
            .and_then(|mut title| title.take())
    }

    pub fn set_composer(&self, snapshot: ComposerSnapshot) {
        if let Ok(mut composer) = self.composer.write() {
            *composer = snapshot;
        }
    }

    pub fn take_composer_actions(&self) -> Vec<ComposerAction> {
        self.composer_actions
            .lock()
            .map(|mut actions| std::mem::take(&mut *actions))
            .unwrap_or_default()
    }

    pub fn bump(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    pub fn cwd(&self) -> PathBuf {
        self.cwd.read().map(|cwd| cwd.clone()).unwrap_or_default()
    }

    pub fn session_id(&self) -> String {
        self.session_id
            .read()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    pub fn project_id(&self) -> String {
        self.project_id
            .read()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    pub fn model(&self) -> String {
        self.model
            .read()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    pub fn hook_names(&self) -> Vec<String> {
        self.hooks
            .read()
            .map(|hooks| hooks.keys().cloned().collect())
            .unwrap_or_default()
    }
}

/// Clears the eval-tool marker on every exit path, including an error and a
/// cancelled future.
pub struct EvalToolGuard {
    host: Arc<HostState>,
}

impl Drop for EvalToolGuard {
    fn drop(&mut self) {
        self.host.eval_tool_depth.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Restores the previous registration scope when a scoped call returns, even
/// on an early return or a cancelled future.
pub struct ScopeReset<'a> {
    host: &'a HostState,
    previous: Scope,
}

impl Drop for ScopeReset<'_> {
    fn drop(&mut self) {
        self.host.set_scope(self.previous.clone());
    }
}

static HOST: OnceLock<Arc<HostState>> = OnceLock::new();

pub fn install(host: Arc<HostState>) -> Result<(), Arc<HostState>> {
    HOST.set(host)
}

pub fn host() -> Option<Arc<HostState>> {
    HOST.get().cloned()
}

pub fn require_host() -> Result<Arc<HostState>, scheme_rs::exceptions::Exception> {
    host().ok_or_else(|| {
        scheme_rs::exceptions::Exception::error(
            "the intron host is not installed; this library is only usable inside intron",
        )
    })
}
