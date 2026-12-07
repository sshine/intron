use std::sync::Arc;

use async_trait::async_trait;
use scheme_rs::proc::Procedure;
use scheme_rs::value::Value;
use serde_json::Value as Json;

use intron_core::provider::ProviderSpec;
use intron_core::tool::{ToolExecutor, ToolResult, ToolSpec};

use crate::runtime::SchemeRuntime;
use crate::scope::Scope;
use crate::value::{json_to_value, value_to_json, value_to_string};

pub struct CommandEntry {
    pub plugin: String,
    pub scope: Scope,
    pub name: String,
    pub summary: String,
    pub procedure: Procedure,
}

pub struct KeyEntry {
    pub plugin: String,
    pub scope: Scope,
    pub key: String,
    pub procedure: Procedure,
}

pub struct StatusEntry {
    pub plugin: String,
    pub scope: Scope,
    pub name: String,
    /// `below` or `composer`. The old `register-status!` bridge always uses
    /// `below`; `register-status-item!` can address either region.
    pub region: String,
    /// `left` or `right`. Ignored by composer items, which are ordered text.
    pub side: String,
    pub order: i32,
    /// Legacy order hint from `register-status!`. Kept for compatibility and
    /// diagnostics; the UI places every below item by `order`.
    pub row: u8,
    pub procedure: Procedure,
}

/// One sampled status item, ready to merge into the built-in defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusSegment {
    pub name: String,
    pub region: String,
    pub side: String,
    pub order: i32,
    pub row: u8,
    pub text: String,
}

pub struct PaneEntry {
    pub plugin: String,
    pub scope: Scope,
    pub name: String,
    pub procedure: Procedure,
}

pub struct PromptEntry {
    pub scope: Scope,
    pub name: String,
    pub order: i32,
    pub body: String,
}

/// A tool whose body is a Scheme procedure. The model sees the same schema as
/// any Rust tool.
pub struct SchemeTool {
    spec: ToolSpec,
    procedure: Procedure,
    runtime: Arc<SchemeRuntime>,
    /// The scope the tool was registered in. A plugin tool runs in its plugin
    /// scope, so `plugin/option` and `history/append!` see the owner rather
    /// than the agent turn that called it.
    scope: Scope,
}

impl SchemeTool {
    pub fn new(
        spec: ToolSpec,
        procedure: Procedure,
        runtime: Arc<SchemeRuntime>,
        scope: Scope,
    ) -> Self {
        Self {
            spec,
            procedure,
            runtime,
            scope,
        }
    }
}

#[async_trait]
impl ToolExecutor for SchemeTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn execute(
        &self,
        _ctx: &intron_core::tool::ToolContext,
        call_id: &str,
        args: Json,
    ) -> ToolResult {
        let args_value = json_to_value(&args);
        let call_value = json_to_value(&Json::String(call_id.to_string()));
        let host = match crate::host::require_host() {
            Ok(host) => host,
            Err(error) => return ToolResult::error(format!("{}: {error}", self.spec.name)),
        };
        // Mirror `SchemeKernel::call_as`: the tool's owner, not the agent turn
        // that happened to invoke it, owns plugin/... bridges and any history
        // note the tool appends.
        let _serial = host.plugin_scope.lock().await;
        let plugin = self.scope.plugin_id().unwrap_or("init").to_string();
        let previous = host
            .current_plugin
            .write()
            .map(|mut current| current.replace(plugin))
            .unwrap_or(None);
        let _reset = host.enter_scope(self.scope.clone());
        let result = self
            .runtime
            .call(&self.procedure, &[args_value, call_value])
            .await;
        if let Ok(mut current) = host.current_plugin.write() {
            *current = previous;
        }
        match result {
            Ok(values) => tool_result_from_values(&values),
            Err(error) => ToolResult::error(format!("{} raised: {error}", self.spec.name)),
        }
    }
}

fn tool_result_from_values(values: &[Value]) -> ToolResult {
    let Some(first) = values.first() else {
        return ToolResult::text("");
    };
    if let Ok(text) = value_to_string(first) {
        return ToolResult::text(text);
    }
    let json = value_to_json(first);
    match &json {
        Json::Object(object) => {
            let content = object
                .get("content")
                .and_then(|value| value.as_str())
                .map(str::to_string)
                .or_else(|| {
                    object
                        .get("text")
                        .and_then(|value| value.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| json.to_string());
            let mut result = ToolResult::text(content);
            result.is_error = object
                .get("isError")
                .or_else(|| object.get("error"))
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            result.terminate = object
                .get("terminate")
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            result.details = object.get("details").cloned();
            result
        }
        Json::String(text) => ToolResult::text(text),
        _ => ToolResult::text(json.to_string()),
    }
}

/// Parse a Scheme alist into an object. Keys may be strings or symbols.
pub fn alist_to_object(value: &Value) -> Json {
    value_to_json(value)
}

pub fn object_get<'a>(object: &'a Json, key: &str) -> Option<&'a Json> {
    object.get(key)
}

pub fn parse_provider_spec(name: &str, options: &Json) -> ProviderSpec {
    ProviderSpec {
        name: name.to_string(),
        base_url: options
            .get("baseUrl")
            .or_else(|| options.get("base-url"))
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string(),
        key_env: options
            .get("keyEnv")
            .or_else(|| options.get("key-env"))
            .and_then(|value| value.as_str())
            .map(str::to_string),
        models: options
            .get("models")
            .and_then(|value| value.as_array())
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// A tiny helper used by the init file: `(println "x")`.
pub fn display_value(value: &Value) -> String {
    value_to_json(value).to_string()
}

#[allow(dead_code)]
fn _json_to_value(json: &Json) -> Value {
    json_to_value(json)
}
