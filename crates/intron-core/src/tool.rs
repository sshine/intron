use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The declaration the model is shown for one tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    #[serde(default = "default_label")]
    pub label: String,
    pub description: String,
    #[serde(default = "empty_parameters")]
    pub parameters: Value,
    #[serde(default = "default_group")]
    pub group: String,
}

fn default_label() -> String {
    String::new()
}

fn default_group() -> String {
    "base".to_string()
}

pub fn empty_parameters() -> Value {
    json!({"type": "object", "properties": {}, "required": []})
}

/// Make a function-parameters schema safe for strict providers.
///
/// A Scheme alist cannot distinguish an empty object from an empty list, so
/// `(parameters '((type . "object") (properties)))` arrives as
/// `{"properties": null}`. Anthropic-style endpoints reject that with
/// `input_schema.properties: Input should be an object`. Every function schema
/// needs an object `properties` and an array `required`; normalize those
/// recursively while leaving ordinary value schemas alone.
pub fn normalize_parameters(parameters: Value) -> Value {
    let mut parameters = if parameters.is_object() {
        parameters
    } else {
        empty_parameters()
    };
    if let Some(object) = parameters.as_object_mut() {
        object
            .entry("type".to_string())
            .or_insert_with(|| json!("object"));
    }
    normalize_schema(&mut parameters);
    parameters
}

fn normalize_schema(schema: &mut Value) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    let is_object_schema = object.get("type").and_then(Value::as_str) == Some("object")
        || object.contains_key("properties")
        || object.contains_key("required");
    if !is_object_schema {
        return;
    }
    match object.get_mut("properties") {
        Some(properties) if properties.is_object() => {
            if let Some(entries) = properties.as_object_mut() {
                for value in entries.values_mut() {
                    normalize_schema(value);
                }
            }
        }
        Some(properties) => *properties = json!({}),
        None => {
            object.insert("properties".to_string(), json!({}));
        }
    }
    match object.get_mut("required") {
        Some(required) if required.is_array() => {}
        Some(required) => *required = json!([]),
        None => {
            object.insert("required".to_string(), json!([]));
        }
    }
    if let Some(items) = object.get_mut("items") {
        normalize_schema(items);
    }
}

impl ToolSpec {
    pub fn new(name: impl Into<String>, description: impl Into<String>, parameters: Value) -> Self {
        let name = name.into();
        Self {
            label: name.clone(),
            name,
            description: description.into(),
            parameters: normalize_parameters(parameters),
            group: default_group(),
        }
    }

    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = group.into();
        self
    }

    pub fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.description,
                "parameters": self.parameters,
            }
        })
    }
}

/// What a tool returns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    #[serde(default, rename = "isError")]
    pub is_error: bool,
    #[serde(default)]
    pub terminate: bool,
}

impl ToolResult {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            details: None,
            is_error: false,
            terminate: false,
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            details: None,
            is_error: true,
            terminate: false,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn terminate(mut self) -> Self {
        self.terminate = true;
        self
    }
}

/// Everything a tool needs to act. `cwd` is the focused project root, never the
/// process working directory.
#[derive(Clone)]
pub struct ToolContext {
    pub cwd: PathBuf,
    pub session_id: String,
    pub project_id: String,
    pub abort: Arc<AtomicBool>,
    pub reads: Arc<Mutex<HashMap<PathBuf, SystemTime>>>,
    /// A dynamic working directory for project focus. Tools resolve relative
    /// paths through this at invocation time, never through the process cwd.
    pub cwd_override: Option<Arc<dyn Fn() -> PathBuf + Send + Sync>>,
}

impl ToolContext {
    pub fn new(cwd: impl Into<PathBuf>, session_id: impl Into<String>) -> Self {
        Self {
            cwd: cwd.into(),
            session_id: session_id.into(),
            project_id: "scratchpad".to_string(),
            abort: Arc::new(AtomicBool::new(false)),
            reads: Arc::new(Mutex::new(HashMap::new())),
            cwd_override: None,
        }
    }

    pub fn abort(&self) -> bool {
        self.abort.load(Ordering::Relaxed)
    }

    pub fn current_dir(&self) -> PathBuf {
        self.cwd_override
            .as_ref()
            .map(|cwd| cwd())
            .unwrap_or_else(|| self.cwd.clone())
    }

    pub fn resolve(&self, path: impl AsRef<Path>) -> PathBuf {
        let path = path.as_ref();
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.current_dir().join(path)
        }
    }

    pub fn note_read(&self, path: PathBuf) {
        let modified = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if let Ok(mut reads) = self.reads.lock() {
            reads.insert(path, modified);
        }
    }

    pub fn was_read(&self, path: &Path) -> bool {
        let Ok(reads) = self.reads.lock() else {
            return false;
        };
        let Some(recorded) = reads.get(path) else {
            return false;
        };
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .map(|modified| modified == *recorded)
            .unwrap_or(false)
    }
}

/// A tool implementation. Scheme-defined tools implement this trait too; the
/// agent never needs to know where a tool came from.
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    fn spec(&self) -> &ToolSpec;
    async fn execute(&self, ctx: &ToolContext, call_id: &str, args: Value) -> ToolResult;
}

#[derive(Default)]
struct RegistryInner {
    tools: Vec<Arc<dyn ToolExecutor>>,
    disabled: HashSet<String>,
    generation: u64,
}

/// A live, cloneable tool registry. Registration order is preserved, across
/// groups and within them.
#[derive(Clone, Default)]
pub struct ToolRegistry {
    inner: Arc<RwLock<RegistryInner>>,
    calls: Arc<AtomicU64>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, tool: Arc<dyn ToolExecutor>) {
        let mut inner = self.inner.write().expect("tool registry poisoned");
        let name = tool.spec().name.clone();
        if let Some(slot) = inner.tools.iter_mut().find(|item| item.spec().name == name) {
            *slot = tool;
        } else {
            inner.tools.push(tool);
        }
        inner.generation += 1;
    }

    pub fn unregister(&self, name: &str) -> bool {
        let mut inner = self.inner.write().expect("tool registry poisoned");
        let before = inner.tools.len();
        inner.tools.retain(|tool| tool.spec().name != name);
        let removed = inner.tools.len() != before;
        if removed {
            inner.generation += 1;
        }
        removed
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn ToolExecutor>> {
        let inner = self.inner.read().expect("tool registry poisoned");
        inner
            .tools
            .iter()
            .find(|tool| tool.spec().name == name)
            .cloned()
    }

    pub fn all(&self) -> Vec<Arc<dyn ToolExecutor>> {
        self.inner
            .read()
            .expect("tool registry poisoned")
            .tools
            .clone()
    }

    pub fn offered(&self) -> Vec<Arc<dyn ToolExecutor>> {
        let inner = self.inner.read().expect("tool registry poisoned");
        inner
            .tools
            .iter()
            .filter(|tool| !inner.disabled.contains(&tool.spec().group))
            .cloned()
            .collect()
    }

    pub fn names(&self) -> Vec<String> {
        self.inner
            .read()
            .expect("tool registry poisoned")
            .tools
            .iter()
            .map(|tool| tool.spec().name.clone())
            .collect()
    }

    pub fn groups(&self) -> Vec<String> {
        let inner = self.inner.read().expect("tool registry poisoned");
        let mut groups = Vec::new();
        for tool in &inner.tools {
            if !groups.contains(&tool.spec().group) {
                groups.push(tool.spec().group.clone());
            }
        }
        groups
    }

    pub fn set_group_enabled(&self, group: &str, enabled: bool) {
        let mut inner = self.inner.write().expect("tool registry poisoned");
        if enabled {
            inner.disabled.remove(group);
        } else {
            inner.disabled.insert(group.to_string());
        }
        inner.generation += 1;
    }

    pub fn group_enabled(&self, group: &str) -> bool {
        !self
            .inner
            .read()
            .expect("tool registry poisoned")
            .disabled
            .contains(group)
    }

    pub fn generation(&self) -> u64 {
        self.inner
            .read()
            .expect("tool registry poisoned")
            .generation
    }

    pub fn schemas(&self) -> Vec<Value> {
        self.offered()
            .iter()
            .map(|tool| tool.spec().schema())
            .collect()
    }

    pub fn next_call_number(&self) -> u64 {
        self.calls.fetch_add(1, Ordering::Relaxed) + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_null_properties_schema_becomes_an_empty_object() {
        // `(parameters '((type . "object") (properties)))` from a Scheme tool.
        let spec = ToolSpec::new(
            "repo-status",
            "show git status",
            json!({"type": "object", "properties": null}),
        );
        assert_eq!(spec.parameters["type"], json!("object"));
        assert_eq!(spec.parameters["properties"], json!({}));
        assert_eq!(spec.parameters["required"], json!([]));
    }

    #[test]
    fn nested_object_schemas_are_normalized_too() {
        let spec = ToolSpec::new(
            "nested",
            "nested options",
            json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string"},
                    "options": {"type": "object", "properties": null}
                }
            }),
        );
        assert_eq!(
            spec.parameters["properties"]["text"],
            json!({"type": "string"})
        );
        assert_eq!(
            spec.parameters["properties"]["options"]["properties"],
            json!({})
        );
        assert_eq!(
            spec.parameters["properties"]["options"]["required"],
            json!([])
        );
    }

    #[test]
    fn a_valid_schema_is_left_alone() {
        let parameters = json!({
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "required": ["text"]
        });
        let spec = ToolSpec::new("shout", "shout", parameters.clone());
        assert_eq!(spec.parameters, parameters);
    }

    #[test]
    fn a_non_object_parameters_value_falls_back_to_empty() {
        let spec = ToolSpec::new("broken", "broken", json!(["not", "an", "object"]));
        assert_eq!(spec.parameters, empty_parameters());
    }
}
