#![allow(unreachable_code)] // the bridge macro emits a tail unreachable for single-value returns

use std::sync::Arc;
use std::time::Duration;

use scheme_rs::exceptions::Exception;
use scheme_rs::proc::Procedure;
use scheme_rs::records::Embedded;
use scheme_rs::registry::bridge;
use scheme_rs::value::{UnpackedValue, Value};
use serde_json::{Map, Value as Json};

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

/// A string or symbol used as an alist key.
fn schema_key(value: &Value) -> Option<String> {
    match Embedded::<String>::try_from(value) {
        Ok(key) => Some((*key).clone()),
        Err(_) => match value.clone().unpack() {
            UnpackedValue::Symbol(symbol) => Some(symbol.to_str().to_string()),
            _ => None,
        },
    }
}

/// The elements of a proper list, or `None` for a scalar or dotted pair.
fn proper_list(value: &Value) -> Option<Vec<Value>> {
    let mut items = Vec::new();
    let mut cursor = value.clone();
    loop {
        match cursor.clone().unpack() {
            UnpackedValue::Null => return Some(items),
            UnpackedValue::Pair(pair) => {
                let (car, cdr) = pair.into();
                items.push(car);
                cursor = cdr;
            }
            _ => return None,
        }
    }
}

/// The value of one alist entry. In `(key value)` the cdr is a one-element
/// list, while in `(key . value)` it is the value itself; unwrap the former.
fn entry_value(cdr: Value) -> Value {
    match proper_list(&cdr) {
        Some(mut items) if items.len() == 1 => items.remove(0),
        _ => cdr,
    }
}

/// Split `(key . value)` or `(key value)` into a key and its value.
fn entry_parts(item: &Value) -> Option<(String, Value)> {
    let UnpackedValue::Pair(pair) = item.clone().unpack() else {
        return None;
    };
    let (car, cdr) = pair.into();
    Some((schema_key(&car)?, entry_value(cdr)))
}

/// One schema entry. `properties`, `required` and the combinators know their
/// own shape; every other key uses the ordinary JSON conversion.
fn schema_entry_to_json(key: &str, value: &Value) -> Json {
    match key {
        "properties" => properties_to_json(value),
        "required" => required_to_json(value),
        "items" | "additionalProperties" => schema_to_json(value),
        "enum" => enum_to_json(value),
        "oneOf" | "anyOf" | "allOf" => schemas_to_json(value),
        _ => value_to_json(value),
    }
}

fn schema_to_json(value: &Value) -> Json {
    if value.is_null() {
        return Json::Null;
    }
    match value.clone().unpack() {
        UnpackedValue::Pair(_) => schema_object_to_json(value),
        _ => value_to_json(value),
    }
}

fn schema_object_to_json(value: &Value) -> Json {
    let mut object = Map::new();
    if let Some((key, entry)) = entry_parts(value) {
        object.insert(key.clone(), schema_entry_to_json(&key, &entry));
        return Json::Object(object);
    }
    let Some(items) = proper_list(value) else {
        return value_to_json(value);
    };
    for item in items {
        let Some((key, entry)) = entry_parts(&item) else {
            return value_to_json(value);
        };
        object.insert(key.clone(), schema_entry_to_json(&key, &entry));
    }
    Json::Object(object)
}

/// `properties` is an object even though Scheme has no empty object. An empty
/// list is `{}`, and a list of pairs (or of one-element wrappers around them)
/// is the object. Anything else is left for validation and normalization.
fn properties_to_json(value: &Value) -> Json {
    if value.is_null() {
        return Json::Object(Map::new());
    }
    if let Some(object) = property_object(value) {
        return object;
    }
    value_to_json(value)
}

fn property_object(value: &Value) -> Option<Json> {
    let mut object = Map::new();
    if let Some((name, schema)) = property_entry(value) {
        object.insert(name, schema_to_json(&schema));
        return Some(Json::Object(object));
    }
    let items = proper_list(value)?;
    for item in items {
        let (name, schema) = property_entry(&item)?;
        object.insert(name, schema_to_json(&schema));
    }
    Some(Json::Object(object))
}

fn property_entry(item: &Value) -> Option<(String, Value)> {
    if let Some(parts) = entry_parts(item) {
        return Some(parts);
    }
    // `(properties (("text" . schema)))` adds one wrapper around the entry.
    let members = proper_list(item)?;
    match members.first() {
        Some(only) if members.len() == 1 => property_entry(only),
        _ => None,
    }
}

/// `required` is a flat array of names. A one-element entry may arrive as the
/// name itself after the proper-list wrapper is removed.
fn required_to_json(value: &Value) -> Json {
    if value.is_null() {
        return Json::Array(Vec::new());
    }
    if let Some(name) = schema_key(value) {
        return Json::Array(vec![Json::String(name)]);
    }
    let Some(items) = proper_list(value) else {
        return value_to_json(value);
    };
    let mut names = Vec::new();
    for item in items {
        if let Some(name) = schema_key(&item) {
            names.push(Json::String(name));
            continue;
        }
        // A one-element nested list is the same wrapper one level deeper.
        let Some(members) = proper_list(&item) else {
            return value_to_json(value);
        };
        let Some(name) = members.first().and_then(schema_key) else {
            return value_to_json(value);
        };
        if members.len() != 1 {
            return value_to_json(value);
        }
        names.push(Json::String(name));
    }
    Json::Array(names)
}

fn enum_to_json(value: &Value) -> Json {
    match proper_list(value) {
        Some(items) => Json::Array(items.iter().map(value_to_json).collect()),
        None => Json::Array(vec![value_to_json(value)]),
    }
}

fn schemas_to_json(value: &Value) -> Json {
    let Some(items) = proper_list(value) else {
        return Json::Array(vec![schema_to_json(value)]);
    };
    // A dotted one-element list can arrive unwrapped as the one schema.
    if !items.is_empty() && items.iter().all(|item| entry_parts(item).is_some()) {
        return Json::Array(vec![schema_object_to_json(value)]);
    }
    Json::Array(items.iter().map(schema_to_json).collect())
}

/// Convert tool `parameters` at the dynamic boundary. A bare `()` is a valid
/// empty array elsewhere, so the schema-aware conversion belongs here rather
/// than in `value_to_json`.
fn parameters_to_json(value: &Value) -> Json {
    if value.is_null() {
        return Json::Null;
    }
    schema_to_json(value)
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
    let parameters = alist_get(&options_value, "parameters")
        .as_ref()
        .map(parameters_to_json)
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
        host.current_scope(),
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
    let order = next_status_order(&status);
    status.retain(|entry| !(entry.name == name && entry.region == "below"));
    status.push(StatusEntry {
        plugin: host.current_plugin_name(),
        scope: host.current_scope(),
        name: name.clone(),
        region: "below".to_string(),
        side,
        order,
        row: row as u8,
        procedure,
    });
    drop(status);
    host.bump();
    Ok(text(name))
}

/// Register one addressable status item in an explicit region and order.
///
/// `region` is `"below"` or `"composer"`; `side` is `"left"` or `"right"` and
/// is ignored for composer items. Registering a built-in id such as `"path"`
/// or `"model"` overrides it; an empty text hides it.
#[bridge(name = "register-status-item!", lib = "(intron host)")]
pub fn register_status_item(
    region: Value,
    name: Value,
    side: Value,
    order: f64,
    procedure_value: Value,
) -> Result<Value, Exception> {
    let host = require_host()?;
    let region = status_region(&value_to_string(&region)?)?;
    let name = value_to_string(&name)?;
    let side = status_side(&value_to_string(&side)?)?;
    let procedure = procedure(&procedure_value)?;
    let mut status = host
        .status
        .write()
        .map_err(|_| Exception::error("status poisoned"))?;
    status.retain(|entry| !(entry.name == name && entry.region == region));
    status.push(StatusEntry {
        plugin: host.current_plugin_name(),
        scope: host.current_scope(),
        name: name.clone(),
        region,
        side,
        order: order as i32,
        row: 0,
        procedure,
    });
    drop(status);
    host.bump();
    Ok(text(name))
}

/// Remove the current plugin's own item with `name`.
///
/// A plugin cannot remove another plugin's or init's registration. Removing an
/// override restores the built-in default on the next frame.
#[bridge(name = "unregister-status!", lib = "(intron host)")]
pub fn unregister_status(name: Value) -> Result<Value, Exception> {
    let host = require_host()?;
    let name = value_to_string(&name)?;
    let owner = host.current_plugin_name();
    let mut status = host
        .status
        .write()
        .map_err(|_| Exception::error("status poisoned"))?;
    let before = status.len();
    status.retain(|entry| !(entry.plugin == owner && entry.name == name));
    let removed = status.len() != before;
    drop(status);
    if removed {
        host.bump();
    }
    Ok(text(name))
}

fn status_region(region: &str) -> Result<String, Exception> {
    match region {
        "below" | "composer" => Ok(region.to_string()),
        other => Err(Exception::error(format!(
            "register-status-item!: region must be \"below\" or \"composer\", got \"{other}\""
        ))),
    }
}

fn status_side(side: &str) -> Result<String, Exception> {
    match side {
        "left" | "right" => Ok(side.to_string()),
        "" => Ok("left".to_string()),
        other => Err(Exception::error(format!(
            "register-status-item!: side must be \"left\" or \"right\", got \"{other}\""
        ))),
    }
}

/// New `register-status!` items land after the built-ins, in registration
/// order. An explicit order can still place a new item anywhere.
fn next_status_order(status: &[StatusEntry]) -> i32 {
    status
        .iter()
        .map(|entry| entry.order)
        .max()
        .map_or(1000, |order| order.max(999).saturating_add(1))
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
