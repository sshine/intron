use std::sync::Mutex;

use async_trait::async_trait;
use intron_core::error::{Error, Result};
use intron_core::message::{ContentBlock, Message, Role, StopReason, Usage};
use intron_core::provider::{Provider, ProviderEvent, ProviderRequest};
use intron_core::selection::ModelChoice;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

/// One scripted turn. The mock emits each field in order.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MockTurn {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub reasoning: String,
    #[serde(default)]
    pub tool_calls: Vec<MockToolCall>,
    #[serde(default)]
    pub stop: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    /// Usage reported for this turn, so the status row can be exercised offline.
    #[serde(default)]
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MockToolCall {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Debug, Clone, Deserialize)]
struct MockScript {
    turns: Vec<MockTurn>,
}

/// A deterministic provider for tests and `--provider mock`.
pub struct MockProvider {
    turns: Mutex<Vec<MockTurn>>,
    requests: Mutex<Vec<ProviderRequest>>,
    fail_after: Option<usize>,
    name: String,
}

impl MockProvider {
    pub fn new(turns: Vec<MockTurn>) -> Self {
        Self {
            turns: Mutex::new(turns),
            requests: Mutex::new(Vec::new()),
            fail_after: None,
            name: "mock".to_string(),
        }
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let script: MockScript = serde_json::from_str(text)?;
        Ok(Self::new(script.turns))
    }

    pub fn say(text: impl Into<String>) -> MockTurn {
        MockTurn {
            text: text.into(),
            ..MockTurn::default()
        }
    }

    pub fn call_tool(name: impl Into<String>, arguments: Value) -> MockTurn {
        MockTurn {
            tool_calls: vec![MockToolCall {
                id: format!("call-{}", uuid::Uuid::new_v4().simple()),
                name: name.into(),
                arguments,
            }],
            stop: Some("tool_calls".to_string()),
            ..MockTurn::default()
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn with_fail_after(mut self, turns: usize) -> Self {
        self.fail_after = Some(turns);
        self
    }

    pub fn requests(&self) -> Vec<ProviderRequest> {
        self.requests
            .lock()
            .map(|requests| requests.clone())
            .unwrap_or_default()
    }

    pub fn turns_used(&self) -> usize {
        self.requests
            .lock()
            .map(|requests| requests.len())
            .unwrap_or(0)
    }
}

#[async_trait]
impl Provider for MockProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        Ok(vec![format!("{}/scripted", self.name)])
    }

    async fn model_choices(&self) -> Result<Vec<ModelChoice>> {
        // A deterministic effort set keeps `/effort` and the model argument
        // popup exerciseable offline.
        Ok(vec![ModelChoice {
            id: format!("{}/scripted", self.name),
            current: false,
            efforts: ["low", "medium", "high"].map(str::to_string).to_vec(),
            default_effort: Some("medium".to_string()),
            effort: None,
        }])
    }

    async fn context_window(&self, _model: &str) -> Option<u64> {
        // A stable window for the status row in tests and screenshots.
        Some(1_000_000)
    }

    async fn stream(
        &self,
        request: ProviderRequest,
        tx: UnboundedSender<ProviderEvent>,
    ) -> Result<Message> {
        let used = {
            let mut requests = self
                .requests
                .lock()
                .map_err(|_| Error::message("mock requests poisoned"))?;
            requests.push(request.clone());
            requests.len()
        };
        if let Some(limit) = self.fail_after
            && used > limit
        {
            let message = format!("mock provider failed after {limit} turn(s)");
            let _ = tx.send(ProviderEvent::Error {
                message: message.clone(),
            });
            return Ok(error_message(message));
        }
        let turn = {
            let mut turns = self
                .turns
                .lock()
                .map_err(|_| Error::message("mock turns poisoned"))?;
            if turns.is_empty() {
                None
            } else {
                Some(turns.remove(0))
            }
        };
        let Some(turn) = turn else {
            let message = "mock provider ran out of scripted turns".to_string();
            let _ = tx.send(ProviderEvent::Error {
                message: message.clone(),
            });
            return Ok(error_message(message));
        };

        let usage = turn.usage.clone();
        if let Some(error) = turn.error {
            let _ = tx.send(ProviderEvent::Error {
                message: error.clone(),
            });
            return Ok(error_message(error));
        }
        if !turn.reasoning.is_empty() {
            let _ = tx.send(ProviderEvent::ReasoningDelta {
                text: turn.reasoning.clone(),
            });
        }
        for word in turn.text.split_inclusive(' ') {
            let _ = tx.send(ProviderEvent::Delta {
                text: word.to_string(),
            });
        }
        let mut content = Vec::new();
        if !turn.reasoning.is_empty() {
            content.push(ContentBlock::Thinking {
                thinking: turn.reasoning,
            });
        }
        if !turn.text.is_empty() {
            content.push(ContentBlock::text(turn.text));
        }
        for call in turn.tool_calls {
            let id = if call.id.is_empty() {
                format!("call-{}", uuid::Uuid::new_v4().simple())
            } else {
                call.id
            };
            let _ = tx.send(ProviderEvent::ToolCallStart {
                id: id.clone(),
                name: call.name.clone(),
                index: content.len() as u32,
            });
            let arguments = serde_json::to_string(&call.arguments).unwrap_or_else(|_| "{}".into());
            let _ = tx.send(ProviderEvent::ToolCallDelta {
                id: id.clone(),
                chunk: arguments,
                index: content.len() as u32,
            });
            let _ = tx.send(ProviderEvent::ToolCallEnd { id: id.clone() });
            content.push(ContentBlock::ToolCall {
                id,
                name: call.name,
                arguments: call.arguments,
                arguments_error: None,
            });
        }
        let stop = turn.stop.as_deref().unwrap_or(
            if content
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolCall { .. }))
            {
                "tool_calls"
            } else {
                "stop"
            },
        );
        let stop_reason = match stop {
            "length" => StopReason::Length,
            "tool_calls" => StopReason::ToolCalls,
            "aborted" => StopReason::Aborted,
            "error" => StopReason::Error,
            _ => StopReason::Stop,
        };
        if let Some(usage) = usage.clone() {
            let _ = tx.send(ProviderEvent::Usage { usage });
        }
        let _ = tx.send(ProviderEvent::Stop {
            reason: stop.to_string(),
        });
        let mut message = Message::new(Role::Assistant, content);
        message.stop_reason = Some(stop_reason);
        message.usage = usage;
        message.model = Some(request.model.clone());
        Ok(message)
    }
}

fn error_message(message: String) -> Message {
    let mut message = Message::new(Role::Assistant, vec![ContentBlock::text(message)]);
    message.stop_reason = Some(StopReason::Error);
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scripted_turn_returns_message() {
        let provider = MockProvider::new(vec![MockProvider::say("hello")]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let message = provider
            .stream(
                ProviderRequest::new("mock/scripted", "s1", vec![Message::user("hi")]),
                tx,
            )
            .await
            .expect("mock stream");
        assert_eq!(message.text(), "hello");
        assert_eq!(message.stop_reason, Some(StopReason::Stop));
        assert!(rx.try_recv().is_ok());
    }
}
