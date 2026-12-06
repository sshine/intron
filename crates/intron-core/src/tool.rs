use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::subagent::SubagentHost;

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
    /// Changes normalization had to make to `parameters`, each naming the
    /// dotted path and the reason. A tool with warnings still works; the
    /// warnings exist so a dynamic mistake is visible instead of silent.
    #[serde(skip)]
    pub schema_warnings: Vec<SchemaProblem>,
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

/// A problem with a function-parameters schema, or a repair normalization had
/// to make. `path` is a dotted path from the schema root; an empty path means
/// the root itself and displays as `$`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaProblem {
    pub path: String,
    pub reason: String,
}

impl SchemaProblem {
    pub fn new(path: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            reason: reason.into(),
        }
    }

    /// The path shown to a user: `$` at the root, otherwise the dotted path.
    pub fn path(&self) -> &str {
        if self.path.is_empty() {
            "$"
        } else {
            &self.path
        }
    }
}

impl std::fmt::Display for SchemaProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path(), self.reason)
    }
}

const JSON_SCHEMA_TYPES: [&str; 7] = [
    "array", "boolean", "integer", "null", "number", "object", "string",
];

fn describe(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn child_path(path: &str, segment: &str) -> String {
    if path.is_empty() {
        segment.to_string()
    } else {
        format!("{path}.{segment}")
    }
}

/// Check the structure of a function-parameters schema.
///
/// This is deliberately not a Draft 2020-12 implementation. It catches the
/// mistakes a dynamic Scheme value makes: the wrong JSON kind where a provider
/// requires an object, a required name that does not exist, a type outside the
/// JSON Schema set, and an empty `enum`. Each failure names a dotted path.
pub fn validate_parameters(parameters: &Value) -> Result<(), SchemaProblem> {
    let Some(object) = parameters.as_object() else {
        return Err(SchemaProblem::new(
            "",
            format!(
                "a function schema must be a JSON object, got {}",
                describe(parameters)
            ),
        ));
    };
    match object.get("type") {
        None => {}
        Some(Value::String(kind)) if kind == "object" => {}
        Some(Value::String(kind)) => {
            return Err(SchemaProblem::new(
                "type",
                format!("a function schema must have type \"object\", got \"{kind}\""),
            ));
        }
        Some(other) => {
            return Err(SchemaProblem::new(
                "type",
                format!(
                    "a function schema type must be the string \"object\", got {}",
                    describe(other)
                ),
            ));
        }
    }
    validate_schema(object, "")
}

fn validate_schema(object: &Map<String, Value>, path: &str) -> Result<(), SchemaProblem> {
    if let Some(kind) = object.get("type") {
        validate_type(kind, path)?;
    }

    let properties = match object.get("properties") {
        None => None,
        Some(Value::Object(entries)) => {
            for (name, schema) in entries {
                let at = child_path(&child_path(path, "properties"), name);
                let Some(schema) = schema.as_object() else {
                    return Err(SchemaProblem::new(
                        at,
                        format!(
                            "a property schema must be a JSON object, got {}",
                            describe(schema)
                        ),
                    ));
                };
                validate_schema(schema, &at)?;
            }
            Some(entries)
        }
        Some(other) => {
            return Err(SchemaProblem::new(
                child_path(path, "properties"),
                format!(
                    "properties must be an object mapping names to schemas, got {}",
                    describe(other)
                ),
            ));
        }
    };

    if let Some(required) = object.get("required") {
        let at = child_path(path, "required");
        let Some(names) = required.as_array() else {
            return Err(SchemaProblem::new(
                at,
                format!(
                    "required must be an array of strings, got {}",
                    describe(required)
                ),
            ));
        };
        for (index, name) in names.iter().enumerate() {
            let Some(name) = name.as_str() else {
                return Err(SchemaProblem::new(
                    at.clone(),
                    format!("required[{index}] must be a string, got {}", describe(name)),
                ));
            };
            match properties {
                Some(properties) if properties.contains_key(name) => {}
                Some(_) => {
                    return Err(SchemaProblem::new(
                        at,
                        format!("required name \"{name}\" is not defined in properties"),
                    ));
                }
                None => {
                    return Err(SchemaProblem::new(
                        at,
                        format!("required name \"{name}\" has no properties object"),
                    ));
                }
            }
        }
    }

    if let Some(enumeration) = object.get("enum") {
        let at = child_path(path, "enum");
        match enumeration {
            Value::Array(items) if items.is_empty() => {
                return Err(SchemaProblem::new(at, "enum must not be empty"));
            }
            Value::Array(_) => {}
            other => {
                return Err(SchemaProblem::new(
                    at,
                    format!("enum must be a non-empty array, got {}", describe(other)),
                ));
            }
        }
    }

    if let Some(items) = object.get("items") {
        let at = child_path(path, "items");
        let Some(items) = items.as_object() else {
            return Err(SchemaProblem::new(
                at,
                format!("items must be a schema object, got {}", describe(items)),
            ));
        };
        validate_schema(items, &at)?;
    }

    if let Some(additional) = object.get("additionalProperties") {
        let at = child_path(path, "additionalProperties");
        match additional {
            Value::Bool(_) => {}
            Value::Object(schema) => validate_schema(schema, &at)?,
            other => {
                return Err(SchemaProblem::new(
                    at,
                    format!(
                        "additionalProperties must be a boolean or a schema object, got {}",
                        describe(other)
                    ),
                ));
            }
        }
    }

    for keyword in ["oneOf", "anyOf", "allOf"] {
        let Some(branches) = object.get(keyword) else {
            continue;
        };
        let at = child_path(path, keyword);
        let Some(branches) = branches.as_array() else {
            return Err(SchemaProblem::new(
                at,
                format!(
                    "{keyword} must be a non-empty array of schemas, got {}",
                    describe(branches)
                ),
            ));
        };
        if branches.is_empty() {
            return Err(SchemaProblem::new(
                at,
                format!("{keyword} must not be empty"),
            ));
        }
        for (index, branch) in branches.iter().enumerate() {
            let at = format!("{at}[{index}]");
            let Some(branch) = branch.as_object() else {
                return Err(SchemaProblem::new(
                    at,
                    format!("a {keyword} branch must be a schema object"),
                ));
            };
            validate_schema(branch, &at)?;
        }
    }

    Ok(())
}

fn validate_type(value: &Value, path: &str) -> Result<(), SchemaProblem> {
    let at = child_path(path, "type");
    match value {
        Value::String(kind) if JSON_SCHEMA_TYPES.contains(&kind.as_str()) => Ok(()),
        Value::String(kind) => Err(SchemaProblem::new(
            at,
            format!("type is not a JSON Schema type: \"{kind}\""),
        )),
        Value::Array(kinds) => {
            if kinds.is_empty() {
                return Err(SchemaProblem::new(at, "type must not be an empty array"));
            }
            for (index, kind) in kinds.iter().enumerate() {
                let Some(kind) = kind.as_str() else {
                    return Err(SchemaProblem::new(
                        at.clone(),
                        format!("type[{index}] must be a string, got {}", describe(kind)),
                    ));
                };
                if !JSON_SCHEMA_TYPES.contains(&kind) {
                    return Err(SchemaProblem::new(
                        at.clone(),
                        format!("type[{index}] is not a JSON Schema type: \"{kind}\""),
                    ));
                }
            }
            Ok(())
        }
        other => Err(SchemaProblem::new(
            at,
            format!(
                "type must be a string or an array of strings, got {}",
                describe(other)
            ),
        )),
    }
}

/// Make a function-parameters schema safe for strict providers, returning every
/// repair alongside the result.
///
/// A dynamic value cannot distinguish an object from an array when it is empty,
/// so `(properties)` from Scheme may arrive as `{"properties": null}`.
/// Anthropic-style endpoints reject that with
/// `input_schema.properties: Input should be an object`. Every function schema
/// needs an object `properties` and an array `required`; normalize those
/// recursively while leaving ordinary value schemas alone.
///
/// Missing defaults and `null` placeholders are benign shorthand: they are
/// logged at `debug!` and do not become warnings. Replacing a value with the
/// wrong JSON kind is lossy, so it stays in the returned warnings for the
/// dynamic boundary to show.
pub fn normalize_parameters(parameters: Value) -> (Value, Vec<SchemaProblem>) {
    let mut warnings = Vec::new();
    let mut parameters = if parameters.is_object() {
        parameters
    } else {
        warnings.push(SchemaProblem::new(
            "",
            format!(
                "parameters must be a JSON object, got {}; replaced with an empty object schema",
                describe(&parameters)
            ),
        ));
        empty_parameters()
    };
    if let Some(object) = parameters.as_object_mut()
        && !object.contains_key("type")
    {
        object.insert("type".to_string(), json!("object"));
        tracing::debug!(
            path = "type",
            reason = "type was missing; added \"object\"",
            "tool parameter schema was normalized"
        );
    }
    normalize_schema(&mut parameters, "", &mut warnings);
    (parameters, warnings)
}

fn normalize_schema(schema: &mut Value, path: &str, warnings: &mut Vec<SchemaProblem>) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    let is_object_schema = object.get("type").and_then(Value::as_str) == Some("object")
        || object.contains_key("properties")
        || object.contains_key("required");
    if !is_object_schema {
        return;
    }
    let properties_path = child_path(path, "properties");
    match object.get_mut("properties") {
        Some(properties) => {
            if !properties.is_object() {
                let reason = format!(
                    "properties was {}; replaced with an empty object",
                    describe(properties)
                );
                if properties.is_null() {
                    tracing::debug!(
                        path = %properties_path,
                        reason = %reason,
                        "tool parameter schema was normalized"
                    );
                } else {
                    warnings.push(SchemaProblem::new(&properties_path, reason));
                }
                *properties = json!({});
            }
            if let Some(entries) = properties.as_object_mut() {
                for (name, value) in entries.iter_mut() {
                    let child = child_path(&properties_path, name);
                    normalize_schema(value, &child, warnings);
                }
            }
        }
        None => {
            object.insert("properties".to_string(), json!({}));
            tracing::debug!(
                path = %properties_path,
                reason = "properties was missing; added an empty object",
                "tool parameter schema was normalized"
            );
        }
    }
    let required_path = child_path(path, "required");
    match object.get_mut("required") {
        Some(required) if required.is_array() => {}
        Some(required) => {
            let reason = format!(
                "required was {}; replaced with an empty array",
                describe(required)
            );
            if required.is_null() {
                tracing::debug!(
                    path = %required_path,
                    reason = %reason,
                    "tool parameter schema was normalized"
                );
            } else {
                warnings.push(SchemaProblem::new(&required_path, reason));
            }
            *required = json!([]);
        }
        None => {
            object.insert("required".to_string(), json!([]));
            tracing::debug!(
                path = %required_path,
                reason = "required was missing; added an empty array",
                "tool parameter schema was normalized"
            );
        }
    }
    if let Some(items) = object.get_mut("items") {
        let child = child_path(path, "items");
        normalize_schema(items, &child, warnings);
    }
    if let Some(additional) = object.get_mut("additionalProperties") {
        let child = child_path(path, "additionalProperties");
        normalize_schema(additional, &child, warnings);
    }
    for keyword in ["oneOf", "anyOf", "allOf"] {
        if let Some(branches) = object.get_mut(keyword)
            && let Some(branches) = branches.as_array_mut()
        {
            for (index, branch) in branches.iter_mut().enumerate() {
                let child = format!("{}[{}]", child_path(path, keyword), index);
                normalize_schema(branch, &child, warnings);
            }
        }
    }
}

impl ToolSpec {
    pub fn new(name: impl Into<String>, description: impl Into<String>, parameters: Value) -> Self {
        let name = name.into();
        let (parameters, schema_warnings) = normalize_parameters(parameters);
        Self {
            label: name.clone(),
            name,
            description: description.into(),
            parameters,
            group: default_group(),
            schema_warnings,
        }
    }

    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = group.into();
        self
    }

    /// The first structural problem in `parameters`, if any.
    pub fn schema_problem(&self) -> Option<SchemaProblem> {
        validate_parameters(&self.parameters).err()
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
    /// The background child host, when this process can spawn one.
    pub subagents: Option<Arc<dyn SubagentHost>>,
    /// The nesting depth of the agent running this tool. The root is 0; a
    /// child of the root is 1.
    pub subagent_depth: u32,
    /// The agent this context belongs to: the root session id, or the child
    /// session id for a subagent.
    pub agent_id: String,
}

impl ToolContext {
    pub fn new(cwd: impl Into<PathBuf>, session_id: impl Into<String>) -> Self {
        let session_id = session_id.into();
        Self {
            cwd: cwd.into(),
            session_id: session_id.clone(),
            project_id: "scratchpad".to_string(),
            abort: Arc::new(AtomicBool::new(false)),
            reads: Arc::new(Mutex::new(HashMap::new())),
            cwd_override: None,
            subagents: None,
            subagent_depth: 0,
            agent_id: session_id,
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
    /// The first structural problem per registered tool, kept so a dynamic or
    /// Rust mistake is reportable instead of only logged.
    invalid: HashMap<String, SchemaProblem>,
    /// Repairs normalization made per registered tool.
    warnings: HashMap<String, Vec<SchemaProblem>>,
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
        let name = tool.spec().name.clone();
        let problem = validate_parameters(&tool.spec().parameters).err();
        let warnings = tool.spec().schema_warnings.clone();
        if let Some(problem) = &problem {
            tracing::error!(
                tool = %name,
                path = %problem.path(),
                reason = %problem.reason,
                "tool has an invalid parameter schema; it will be omitted from provider requests"
            );
        }
        for warning in &warnings {
            tracing::warn!(
                tool = %name,
                path = %warning.path(),
                reason = %warning.reason,
                "tool parameter schema was normalized"
            );
        }
        let mut inner = self.inner.write().expect("tool registry poisoned");
        if let Some(slot) = inner.tools.iter_mut().find(|item| item.spec().name == name) {
            *slot = tool;
        } else {
            inner.tools.push(tool);
        }
        match problem {
            Some(problem) => {
                inner.invalid.insert(name.clone(), problem);
            }
            None => {
                inner.invalid.remove(&name);
            }
        }
        if warnings.is_empty() {
            inner.warnings.remove(&name);
        } else {
            inner.warnings.insert(name, warnings);
        }
        inner.generation += 1;
    }

    pub fn unregister(&self, name: &str) -> bool {
        let mut inner = self.inner.write().expect("tool registry poisoned");
        let before = inner.tools.len();
        inner.tools.retain(|tool| tool.spec().name != name);
        let removed = inner.tools.len() != before;
        if removed {
            inner.invalid.remove(name);
            inner.warnings.remove(name);
            inner.generation += 1;
        }
        removed
    }

    /// A registry view that shares the same tool instances but omits the named
    /// tools. Disabled groups and schema diagnostics are copied. The child
    /// manager uses this to remove `subagent` at the depth limit without
    /// mutating the parent's registry.
    pub fn without(&self, names: &[&str]) -> ToolRegistry {
        let inner = self.inner.read().expect("tool registry poisoned");
        let tools: Vec<Arc<dyn ToolExecutor>> = inner
            .tools
            .iter()
            .filter(|tool| !names.contains(&tool.spec().name.as_str()))
            .cloned()
            .collect();
        let filtered = RegistryInner {
            tools,
            disabled: inner.disabled.clone(),
            invalid: inner.invalid.clone(),
            warnings: inner.warnings.clone(),
            generation: inner.generation,
        };
        Self {
            inner: Arc::new(RwLock::new(filtered)),
            calls: self.calls.clone(),
        }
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

    /// Tools whose schema failed validation, in registration order.
    pub fn invalid_tools(&self) -> Vec<(String, SchemaProblem)> {
        let inner = self.inner.read().expect("tool registry poisoned");
        inner
            .tools
            .iter()
            .filter_map(|tool| {
                let name = &tool.spec().name;
                inner
                    .invalid
                    .get(name)
                    .map(|problem| (name.clone(), problem.clone()))
            })
            .collect()
    }

    /// Repairs normalization made to registered tool schemas, in registration
    /// order.
    pub fn schema_warnings(&self) -> Vec<(String, SchemaProblem)> {
        let inner = self.inner.read().expect("tool registry poisoned");
        inner
            .tools
            .iter()
            .flat_map(|tool| {
                let name = &tool.spec().name;
                inner
                    .warnings
                    .get(name)
                    .into_iter()
                    .flatten()
                    .map(|warning| (name.clone(), warning.clone()))
            })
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
            .filter(|tool| tool.spec().schema_problem().is_none())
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

    struct Stub {
        spec: ToolSpec,
    }

    #[async_trait]
    impl ToolExecutor for Stub {
        fn spec(&self) -> &ToolSpec {
            &self.spec
        }

        async fn execute(&self, _ctx: &ToolContext, _call_id: &str, _args: Value) -> ToolResult {
            ToolResult::text("stub")
        }
    }

    fn problem_path(parameters: Value) -> String {
        let error = validate_parameters(&parameters).expect_err("schema should be rejected");
        error.path().to_string()
    }

    #[test]
    fn a_null_properties_schema_becomes_an_empty_object_without_a_warning() {
        // `(parameters '((type . "object") (properties)))` from a Scheme tool.
        let spec = ToolSpec::new(
            "repo-status",
            "show git status",
            json!({"type": "object", "properties": null}),
        );
        assert_eq!(spec.parameters["type"], json!("object"));
        assert_eq!(spec.parameters["properties"], json!({}));
        assert_eq!(spec.parameters["required"], json!([]));
        assert!(validate_parameters(&spec.parameters).is_ok());
        assert!(
            spec.schema_warnings.is_empty(),
            "an empty properties object is benign shorthand: {:?}",
            spec.schema_warnings
        );
    }

    #[test]
    fn nested_object_schemas_are_normalized_without_warnings() {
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
        assert!(
            spec.schema_warnings.is_empty(),
            "a nested empty properties object is benign shorthand: {:?}",
            spec.schema_warnings
        );
    }

    #[test]
    fn lossy_replacements_are_still_reported() {
        let properties = ToolSpec::new(
            "lossy-properties",
            "wrong kind",
            json!({"type": "object", "properties": "x"}),
        );
        assert_eq!(properties.parameters["properties"], json!({}));
        assert!(
            properties
                .schema_warnings
                .iter()
                .any(|warning| warning.path() == "properties" && warning.reason.contains("string")),
            "{:?}",
            properties.schema_warnings
        );

        let required = ToolSpec::new(
            "lossy-required",
            "wrong kind",
            json!({"type": "object", "properties": {}, "required": "text"}),
        );
        assert_eq!(required.parameters["required"], json!([]));
        assert!(
            required
                .schema_warnings
                .iter()
                .any(|warning| warning.path() == "required" && warning.reason.contains("string")),
            "{:?}",
            required.schema_warnings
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
        assert!(
            spec.schema_warnings.is_empty(),
            "{:?}",
            spec.schema_warnings
        );
        assert!(validate_parameters(&spec.parameters).is_ok());
    }

    #[test]
    fn a_non_object_parameters_value_falls_back_to_empty_with_a_warning() {
        let spec = ToolSpec::new("broken", "broken", json!(["not", "an", "object"]));
        assert_eq!(spec.parameters, empty_parameters());
        assert!(
            spec.schema_warnings
                .iter()
                .any(|warning| warning.path() == "$" && warning.reason.contains("array")),
            "{:?}",
            spec.schema_warnings
        );
    }

    #[test]
    fn wrong_json_kinds_are_rejected_at_precise_paths() {
        assert_eq!(
            problem_path(json!({"type": "object", "properties": []})),
            "properties"
        );
        assert_eq!(
            problem_path(json!({"type": "object", "properties": "x"})),
            "properties"
        );
        assert_eq!(
            problem_path(json!({"type": "object", "properties": {}, "required": "id"})),
            "required"
        );
        assert_eq!(
            problem_path(json!({"type": "object", "properties": {}, "required": ["missing"]})),
            "required"
        );
        assert_eq!(
            problem_path(json!({"type": "object", "properties": {"x": null}})),
            "properties.x"
        );
        assert_eq!(problem_path(json!({"type": 7})), "type");
        assert_eq!(
            problem_path(json!({
                "type": "object",
                "properties": {"choice": {"type": "string", "enum": []}}
            })),
            "properties.choice.enum"
        );
        assert_eq!(
            problem_path(json!({
                "type": "object",
                "properties": {"tags": {"type": "array", "items": null}}
            })),
            "properties.tags.items"
        );
        assert_eq!(
            problem_path(json!({"type": "object", "properties": {}, "additionalProperties": null})),
            "additionalProperties"
        );
    }

    #[test]
    fn malformed_schemas_are_rejected_at_their_paths() {
        assert_eq!(
            problem_path(json!({"type": "object", "properties": "x"})),
            "properties"
        );
        assert_eq!(
            problem_path(json!({"type": "object", "properties": {}, "required": "text"})),
            "required"
        );
        assert_eq!(problem_path(json!({"type": "unknown"})), "type");
        assert_eq!(
            problem_path(json!({
                "type": "object",
                "properties": {"tags": {"type": "array", "items": null}}
            })),
            "properties.tags.items"
        );
    }

    #[test]
    fn root_and_type_mistakes_name_the_root_or_type() {
        let root = validate_parameters(&json!([])).expect_err("root array");
        assert_eq!(root.path(), "$");
        let kind = validate_parameters(&json!({"type": "map"})).expect_err("unknown type");
        assert_eq!(kind.path(), "type");
        assert!(kind.reason.contains("map"), "{kind}");
    }

    #[test]
    fn a_modern_schema_with_combinators_passes() {
        let parameters = json!({
            "type": "object",
            "properties": {
                "mode": {"type": ["string", "null"], "enum": ["fast", "safe", null]},
                "options": {
                    "oneOf": [
                        {"type": "object", "properties": {"depth": {"type": "integer"}}, "required": ["depth"]},
                        {"type": "null"}
                    ]
                },
                "tags": {
                    "type": "array",
                    "items": {"type": "string"},
                    "additionalProperties": false
                }
            },
            "required": ["mode"],
            "additionalProperties": {"type": "string"}
        });
        assert_eq!(validate_parameters(&parameters), Ok(()));
        let spec = ToolSpec::new("modern", "modern", parameters.clone());
        assert_eq!(spec.parameters, parameters);
        assert!(
            spec.schema_warnings.is_empty(),
            "{:?}",
            spec.schema_warnings
        );
    }

    #[test]
    fn the_registry_keeps_invalid_tools_out_of_schemas_and_reports_them() {
        let tools = ToolRegistry::new();
        tools.register(Arc::new(Stub {
            spec: ToolSpec::new(
                "ok",
                "valid",
                json!({"type": "object", "properties": {}, "required": []}),
            ),
        }));
        tools.register(Arc::new(Stub {
            spec: ToolSpec::new(
                "bad",
                "invalid required name",
                json!({"type": "object", "properties": {}, "required": ["missing"]}),
            ),
        }));

        assert_eq!(tools.names(), vec!["ok".to_string(), "bad".to_string()]);
        let schemas = tools.schemas();
        assert_eq!(schemas.len(), 1);
        assert_eq!(schemas[0]["function"]["name"], json!("ok"));

        let invalid = tools.invalid_tools();
        assert_eq!(invalid.len(), 1);
        assert_eq!(invalid[0].0, "bad");
        assert_eq!(invalid[0].1.path(), "required");
        assert!(invalid[0].1.reason.contains("missing"), "{:?}", invalid);
    }

    #[test]
    fn without_shares_the_tool_instances_and_keeps_disabled_groups() {
        let tools = ToolRegistry::new();
        let read: Arc<dyn ToolExecutor> = Arc::new(Stub {
            spec: ToolSpec::new("read", "read", empty_parameters()),
        });
        let subagent: Arc<dyn ToolExecutor> = Arc::new(Stub {
            spec: ToolSpec::new("subagent", "spawn", empty_parameters()).group("agents"),
        });
        tools.register(read.clone());
        tools.register(subagent);
        tools.set_group_enabled("agents", false);

        let filtered = tools.without(&["subagent"]);
        assert_eq!(filtered.names(), vec!["read".to_string()]);
        let filtered_read = filtered.get("read").expect("read survives the filter");
        assert!(Arc::ptr_eq(&filtered_read, &read));
        assert!(!filtered.group_enabled("agents"));
        // The parent still has both tools and its own disabled set.
        assert_eq!(
            tools.names(),
            vec!["read".to_string(), "subagent".to_string()]
        );
        assert!(!tools.group_enabled("agents"));
    }
}
