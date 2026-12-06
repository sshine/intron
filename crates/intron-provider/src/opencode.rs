use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::StreamExt;
use intron_core::auth::AuthStore;
use intron_core::config;
use intron_core::error::{Error, Result};
use intron_core::message::{ContentBlock, Message, Role, StopReason, Usage};
use intron_core::provider::{Provider, ProviderEvent, ProviderRequest};
use intron_core::selection::ModelChoice;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use crate::http_log::{self, HttpErrorLog, HttpErrorRecord, HttpRequestInfo};

pub const DEFAULT_BASE_URL: &str = "https://opencode.ai/zen/go/v1";
pub const PROVIDER_ID: &str = "opencode-go";

/// Reserved for the retry loop. An HTTP failure is attempt 0 until retries
/// exist.
const HTTP_ATTEMPT: u32 = 0;

pub struct OpenCodeProvider {
    client: reqwest::Client,
    base_url: String,
    api_key: Option<String>,
    http_log: HttpErrorLog,
    /// The last successful `/models` response, so listing models, reading
    /// context windows and filling effort metadata share one request.
    models_cache: tokio::sync::Mutex<Option<(Instant, Value)>>,
}

/// How long a `/models` response is reused. Model metadata changes rarely; a
/// user can switch provider or restart to force a fresh response.
const MODELS_TTL: Duration = Duration::from_secs(300);

impl OpenCodeProvider {
    pub fn new(api_key: Option<String>) -> Self {
        let base_url = std::env::var("INTRON_OPENCODE_BASE_URL")
            .unwrap_or_else(|_| DEFAULT_BASE_URL.to_string());
        Self::with_base_url(api_key, base_url)
    }

    /// Build against an explicit base URL. Tests use this instead of mutating
    /// the process environment, which races with parallel tests.
    pub fn with_base_url(api_key: Option<String>, base_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::builder()
                .user_agent(config::user_agent())
                .build()
                .expect("reqwest client"),
            base_url: base_url.into(),
            api_key,
            http_log: HttpErrorLog::default(),
            models_cache: tokio::sync::Mutex::new(None),
        }
    }

    /// Replace the HTTP error log sink. Tests point it at a temporary path.
    pub fn with_http_log(mut self, http_log: HttpErrorLog) -> Self {
        self.http_log = http_log;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn request_info(&self, path: &str, method: &str, model: Option<&str>) -> HttpRequestInfo {
        HttpRequestInfo {
            provider: PROVIDER_ID.to_string(),
            base_url: self.base_url.trim_end_matches('/').to_string(),
            path: path.to_string(),
            method: method.to_string(),
            model: model.map(str::to_string),
            attempt: HTTP_ATTEMPT,
        }
    }

    fn log_response(
        &self,
        info: &HttpRequestInfo,
        status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
        body: &str,
        elapsed: Duration,
    ) -> Option<PathBuf> {
        let record = HttpErrorRecord::response(
            info,
            status,
            headers,
            body,
            Some(elapsed),
            self.api_key.as_deref(),
        );
        self.http_log.record(&record)
    }

    fn transport_error(&self, info: &HttpRequestInfo, error: &str, elapsed: Duration) -> Error {
        let record =
            HttpErrorRecord::transport(info, error, Some(elapsed), self.api_key.as_deref());
        let logged = self.http_log.record(&record);
        Error::message(format!("{error}{}", log_suffix(logged)))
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
        {
            let cache = self.models_cache.lock().await;
            if let Some((at, value)) = cache.as_ref()
                && at.elapsed() < MODELS_TTL
            {
                return Ok(value.clone());
            }
        }
        let value = self.fetch_models().await?;
        *self.models_cache.lock().await = Some((Instant::now(), value.clone()));
        Ok(value)
    }

    async fn fetch_models(&self) -> Result<Value> {
        let path = "/models";
        let url = format!("{}{path}", self.base_url.trim_end_matches('/'));
        let mut request = self
            .client
            .get(url)
            .header("User-Agent", config::user_agent())
            .header("Accept", "application/json");
        if let Some(key) = self.api_key.as_deref().filter(|key| !key.is_empty()) {
            request = request.header("Authorization", format!("Bearer {key}"));
        }
        let info = self.request_info(path, "GET", None);
        let started = Instant::now();
        let response = request.send().await.map_err(|error| {
            self.transport_error(
                &info,
                &format!("request failed: {error}"),
                started.elapsed(),
            )
        })?;
        if !response.status().is_success() {
            let status = response.status();
            let headers = response.headers().clone();
            let body = response.text().await.unwrap_or_default();
            let logged = self.log_response(&info, status, &headers, &body, started.elapsed());
            return Err(Error::message(format!(
                "HTTP {status} from {} {path}: {body}{}",
                self.base_url.trim_end_matches('/'),
                log_suffix(logged)
            )));
        }
        response.json().await.map_err(|error| {
            self.transport_error(
                &info,
                &format!("could not decode the response: {error}"),
                started.elapsed(),
            )
        })
    }
}

#[async_trait]
impl Provider for OpenCodeProvider {
    fn name(&self) -> &str {
        PROVIDER_ID
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        let value = self.models_value().await?;
        Ok(model_choices_from_value(&value)
            .into_iter()
            .map(|choice| choice.id)
            .collect())
    }

    async fn model_choices(&self) -> Result<Vec<ModelChoice>> {
        let value = self.models_value().await?;
        Ok(model_choices_from_value(&value))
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
        let body = chat_body(&request, model);

        let path = "/chat/completions";
        let url = format!("{}{path}", self.base_url.trim_end_matches('/'));
        let info = self.request_info(path, "POST", Some(model));
        let started = Instant::now();
        let response = self
            .client
            .post(url)
            .header("Authorization", format!("Bearer {key}"))
            .header("User-Agent", config::user_agent())
            .header("x-opencode-session", &request.session_id)
            .json(&body)
            .send()
            .await
            .map_err(|error| {
                self.transport_error(
                    &info,
                    &format!("request failed: {error}"),
                    started.elapsed(),
                )
            })?;

        if !response.status().is_success() {
            let status = response.status();
            let headers = response.headers().clone();
            let body = response.text().await.unwrap_or_default();
            let logged = self.log_response(&info, status, &headers, &body, started.elapsed());
            let message = format!(
                "HTTP {status} from the provider: {body}{}",
                log_suffix(logged)
            );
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
            let chunk = chunk.map_err(|error| {
                self.transport_error(&info, &format!("stream failed: {error}"), started.elapsed())
            })?;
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

/// The OpenAI-compatible chat body. Kept pure so a test can assert the wire
/// fields without a server; `reasoning_effort` is present only when the caller
/// resolved an advertised level for this model.
pub fn chat_body(request: &ProviderRequest, model: &str) -> Value {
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
    if let Some(effort) = request
        .effort
        .as_deref()
        .filter(|effort| !effort.is_empty())
    {
        body["reasoning_effort"] = json!(effort);
    }
    body
}

/// Parse the model list, including reasoning-effort metadata.
///
/// The provider advertises `capabilities.reasoning.effort` as an array of
/// level names and sometimes `capabilities.reasoning.default` as
/// `{"type": "effort", "value": "high"}`. A model with
/// `reasoning.supported: false` or without an effort array offers no effort
/// selection, so no level is ever sent for it.
pub fn model_choices_from_value(value: &Value) -> Vec<ModelChoice> {
    let Some(data) = value.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    data.iter()
        .filter_map(|entry| {
            let id = entry.get("id").and_then(Value::as_str)?;
            let reasoning = entry
                .get("capabilities")
                .and_then(|value| value.get("reasoning"));
            let supported = reasoning
                .and_then(|value| value.get("supported"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let efforts = if supported {
                reasoning
                    .and_then(|value| value.get("effort"))
                    .and_then(Value::as_array)
                    .map(|levels| {
                        levels
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let default_effort = reasoning
                .and_then(|value| value.get("default"))
                .filter(|value| value.get("type").and_then(Value::as_str) == Some("effort"))
                .and_then(|value| value.get("value"))
                .and_then(Value::as_str)
                .map(str::to_string);
            Some(ModelChoice {
                id: format!("{PROVIDER_ID}/{id}"),
                current: false,
                efforts,
                default_effort,
                effort: None,
            })
        })
        .collect()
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

fn log_suffix(logged: Option<PathBuf>) -> String {
    logged
        .map(|path| format!(" (logged to {})", http_log::display_path(&path)))
        .unwrap_or_default()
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
        let dir = tempfile::tempdir().expect("temporary log directory");
        let log_path = dir.path().join(http_log::FILE_NAME);

        let (base_url, server) = models_server(
            "200 OK",
            r#"{"data":[{"id":"glm-5.3"}]}"#,
            "Authorization: Bearer sk-good",
        )
        .await;
        let provider = OpenCodeProvider::with_base_url(Some("sk-good".to_string()), base_url)
            .with_http_log(HttpErrorLog::new(&log_path));
        provider
            .validate_key()
            .await
            .expect("200 validates the key");
        server.await.expect("server finished");
        assert!(
            !log_path.exists(),
            "a successful request must not create the error log"
        );

        let (base_url, server) = models_server(
            "401 Unauthorized",
            r#"{"error":"bad key"}"#,
            "Authorization: Bearer sk-bad",
        )
        .await;
        let provider = OpenCodeProvider::with_base_url(Some("sk-bad".to_string()), base_url)
            .with_http_log(HttpErrorLog::new(&log_path));
        let error = provider
            .validate_key()
            .await
            .expect_err("401 rejects the key");
        assert!(error.to_string().contains("401"), "{error}");
        assert!(error.to_string().contains("bad key"), "{error}");
        assert!(error.to_string().contains("logged to"), "{error}");
        server.await.expect("server finished");

        let text = std::fs::read_to_string(&log_path).expect("the 401 is logged");
        assert!(!text.contains("sk-bad"), "the API key leaked: {text}");
        let line = text.lines().next().expect("one JSONL line");
        let record: Value = serde_json::from_str(line).expect("valid JSONL");
        assert_eq!(record["status"], 401);
        assert_eq!(record["path"], "/models");
        assert_eq!(record["method"], "GET");
        assert!(
            record["body_excerpt"]
                .as_str()
                .is_some_and(|body| body.contains("bad key"))
        );
    }

    #[tokio::test]
    async fn a_429_is_logged_with_rate_limit_headers_and_body() {
        use std::io::{Read, Write};

        const SECRET: &str = "sk-test-secret";
        let dir = tempfile::tempdir().expect("temporary log directory");
        let log_path = dir.path().join(http_log::FILE_NAME);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a 429 server");
        let address = listener.local_addr().expect("server address");
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept one request");
            let mut buffer = [0u8; 8192];
            let read = socket.read(&mut buffer).expect("read request");
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            assert!(
                request.starts_with("POST /chat/completions "),
                "unexpected request: {request}"
            );
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains(&format!("authorization: bearer {SECRET}")),
                "missing authorization: {request}"
            );
            let body = r#"{"error":"rate limited","retry_after":42}"#;
            let response = format!(
                "HTTP/1.1 429 Too Many Requests\r\n\
                 Content-Type: application/json\r\n\
                 Retry-After: 42\r\n\
                 x-ratelimit-remaining: 0\r\n\
                 x-ratelimit-limit-requests: 100\r\n\
                 x-request-id: req-abc123\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .expect("write response");
        });

        let provider =
            OpenCodeProvider::with_base_url(Some(SECRET.to_string()), format!("http://{address}"))
                .with_http_log(HttpErrorLog::new(&log_path));
        let request =
            ProviderRequest::new(format!("{PROVIDER_ID}/test-model"), "session-1", Vec::new());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let message = provider
            .stream(request, tx)
            .await
            .expect("a 429 becomes a synthetic error message");
        let event = rx.recv().await.expect("an error event");
        assert!(
            matches!(event, ProviderEvent::Error { .. }),
            "unexpected event: {event:?}"
        );
        server.join().expect("server thread finished");

        let text = message
            .content
            .iter()
            .find_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .expect("the synthetic message has text");
        assert!(text.contains("HTTP 429"), "{text}");
        assert!(text.contains("logged to"), "{text}");
        assert!(!text.contains(SECRET), "the API key leaked: {text}");

        let log = std::fs::read_to_string(&log_path).expect("the 429 is logged");
        assert!(!log.contains(SECRET), "the API key leaked: {log}");
        let line = log.lines().next().expect("one JSONL line");
        let record: Value = serde_json::from_str(line).expect("valid JSONL");
        assert_eq!(record["status"], 429);
        assert_eq!(record["reason"], "Too Many Requests");
        assert_eq!(record["provider"], PROVIDER_ID);
        assert_eq!(record["path"], "/chat/completions");
        assert_eq!(record["method"], "POST");
        assert_eq!(record["model"], "test-model");
        assert_eq!(record["request_id"], "req-abc123");
        assert_eq!(record["retry_after"], "42");
        assert_eq!(record["headers"]["retry-after"], "42");
        assert_eq!(record["headers"]["x-ratelimit-remaining"], "0");
        assert_eq!(record["rate_limit_headers"]["x-ratelimit-remaining"], "0");
        assert_eq!(
            record["rate_limit_headers"]["x-ratelimit-limit-requests"],
            "100"
        );
        assert!(
            record["body_excerpt"]
                .as_str()
                .is_some_and(|body| body.contains("rate limited"))
        );
        assert_eq!(record["attempt"], 0);
        assert!(record["elapsed_ms"].as_u64().is_some());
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
    fn model_choices_parse_effort_metadata() {
        let value = json!({
            "data": [
                {
                    "id": "claude-haiku-5-5",
                    "capabilities": {
                        "reasoning": {
                            "supported": true,
                            "effort": ["low", "high", "max"],
                            "default": {"type": "effort", "value": "high"}
                        }
                    }
                },
                {
                    "id": "glm-5.3",
                    "capabilities": {"reasoning": {"supported": true, "effort": ["none", "high"]}}
                },
                {
                    "id": "no-reasoning"
                },
                {
                    "id": "not-supported",
                    "capabilities": {
                        "reasoning": {
                            "supported": false,
                            "effort": ["low", "high"],
                            "default": {"type": "effort", "value": "high"}
                        }
                    }
                }
            ]
        });
        let choices = model_choices_from_value(&value);
        assert_eq!(choices.len(), 4);
        assert_eq!(choices[0].id, "opencode-go/claude-haiku-5-5");
        assert_eq!(choices[0].efforts, vec!["low", "high", "max"]);
        assert_eq!(choices[0].default_effort.as_deref(), Some("high"));
        assert_eq!(choices[1].efforts, vec!["none", "high"]);
        assert_eq!(choices[1].default_effort, None);
        assert!(choices[2].efforts.is_empty());
        assert!(choices[3].efforts.is_empty());
        assert_eq!(choices[3].default_effort.as_deref(), Some("high"));
        assert_eq!(
            intron_core::selection::default_effort(
                &choices[0].efforts,
                choices[0].default_effort.as_deref()
            )
            .as_deref(),
            Some("high")
        );
    }

    #[test]
    fn chat_body_carries_reasoning_effort_only_when_set() {
        let mut request =
            ProviderRequest::new(format!("{PROVIDER_ID}/test-model"), "session-1", Vec::new());
        let body = chat_body(&request, "test-model");
        assert!(body.get("reasoning_effort").is_none());

        request.effort = Some("high".to_string());
        let body = chat_body(&request, "test-model");
        assert_eq!(body["reasoning_effort"], "high");

        request.effort = Some(String::new());
        let body = chat_body(&request, "test-model");
        assert!(body.get("reasoning_effort").is_none());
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
