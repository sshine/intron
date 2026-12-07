use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use intron_core::tool::{ToolContext, ToolExecutor, ToolRegistry, ToolResult, ToolSpec};

use crate::kernel::SchemeKernel;
use crate::scope::Scope;

/// The `eval` tool reaches the same live image as a comma line. It is strictly
/// more dangerous than `bash`: it runs inside the process holding credentials
/// and the terminal.
pub struct EvalTool {
    kernel: Arc<SchemeKernel>,
}

impl EvalTool {
    pub fn new(kernel: Arc<SchemeKernel>) -> Self {
        Self { kernel }
    }
}

#[async_trait]
impl ToolExecutor for EvalTool {
    fn spec(&self) -> &ToolSpec {
        static SPEC: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        SPEC.get_or_init(|| {
            ToolSpec::new(
                "eval",
                "Evaluate Scheme in the live intron image. mode=eval (default), reload a source file, or describe a binding.",
                json!({
                    "type": "object",
                    "properties": {
                        "source": {"type": "string", "description": "Scheme source for mode=eval"},
                        "module": {"type": "string", "description": "source path for mode=reload"},
                        "mode": {"type": "string", "enum": ["eval", "reload", "describe"]},
                        "persist": {"type": "boolean", "description": "append a registration change to init.scm instead of leaving it in the turn scope (default false)"}
                    },
                    "required": []
                }),
            )
        })
    }

    async fn execute(&self, _ctx: &ToolContext, _call_id: &str, args: Value) -> ToolResult {
        // A history note is an extension decision. Keep the marker on for every
        // mode of the model's eval tool, including `persist: true` (which would
        // otherwise look like an init.scm append through its Init scope).
        let _eval_guard = self.kernel.host.begin_eval_tool();
        let mode = args
            .get("mode")
            .and_then(|value| value.as_str())
            .unwrap_or("eval");
        match mode {
            "reload" => {
                let Some(module) = args.get("module").and_then(|value| value.as_str()) else {
                    return ToolResult::error("eval: mode=reload needs module");
                };
                match self.kernel.reload_source(module).await {
                    Ok(count) => {
                        ToolResult::text(format!("reloaded {count} form(s) from {module}"))
                    }
                    Err(error) => ToolResult::error(format!("eval: {error}")),
                }
            }
            "describe" => {
                let Some(source) = args.get("source").and_then(|value| value.as_str()) else {
                    return ToolResult::error("eval: mode=describe needs source");
                };
                match self.kernel.eval(source).await {
                    Ok(values) => {
                        ToolResult::text(crate::value::values_to_json(&values).to_string())
                    }
                    Err(error) => ToolResult::error(format!("eval: {error}")),
                }
            }
            _ => {
                let Some(source) = args.get("source").and_then(|value| value.as_str()) else {
                    return ToolResult::error("eval: missing source");
                };
                // An agent's eval is temporary by default: its registrations
                // live for the current turn and are removed when the run ends.
                // `persist` opts into init.scm, which is what makes a change
                // survive a restart.
                let persist = args
                    .get("persist")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let scope = if persist {
                    Scope::init()
                } else {
                    self.kernel.host.turn_scope()
                };
                let before = self.kernel.host.generation();
                match self.kernel.eval_in_scope(scope, source).await {
                    Ok(values) => {
                        let changed = self.kernel.host.generation() != before;
                        let persisted = persist
                            && changed
                            && self
                                .kernel
                                .host
                                .settings
                                .read()
                                .map(|settings| settings.auto_persist)
                                .unwrap_or(false)
                            && self.kernel.append_to_init(source).is_ok();
                        ToolResult::text(crate::value::values_to_json(&values).to_string())
                            .with_details(json!({"changed": changed, "persisted": persisted}))
                    }
                    Err(error) => ToolResult::error(format!("eval: {error}")),
                }
            }
        }
    }
}

pub fn register_eval(registry: &ToolRegistry, kernel: Arc<SchemeKernel>) {
    registry.register(Arc::new(EvalTool::new(kernel)));
}
