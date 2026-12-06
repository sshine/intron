#![allow(unreachable_code)] // the bridge macro emits a tail unreachable for single-value returns

use std::sync::Arc;
use std::time::Duration;

use scheme_rs::exceptions::Exception;
use scheme_rs::proc::Procedure;
use scheme_rs::records::Embedded;
use scheme_rs::registry::bridge;
use scheme_rs::value::{UnpackedValue, Value};
use serde_json::Value as Json;

use intron_core::message::now_iso8601;
use intron_core::tool::ToolSpec;

use crate::host::require_host;
use crate::registry::{
    CommandEntry, KeyEntry, PaneEntry, PromptEntry, SchemeTool, StatusEntry, parse_provider_spec,
};
use crate::scope::Scope;
use crate::value::{json_to_value, value_to_json, value_to_string};

fn text(value: impl Into<String>) -> Value {
    Value::from(value.into())
}

fn option<'a>(object: &'a Json, key: &str) -> Option<&'a Json> {
    object.get(key)
}

fn procedure(value: &Value) -> Result<Procedure, Exception> {
    value
        .clone()
        .try_into()
        .map_err(|_| Exception::error("expected a procedure"))
}

/// Read a value out of a Scheme alist without round-tripping through JSON,
/// which would stringify procedures.
fn alist_get(value: &Value, key: &str) -> Option<Value> {
    let mut items = Vec::new();
    scheme_rs::lists::list_to_vec(value, &mut items);
    for item in items {
        if let UnpackedValue::Pair(pair) = item.unpack() {
            let (car, cdr) = pair.into();
            let matches = Embedded::<String>::try_from(&car)
                .map(|name| *name == key)
                .unwrap_or_else(|_| match car.clone().unpack() {
                    UnpackedValue::Symbol(name) => &*name.to_str() == key,
                    _ => false,
                });
            if matches {
                return Some(cdr);
            }
        }
    }
    None
}

#[bridge(name = "host/now", lib = "(intron host)")]
pub fn host_now() -> Result<Value, Exception> {
    Ok(text(now_iso8601()))
}

#[bridge(name = "host/mode", lib = "(intron host)")]
pub fn host_mode() -> Result<Value, Exception> {
    Ok(Value::from(require_host()?.mode.clone()))
}

#[bridge(name = "host/cwd", lib = "(intron host)")]
pub fn host_cwd() -> Result<Value, Exception> {
    let host = require_host()?;
    Ok(text(host.cwd().display().to_string()))
}

#[bridge(name = "host/session-id", lib = "(intron host)")]
pub fn host_session_id() -> Result<Value, Exception> {
    Ok(text(require_host()?.session_id()))
}

#[bridge(name = "host/project-id", lib = "(intron host)")]
pub fn host_project_id() -> Result<Value, Exception> {
    Ok(text(require_host()?.project_id()))
}

#[bridge(name = "host/model", lib = "(intron host)")]
pub fn host_model() -> Result<Value, Exception> {
    Ok(text(require_host()?.model()))
}

#[bridge(name = "host/settings", lib = "(intron host)")]
pub fn host_settings() -> Result<Value, Exception> {
    let host = require_host()?;
    let settings = host
        .settings
        .read()
        .map_err(|_| Exception::error("settings poisoned"))?;
    Ok(json_to_value(&settings.as_json()))
}

#[bridge(name = "host/set-setting!", lib = "(intron host)")]
pub fn host_set_setting(name: Value, value: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let name = value_to_string(&name)?;
    let value = value_to_json(&value);
    let mut settings = host
        .settings
        .write()
        .map_err(|_| Exception::error("settings poisoned"))?;
    settings
        .set(&name, value.clone())
        .map_err(Exception::error)?;
    if name == "model"
        && let Ok(mut model) = host.model.write()
    {
        *model = value.as_str().unwrap_or_default().to_string();
    }
    // A Scheme settings write is persistent: plugins and `,set` share the same
    // settings.json, so a restart sees the same table style or model.
    settings.save().map_err(Exception::error)?;
    drop(settings);
    host.bump();
    Ok(text(name))
}

/// The four base colours and the semantic colours derived from them.
///
/// Keys include `orange`, `green`, `blue`, `purple`, `primary`, `secondary`,
/// `accent`, `success`, `info`, `warning`, `error`, the neutral surfaces and
/// `orangeShades`/`orangeInactive` for the seeded spinner. Values are
/// `#rrggbb` strings.
#[bridge(name = "host/palette", lib = "(intron host)")]
pub fn host_palette() -> Result<Value, Exception> {
    let host = require_host()?;
    let palette = host
        .settings
        .read()
        .map_err(|_| Exception::error("settings poisoned"))?
        .palette();
    Ok(json_to_value(&palette.as_json()))
}

#[bridge(name = "host/read-file", lib = "(intron host)")]
pub fn host_read_file(path: Value, offset: f64, limit: f64) -> Result<Value, Exception> {
    let host = require_host()?;
    let path = value_to_string(&path)?;
    let path = if std::path::Path::new(&path).is_absolute() {
        std::path::PathBuf::from(path)
    } else {
        host.cwd().join(path)
    };
    let contents = std::fs::read_to_string(&path).map_err(Exception::error)?;
    let offset = offset.max(1.0) as usize;
    let limit = limit.max(1.0) as usize;
    let selected: Vec<&str> = contents.lines().skip(offset - 1).take(limit).collect();
    let mut out = selected.join("\n");
    let total = contents.lines().count();
    if offset - 1 + selected.len() < total {
        out.push_str(&format!(
            "\n[showing lines {}-{} of {total}. Use offset={} to continue.]",
            offset,
            offset - 1 + selected.len(),
            offset + selected.len()
        ));
    }
    Ok(text(out))
}

#[bridge(name = "host/write-file", lib = "(intron host)")]
pub fn host_write_file(path: Value, content: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let path = value_to_string(&path)?;
    let content = value_to_string(&content)?;
    let path = if std::path::Path::new(&path).is_absolute() {
        std::path::PathBuf::from(path)
    } else {
        host.cwd().join(path)
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(Exception::error)?;
    }
    std::fs::write(&path, &content).map_err(Exception::error)?;
    Ok(text(format!(
        "wrote {} bytes to {}",
        content.len(),
        path.display()
    )))
}

#[bridge(name = "host/bash", lib = "(intron host)")]
pub async fn host_bash(command: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let command = value_to_string(&command)?;
    let cwd = host.cwd();
    let timeout_ms = host
        .settings
        .read()
        .map(|settings| settings.tool_timeout_ms)
        .unwrap_or(120_000);
    let future = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(&command)
        .current_dir(&cwd)
        .stdin(std::process::Stdio::null())
        .output();
    let output = tokio::time::timeout(Duration::from_millis(timeout_ms), future)
        .await
        .map_err(|_| Exception::error(format!("command timed out after {timeout_ms} ms")))?
        .map_err(Exception::error)?;
    let mut out = String::from_utf8_lossy(&output.stdout).into_owned();
    out.push_str(&String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        out.push_str(&format!(
            "\nexit status {}",
            output.status.code().unwrap_or(-1)
        ));
    }
    if out.trim().is_empty() {
        out.push_str("(no output)");
    }
    Ok(Value::from(out))
}

#[bridge(name = "host/log", lib = "(intron host)")]
pub fn host_log(level: Value, message: Value) -> Result<Value, Exception> {
    let level = value_to_string(&level)?;
    let message = value_to_string(&message)?;
    match level.as_str() {
        "error" => tracing::error!("{message}"),
        "warn" => tracing::warn!("{message}"),
        "debug" => tracing::debug!("{message}"),
        _ => tracing::info!("{message}"),
    }
    Ok(Value::null())
}

#[bridge(name = "host/json-parse", lib = "(intron host)")]
pub fn host_json_parse(text: Value) -> Result<Value, Exception> {
    let text = value_to_string(&text)?;
    let json: Json = serde_json::from_str(&text).map_err(Exception::error)?;
    Ok(json_to_value(&json))
}

#[bridge(name = "host/json-string", lib = "(intron host)")]
pub fn host_json_string(value: Value) -> Result<Value, Exception> {
    Ok(text(
        serde_json::to_string(&value_to_json(&value)).map_err(Exception::error)?,
    ))
}

#[bridge(name = "register-tool!", lib = "(intron host)")]
pub fn register_tool(name: Value, options_value: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let name = value_to_string(&name)?;
    let options = value_to_json(&options_value);
    let description = option(&options, "description")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let group = option(&options, "group")
        .and_then(|value| value.as_str())
        .unwrap_or("base")
        .to_string();
    let parameters = option(&options, "parameters")
        .cloned()
        .unwrap_or_else(intron_core::tool::empty_parameters);
    let execute = alist_get(&options_value, "execute")
        .ok_or_else(|| Exception::error("register-tool!: missing execute procedure"))?;
    let execute = procedure(&execute)?;
    let mut spec = ToolSpec::new(name.clone(), description, parameters);
    spec.group = group;
    // A Scheme value is untyped, so this boundary repairs what it can and
    // reports every repair by tool name and path. The registry logs the same
    // warnings; the note is what reaches a user watching the transcript.
    for warning in &spec.schema_warnings {
        host.push_note(format!(
            "tool {name}: parameter schema normalized at {}: {}",
            warning.path(),
            warning.reason
        ));
    }
    // Refuse a tool that would break the next request. `define-tool` and an
    // init.scm form both surface this exception instead of registering it.
    if let Some(problem) = spec.schema_problem() {
        return Err(Exception::error(format!(
            "register-tool!: tool \"{name}\" has an invalid parameters schema at {}: {}",
            problem.path(),
            problem.reason
        )));
    }
    host.tools.register(Arc::new(SchemeTool::new(
        spec,
        execute,
        host.runtime.clone(),
    )));
    if let Ok(mut scopes) = host.tool_scopes.write() {
        scopes.insert(name.clone(), host.current_scope());
    }
    host.bump();
    Ok(text(name))
}

#[bridge(name = "unregister-tool!", lib = "(intron host)")]
pub fn unregister_tool(name: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let name = value_to_string(&name)?;
    let removed = host.tools.unregister(&name);
    if let Ok(mut scopes) = host.tool_scopes.write() {
        scopes.remove(&name);
    }
    if removed {
        host.bump();
    }
    Ok(Value::from(removed))
}

#[bridge(name = "set-hook!", lib = "(intron host)")]
pub fn set_hook(name: Value, procedure_value: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let name = value_to_string(&name)?;
    let procedure = procedure(&procedure_value)?;
    host.hooks
        .write()
        .map_err(|_| Exception::error("hooks poisoned"))?
        .insert(name.clone(), (host.current_scope(), procedure));
    host.bump();
    Ok(text(name))
}

#[bridge(name = "remove-hook!", lib = "(intron host)")]
pub fn remove_hook(name: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let name = value_to_string(&name)?;
    let removed = host
        .hooks
        .write()
        .map_err(|_| Exception::error("hooks poisoned"))?
        .remove(&name)
        .is_some();
    if removed {
        host.bump();
    }
    Ok(Value::from(removed))
}

#[bridge(name = "register-command!", lib = "(intron host)")]
pub fn register_command(
    name: Value,
    summary: Value,
    procedure_value: Value,
) -> Result<Value, Exception> {
    let host = require_host()?;
    let name = value_to_string(&name)?;
    let summary = value_to_string(&summary)?;
    let procedure = procedure(&procedure_value)?;
    let mut commands = host
        .commands
        .write()
        .map_err(|_| Exception::error("commands poisoned"))?;
    commands.retain(|entry| entry.name != name);
    commands.push(CommandEntry {
        plugin: host.current_plugin_name(),
        scope: host.current_scope(),
        name: name.clone(),
        summary,
        procedure,
    });
    drop(commands);
    host.bump();
    Ok(text(name))
}

#[bridge(name = "register-key!", lib = "(intron host)")]
pub fn register_key(key: Value, procedure_value: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let key = value_to_string(&key)?;
    let procedure = procedure(&procedure_value)?;
    let mut keys = host
        .keys
        .write()
        .map_err(|_| Exception::error("keys poisoned"))?;
    keys.retain(|entry| entry.key != key);
    keys.push(KeyEntry {
        plugin: host.current_plugin_name(),
        scope: host.current_scope(),
        key: key.clone(),
        procedure,
    });
    drop(keys);
    host.bump();
    Ok(text(key))
}

#[bridge(name = "register-status!", lib = "(intron host)")]
pub fn register_status(
    name: Value,
    row: f64,
    side: Value,
    procedure_value: Value,
) -> Result<Value, Exception> {
    let host = require_host()?;
    let name = value_to_string(&name)?;
    let side = value_to_string(&side)?;
    let procedure = procedure(&procedure_value)?;
    let mut status = host
        .status
        .write()
        .map_err(|_| Exception::error("status poisoned"))?;
    status.retain(|entry| entry.name != name);
    status.push(StatusEntry {
        plugin: host.current_plugin_name(),
        scope: host.current_scope(),
        name: name.clone(),
        row: row as u8,
        side,
        procedure,
    });
    drop(status);
    host.bump();
    Ok(text(name))
}

#[bridge(name = "register-pane!", lib = "(intron host)")]
pub fn register_pane(name: Value, procedure_value: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let name = value_to_string(&name)?;
    let procedure = procedure(&procedure_value)?;
    let mut panes = host
        .panes
        .write()
        .map_err(|_| Exception::error("panes poisoned"))?;
    panes.retain(|entry| entry.name != name);
    panes.push(PaneEntry {
        plugin: host.current_plugin_name(),
        scope: host.current_scope(),
        name: name.clone(),
        procedure,
    });
    drop(panes);
    host.bump();
    Ok(text(name))
}

#[bridge(name = "register-prompt-section!", lib = "(intron host)")]
pub fn register_prompt_section(name: Value, order: f64, body: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let name = value_to_string(&name)?;
    let body = value_to_string(&body)?;
    let mut sections = host
        .prompt_sections
        .write()
        .map_err(|_| Exception::error("prompt sections poisoned"))?;
    sections.retain(|entry| entry.name != name);
    sections.push(PromptEntry {
        scope: host.current_scope(),
        name: name.clone(),
        order: order as i32,
        body,
    });
    drop(sections);
    host.bump();
    Ok(text(name))
}

#[bridge(name = "register-provider!", lib = "(intron host)")]
pub fn register_provider(name: Value, options: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let name = value_to_string(&name)?;
    let options = value_to_json(&options);
    let spec = parse_provider_spec(&name, &options);
    let mut providers = host
        .providers
        .write()
        .map_err(|_| Exception::error("providers poisoned"))?;
    providers.retain(|(_, entry)| entry.name != name);
    providers.push((host.current_scope(), spec));
    drop(providers);
    host.bump();
    Ok(text(name))
}

/// Remove everything owned by the session or the active turn. `plugin` is left
/// to `,plugins-reload`, and `init` cannot be cleared from Scheme.
#[bridge(name = "host/clear-scope!", lib = "(intron host)")]
pub fn clear_scope(scope: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let name = match scope.clone().unpack() {
        UnpackedValue::Symbol(symbol) => symbol.to_str().to_string(),
        _ => value_to_string(&scope)?,
    };
    let target = match name.as_str() {
        "agent" | "session" => host.agent_scope(),
        "turn" => {
            let Some(turn) = host.active_turn() else {
                return Ok(Value::from(0u64));
            };
            Scope::turn(host.session_id(), turn)
        }
        other => {
            return Err(Exception::error(format!(
                "clear-scope!: expected 'agent or 'turn, got {other}"
            )));
        }
    };
    Ok(Value::from(host.clear_scope_tree(&target) as u64))
}

#[bridge(name = "set-model!", lib = "(intron host)")]
pub fn set_model(model: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let model = value_to_string(&model)?;
    if let Ok(mut current) = host.model.write() {
        *current = model.clone();
    }
    if let Ok(mut settings) = host.settings.write() {
        settings.model = model.clone();
    }
    host.bump();
    Ok(text(model))
}
