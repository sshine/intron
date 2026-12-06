//! The agent loop: outer follow-ups wrapping inner tool calls and steering.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use intron_core::agent::RunEndReason;
use intron_core::event::{AgentEvent, MessageUpdate};
use intron_core::hooks::{AgentHooks, FinishTurn};
use intron_core::message::{ContentBlock, Message, Role, StopReason};
use intron_core::prompt::PromptSections;
use intron_core::provider::{Provider, ProviderEvent, ProviderRequest};
use intron_core::settings::Settings;
use intron_core::tool::{ToolContext, ToolExecutor, ToolRegistry, ToolResult, validate_parameters};

pub struct Agent {
    pub provider: Arc<dyn Provider>,
    pub tools: ToolRegistry,
    pub hooks: Arc<dyn AgentHooks>,
    pub settings: Settings,
    pub session_id: String,
    pub model: String,
    pub effort: Option<String>,
    pub messages: Vec<Message>,
    pub prompt: PromptSections,
    pub tool_context: ToolContext,
    pub abort: Arc<AtomicBool>,
    pub events: UnboundedSender<AgentEvent>,
    pub on_message: Arc<dyn Fn(&Message) + Send + Sync>,
    pub on_run_end: Arc<dyn Fn(RunEndReason, u32) + Send + Sync>,
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub reason: RunEndReason,
    pub turns: u32,
    pub message: String,
    pub final_message: Option<Message>,
}

/// Enabled tools whose schema passed validation. The system prompt and the
/// wire request must agree, so an invalid tool is advertised nowhere.
fn usable_tools(tools: &ToolRegistry) -> Vec<Arc<dyn ToolExecutor>> {
    tools
        .offered()
        .into_iter()
        .filter(|tool| validate_parameters(&tool.spec().parameters).is_ok())
        .collect()
}

/// Build `request.tools`, omitting and naming any tool whose schema is invalid.
///
/// The registry records the same problem at registration time; this check is
/// the last line before serialization and covers a tool registered before a
/// boundary existed or mutated afterwards. Never send an invalid schema.
fn request_tool_schemas(tools: &ToolRegistry) -> Vec<Value> {
    tools
        .offered()
        .into_iter()
        .filter_map(|tool| {
            let spec = tool.spec();
            match validate_parameters(&spec.parameters) {
                Ok(()) => Some(spec.schema()),
                Err(problem) => {
                    tracing::error!(
                        tool = %spec.name,
                        path = %problem.path(),
                        reason = %problem.reason,
                        "omitting a tool with an invalid parameter schema"
                    );
                    None
                }
            }
        })
        .collect()
}

impl Agent {
    pub async fn run(&mut self) -> RunOutcome {
        let _ = self.events.send(AgentEvent::AgentStart {
            session_id: self.session_id.clone(),
        });
        let mut turns = 0u32;
        let mut last_response: Option<Message> = None;
        let mut pending = self.hooks.steering_messages().await;
        let mut more_tools = true;
        loop {
            if self.settings.max_turns > 0 && turns >= self.settings.max_turns {
                let message = format!(
                    "ran out of autonomy after {} turns",
                    self.settings.max_turns
                );
                let _ = self.events.send(AgentEvent::LimitReached {
                    turns,
                    max_turns: self.settings.max_turns,
                    message: message.clone(),
                    hint: "send another prompt or raise max-turns".to_string(),
                });
                return self.finish(
                    RunEndReason::Limit,
                    turns,
                    message.clone(),
                    last_response.clone(),
                );
            }
            if !more_tools && pending.is_empty() {
                let follow_up = self.hooks.follow_up_messages().await;
                if !follow_up.is_empty() {
                    pending = follow_up;
                    more_tools = false;
                    continue;
                }
                return self.finish(
                    RunEndReason::Done,
                    turns,
                    "done".to_string(),
                    last_response.clone(),
                );
            }
            if self.abort.load(Ordering::Relaxed) {
                return self.finish(
                    RunEndReason::Aborted,
                    turns,
                    "aborted".to_string(),
                    last_response.clone(),
                );
            }
            turns += 1;
            for message in pending.drain(..) {
                self.messages.push(message.clone());
                (self.on_message)(&message);
            }
            let _ = self.events.send(AgentEvent::TurnStart { turn: turns });

            let response = match self.run_turn().await {
                Ok(response) => response,
                Err(error) => {
                    let message = format!("{error}");
                    let _ = self.events.send(AgentEvent::Error {
                        message: message.clone(),
                    });
                    return self.finish(
                        RunEndReason::Error,
                        turns,
                        message.clone(),
                        last_response.clone(),
                    );
                }
            };
            last_response = Some(response.clone());
            self.messages.push(response.clone());
            (self.on_message)(&response);

            match response.stop_reason {
                Some(StopReason::Error) => {
                    let _ = self.events.send(AgentEvent::TurnEnd { turn: turns });
                    return self.finish(
                        RunEndReason::Error,
                        turns,
                        "the provider reported an error".to_string(),
                        Some(response),
                    );
                }
                Some(StopReason::Aborted) => {
                    let _ = self.events.send(AgentEvent::TurnEnd { turn: turns });
                    return self.finish(
                        RunEndReason::Aborted,
                        turns,
                        "aborted".to_string(),
                        Some(response),
                    );
                }
                _ => {}
            }

            let (results, all_terminate) = self.execute_tool_calls(&response).await;
            let had_tools = !results.is_empty();
            if had_tools {
                let tool_message = Message::new(Role::ToolResult, results);
                self.messages.push(tool_message.clone());
                (self.on_message)(&tool_message);
            }
            let _ = self.events.send(AgentEvent::TurnEnd { turn: turns });

            match self.hooks.finish_turn(&response).await {
                FinishTurn::End => {
                    return self.finish(
                        RunEndReason::Hook,
                        turns,
                        "a hook ended the run".to_string(),
                        Some(response),
                    );
                }
                FinishTurn::Stop(reason) => {
                    return self.finish(RunEndReason::Hook, turns, reason, Some(response));
                }
                FinishTurn::Continue => {}
            }

            if all_terminate {
                return self.finish(
                    RunEndReason::Terminated,
                    turns,
                    "every tool asked to end the run".to_string(),
                    Some(response),
                );
            }

            pending = self.hooks.steering_messages().await;
            more_tools = had_tools;
        }
    }

    async fn run_turn(&mut self) -> intron_core::Result<Message> {
        let mut request = ProviderRequest::new(
            self.model.clone(),
            self.session_id.clone(),
            self.context_messages(),
        );
        request.tools = request_tool_schemas(&self.tools);
        request.temperature = Some(self.settings.temperature);
        request.max_tokens = Some(self.settings.max_tokens);
        request.effort = self.effort.clone();
        request.abort = Some(self.abort.clone());
        self.hooks.prepare_request(&mut request).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let provider = self.provider.clone();
        let stream = async move { provider.stream(request, tx).await };
        let mut stream = Box::pin(stream);
        let mut message_id: Option<String> = None;
        loop {
            tokio::select! {
                result = &mut stream => {
                    let message = result?;
                    if message_id.is_none() {
                        message_id = Some(intron_core::util::new_id());
                        let _ = self.events.send(AgentEvent::MessageStart {
                            message: Message::new(Role::Assistant, Vec::new()),
                        });
                    }
                    let id = message_id.as_deref().unwrap_or_default();
                    while let Ok(update) = rx.try_recv() {
                        self.forward_update(id, update);
                    }
                    let _ = self.events.send(AgentEvent::MessageEnd {
                        message: message.clone(),
                    });
                    return Ok(message);
                }
                Some(update) = rx.recv() => {
                    if message_id.is_none() {
                        message_id = Some(intron_core::util::new_id());
                        let _ = self.events.send(AgentEvent::MessageStart {
                            message: Message::new(Role::Assistant, Vec::new()),
                        });
                    }
                    let id = message_id.as_deref().unwrap_or_default();
                    self.forward_update(id, update);
                }
            }
        }
    }

    fn forward_update(&self, message_id: &str, event: ProviderEvent) {
        let update = match event {
            ProviderEvent::Delta { text } => MessageUpdate::Delta { text },
            ProviderEvent::ReasoningDelta { text } => MessageUpdate::ThinkingDelta { text },
            ProviderEvent::ToolCallStart { id, name, .. } => {
                MessageUpdate::ToolCallStart { id, name }
            }
            ProviderEvent::ToolCallDelta { id, chunk, .. } => {
                MessageUpdate::ToolCallDelta { id, chunk }
            }
            ProviderEvent::ToolCallEnd { id } => MessageUpdate::ToolCallEnd { id },
            ProviderEvent::Usage { usage } => MessageUpdate::Usage { usage },
            ProviderEvent::Stop { reason } => MessageUpdate::StopReason { value: reason },
            ProviderEvent::Error { message } => MessageUpdate::Unknown {
                value: Value::String(message),
            },
            ProviderEvent::Retry { attempt, after_ms } => MessageUpdate::Unknown {
                value: serde_json::json!({"retry": attempt, "afterMs": after_ms}),
            },
        };
        let _ = self.events.send(AgentEvent::MessageUpdate {
            message_id: message_id.to_string(),
            update,
        });
    }

    fn context_messages(&self) -> Vec<Message> {
        let mut messages = Vec::new();
        let mut prompt = self.prompt.clone();
        let tool_list = usable_tools(&self.tools)
            .iter()
            .map(|tool| format!("- {}: {}", tool.spec().name, tool.spec().description))
            .collect::<Vec<_>>()
            .join("\n");
        if !tool_list.is_empty() {
            prompt.set("tools", 10, tool_list);
        }
        let system = prompt.render();
        if !system.is_empty() {
            messages.push(Message::system(system));
        }
        messages.extend(self.messages.clone());
        messages
    }

    async fn execute_tool_calls(&mut self, message: &Message) -> (Vec<ContentBlock>, bool) {
        let calls: Vec<&ContentBlock> = message.tool_calls();
        if calls.is_empty() {
            return (Vec::new(), false);
        }
        let length = message.stop_reason == Some(StopReason::Length);
        let mut results = Vec::new();
        let mut all_terminate = true;
        let mut any = false;
        for block in calls {
            let ContentBlock::ToolCall {
                id,
                name,
                arguments,
                arguments_error,
            } = block
            else {
                continue;
            };
            any = true;
            if length {
                all_terminate = false;
                results.push(ContentBlock::tool_result(
                    id.clone(),
                    format!("{name}: the response hit the output limit; arguments may be incomplete, so the call was not run"),
                    true,
                ));
                continue;
            }
            if self.abort.load(Ordering::Relaxed) {
                all_terminate = false;
                results.push(ContentBlock::tool_result(id.clone(), "aborted", true));
                continue;
            }
            if let Some(error) = arguments_error {
                all_terminate = false;
                results.push(ContentBlock::tool_result(id.clone(), error, true));
                continue;
            }
            let _ = self.events.send(AgentEvent::ToolExecutionStart {
                tool_call_id: id.clone(),
                name: name.clone(),
                arguments: arguments.clone(),
            });
            let started = Instant::now();
            let mut result =
                if let Some((block, reason)) = self.hooks.before_tool_call(name, arguments).await {
                    if block {
                        ToolResult::error(reason)
                    } else {
                        ToolResult::text(reason)
                    }
                } else if let Some(tool) = self.tools.get(name) {
                    let timeout = Duration::from_millis(self.settings.tool_timeout_ms.max(1));
                    match tokio::time::timeout(
                        timeout,
                        tool.execute(&self.tool_context, id, arguments.clone()),
                    )
                    .await
                    {
                        Ok(result) => result,
                        Err(_) => ToolResult::error(format!(
                            "{name} timed out after {} ms",
                            self.settings.tool_timeout_ms
                        )),
                    }
                } else {
                    ToolResult::error(format!(
                        "no such tool: {name}. Available: {}",
                        self.tools.names().join(", ")
                    ))
                };
            self.hooks
                .after_tool_call(name, arguments, &mut result)
                .await;
            let _ = self.events.send(AgentEvent::ToolExecutionEnd {
                tool_call_id: id.clone(),
                name: name.clone(),
                result: result.clone(),
                duration_ms: started.elapsed().as_millis() as u64,
            });
            if !result.terminate {
                all_terminate = false;
            }
            results.push(ContentBlock::tool_result(
                id.clone(),
                result.content,
                result.is_error,
            ));
        }
        if !any {
            all_terminate = false;
        }
        (results, all_terminate)
    }

    fn finish(
        &mut self,
        reason: RunEndReason,
        turns: u32,
        message: String,
        final_message: Option<Message>,
    ) -> RunOutcome {
        (self.on_run_end)(reason.clone(), turns);
        let _ = self.events.send(AgentEvent::RunEnd {
            reason: reason.as_str().to_string(),
            turns,
            message: message.clone(),
        });
        let _ = self.events.send(AgentEvent::AgentEnd);
        RunOutcome {
            reason,
            turns,
            message,
            final_message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use intron_core::tool::ToolSpec;
    use serde_json::json;

    struct Stub {
        spec: ToolSpec,
    }

    #[async_trait::async_trait]
    impl ToolExecutor for Stub {
        fn spec(&self) -> &ToolSpec {
            &self.spec
        }

        async fn execute(&self, _ctx: &ToolContext, _call_id: &str, _args: Value) -> ToolResult {
            ToolResult::text("stub")
        }
    }

    #[test]
    fn the_request_contains_only_valid_tools_and_the_invalid_one_is_reported() {
        let tools = ToolRegistry::new();
        tools.register(Arc::new(Stub {
            spec: ToolSpec::new(
                "ok",
                "a valid tool",
                json!({"type": "object", "properties": {}, "required": []}),
            ),
        }));
        // `required` names a property that does not exist. Normalization keeps
        // the array, so this remains invalid and must be filtered on the wire.
        tools.register(Arc::new(Stub {
            spec: ToolSpec::new(
                "bad",
                "an invalid tool",
                json!({"type": "object", "properties": {}, "required": ["missing"]}),
            ),
        }));

        let schemas = request_tool_schemas(&tools);
        assert_eq!(schemas.len(), 1);
        assert_eq!(schemas[0]["function"]["name"], json!("ok"));

        let invalid = tools.invalid_tools();
        assert_eq!(invalid.len(), 1);
        assert_eq!(invalid[0].0, "bad");
        assert_eq!(invalid[0].1.path(), "required");
        assert!(invalid[0].1.reason.contains("missing"));

        // The prompt list uses the same filter, so the model is not told about
        // a tool it cannot call.
        let usable = usable_tools(&tools);
        assert_eq!(usable.len(), 1);
        assert_eq!(usable[0].spec().name, "ok");
    }
}
