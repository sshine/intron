use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::StreamExt;
use intron_core::auth::AuthStore;
use intron_core::config;
use intron_core::error::{Error, Result};
use intron_core::message::{ContentBlock, Message, Role, StopReason, Usage};
use intron_core::provider::{Provider, ProviderEvent, ProviderRequest};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

pub const DEFAULT_BASE_URL: &str = "https://opencode.ai/zen/go/v1";
pub const PROVIDER_ID: &str = "opencode-go";

pub struct OpenCodeProvider {
    client: reqwest::Client,
    base_url: String,
    api_key: Option<String>,
}

impl OpenCodeProvider {
    pub fn new(api_key: Option<String>) -> Self {
        let base_url = std::env::var("INTRON_OPENCODE_BASE_URL")
            .unwrap_or_else(|_| DEFAULT_BASE_URL.to_string());
        Self {
            client: reqwest::Client::builder()
                .user_agent(config::user_agent())
                .build()
                .expect("reqwest client"),
            base_url,
            api_key,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Validate a key with an authenticated `GET /models`. A non-200 response
    /// is an error that keeps the status and body, so `auth login` can say why
    /// the key was rejected.
    pub async fn validate_key(&self) -> Result<()> {
        let _ = self.key()?;
        self.models_value().await.map(|_| ())
    }

    fn key(&self) -> Result<&str> {
        self.api_key
            .as_deref()
            .ok_or_else(|| Error::message(AuthStore::new().missing_key_message(PROVIDER_ID)))
    }

    async fn models_value(&self) -> Result<Value> {
        let url = format!("{}/models", self.base_url.trim_end_matches('/'));
        let mut request = self
            .client
            .get(url)
            .header("User-Agent", config::user_agent())
            .header("Accept", "application/json");
        if let Some(key) = self.api_key.as_deref().filter(|key| !key.is_empty()) {
            request = request.header("Authorization", format!("Bearer {key}"));
        }
        let response = request.send().await.map_err(http_error)?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(Error::message(format!(
                "HTTP {status} from {} /models: {body}",
                self.base_url.trim_end_matches('/')
            )));
        }
        response.json().await.map_err(http_error)
    }
}

#[async_trait]
impl Provider for OpenCodeProvider {
    fn name(&self) -> &str {
        PROVIDER_ID
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        let value = self.models_value().await?;
        let mut models = Vec::new();
        if let Some(data) = value.get("data").and_then(|value| value.as_array()) {
            for entry in data {
                if let Some(id) = entry.get("id").and_then(|value| value.as_str()) {
                    models.push(format!("{PROVIDER_ID}/{id}"));
                }
            }
        }
        Ok(models)
    }

    async fn context_window(&self, model: &str) -> Option<u64> {
        let value = self.models_value().await.ok()?;
        context_limit(&value, model)
    }

    async fn stream(
        &self,
        request: ProviderRequest,
        tx: UnboundedSender<ProviderEvent>,
    ) -> Result<Message> {
        let key = self.key()?;
        let model = request
            .model
            .strip_prefix(&format!("{PROVIDER_ID}/"))
            .unwrap_or(&request.model);
        let mut body = json!({
            "model": model,
            "stream": true,
            "messages": openai_messages(&request.messages),
            "parallel_tool_calls": true,
        });
        if !request.tools.is_empty() {
            body["tools"] = Value::Array(request.tools.clone());
        } else {
            body.as_object_mut()
                .map(|object| object.remove("parallel_tool_calls"));
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }
        if let Some(max_tokens) = request.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }

        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let response = self
            .client
            .post(url)
            .header("Authorization", format!("Bearer {key}"))
            .header("User-Agent", config::user_agent())
            .header("x-opencode-session", &request.session_id)
            .json(&body)
            .send()
            .await
            .map_err(http_error)?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            let message = format!("HTTP {status} from the provider: {body}");
            let _ = tx.send(ProviderEvent::Error {
                message: message.clone(),
            });
            return Ok(error_message(message, model));
        }

        let mut state = StreamState::new(model);
        let mut sse = SseBuffer::default();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            if request
                .abort
                .as_ref()
                .is_some_and(|abort| abort.load(std::sync::atomic::Ordering::Relaxed))
            {
                state.stop_reason = StopReason::Aborted;
                break;
            }
            let chunk = chunk.map_err(http_error)?;
            for frame in sse.push(&chunk) {
                if frame == "[DONE]" {
                    continue;
                }
                match serde_json::from_str::<Value>(&frame) {
                    Ok(value) => state.decode(&value, &tx),
                    Err(error) => tracing::warn!(%error, "could not decode a chat chunk"),
                }
            }
        }
        Ok(state.finish())
    }
}

/// Read `limit.context` for a model from a `/models` response. The model may
/// be bare or prefixed with the provider id.
fn context_limit(value: &Value, model: &str) -> Option<u64> {
    let bare = model
        .strip_prefix(&format!("{PROVIDER_ID}/"))
        .unwrap_or(model);
    value
        .get("data")?
        .as_array()?
        .iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(bare))?
        .get("limit")?
        .get("context")?
        .as_u64()
}

fn http_error(error: reqwest::Error) -> Error {
    Error::message(format!("request failed: {error}"))
}

fn error_message(message: String, model: &str) -> Message {
    let mut message = Message::new(Role::Assistant, vec![ContentBlock::text(message)]);
    message.stop_reason = Some(StopReason::Error);
    message.model = Some(model.to_string());
    message
}

/// Convert intron messages to OpenAI chat messages. Tool results expand to one
/// `role: tool` message per result block.
pub fn openai_messages(messages: &[Message]) -> Value {
    let mut out = Vec::new();
    for message in messages {
        match message.role {
            Role::ToolResult => {
                for block in &message.content {
                    if let ContentBlock::ToolResult {
                        tool_call_id,
                        content,
                        ..
                    } = block
                    {
                        out.push(json!({
                            "role": "tool",
                            "tool_call_id": tool_call_id,
                            "content": blocks_text(content),
                        }));
                    }
                }
            }
            Role::Assistant => {
                let calls: Vec<Value> = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                            ..
                        } => Some(json!({
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": name,
                                "arguments": serde_json::to_string(arguments).unwrap_or_else(|_| "{}".into()),
                            }
                        })),
                        _ => None,
                    })
                    .collect();
                let text = {
                    let mut text = String::new();
                    for block in &message.content {
                        if let ContentBlock::Text { text: part } = block {
                            text.push_str(part);
                        }
                    }
                    text
                };
                let mut entry = json!({
                    "role": "assistant",
                    "content": if text.is_empty() { Value::Null } else { Value::String(text) },
                });
                if !calls.is_empty() {
                    entry["tool_calls"] = Value::Array(calls);
                }
                out.push(entry);
            }
            Role::System | Role::User => {
                out.push(json!({
                    "role": if message.role == Role::System { "system" } else { "user" },
                    "content": blocks_text(&message.content),
                }));
            }
        }
    }
    Value::Array(out)
}

fn blocks_text(blocks: &[ContentBlock]) -> String {
    let mut text = String::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text: part } => text.push_str(part),
            ContentBlock::ToolResult { content, .. } => text.push_str(&blocks_text(content)),
            _ => {}
        }
    }
    text
}

#[derive(Default)]
struct ToolAccum {
    id: String,
    name: String,
    arguments: String,
}

struct StreamState {
    model: String,
    text: String,
    thinking: String,
    tools: BTreeMap<u32, ToolAccum>,
    usage: Usage,
    stop_reason: StopReason,
}

impl StreamState {
    fn new(model: &str) -> Self {
        Self {
            model: model.to_string(),
            text: String::new(),
            thinking: String::new(),
            tools: BTreeMap::new(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
        }
    }

    fn decode(&mut self, chunk: &Value, tx: &UnboundedSender<ProviderEvent>) {
        if let Some(usage) = chunk.get("usage").filter(|value| !value.is_null()) {
            self.usage = decode_usage(usage);
            let _ = tx.send(ProviderEvent::Usage {
                usage: self.usage.clone(),
            });
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(|value| value.as_array())
            .and_then(|choices| choices.first())
        else {
            return;
        };
        if let Some(delta) = choice.get("delta") {
            if let Some(text) = delta.get("content").and_then(|value| value.as_str())
                && !text.is_empty()
            {
                self.text.push_str(text);
                let _ = tx.send(ProviderEvent::Delta {
                    text: text.to_string(),
                });
            }
            let reasoning = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(|value| value.as_str());
            if let Some(reasoning) = reasoning
                && !reasoning.is_empty()
            {
                self.thinking.push_str(reasoning);
                let _ = tx.send(ProviderEvent::ReasoningDelta {
                    text: reasoning.to_string(),
                });
            }
            if let Some(calls) = delta.get("tool_calls").and_then(|value| value.as_array()) {
                for call in calls {
                    let index = call
                        .get("index")
                        .and_then(|value| value.as_u64())
                        .unwrap_or(0) as u32;
                    let id = call.get("id").and_then(|value| value.as_str());
                    let function = call.get("function");
                    let name = function
                        .and_then(|value| value.get("name"))
                        .and_then(|value| value.as_str());
                    let arguments = function
                        .and_then(|value| value.get("arguments"))
                        .and_then(|value| value.as_str());
                    let entry = self.tools.entry(index).or_default();
                    if let Some(id) = id
                        && !id.is_empty()
                    {
                        entry.id = id.to_string();
                        let _ = tx.send(ProviderEvent::ToolCallStart {
                            id: id.to_string(),
                            name: name.unwrap_or_default().to_string(),
                            index,
                        });
                    }
                    if let Some(name) = name
                        && !name.is_empty()
                    {
                        entry.name = name.to_string();
                    }
                    if let Some(arguments) = arguments
                        && !arguments.is_empty()
                    {
                        entry.arguments.push_str(arguments);
                        let _ = tx.send(ProviderEvent::ToolCallDelta {
                            id: entry.id.clone(),
                            chunk: arguments.to_string(),
                            index,
                        });
                    }
                }
            }
        }
        if let Some(reason) = choice.get("finish_reason").and_then(|value| value.as_str()) {
            self.stop_reason = match reason {
                "length" => StopReason::Length,
                "tool_calls" => StopReason::ToolCalls,
                "content_filter" => StopReason::Error,
                _ => StopReason::Stop,
            };
            let _ = tx.send(ProviderEvent::Stop {
                reason: reason.to_string(),
            });
        }
    }

    fn finish(self) -> Message {
        let mut content = Vec::new();
        if !self.thinking.is_empty() {
            content.push(ContentBlock::Thinking {
                thinking: self.thinking,
            });
        }
        if !self.text.is_empty() {
            content.push(ContentBlock::text(self.text));
        }
        for tool in self.tools.into_values() {
            let (arguments, arguments_error) = match serde_json::from_str(&tool.arguments) {
                Ok(arguments) => (arguments, None),
                Err(error) => (
                    Value::String(tool.arguments.clone()),
                    Some(format!("invalid tool arguments: {error}")),
                ),
            };
            content.push(ContentBlock::ToolCall {
                id: tool.id,
                name: tool.name,
                arguments,
                arguments_error,
            });
        }
        let mut message = Message::new(Role::Assistant, content);
        message.stop_reason = Some(self.stop_reason);
        message.usage = Some(self.usage.clone());
        message.cost = self.usage.cost;
        message.model = Some(self.model);
        message
    }
}

fn decode_usage(value: &Value) -> Usage {
    let get = |path: &[&str]| -> u64 {
        let mut current = value;
        for key in path {
            current = current.get(*key).unwrap_or(&Value::Null);
        }
        current.as_u64().unwrap_or(0)
    };
    let cost = value
        .get("cost")
        .and_then(|value| value.as_f64())
        .or_else(|| {
            value
                .pointer("/opencode/list_cost")
                .and_then(|value| value.as_f64())
        });
    Usage {
        input: get(&["prompt_tokens"]),
        output: get(&["completion_tokens"]),
        cached: get(&["prompt_tokens_details", "cached_tokens"]),
        cost,
        reasoning: get(&["completion_tokens_details", "reasoning_tokens"]),
    }
}

#[derive(Default)]
struct SseBuffer {
    buffer: String,
}

impl SseBuffer {
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buffer.push_str(&String::from_utf8_lossy(chunk));
        let mut frames = Vec::new();
        while let Some(end) = self.buffer.find("\n\n") {
            let frame = self.buffer[..end].replace('\r', "");
            self.buffer.drain(..end + 2);
            let mut data = Vec::new();
            for line in frame.lines() {
                if let Some(payload) = line.strip_prefix("data:") {
                    data.push(payload.trim_start());
                }
            }
            if !data.is_empty() {
                frames.push(data.join("\n"));
            }
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn models_server(
        status: &'static str,
        body: &'static str,
        expected_authorization: &'static str,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a local models server");
        let address = listener.local_addr().expect("server address");
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept one request");
            let mut buffer = [0u8; 2048];
            let read = socket.read(&mut buffer).await.expect("read request");
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            assert!(
                request.starts_with("GET /models "),
                "unexpected request: {request}"
            );
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains(&expected_authorization.to_ascii_lowercase()),
                "missing authorization: {request}"
            );
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write response");
        });
        (format!("http://{address}"), handle)
    }

    #[tokio::test]
    async fn validate_key_uses_an_authenticated_models_request() {
        let (base_url, server) = models_server(
            "200 OK",
            r#"{"data":[{"id":"glm-5.3"}]}"#,
            "Authorization: Bearer sk-good",
        )
        .await;
        // This integration-style test is the only one that touches the base URL.
        unsafe {
            std::env::set_var("INTRON_OPENCODE_BASE_URL", &base_url);
        }
        let provider = OpenCodeProvider::new(Some("sk-good".to_string()));
        provider
            .validate_key()
            .await
            .expect("200 validates the key");
        server.await.expect("server finished");

        let (base_url, server) = models_server(
            "401 Unauthorized",
            r#"{"error":"bad key"}"#,
            "Authorization: Bearer sk-bad",
        )
        .await;
        unsafe {
            std::env::set_var("INTRON_OPENCODE_BASE_URL", &base_url);
        }
        let provider = OpenCodeProvider::new(Some("sk-bad".to_string()));
        let error = provider
            .validate_key()
            .await
            .expect_err("401 rejects the key");
        assert!(error.to_string().contains("401"), "{error}");
        assert!(error.to_string().contains("bad key"), "{error}");
        server.await.expect("server finished");
    }

    #[test]
    fn sse_frames_split_across_chunks() {
        let mut buffer = SseBuffer::default();
        assert!(buffer.push(b"data: {\"a\":").is_empty());
        let frames = buffer.push(b"1}\n\ndata: [DONE]\n\n");
        assert_eq!(frames, vec!["{\"a\":1}", "[DONE]"]);
    }

    #[test]
    fn context_limit_matches_bare_and_prefixed_models() {
        let value = json!({
            "data": [
                {"id": "other", "limit": {"context": 1000}},
                {"id": "deepseek-v4.1-flash", "limit": {"context": 1_000_000}}
            ]
        });
        assert_eq!(
            context_limit(&value, "deepseek-v4.1-flash"),
            Some(1_000_000)
        );
        assert_eq!(
            context_limit(&value, "opencode-go/deepseek-v4.1-flash"),
            Some(1_000_000)
        );
        assert_eq!(context_limit(&value, "missing"), None);
        assert_eq!(context_limit(&json!({"data": []}), "x"), None);
    }

    #[test]
    fn usage_maps_reasoning_and_cost() {
        let usage = decode_usage(&json!({
            "prompt_tokens": 10,
            "completion_tokens": 20,
            "prompt_tokens_details": {"cached_tokens": 3},
            "completion_tokens_details": {"reasoning_tokens": 4},
            "cost": 0.5
        }));
        assert_eq!(usage.input, 10);
        assert_eq!(usage.output, 20);
        assert_eq!(usage.cached, 3);
        assert_eq!(usage.reasoning, 4);
        assert_eq!(usage.cost, Some(0.5));
    }
}
