#![allow(unreachable_code)] // the bridge macro emits a tail unreachable for single-value returns

//! Scheme plugins: discovery, lifecycle, events, slots and the TUI bridges.
//!
//! A plugin is a `.scm` file (or a directory with a `plugin.scm`) under
//! `~/.config/intron/plugins`. It registers capabilities with the ordinary
//! registries plus the plugin-only ones:
//!
//! * `(register-plugin! id description setup)` declares a plugin and its
//!   setup procedure. The setup receives a context alist and returns a
//!   teardown procedure or `#f`.
//! * `(register-event! name proc)` observes agent events (`run-start`,
//!   `tool-start`, `run-end`, ...). Unlike hooks, any number may subscribe.
//! * `(register-slot! region name proc)` contributes lines to `footer`
//!   (below the transcript) or `composer` (above the prompt).
//! * `(register-spinner! frames interval-ms)` replaces the status spinner.
//! * `(register-key! name proc)` and `(register-command! name summary proc)`
//!   from the base kernel still apply; the owning plugin is recorded so
//!   `plugin/option` and `plugin/storage-*` are scoped correctly.
//!
//! The bridges here are thin. All state lives in
//! [`HostState`](crate::host::HostState); the UI samples slots and drains
//! composer actions without ever calling into Scheme from its own task.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use scheme_rs::exceptions::Exception;
use scheme_rs::proc::Procedure;
use scheme_rs::registry::bridge;
use scheme_rs::value::Value;
use serde_json::{Value as Json, json};
use tokio::sync::broadcast;

use intron_core::config;
use intron_core::error::Result as CoreResult;
use intron_core::event::AgentEvent;
use intron_core::plugin::{ComposerAction, PluginInfo, SpinnerSpec};
use intron_core::session::{History, TagTarget, Tags, Visibility};

use crate::host::{EventEntry, HostState, SlotEntry, require_host};
use crate::kernel::SchemeKernel;
use crate::scope::Scope;
use crate::value::{json_to_value, value_to_json, value_to_string};

/// Plugins that make up the default appearance. They are ordinary editable
/// files, seeded once; the marker keeps a deliberately deleted plugin deleted.
const DEFAULT_SPINNER: &str = include_str!("../../../assets/plugins/spinner-blips.scm");
const DEFAULT_TIMER: &str = include_str!("../../../assets/plugins/turn-timer.scm");
const DEFAULT_PLUGINS: [(&str, &str); 2] = [
    ("spinner-blips.scm", DEFAULT_SPINNER),
    ("turn-timer.scm", DEFAULT_TIMER),
];

/// Seed missing default plugins the first time this config is seen.
///
/// A directory without the marker predates the marker (or is a fresh one); add
/// whatever defaults are missing and mark it. After that, the directory is the
/// user's: removing a default plugin does not bring it back.
fn seed_default_plugins(dir: &Path) {
    let existed = dir.exists();
    if !existed {
        let _ = config::ensure_dir(dir);
    }
    // v1 of the seeded spinner predates per-cell colours and the firework
    // design. v2 still hard-codes the orange instead of reading the palette.
    // Replace exactly those seeded files; a user-edited one is left alone
    // unless it still has the default signature.
    let spinner = dir.join("spinner-blips.scm");
    if let Ok(text) = std::fs::read_to_string(&spinner)
        && ((text.starts_with(";;; A red Knight Rider blip")
            && !text.contains("spinner-frame-colors!"))
            || (text.starts_with(";;; intron default plugin: spinner-blips v2")
                && text.contains("(spinner-color! \"#fab283\")")))
    {
        let _ = std::fs::write(&spinner, DEFAULT_SPINNER);
    }
    let marker = dir.join(".seeded");
    if marker.exists() {
        return;
    }
    for (name, body) in DEFAULT_PLUGINS {
        let path = dir.join(name);
        if !path.exists() {
            let _ = std::fs::write(path, body);
        }
    }
    let _ = std::fs::write(marker, "1\n");
}

/// Walk the plugin directory in a stable order.
pub fn discover(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension == "scm") {
            files.push(path);
        } else if path.is_dir() {
            let nested = path.join("plugin.scm");
            if nested.is_file() {
                files.push(nested);
            }
        }
    }
    files.sort();
    files
}

impl SchemeKernel {
    /// Call a procedure as `plugin`, with `plugin/...` bridges scoped to it.
    ///
    /// `plugin_scope` is taken before the interpreter lock and held across the
    /// await, so two tasks cannot observe each other's current plugin.
    pub async fn call_as(
        &self,
        plugin: &str,
        procedure: &Procedure,
        args: &[Value],
    ) -> CoreResult<Vec<Value>> {
        let _scope = self.host.plugin_scope.lock().await;
        let previous = self
            .host
            .current_plugin
            .write()
            .map(|mut current| current.replace(plugin.to_string()))
            .unwrap_or(None);
        let _reset = self.host.enter_scope(Scope::plugin(plugin));
        let result = self.call(procedure, args).await;
        if let Ok(mut current) = self.host.current_plugin.write() {
            *current = previous;
        }
        result
    }

    /// Load every plugin file without running its setup.
    ///
    /// The file's top-level forms are evaluated in the live image, so it can
    /// define helpers and call `register-plugin!`. Setup runs later, after all
    /// files are loaded, which lets one plugin depend on another's helpers.
    pub async fn load_plugins(&self) -> Vec<(PathBuf, String)> {
        let dir = config::plugins_dir();
        seed_default_plugins(&dir);
        let mut errors = Vec::new();
        for path in discover(&dir) {
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(error) => {
                    errors.push((path.clone(), error.to_string()));
                    continue;
                }
            };
            for form in crate::kernel::split_forms(&text) {
                if let Err(error) = self.eval(&form).await {
                    errors.push((path.clone(), format!("{error}")));
                    break;
                }
            }
        }
        errors
    }

    /// Run the setup procedure of every declared plugin once.
    ///
    /// A plugin is marked loaded even when setup raises, with the error kept
    /// for `/plugins`, so a broken extension does not disappear silently.
    pub async fn run_plugins(&self) {
        let entries: Vec<(String, Procedure)> = self
            .host
            .plugin_setups
            .read()
            .map(|setups| setups.clone())
            .unwrap_or_default();
        for (id, setup) in entries {
            let context = plugin_context(&self.host, &id);
            match self.call_as(&id, &setup, &[context]).await {
                Ok(values) => {
                    if let Some(teardown) = values
                        .first()
                        .and_then(|value| Procedure::try_from(value.clone()).ok())
                        && let Ok(mut teardowns) = self.host.plugin_teardowns.write()
                    {
                        teardowns.insert(id.clone(), teardown);
                    }
                    mark_plugin(&self.host, &id, Ok(()));
                }
                Err(error) => mark_plugin(&self.host, &id, Err(format!("{error}"))),
            }
        }
    }

    /// Tear down every plugin, clear its registrations, and load and run the
    /// current files again.
    pub async fn reload_plugins(&self) -> Vec<(PathBuf, String)> {
        self.teardown_plugins().await;
        if let Ok(mut current) = self.host.current_plugin.write() {
            *current = None;
        }
        self.host.set_scope(Scope::init());
        if let Ok(mut setups) = self.host.plugin_setups.write() {
            setups.clear();
        }
        if let Ok(mut plugins) = self.host.plugins.write() {
            plugins.clear();
        }
        // A reload drops every plugin-owned registration and keeps init,
        // session and turn scopes. Session tweaks survive a reload; the agent
        // clears its own turn when the run ends.
        if let Ok(mut commands) = self.host.commands.write() {
            commands.retain(|entry| !entry.scope.is_plugin());
        }
        if let Ok(mut keys) = self.host.keys.write() {
            keys.retain(|entry| !entry.scope.is_plugin());
        }
        if let Ok(mut status) = self.host.status.write() {
            status.retain(|entry| !entry.scope.is_plugin());
        }
        if let Ok(mut panes) = self.host.panes.write() {
            panes.retain(|entry| !entry.scope.is_plugin());
        }
        if let Ok(mut events) = self.host.events.write() {
            events.retain(|entry| !entry.scope.is_plugin());
        }
        if let Ok(mut slots) = self.host.slots.write() {
            slots.retain(|entry| !entry.scope.is_plugin());
        }
        if let Ok(mut sections) = self.host.prompt_sections.write() {
            sections.retain(|entry| !entry.scope.is_plugin());
        }
        if let Ok(mut providers) = self.host.providers.write() {
            providers.retain(|(owner, _)| !owner.is_plugin());
        }
        if let Ok(mut hooks) = self.host.hooks.write() {
            hooks.retain(|_, (owner, _)| !owner.is_plugin());
        }
        if let Ok(mut tool_scopes) = self.host.tool_scopes.write() {
            let names: Vec<String> = tool_scopes
                .iter()
                .filter(|(_, owner)| owner.is_plugin())
                .map(|(name, _)| name.clone())
                .collect();
            for name in &names {
                self.host.tools.unregister(name);
                tool_scopes.remove(name);
            }
        }
        if let Ok(mut spinner) = self.host.spinner.write() {
            *spinner = SpinnerSpec::default();
        }
        if let Ok(mut options) = self.host.plugin_options.write() {
            // A reload also picks up an edited plugins.json.
            *options = config::read_json(&config::plugin_options_file()).unwrap_or(Json::Null);
        }
        let errors = self.load_plugins().await;
        self.run_plugins().await;
        errors
    }

    /// Call each teardown procedure, newest first.
    pub async fn teardown_plugins(&self) {
        let teardowns: Vec<(String, Procedure)> = self
            .host
            .plugin_teardowns
            .write()
            .map(|mut teardowns| teardowns.drain().collect())
            .unwrap_or_default();
        for (id, procedure) in teardowns.into_iter().rev() {
            let _ = self.call_as(&id, &procedure, &[]).await;
        }
    }

    /// Call every procedure subscribed to `event` with its JSON payload.
    pub async fn dispatch_event(&self, event: &AgentEvent) {
        // A history note is a UI notification. Dispatching it back to plugins
        // would let an `"*"` subscriber append another note from its own
        // history handler, forever.
        if matches!(event, AgentEvent::History { .. }) {
            return;
        }
        let (name, payload) = intron_core::plugin::agent_event(event);
        let entries: Vec<(String, Procedure)> = self
            .host
            .events
            .read()
            .map(|events| {
                events
                    .iter()
                    .filter(|entry| entry.event == name || entry.event == "*")
                    .map(|entry| (entry.plugin.clone(), entry.procedure.clone()))
                    .collect()
            })
            .unwrap_or_default();
        if entries.is_empty() {
            return;
        }
        // Streaming deltas are useful as an activity signal, not as a token
        // feed. Coalesce them to one dispatch per 100 ms; every structural
        // event still arrives in order and unthrottled. A plugin that needs
        // every token can read the session file.
        let streaming = matches!(
            event,
            AgentEvent::MessageUpdate {
                update: intron_core::event::MessageUpdate::Delta { .. }
                    | intron_core::event::MessageUpdate::ThinkingDelta { .. }
                    | intron_core::event::MessageUpdate::ToolCallDelta { .. },
                ..
            }
        );
        if streaming {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            let last = self
                .host
                .last_delta
                .swap(now, std::sync::atomic::Ordering::Relaxed);
            if now.saturating_sub(last) < 100 {
                return;
            }
        }
        let payload = json_to_value(&payload);
        for (plugin, procedure) in entries {
            let _ = self
                .call_as(&plugin, &procedure, std::slice::from_ref(&payload))
                .await;
        }
    }

    /// Call every plugin slot in `region` and return `(name, lines)`.
    pub async fn slot_lines(&self, region: &str) -> Vec<(String, Vec<String>)> {
        let entries: Vec<(String, String, Procedure)> = self
            .host
            .slots
            .read()
            .map(|slots| {
                slots
                    .iter()
                    .filter(|entry| entry.region == region)
                    .map(|entry| {
                        (
                            entry.plugin.clone(),
                            entry.name.clone(),
                            entry.procedure.clone(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut out = Vec::new();
        for (plugin, name, procedure) in entries {
            let lines = match self.call_as(&plugin, &procedure, &[]).await {
                Ok(values) => values_to_lines(&values),
                Err(error) => vec![format!("!{error}")],
            };
            out.push((name, lines));
        }
        out
    }

    /// A copy of the loaded plugin list for `/plugins`.
    pub fn plugin_listing(&self) -> Vec<PluginInfo> {
        self.host
            .plugins
            .read()
            .map(|plugins| plugins.clone())
            .unwrap_or_default()
    }
}

/// Build the one argument every setup receives: an alist describing itself.
fn plugin_context(host: &Arc<HostState>, id: &str) -> Value {
    let options = host
        .plugin_options
        .read()
        .ok()
        .and_then(|options| options.get(id).cloned())
        .unwrap_or(Json::Null);
    json_to_value(&json!({
        "id": id,
        "options": options,
    }))
}

fn mark_plugin(host: &Arc<HostState>, id: &str, outcome: std::result::Result<(), String>) {
    if let Ok(mut plugins) = host.plugins.write()
        && let Some(info) = plugins.iter_mut().find(|info| info.id == id)
    {
        info.loaded = outcome.is_ok();
        info.error = outcome.err();
    }
}

fn values_to_lines(values: &[Value]) -> Vec<String> {
    match values {
        [] => Vec::new(),
        [value] => match value_to_json(value) {
            Json::String(text) => text.lines().map(str::to_string).collect(),
            Json::Array(items) => items
                .into_iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect(),
            Json::Null => Vec::new(),
            other => vec![other.to_string()],
        },
        values => values
            .iter()
            .map(|value| match value_to_json(value) {
                Json::String(text) => text,
                other => other.to_string(),
            })
            .collect(),
    }
}

/// Observe agent events on a task of its own. Event procedures can call the
/// model and take their time; ordering is preserved and the UI never waits.
///
/// `after_dispatch` is the worker's history flush: `(history/append! ...)`
/// only queues, and this is where a note produced by a slow `run-end` handler
/// is appended to the session exactly once.
pub fn run_event_loop(
    kernel: Arc<SchemeKernel>,
    mut events: broadcast::Receiver<AgentEvent>,
    after_dispatch: Arc<dyn Fn() + Send + Sync>,
) {
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    kernel.dispatch_event(&event).await;
                    after_dispatch();
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

// --- plugin declaration and event/slot/spinner registries -------------------

#[bridge(name = "register-plugin!", lib = "(intron host)")]
pub fn register_plugin(id: Value, description: Value, setup: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let id = value_to_string(&id)?;
    let description = value_to_string(&description)?;
    let setup: Procedure = setup
        .clone()
        .try_into()
        .map_err(|_| Exception::error("register-plugin!: setup must be a procedure"))?;
    if let Ok(mut plugins) = host.plugins.write()
        && !plugins.iter().any(|info| info.id == id)
    {
        plugins.push(PluginInfo {
            id: id.clone(),
            description,
            loaded: false,
            error: None,
        });
    }
    host.plugin_setups
        .write()
        .map_err(|_| Exception::error("plugin setups poisoned"))?
        .push((id.clone(), setup));
    host.bump();
    Ok(Value::from(id))
}

#[bridge(name = "register-event!", lib = "(intron host)")]
pub fn register_event(name: Value, procedure_value: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let event = value_to_string(&name)?;
    let procedure: Procedure = procedure_value
        .clone()
        .try_into()
        .map_err(|_| Exception::error("register-event!: expected a procedure"))?;
    let plugin = host.current_plugin_name();
    host.events
        .write()
        .map_err(|_| Exception::error("events poisoned"))?
        .push(EventEntry {
            plugin,
            scope: host.current_scope(),
            event: event.clone(),
            procedure,
        });
    host.bump();
    Ok(Value::from(event))
}

#[bridge(name = "register-slot!", lib = "(intron host)")]
pub fn register_slot(
    region: Value,
    name: Value,
    procedure_value: Value,
) -> Result<Value, Exception> {
    let host = require_host()?;
    let region = value_to_string(&region)?;
    if region != "footer" && region != "composer" {
        return Err(Exception::error(
            "register-slot!: region must be \"footer\" or \"composer\"",
        ));
    }
    let name = value_to_string(&name)?;
    let procedure: Procedure = procedure_value
        .clone()
        .try_into()
        .map_err(|_| Exception::error("register-slot!: expected a procedure"))?;
    let plugin = host.current_plugin_name();
    let mut slots = host
        .slots
        .write()
        .map_err(|_| Exception::error("slots poisoned"))?;
    slots.retain(|entry| !(entry.plugin == plugin && entry.name == name));
    slots.push(SlotEntry {
        plugin,
        scope: host.current_scope(),
        name: name.clone(),
        region,
        procedure,
    });
    drop(slots);
    host.bump();
    Ok(Value::from(name))
}

#[bridge(name = "register-spinner!", lib = "(intron host)")]
pub fn register_spinner(frames: Value, interval_ms: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let frames = match value_to_json(&frames) {
        Json::Array(items) => items
            .into_iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect::<Vec<_>>(),
        Json::String(text) => text.chars().map(|ch| ch.to_string()).collect(),
        _ => {
            return Err(Exception::error(
                "register-spinner!: expected a list of strings",
            ));
        }
    };
    if frames.is_empty() {
        return Err(Exception::error(
            "register-spinner!: at least one frame is required",
        ));
    }
    // Scheme numbers arrive as f64 through the JSON conversion.
    let interval_ms = value_to_json(&interval_ms)
        .as_f64()
        .unwrap_or(120.0)
        .max(16.0) as u64;
    let previous = host
        .spinner
        .read()
        .map(|spinner| spinner.clone())
        .unwrap_or_default();
    let spec = merge_spinner(&previous, frames, interval_ms);
    *host
        .spinner
        .write()
        .map_err(|_| Exception::error("spinner poisoned"))? = spec.clone();
    host.bump();
    Ok(json_to_value(&json!({
        "frames": spec.frames.len(),
        "intervalMs": spec.interval_ms,
    })))
}

// --- plugin options and storage ---------------------------------------------

/// Set per-cell colours for every frame, as one flat list of `#rrggbb`
/// strings. The cell width comes from the frames registered just before it.
///
/// A flat list avoids the JSON object/array ambiguity in `value_to_json`: a
/// list of lists would be read as an association list.
/// A two-argument `register-spinner!` from an older plugin keeps the colours
/// of a frame set it reproduces exactly.
///
/// The default blip plugin was seeded before per-cell colours existed. Without
/// this merge, restarting with that file would replace the gradient with one
/// flat colour; a custom frame set still starts with a clean slate.
fn merge_spinner(previous: &SpinnerSpec, frames: Vec<String>, interval_ms: u64) -> SpinnerSpec {
    let frame_colors = if previous.frames == frames {
        previous.frame_colors.clone()
    } else {
        Vec::new()
    };
    SpinnerSpec {
        frames,
        interval_ms,
        color: previous.color.clone(),
        frame_colors,
    }
}

#[bridge(name = "spinner-frame-colors!", lib = "(intron host)")]
pub fn spinner_frame_colors(frames: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let flat: Vec<String> = serde_json::from_value(value_to_json(&frames))
        .map_err(|error| Exception::error(format!("spinner-frame-colors!: {error}")))?;
    let mut spinner = host
        .spinner
        .write()
        .map_err(|_| Exception::error("spinner poisoned"))?;
    let width = spinner
        .frames
        .first()
        .map(|frame| frame.chars().count())
        .unwrap_or(0);
    if width == 0 || flat.len() != spinner.frames.len() * width {
        return Err(Exception::error(format!(
            "spinner-frame-colors!: {} colours for {} frames of {} cells",
            flat.len(),
            spinner.frames.len(),
            width
        )));
    }
    if spinner
        .frames
        .iter()
        .any(|frame| frame.chars().count() != width)
    {
        return Err(Exception::error(
            "spinner-frame-colors!: every frame must have the same cell count",
        ));
    }
    spinner.frame_colors = flat.chunks(width).map(<[String]>::to_vec).collect();
    drop(spinner);
    host.bump();
    Ok(Value::null())
}

#[bridge(name = "spinner-color!", lib = "(intron host)")]
pub fn spinner_color(color: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let color = value_to_string(&color)?;
    if !color.starts_with('#') || (color.len() != 7 && color.len() != 4) {
        return Err(Exception::error(
            "spinner-color!: expected a #rrggbb or #rgb colour",
        ));
    }
    host.spinner
        .write()
        .map_err(|_| Exception::error("spinner poisoned"))?
        .color = Some(color.clone());
    host.bump();
    Ok(Value::from(color))
}

#[bridge(name = "plugin/id", lib = "(intron host)")]
pub fn plugin_id() -> Result<Value, Exception> {
    let host = require_host()?;
    Ok(Value::from(host.current_plugin().unwrap_or_default()))
}

#[bridge(name = "plugin/option", lib = "(intron host)")]
pub fn plugin_option(key: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let Some(id) = host.current_plugin() else {
        return Ok(Value::null());
    };
    let key = value_to_string(&key)?;
    let value = host
        .plugin_options
        .read()
        .ok()
        .and_then(|options| options.get(&id).cloned())
        .and_then(|options| options.get(&key).cloned())
        .unwrap_or(Json::Null);
    Ok(json_to_value(&value))
}

#[bridge(name = "plugin/options", lib = "(intron host)")]
pub fn plugin_options() -> Result<Value, Exception> {
    let host = require_host()?;
    let Some(id) = host.current_plugin() else {
        return Ok(Value::null());
    };
    let value = host
        .plugin_options
        .read()
        .ok()
        .and_then(|options| options.get(&id).cloned())
        .unwrap_or(Json::Null);
    Ok(json_to_value(&value))
}

#[bridge(name = "plugin/storage-get", lib = "(intron host)")]
pub fn plugin_storage_get(key: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let Some(id) = host.current_plugin() else {
        return Ok(Value::null());
    };
    let key = value_to_string(&key)?;
    let state = read_plugin_state(&host, &id)?;
    Ok(json_to_value(
        &state.get(&key).cloned().unwrap_or(Json::Null),
    ))
}

#[bridge(name = "plugin/storage-set!", lib = "(intron host)")]
pub fn plugin_storage_set(key: Value, value: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let Some(id) = host.current_plugin() else {
        return Err(Exception::error("plugin/storage-set!: no current plugin"));
    };
    let key = value_to_string(&key)?;
    let value = value_to_json(&value);
    let mut state = read_plugin_state(&host, &id)?;
    match &mut state {
        Json::Object(object) => {
            object.insert(key.clone(), value);
        }
        other => *other = json!({ key.clone(): value }),
    }
    write_plugin_state(&host, &id, &state)?;
    Ok(Value::from(key))
}

fn read_plugin_state(host: &Arc<HostState>, id: &str) -> Result<Json, Exception> {
    if let Ok(state) = host.plugin_state.lock()
        && let Some(value) = state.get(id)
    {
        return Ok(value.clone());
    }
    let path = config::plugin_state_dir().join(format!("{id}.json"));
    let value = config::read_json(&path).unwrap_or_else(|| json!({}));
    if let Ok(mut state) = host.plugin_state.lock() {
        state.insert(id.to_string(), value.clone());
    }
    Ok(value)
}

fn write_plugin_state(host: &Arc<HostState>, id: &str, value: &Json) -> Result<(), Exception> {
    let path = config::plugin_state_dir().join(format!("{id}.json"));
    config::write_json(&path, value).map_err(Exception::error)?;
    if let Ok(mut state) = host.plugin_state.lock() {
        state.insert(id.to_string(), value.clone());
    }
    Ok(())
}

// --- notifications, terminal title, generation ------------------------------

#[bridge(name = "host/millis", lib = "(intron host)")]
pub fn host_millis() -> Result<Value, Exception> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64;
    Ok(Value::from(millis))
}

#[bridge(name = "session/id", lib = "(intron host)")]
pub fn session_id() -> Result<Value, Exception> {
    let host = require_host()?;
    Ok(Value::from(host.session_id()))
}

#[bridge(name = "session/transcript", lib = "(intron host)")]
pub fn session_transcript(max_chars: Value) -> Result<Value, Exception> {
    let max = value_to_json(&max_chars).as_f64().unwrap_or(12_000.0) as usize;
    let host = require_host()?;
    let session_id = host.session_id();
    let path = intron_core::session_index::SessionIndex::path_for(&session_id);
    if !path.is_file() {
        return Ok(Value::from(String::new()));
    }
    let session = intron_core::session::Session::open(&path)
        .map_err(|error| Exception::error(format!("{error}")))?;
    Ok(Value::from(compact_transcript(
        &session.context_messages(),
        max,
    )))
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    format!("{}…", text.chars().take(max).collect::<String>())
}

/// A compact transcript for a model prompt: user prompts, assistant prose and
/// a one-line tool call summary. The session file keeps the full record.
fn compact_transcript(messages: &[intron_core::message::Message], max: usize) -> String {
    use intron_core::message::{ContentBlock, Role};
    let start = messages
        .iter()
        .rposition(|message| message.role == Role::User)
        .unwrap_or(0);
    let mut blocks = Vec::new();
    for message in &messages[start..] {
        match message.role {
            Role::User => blocks.push(format!("USER:\n{}", shorten(&message.text(), 1500))),
            Role::Assistant => {
                for block in &message.content {
                    match block {
                        ContentBlock::Text { text } if !text.trim().is_empty() => {
                            blocks.push(format!("ASSISTANT:\n{}", shorten(text, 1200)));
                        }
                        ContentBlock::ToolCall {
                            name, arguments, ..
                        } => {
                            blocks.push(format!(
                                "TOOL {name}({})",
                                shorten(&arguments.to_string(), 120)
                            ));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let text = blocks.join("\n\n");
    if text.chars().count() <= max {
        return text;
    }
    let head: String = text.chars().take(max * 2 / 5).collect();
    let tail: String = text
        .chars()
        .rev()
        .take(max.saturating_sub(max * 2 / 5 + 24))
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("{head}\n\n... (truncated) ...\n\n{tail}")
}

#[bridge(name = "host/notify", lib = "(intron host)")]
pub fn host_notify(text: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let text = value_to_string(&text)?;
    if let Ok(mut notes) = host.notes.lock() {
        notes.push(text);
    }
    Ok(Value::null())
}

/// Append a persisted note to the transcript. The host has no session handle,
/// so the note is queued and the worker appends it after an event dispatch, a
/// run, or an eval. The whole body is stored; the TUI caps the drawn block at
/// three rows and it is never part of the provider context.
///
/// Only `init.scm` and plugin code may append. The model's `eval` tool is
/// rejected even with `persist: true`, so a note is always an extension
/// decision rather than something the model wrote into the transcript.
///
/// ```scheme
/// (history/append! "Brief" "The parser and its tests changed")
/// ```
/// Show a local image inline in the transcript. The UI resolves a relative
/// path against the focused project root and renders it with the Kitty
/// graphics protocol in Ghostty; elsewhere it reports that previews need a
/// Kitty-graphics terminal. This is a presentation call and never persists
/// session content, so it is available from `,` evals and plugins alike.
///
/// ```scheme
/// (image/preview! "docs/screenshot-chat.png")
/// ```
#[bridge(name = "image/preview!", lib = "(intron host)")]
pub fn image_preview(path: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let path = value_to_string(&path)?.trim().to_string();
    if path.is_empty() {
        return Err(Exception::error("image/preview!: path is empty"));
    }
    host.push_image_preview(path);
    Ok(Value::null())
}

#[bridge(name = "history/append!", lib = "(intron host)")]
pub fn history_append(title: Value, text: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    if host.eval_tool_active() {
        return Err(Exception::error(
            "history/append!: the model's eval tool cannot append history",
        ));
    }
    let scope = host.current_scope();
    if !(scope.is_init() || scope.is_plugin()) {
        return Err(Exception::error(
            "history/append!: only init.scm and plugins may append history",
        ));
    }
    let title = value_to_string(&title)?.trim().to_string();
    if title.is_empty() {
        return Err(Exception::error("history/append!: title is empty"));
    }
    let text = value_to_string(&text)?.trim().to_string();
    if text.is_empty() {
        return Err(Exception::error("history/append!: text is empty"));
    }
    let mut history = History::new(title, cap_history_text(sanitize_history_text(&text)));
    if let Some(plugin) = scope.plugin_id() {
        history = history.with_source(plugin);
    }
    host.push_history(history);
    Ok(Value::null())
}

/// Append a harness-only tag to the transcript. The first argument is the
/// machine kind, the second is an optional body, and the third is an alist of
/// options. Only `init.scm` and plugins may append, for the same reasons as
/// `(history/append! ...)`. A tag is hidden unless it explicitly asks for
/// transcript or panel visibility.
///
/// ```scheme
/// (history/tag! "progress"
///   "Parser split; 12 tests pass"
///   '(("title" . "Progress")
///     ("scope" . "session:intr_root")
///     ("visibility" . "transcript")
///     ("target" . (("entry" . "intr_run_end_id")))))
/// ```
#[bridge(name = "history/tag!", lib = "(intron host)")]
pub fn history_tag(kind: Value, text: Value, options: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    if host.eval_tool_active() {
        return Err(Exception::error(
            "history/tag!: the model's eval tool cannot append tags",
        ));
    }
    let scope = host.current_scope();
    if !(scope.is_init() || scope.is_plugin()) {
        return Err(Exception::error(
            "history/tag!: only init.scm and plugins may append tags",
        ));
    }

    let kind = value_to_string(&kind)?.trim().to_string();
    if kind.is_empty() {
        return Err(Exception::error("history/tag!: kind is empty"));
    }
    let text = cap_history_text(sanitize_history_text(&value_to_string(&text)?));
    let options = value_to_json(&options);
    let options = match options {
        Json::Null => Json::Object(Default::default()),
        Json::Object(object) => Json::Object(object),
        _ => {
            return Err(Exception::error(
                "history/tag!: options must be an alist or an object",
            ));
        }
    };

    let title = options
        .get("title")
        .and_then(Json::as_str)
        .map(sanitize_history_text)
        .unwrap_or_default();
    let visibility = visibility_from(options.get("visibility"));
    let scope_name = options
        .get("scope")
        .and_then(Json::as_str)
        .map(str::to_string);
    let target = match options.get("target") {
        Some(value) => Some(tag_target_from(value)?),
        None => None,
    };

    let mut tags = Tags {
        schema: 1,
        kind: Some(kind),
        target,
        scope: scope_name,
        visibility,
        extra: Default::default(),
    };
    for (key, value) in options.as_object().into_iter().flatten() {
        if matches!(
            key.as_str(),
            "title" | "scope" | "visibility" | "target" | "kind"
        ) {
            continue;
        }
        tags.extra.insert(key.clone(), value.clone());
    }

    let history = History {
        title,
        text,
        source: scope.plugin_id().map(str::to_string),
        tags: Some(tags),
    };
    host.push_history(history);
    Ok(Value::null())
}

fn visibility_from(value: Option<&Json>) -> Visibility {
    match value.and_then(Json::as_str) {
        None => Visibility::Hidden,
        Some("transcript") => Visibility::Transcript,
        Some("panel") => Visibility::Panel,
        Some("hidden") => Visibility::Hidden,
        Some(_) => Visibility::Unknown,
    }
}

fn tag_target_from(value: &Json) -> Result<TagTarget, Exception> {
    let Some(object) = value.as_object() else {
        return Err(Exception::error(
            "history/tag!: target must be an alist or an object",
        ));
    };
    let field = |name: &str| object.get(name).and_then(Json::as_str).map(str::to_string);
    let target = TagTarget {
        entry: field("entry"),
        from: field("from"),
        to: field("to"),
    };
    if target.entry.is_none() && target.from.is_none() && target.to.is_none() {
        return Err(Exception::error(
            "history/tag!: target needs entry, from or to",
        ));
    }
    Ok(target)
}

const HISTORY_TEXT_MAX: usize = 16 * 1024;

fn sanitize_history_text(text: &str) -> String {
    text.chars()
        .filter(|ch| *ch == '\n' || *ch == '\t' || !ch.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

fn cap_history_text(text: String) -> String {
    if text.chars().count() <= HISTORY_TEXT_MAX {
        return text;
    }
    text.chars().take(HISTORY_TEXT_MAX).collect()
}

#[bridge(name = "host/terminal-title!", lib = "(intron host)")]
pub fn host_terminal_title(text: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let text = single_line(&value_to_string(&text)?);
    if let Ok(mut title) = host.terminal_title.lock() {
        *title = Some(text);
    }
    Ok(Value::null())
}

/// Terminal titles are one line and must not carry terminal controls.
fn single_line(text: &str) -> String {
    let text: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[bridge(name = "host/generate-text", lib = "(intron host)")]
pub async fn host_generate_text(prompt: Value, model: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let prompt = value_to_string(&prompt)?;
    let model = value_to_string(&model)
        .ok()
        .filter(|model| !model.is_empty());
    let generator = host
        .generator
        .read()
        .ok()
        .and_then(|generator| generator.clone())
        .ok_or_else(|| Exception::error("host/generate-text: no provider is installed"))?;
    match generator.generate_text(&prompt, model.as_deref()).await {
        Ok(text) => Ok(Value::from(text)),
        Err(error) => Err(Exception::error(format!("{error}"))),
    }
}

/// A generation result that never raises: `((ok . #t) (text . "..."))` or
/// `((ok . #f) (error . "..."))`.
///
/// A plugin that paints a pending state needs to see a provider failure and
/// clear it. scheme-rs has no `guard`, so a raising bridge would abort the
/// handler with the pending flag still set.
#[bridge(name = "host/try-generate-text", lib = "(intron host)")]
pub async fn host_try_generate_text(prompt: Value, model: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let prompt = value_to_string(&prompt)?;
    let model = value_to_string(&model)
        .ok()
        .filter(|model| !model.is_empty());
    let result = match host
        .generator
        .read()
        .ok()
        .and_then(|generator| generator.clone())
    {
        Some(generator) => match generator.generate_text(&prompt, model.as_deref()).await {
            Ok(text) => json!({"ok": true, "text": text}),
            Err(error) => json!({"ok": false, "error": error.to_string()}),
        },
        None => json!({"ok": false, "error": "no provider is installed"}),
    };
    Ok(json_to_value(&result))
}

// --- composer access --------------------------------------------------------

#[bridge(name = "composer/text", lib = "(intron host)")]
pub fn composer_text() -> Result<Value, Exception> {
    let host = require_host()?;
    Ok(Value::from(
        host.composer
            .read()
            .map(|composer| composer.text.clone())
            .unwrap_or_default(),
    ))
}

#[bridge(name = "composer/cursor", lib = "(intron host)")]
pub fn composer_cursor() -> Result<Value, Exception> {
    let host = require_host()?;
    let (row, col) = host
        .composer
        .read()
        .map(|composer| (composer.cursor_row, composer.cursor_col))
        .unwrap_or((0, 0));
    Ok(json_to_value(&json!({"row": row, "col": col})))
}

#[bridge(name = "composer/selection", lib = "(intron host)")]
pub fn composer_selection() -> Result<Value, Exception> {
    let host = require_host()?;
    Ok(
        match host
            .composer
            .read()
            .ok()
            .and_then(|composer| composer.selection.clone())
        {
            Some(text) => Value::from(text),
            None => Value::null(),
        },
    )
}

fn push_action(host: &Arc<HostState>, action: ComposerAction) -> Result<Value, Exception> {
    host.composer_actions
        .lock()
        .map_err(|_| Exception::error("composer actions poisoned"))?
        .push(action);
    Ok(Value::null())
}

#[bridge(name = "composer/insert!", lib = "(intron host)")]
pub fn composer_insert(text: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    push_action(&host, ComposerAction::Insert(value_to_string(&text)?))
}

#[bridge(name = "composer/set-text!", lib = "(intron host)")]
pub fn composer_set_text(text: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    push_action(&host, ComposerAction::SetText(value_to_string(&text)?))
}

#[bridge(name = "composer/kill-line-start!", lib = "(intron host)")]
pub fn composer_kill_line_start() -> Result<Value, Exception> {
    let host = require_host()?;
    push_action(&host, ComposerAction::KillToLineStart)
}

#[bridge(name = "composer/kill-line-end!", lib = "(intron host)")]
pub fn composer_kill_line_end() -> Result<Value, Exception> {
    let host = require_host()?;
    push_action(&host, ComposerAction::KillToLineEnd)
}

#[bridge(name = "composer/yank!", lib = "(intron host)")]
pub fn composer_yank() -> Result<Value, Exception> {
    let host = require_host()?;
    push_action(&host, ComposerAction::Yank)
}

#[bridge(name = "composer/clear!", lib = "(intron host)")]
pub fn composer_clear() -> Result<Value, Exception> {
    let host = require_host()?;
    push_action(&host, ComposerAction::Clear)
}

// --- session data for plugins -----------------------------------------------

#[bridge(name = "session/list", lib = "(intron host)")]
pub fn session_list() -> Result<Value, Exception> {
    let index = intron_core::session_index::SessionIndex::load()
        .map_err(|error| Exception::error(format!("{error}")))?;
    let sessions: Vec<Json> = index
        .list()
        .into_iter()
        .map(|info| {
            json!({
                "id": info.id,
                "projectId": info.project_id,
                "title": info.title,
                "updatedAt": info.updated_at,
                "startDirectory": info.start_directory,
            })
        })
        .collect();
    Ok(json_to_value(&Json::Array(sessions)))
}

#[bridge(name = "session/messages", lib = "(intron host)")]
pub fn session_messages(session_id: Value) -> Result<Value, Exception> {
    let session_id = value_to_string(&session_id)?;
    let path = intron_core::session_index::SessionIndex::path_for(&session_id);
    if !path.is_file() {
        return Err(Exception::error(format!("no such session: {session_id}")));
    }
    let session = intron_core::session::Session::open(&path)
        .map_err(|error| Exception::error(format!("{error}")))?;
    let messages: Vec<Json> = session
        .context_messages()
        .into_iter()
        .map(|message| serde_json::to_value(message).unwrap_or(Json::Null))
        .collect();
    Ok(json_to_value(&Json::Array(messages)))
}

#[cfg(test)]
mod tests {
    use super::merge_spinner;
    use intron_core::plugin::SpinnerSpec;

    #[test]
    fn re_registering_the_same_frames_keeps_their_colours() {
        let previous = SpinnerSpec::default();
        let merged = merge_spinner(&previous, previous.frames.clone(), 80);
        assert_eq!(merged.frame_colors, previous.frame_colors);
        assert_eq!(merged.color, previous.color);
        assert_eq!(merged.interval_ms, 80);
    }

    #[test]
    fn a_different_frame_set_starts_without_colours() {
        let previous = SpinnerSpec::default();
        let merged = merge_spinner(&previous, vec!["A".to_string()], 40);
        assert!(merged.frame_colors.is_empty());
        assert_eq!(merged.interval_ms, 40);
    }
}
