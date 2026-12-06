use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use crate::error::Result;
use crate::message::{Message, Usage};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderRequest {
    pub model: String,
    #[serde(rename = "sessionId")]
    pub session_id: String,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub tools: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(rename = "maxTokens", default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Reasoning effort for providers that advertise per-model levels. The
    /// provider decides the wire field; a model with no advertised levels omits
    /// this entirely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Not part of the wire request. The agent sets this so a provider can stop
    /// at a frame boundary and keep partial text.
    #[serde(skip)]
    pub abort: Option<Arc<AtomicBool>>,
}

impl ProviderRequest {
    pub fn new(
        model: impl Into<String>,
        session_id: impl Into<String>,
        messages: Vec<Message>,
    ) -> Self {
        Self {
            model: model.into(),
            session_id: session_id.into(),
            messages,
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
            effort: None,
            abort: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ProviderEvent {
    Delta {
        text: String,
    },
    ReasoningDelta {
        text: String,
    },
    ToolCallStart {
        id: String,
        name: String,
        index: u32,
    },
    ToolCallDelta {
        id: String,
        chunk: String,
        index: u32,
    },
    ToolCallEnd {
        id: String,
    },
    Usage {
        usage: Usage,
    },
    Stop {
        reason: String,
    },
    Error {
        message: String,
    },
    Retry {
        attempt: u32,
        after_ms: u64,
    },
}

#[async_trait]
pub trait Provider: Send + Sync {
    fn name(&self) -> &str;
    async fn list_models(&self) -> Result<Vec<String>>;
    /// Every model choice for the TUI, including advertised reasoning-effort
    /// levels and defaults. The default keeps simple providers working and is
    /// also what the CLI's `list_models` path uses.
    async fn model_choices(&self) -> Result<Vec<crate::selection::ModelChoice>> {
        Ok(self
            .list_models()
            .await?
            .into_iter()
            .map(|id| crate::selection::ModelChoice::new(id, false))
            .collect())
    }
    /// The model's context window in tokens, when the provider advertises it.
    /// Used only for the status row; `None` means show the token total alone.
    async fn context_window(&self, _model: &str) -> Option<u64> {
        None
    }
    /// Stream one assistant message. Events go to `tx`; the final message is
    /// also returned so the caller does not have to reconstruct it.
    async fn stream(
        &self,
        request: ProviderRequest,
        tx: UnboundedSender<ProviderEvent>,
    ) -> Result<Message>;
}

/// A provider declared by `register-provider!` in Scheme. The provider crate
/// turns this into an OpenAI-compatible client.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderSpec {
    pub name: String,
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    #[serde(rename = "keyEnv", default)]
    pub key_env: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
}
