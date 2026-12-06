use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use scheme_rs::value::Value;
use serde_json::Value as Json;

use intron_core::config;
use intron_core::error::{Error, Result};
use intron_core::settings::Settings;
use intron_core::tool::ToolRegistry;

use crate::host::{HostState, install};
use crate::registry::StatusSegment;
use crate::runtime::SchemeRuntime;
use crate::scope::Scope;
use crate::value::{json_to_value, value_to_json, values_to_json};

pub const DEFAULT_INIT: &str = include_str!("../../../assets/init.scm");

/* Ergonomic forms live in the kernel, not only in the default init file, so
an older init.scm still gets them. */
pub const PRELUDE: &str = r#"
(define-syntax define-tool
  (syntax-rules ()
    ((_ name (key value) ...)
     (register-tool! name (list (cons (quote key) value) ...)))))
(define-syntax define-hook
  (syntax-rules ()
    ((_ name proc) (set-hook! name proc))))
(define-syntax define-command
  (syntax-rules ()
    ((_ name summary body ...)
     (register-command! name summary (lambda (args) body ...)))))
(define-syntax define-plugin
  (syntax-rules ()
    ((_ id description body ...)
     (register-plugin! id description (lambda (context) body ...)))))

;; The default output procedures must not write to the process stdout while a
;; ratatui frame owns the terminal. scheme-rs's current output port lives on a
;; private continuation barrier, so the prelude proxies the default arities
;; through the host output buffer. An explicit port still reaches the original
;; procedure, and the captured text is returned as the REPL result output.
(define %intron-display display)
(define %intron-write write)
(define %intron-newline newline)
(define %intron-write-char write-char)
(define (display object . port)
  (if (null? port)
      (host/display-output object)
      (%intron-display object (car port))))
(define (write object . port)
  (if (null? port)
      (host/write-output object)
      (%intron-write object (car port))))
(define (newline . port)
  (if (null? port)
      (host/newline-output)
      (%intron-newline (car port))))
(define (write-char chr . port)
  (if (null? port)
      (host/write-char-output chr)
      (%intron-write-char chr (car port))))
"#;

#[derive(Debug, Clone)]
pub struct ReplResult {
    pub ok: bool,
    pub repr: String,
    pub output: String,
    pub changed: bool,
    pub persisted: bool,
    pub error: Option<String>,
}

pub struct SchemeKernel {
    pub host: Arc<HostState>,
    init_path: PathBuf,
    loaded_sources: Mutex<Vec<PathBuf>>,
}

impl SchemeKernel {
    pub fn boot(
        mode: impl Into<String>,
        cwd: PathBuf,
        session_id: impl Into<String>,
        project_id: impl Into<String>,
        settings: Settings,
        tools: ToolRegistry,
    ) -> Result<Arc<Self>> {
        let runtime = SchemeRuntime::new()?;
        let host = Arc::new(HostState::new(
            runtime.clone(),
            mode,
            cwd,
            session_id,
            project_id,
            settings,
            tools,
        ));
        install(host.clone()).map_err(|_| Error::message("a Scheme host is already installed"))?;
        let init_path = config::init_file();
        let kernel = Arc::new(Self {
            host,
            init_path,
            loaded_sources: Mutex::new(Vec::new()),
        });
        Ok(kernel)
    }

    pub async fn initialize(&self) -> Result<()> {
        self.initialize_with_init(true).await
    }

    pub async fn initialize_bare(&self) -> Result<()> {
        self.initialize_with_init(false).await
    }

    async fn initialize_with_init(&self, load_init: bool) -> Result<()> {
        tracing::info!("scheme: importing (rnrs) (intron host)");
        self.eval("(import (rnrs) (intron host))").await?;
        tracing::info!("scheme: import done");
        self.eval(PRELUDE).await?;
        if !load_init {
            return Ok(());
        }
        let mut init = if self.init_path.is_file() {
            std::fs::read_to_string(&self.init_path)?
        } else {
            if let Some(parent) = self.init_path.parent() {
                config::ensure_dir(parent)?;
            }
            std::fs::write(&self.init_path, DEFAULT_INIT)?;
            DEFAULT_INIT.to_string()
        };
        let mut migrated = false;
        if looks_like_guile(&init) {
            backup_init(&self.init_path)?;
            std::fs::write(&self.init_path, DEFAULT_INIT)?;
            init = DEFAULT_INIT.to_string();
            migrated = true;
        }
        let mut errors = Vec::new();
        for form in split_forms(&init) {
            if let Err(error) = self.eval(&form).await {
                errors.push(format!("{error}"));
            }
        }
        if !errors.is_empty() && !migrated {
            // A Guile init that did not advertise itself can still fail to read.
            // Record why before replacing it: a silent reset hides a real
            // extension mistake (for example an invalid tool schema).
            let problems = errors.join("; ");
            tracing::error!(
                %problems,
                path = %self.init_path.display(),
                "init.scm failed; moving it aside and writing the default"
            );
            self.host.push_note(format!("init.scm failed: {problems}"));
            backup_init(&self.init_path)?;
            std::fs::write(&self.init_path, DEFAULT_INIT)?;
            errors.clear();
            for form in split_forms(DEFAULT_INIT) {
                if let Err(error) = self.eval(&form).await {
                    errors.push(format!("{error}"));
                }
            }
        }
        if !errors.is_empty() {
            return Err(Error::message(format!(
                "init.scm had {} problem(s): {}",
                errors.len(),
                errors.join("; ")
            )));
        }
        Ok(())
    }

    pub async fn eval(&self, source: &str) -> Result<Vec<Value>> {
        self.host.runtime.eval(source).await
    }

    /// Evaluate `source` so registrations it makes are owned by `scope`.
    ///
    /// The scope is serialized by the same mutex as `call_as`, so two tasks
    /// cannot observe each other's scope, and it is restored on every exit.
    pub async fn eval_in_scope(&self, scope: Scope, source: &str) -> Result<Vec<Value>> {
        let _serial = self.host.plugin_scope.lock().await;
        let _reset = self.host.enter_scope(scope);
        self.eval(source).await
    }

    /// The captured-output form of [`eval_in_scope`].
    pub async fn eval_captured_in_scope(
        &self,
        scope: Scope,
        source: &str,
    ) -> (Result<Vec<Value>>, String) {
        let _serial = self.host.plugin_scope.lock().await;
        let _reset = self.host.enter_scope(scope);
        self.host.runtime.eval_captured(source).await
    }

    /// Open the turn an agent eval registers into. The worker calls this before
    /// each run and [`end_turn`](Self::end_turn) after it.
    pub fn begin_turn(&self) -> u64 {
        self.host.begin_turn()
    }

    /// Close the active turn and remove every registration it made.
    pub async fn end_turn(&self) {
        let _serial = self.host.plugin_scope.lock().await;
        let Some(turn) = self.host.take_turn() else {
            return;
        };
        let scope = Scope::turn(self.host.session_id(), turn);
        self.host.clear_scope_tree(&scope);
    }

    pub async fn eval_json(&self, source: &str) -> Result<Json> {
        let values = self.eval(source).await?;
        Ok(values_to_json(&values))
    }

    pub async fn call(
        &self,
        procedure: &scheme_rs::proc::Procedure,
        args: &[Value],
    ) -> Result<Vec<Value>> {
        self.host.runtime.call(procedure, args).await
    }

    pub fn init_path(&self) -> &Path {
        &self.init_path
    }

    pub async fn load_source(&self, path: impl Into<PathBuf>) -> Result<usize> {
        let path = path.into();
        let text = std::fs::read_to_string(&path)?;
        let mut count = 0;
        for form in split_forms(&text) {
            self.eval(&form)
                .await
                .map_err(|error| error.context(format!("loading {}", path.display())))?;
            count += 1;
        }
        if let Ok(mut sources) = self.loaded_sources.lock() {
            sources.retain(|source| source != &path);
            sources.push(path);
        }
        Ok(count)
    }

    pub async fn reload_source(&self, path: impl Into<PathBuf>) -> Result<usize> {
        self.load_source(path).await
    }

    pub async fn reload_all(&self) -> Result<(usize, Vec<String>)> {
        let sources = self
            .loaded_sources
            .lock()
            .map(|sources| sources.clone())
            .unwrap_or_default();
        let mut files = 0;
        let mut errors = Vec::new();
        for source in sources {
            match self.load_source(&source).await {
                Ok(_) => files += 1,
                Err(error) => errors.push(format!("{}: {error}", source.display())),
            }
        }
        Ok((files, errors))
    }

    pub fn loaded_sources(&self) -> Vec<PathBuf> {
        self.loaded_sources
            .lock()
            .map(|sources| sources.clone())
            .unwrap_or_default()
    }

    pub async fn run_comma(&self, line: &str) -> ReplResult {
        let body = line.strip_prefix(',').unwrap_or(line).trim();
        if body.is_empty() {
            return ReplResult {
                ok: false,
                repr: String::new(),
                output: String::new(),
                changed: false,
                persisted: false,
                error: Some("nothing after the comma".to_string()),
            };
        }
        let (command, rest) = match body.split_once(char::is_whitespace) {
            Some((command, rest)) => (command, rest.trim()),
            None => (body, ""),
        };
        match command {
            "help" => self.ok(self.help()),
            "tools" => {
                let host = self.host.clone();
                let mut lines = host.tools.names();
                for (name, problem) in host.tools.invalid_tools() {
                    lines.push(format!("!! {name}: invalid schema at {problem}"));
                }
                self.ok(lines.join("\n"))
            }
            "keys" => {
                let keys = self
                    .host
                    .keys
                    .read()
                    .map(|keys| {
                        keys.iter()
                            .map(|entry| entry.key.clone())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                self.ok(keys.join("\n"))
            }
            "hooks" => self.ok(self.host.hook_names().join("\n")),
            "plugins" => self.ok(self.plugin_lines()),
            "plugins-reload" => self.comma_plugins_reload().await,
            "settings" | "set" => self.comma_set(rest).await,
            "scope" => self.comma_scope(rest).await,
            "r" => self.comma_reload(rest).await,
            "swap" => self.comma_swap().await,
            "m" => {
                let sources = self.loaded_sources();
                self.ok(sources
                    .iter()
                    .map(|source| source.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            _ => self.eval_and_persist(body).await,
        }
    }

    async fn eval_and_persist(&self, source: &str) -> ReplResult {
        let before = self.host.generation();
        let started = std::time::Instant::now();
        // The REPL owns what it registers only for this agent: a `,expr` that
        // adds a status row or a key binding must not become part of
        // `init.scm`, or the next boot would resurrect an experiment. Settings
        // persist through their own path (`comma_set`).
        // `display`, `write`, `newline` and `write-char` are proxied to the
        // host buffer. Capturing under the interpreter lock makes a
        // `(begin ...)` with several writes concatenate in source order, and
        // an eval that fails still returns what it produced before the error.
        let scope = self.host.agent_scope();
        let (result, output) = self.eval_captured_in_scope(scope, source).await;
        match result {
            Ok(values) => {
                let changed = self.host.generation() != before;
                let json = values_to_json(&values);
                let repr = match json {
                    Json::Null => String::new(),
                    value => value.to_string(),
                };
                ReplResult {
                    ok: true,
                    repr,
                    output,
                    changed,
                    persisted: false,
                    error: None,
                }
            }
            Err(error) => ReplResult {
                ok: false,
                repr: String::new(),
                output,
                changed: false,
                persisted: false,
                error: Some(format!("{error} ({} ms)", started.elapsed().as_millis())),
            },
        }
    }

    async fn comma_set(&self, rest: &str) -> ReplResult {
        let host = self.host.clone();
        if rest.is_empty() {
            let settings = host
                .settings
                .read()
                .map(|settings| settings.as_json())
                .unwrap_or(Json::Null);
            return self.ok(settings.to_string());
        }
        let (key, value_source) = match rest.split_once(char::is_whitespace) {
            Some((key, value)) => (key, value.trim()),
            None => {
                let value = host
                    .settings
                    .read()
                    .ok()
                    .and_then(|settings| settings.get(rest));
                return match value {
                    Some(value) => self.ok(value.to_string()),
                    None => self.fail(format!("unknown setting: {rest}")),
                };
            }
        };
        // `,set tableStyle rounded` must work without quoting: `rounded` is a
        // bare token, and the interpreter has no binding for it. A table style
        // is always a keyword, so fall back to the literal text when the
        // symbol is unbound; an unknown value is rejected by `Settings::set`.
        let value = match self.eval(value_source).await {
            Ok(values) => values_to_json(&values),
            Err(error) => {
                if matches!(key, "table-style" | "tableStyle") {
                    Json::String(value_source.trim().to_string())
                } else {
                    return self.fail(format!("{error}"));
                }
            }
        };
        let mut settings = match host.settings.write() {
            Ok(settings) => settings,
            Err(_) => return self.fail("settings poisoned"),
        };
        match settings.set(key, value) {
            Ok(()) => {
                if key == "model"
                    && let Ok(mut model) = host.model.write()
                    && let Some(text) = settings
                        .get(key)
                        .and_then(|value| value.as_str().map(str::to_string))
                {
                    *model = text;
                }
                // A bare table-style token (`rounded`) is not a bound Scheme
                // symbol, so write the canonical keyword as a string into
                // init.scm rather than replaying the invalid bare symbol.
                let init_value = if matches!(key, "table-style" | "tableStyle") {
                    format!("\"{}\"", settings.table_style.as_str())
                } else {
                    value_source.to_string()
                };
                // `,set` is a persisted setting, not only a live one: write
                // settings.json so the choice survives a restart.
                let saved = settings.save();
                drop(settings);
                host.bump();
                if settings_auto_persist(&host) {
                    let _ =
                        self.append_to_init(&format!("(host/set-setting! \"{key}\" {init_value})"));
                }
                match saved {
                    Ok(()) => self.ok(format!("{key} = {value_source}")),
                    Err(error) => self.fail(format!(
                        "{key} = {value_source}, but settings.json could not be saved: {error}"
                    )),
                }
            }
            Err(error) => self.fail(format!("{error}")),
        }
    }

    async fn comma_scope(&self, rest: &str) -> ReplResult {
        let mut parts = rest.split_whitespace();
        match parts.next() {
            None | Some("current") => {
                let current = self.host.current_scope();
                let mut lines = vec![format!("current scope: {current}")];
                for (scope, count) in self.host.scope_counts() {
                    lines.push(format!("  {scope}: {count}"));
                }
                self.ok(lines.join("\n"))
            }
            Some("clear") => {
                let target = parts.next().unwrap_or("agent");
                let scope = match target {
                    "agent" | "session" => self.host.agent_scope(),
                    "turn" => match self.host.active_turn() {
                        Some(turn) => Scope::turn(self.host.session_id(), turn),
                        None => return self.fail("no turn is active"),
                    },
                    other => {
                        return self.fail(format!("usage: ,scope clear agent|turn (got {other})"));
                    }
                };
                let removed = {
                    let _serial = self.host.plugin_scope.lock().await;
                    self.host.clear_scope_tree(&scope)
                };
                self.ok(format!("cleared {removed} registration(s) from {scope}"))
            }
            Some(other) => self.fail(format!("usage: ,scope [clear agent|turn] (got {other})")),
        }
    }

    fn plugin_lines(&self) -> String {
        let plugins = self.plugin_listing();
        if plugins.is_empty() {
            return "no plugins loaded; put .scm files in ~/.config/intron/plugins".to_string();
        }
        plugins
            .iter()
            .map(|plugin| {
                let state = match (&plugin.error, plugin.loaded) {
                    (Some(error), _) => format!("failed: {error}"),
                    (None, true) => "loaded".to_string(),
                    (None, false) => "declared".to_string(),
                };
                format!("{} — {} ({state})", plugin.id, plugin.description)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn comma_plugins_reload(&self) -> ReplResult {
        let errors = self.reload_plugins().await;
        let loaded = self.plugin_listing().len();
        if errors.is_empty() {
            self.ok(format!("reloaded {loaded} plugin(s)"))
        } else {
            self.fail(format!(
                "reloaded {loaded} plugin(s), {} file(s) failed: {}",
                errors.len(),
                errors
                    .iter()
                    .map(|(path, error)| format!("{}: {error}", path.display()))
                    .collect::<Vec<_>>()
                    .join("; ")
            ))
        }
    }

    async fn comma_reload(&self, rest: &str) -> ReplResult {
        let path = rest.trim().trim_matches('(').trim_matches(')').trim();
        if path.is_empty() {
            return self.fail("usage: ,r PATH");
        }
        let path = PathBuf::from(path);
        match self.reload_source(&path).await {
            Ok(count) => self.ok(format!(
                "reloaded {} form(s) from {}",
                count,
                path.display()
            )),
            Err(error) => self.fail(format!("{error}")),
        }
    }

    async fn comma_swap(&self) -> ReplResult {
        match self.reload_all().await {
            Ok((files, errors)) if errors.is_empty() => {
                self.host.bump();
                self.ok(format!("reloaded {files} source(s)"))
            }
            Ok((files, errors)) => self.fail(format!(
                "reloaded {files} source(s), {} failed: {}",
                errors.len(),
                errors.join("; ")
            )),
            Err(error) => self.fail(format!("{error}")),
        }
    }

    fn help(&self) -> String {
        [
            ",help                 list comma commands",
            ",tools                list registered tools",
            ",keys                 list registered keys",
            ",hooks                list registered hooks",
            ",plugins              list Scheme plugins",
            ",plugins-reload       re-read and re-run the plugin directory",
            ",settings             show settings",
            ",set KEY VALUE        change a setting",
            ",scope                show registration scopes and counts",
            ",scope clear agent    drop agent-owned registrations",
            ",scope clear turn     drop the active turn's registrations",
            ",r PATH               re-evaluate a Scheme source file",
            ",swap                 re-evaluate every loaded source",
            ",m                    list loaded sources",
            ",EXPR                 evaluate Scheme",
        ]
        .join("\n")
    }

    pub fn append_to_init(&self, source: &str) -> Result<()> {
        use std::io::Write;
        if let Some(parent) = self.init_path.parent() {
            config::ensure_dir(parent)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.init_path)?;
        writeln!(
            file,
            "\n;; {} — persisted from the intron REPL",
            intron_core::message::now_iso8601()
        )?;
        writeln!(file, "{}", source.trim())?;
        file.flush()?;
        Ok(())
    }

    fn ok(&self, text: impl Into<String>) -> ReplResult {
        ReplResult {
            ok: true,
            repr: text.into(),
            output: String::new(),
            changed: false,
            persisted: false,
            error: None,
        }
    }

    fn fail(&self, error: impl Into<String>) -> ReplResult {
        ReplResult {
            ok: false,
            repr: String::new(),
            output: String::new(),
            changed: false,
            persisted: false,
            error: Some(error.into()),
        }
    }
}

fn settings_auto_persist(host: &HostState) -> bool {
    host.settings
        .read()
        .map(|settings| settings.auto_persist)
        .unwrap_or(false)
}

/// Split a Scheme file into top-level forms. This is deliberately small: it
/// handles strings, line comments, block comments and the bracket forms the
/// extension files use.
pub fn split_forms(text: &str) -> Vec<String> {
    let mut forms = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    let mut in_comment = false;
    let mut block_comment = 0i32;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
            }
            continue;
        }
        if block_comment > 0 {
            if ch == '|' && chars.peek() == Some(&'#') {
                chars.next();
                block_comment -= 1;
            } else if ch == '#' && chars.peek() == Some(&'|') {
                chars.next();
                block_comment += 1;
            }
            continue;
        }
        if in_string {
            current.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            ';' => in_comment = true,
            '#' if chars.peek() == Some(&'|') => {
                chars.next();
                block_comment = 1;
            }
            '"' => {
                in_string = true;
                current.push(ch);
            }
            '(' | '[' | '{' => {
                depth += 1;
                current.push(ch);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                current.push(ch);
                if depth == 0 {
                    let form = current.trim().to_string();
                    if !form.is_empty() {
                        forms.push(form);
                    }
                    current.clear();
                }
            }
            _ => {
                if depth > 0 || !ch.is_whitespace() {
                    current.push(ch);
                }
            }
        }
    }
    let tail = current.trim();
    if !tail.is_empty() {
        forms.push(tail.to_string());
    }
    forms
}

#[allow(dead_code)]
fn _json_to_value(json: &Json) -> Value {
    json_to_value(json)
}

pub fn value_json(value: &Value) -> Json {
    value_to_json(value)
}

impl SchemeKernel {
    /// Run a Scheme-registered slash command. Returns `None` when no command
    /// with that name exists.
    pub async fn run_command(&self, name: &str, argument: &str) -> Option<Result<String>> {
        let (plugin, procedure) = {
            let commands = self.host.commands.read().ok()?;
            commands
                .iter()
                .find(|entry| entry.name == name)
                .map(|entry| (entry.plugin.clone(), entry.procedure.clone()))
        }?;
        match self
            .call_as(&plugin, &procedure, &[Value::from(argument.to_string())])
            .await
        {
            Ok(values) => Some(Ok(render_values(&values))),
            Err(error) => Some(Err(error)),
        }
    }

    /// Run a Scheme key binding. Returns `None` when the key is unbound.
    pub async fn run_key(&self, key: &str) -> Option<Result<String>> {
        let (plugin, procedure) = {
            let keys = self.host.keys.read().ok()?;
            keys.iter()
                .find(|entry| entry.key == key)
                .map(|entry| (entry.plugin.clone(), entry.procedure.clone()))
        }?;
        match self.call_as(&plugin, &procedure, &[]).await {
            Ok(values) => Some(Ok(render_values(&values))),
            Err(error) => Some(Err(error)),
        }
    }

    /// Call every registered status item and return its addressable fields.
    ///
    /// The UI merges these into the built-in defaults by `(name, region)`.
    pub async fn status_segments(&self) -> Vec<StatusSegment> {
        let entries = {
            let Ok(status) = self.host.status.read() else {
                return Vec::new();
            };
            status
                .iter()
                .map(|entry| {
                    (
                        entry.plugin.clone(),
                        entry.name.clone(),
                        entry.region.clone(),
                        entry.side.clone(),
                        entry.order,
                        entry.row,
                        entry.procedure.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut out = Vec::new();
        for (plugin, name, region, side, order, row, procedure) in entries {
            let text = match self.call_as(&plugin, &procedure, &[]).await {
                Ok(values) => render_values(&values),
                Err(error) => format!("!{error}"),
            };
            out.push(StatusSegment {
                name,
                region,
                side,
                order,
                row,
                text,
            });
        }
        out
    }

    /// Call every registered pane and return its lines.
    pub async fn pane_lines(&self) -> Vec<(String, Vec<String>)> {
        let entries = {
            let Ok(panes) = self.host.panes.read() else {
                return Vec::new();
            };
            panes
                .iter()
                .map(|entry| {
                    (
                        entry.plugin.clone(),
                        entry.name.clone(),
                        entry.procedure.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut out = Vec::new();
        for (plugin, name, procedure) in entries {
            let lines = match self.call_as(&plugin, &procedure, &[]).await {
                Ok(values) => values_to_json(&values)
                    .as_array()
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(|value| value.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_else(|| vec![render_values(&values)]),
                Err(error) => vec![format!("!{error}")],
            };
            out.push((name, lines));
        }
        out
    }
}

fn render_values(values: &[Value]) -> String {
    match values_to_json(values) {
        Json::Null => String::new(),
        Json::String(text) => text,
        value => value.to_string(),
    }
}

fn looks_like_guile(text: &str) -> bool {
    text.contains("define-module") || text.contains("#:use-module")
}

fn backup_init(path: &Path) -> Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    let stamp = intron_core::message::now_iso8601().replace(':', "-");
    let backup = path.with_file_name(format!("init.scm.guile-{stamp}"));
    std::fs::rename(path, &backup)?;
    tracing::warn!(
        ?backup,
        "moved a Guile init.scm aside and wrote the R6RS default"
    );
    Ok(())
}
