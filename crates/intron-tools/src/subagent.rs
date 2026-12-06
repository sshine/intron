//! The `subagent` tool: start a background child and return immediately.
//!
//! The child's answer is never part of this tool result. It arrives later as a
//! synthetic `<background-result kind="subagent" ...>` message in the parent
//! session, so the model must not sleep, poll or duplicate the child's work.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use intron_core::subagent::SubagentRequest;
use intron_core::tool::{ToolContext, ToolExecutor, ToolResult, ToolSpec};

pub struct SubagentTool;

const DESCRIPTION: &str = "\
Spawn a subagent in a child session to work on a task.

Subagents always run in the background: this call returns immediately with a
sessionID, and you receive a `<background-result kind=\"subagent\" ...>`
message each time the child goes idle, including after later work.

Keep working on non-overlapping tasks, or briefly tell the user what you
launched and end your response. Do not sleep, poll, or proactively check on the
child's progress, and do not duplicate its work.

A new child starts with fresh context, so include all relevant context and
instructions. Pass the returned sessionID to continue that child. Set `model`
only when the user explicitly asks for a particular model.";

fn optional_string(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[async_trait]
impl ToolExecutor for SubagentTool {
    fn spec(&self) -> &ToolSpec {
        static SPEC: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        SPEC.get_or_init(|| {
            ToolSpec::new(
                "subagent",
                DESCRIPTION,
                json!({
                    "type": "object",
                    "properties": {
                        "description": {
                            "type": "string",
                            "description": "A short 3-5 word label for the task, shown to the user"
                        },
                        "prompt": {
                            "type": "string",
                            "description": "The full task and all context the child needs"
                        },
                        "agent": {
                            "type": "string",
                            "description": "Optional agent profile name; defaults to general"
                        },
                        "model": {
                            "type": "string",
                            "description": "Optional full provider/model id; inherits the parent model otherwise"
                        },
                        "sessionID": {
                            "type": "string",
                            "description": "Continue an existing child session instead of starting a new one"
                        }
                    },
                    "required": ["description", "prompt"]
                }),
            )
            .group("agents")
        })
    }

    async fn execute(&self, ctx: &ToolContext, _call_id: &str, args: Value) -> ToolResult {
        let Some(host) = ctx.subagents.as_ref() else {
            return ToolResult::error(
                "subagents are not available in this session: no child manager is attached",
            );
        };
        let max_depth = host.max_depth();
        if ctx.subagent_depth >= max_depth {
            return ToolResult::error(format!(
                "subagent depth limit reached ({max_depth}); this agent may not spawn another child"
            ));
        }
        let Some(prompt) = optional_string(&args, "prompt") else {
            return ToolResult::error("subagent: missing prompt");
        };
        let Some(description) = optional_string(&args, "description") else {
            return ToolResult::error("subagent: missing description");
        };
        let agent = optional_string(&args, "agent").unwrap_or_else(|| "general".to_string());
        let request = SubagentRequest {
            parent_session_id: ctx.session_id.clone(),
            project_id: ctx.project_id.clone(),
            cwd: ctx.current_dir(),
            description,
            prompt,
            agent,
            model: optional_string(&args, "model"),
            effort: None,
            depth: ctx.subagent_depth,
            resume_session_id: optional_string(&args, "sessionID"),
        };
        match host.spawn(request) {
            Ok(handle) => ToolResult::text(format!(
                "The subagent is working in the background (sessionID: {}).\n\
                 A `<background-result kind=\"subagent\" sessionID=\"{}\">` message will arrive in this session when it goes idle, and again after later work.\n\
                 Do not sleep, poll, or duplicate its work. Work on something non-overlapping, or briefly tell the user what you launched and end your response.",
                handle.session_id, handle.session_id
            ))
            .with_details(json!({
                "sessionID": handle.session_id,
                "status": "running",
            })),
            Err(error) => ToolResult::error(format!("subagent: {error}")),
        }
    }
}

/// Register the tool. The root registry always has it; the child manager
/// removes it with [`intron_core::tool::ToolRegistry::without`] at the depth
/// limit.
pub fn register(registry: &intron_core::tool::ToolRegistry) {
    registry.register(Arc::new(SubagentTool));
}

#[cfg(test)]
mod tests {
    use super::*;
    use intron_core::subagent::{SubagentHandle, SubagentHost};
    use intron_core::tool::ToolRegistry;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeHost {
        requests: Mutex<Vec<SubagentRequest>>,
        max_depth: u32,
    }

    impl SubagentHost for FakeHost {
        fn spawn(&self, request: SubagentRequest) -> intron_core::Result<SubagentHandle> {
            let session_id = format!("child-{}", request.description);
            self.requests.lock().expect("fake requests").push(request);
            Ok(SubagentHandle { session_id })
        }

        fn cancel(&self, _session_id: &str) -> bool {
            false
        }

        fn max_depth(&self) -> u32 {
            self.max_depth
        }
    }

    fn context(host: Arc<FakeHost>, depth: u32) -> ToolContext {
        let mut ctx = ToolContext::new("/tmp", "parent");
        ctx.subagents = Some(host);
        ctx.subagent_depth = depth;
        ctx.agent_id = "parent".to_string();
        ctx
    }

    #[tokio::test]
    async fn the_tool_returns_a_handle_without_waiting_for_the_child() {
        let host = Arc::new(FakeHost {
            max_depth: 2,
            ..FakeHost::default()
        });
        let ctx = context(host.clone(), 0);
        let result = SubagentTool
            .execute(
                &ctx,
                "call",
                json!({"description": "review parser", "prompt": "read the parser"}),
            )
            .await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("sessionID: child-review parser"));
        assert!(result.content.contains("<background-result"));
        assert!(result.content.contains("Do not sleep, poll"));
        let requests = host.requests.lock().expect("requests");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].parent_session_id, "parent");
        assert_eq!(requests[0].agent, "general");
        assert_eq!(requests[0].depth, 0);
    }

    #[tokio::test]
    async fn a_context_without_a_host_gets_an_actionable_error() {
        let ctx = ToolContext::new("/tmp", "parent");
        let result = SubagentTool
            .execute(&ctx, "call", json!({"description": "x", "prompt": "y"}))
            .await;
        assert!(result.is_error);
        assert!(
            result.content.contains("not available"),
            "{}",
            result.content
        );
    }

    #[tokio::test]
    async fn the_depth_limit_is_enforced_before_spawning() {
        let host = Arc::new(FakeHost {
            max_depth: 1,
            ..FakeHost::default()
        });
        let ctx = context(host.clone(), 1);
        let result = SubagentTool
            .execute(&ctx, "call", json!({"description": "x", "prompt": "y"}))
            .await;
        assert!(result.is_error);
        assert!(result.content.contains("depth limit"), "{}", result.content);
        assert!(host.requests.lock().expect("requests").is_empty());
    }

    #[tokio::test]
    async fn a_missing_prompt_is_rejected() {
        let host = Arc::new(FakeHost {
            max_depth: 1,
            ..FakeHost::default()
        });
        let ctx = context(host, 0);
        let result = SubagentTool
            .execute(&ctx, "call", json!({"description": "x"}))
            .await;
        assert!(result.is_error);
        assert!(result.content.contains("prompt"));
    }

    #[test]
    fn the_registered_tool_has_a_valid_schema() {
        let tools = ToolRegistry::new();
        register(&tools);
        assert!(tools.invalid_tools().is_empty());
        assert!(tools.schema_warnings().is_empty());
    }
}
