use async_trait::async_trait;
use serde_json::Value;

use crate::message::Message;
use crate::provider::ProviderRequest;
use crate::tool::ToolResult;

/// What `finish-turn` decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishTurn {
    Continue,
    /// End the run normally.
    End,
    /// End the run with this reason.
    Stop(String),
}

/// The seven extension points intron exposes. Every method has a neutral
/// default, so a test can use `()` as the hook set.
#[async_trait]
pub trait AgentHooks: Send + Sync {
    async fn prepare_request(&self, _request: &mut ProviderRequest) {}

    async fn finish_turn(&self, _message: &Message) -> FinishTurn {
        FinishTurn::Continue
    }

    async fn before_tool_call(&self, _name: &str, _arguments: &Value) -> Option<(bool, String)> {
        None
    }

    async fn after_tool_call(&self, _name: &str, _arguments: &Value, _result: &mut ToolResult) {}

    async fn steering_messages(&self) -> Vec<Message> {
        Vec::new()
    }

    async fn follow_up_messages(&self) -> Vec<Message> {
        Vec::new()
    }
}

/// The default hook set.
pub struct NoHooks;

#[async_trait]
impl AgentHooks for NoHooks {}
