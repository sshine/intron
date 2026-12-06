//! Live web search through Tavily.
//!
//! The key is resolved through [`intron_core::secrets`]: the environment wins,
//! then the system keyring through SecretSpec. The tool never needs a key at
//! boot; a missing one is a tool error that names the command which fixes it.

use std::sync::OnceLock;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use intron_core::config;
use intron_core::secrets::resolve_secret;
use intron_core::tool::{ToolContext, ToolExecutor, ToolResult, ToolSpec};

const SECRET_NAME: &str = "TAVILY_API_KEY";
const DEFAULT_BASE_URL: &str = "https://api.tavily.com";
const MISSING_KEY: &str =
    "TAVILY_API_KEY is not set; run `intron auth set-secret tavily` or export it.";
const DEFAULT_MAX_RESULTS: u64 = 5;
const MAX_RESULTS: u64 = 20;
const MAX_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_SNIPPET_CHARS: usize = 600;
const MAX_ERROR_BODY_CHARS: usize = 512;

pub struct WebSearchTool;

#[derive(Debug)]
struct SearchParams {
    query: String,
    max_results: u64,
    search_depth: &'static str,
    include_answer: bool,
}

impl SearchParams {
    fn parse(args: &Value) -> std::result::Result<Self, String> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|query| !query.is_empty())
            .ok_or_else(|| "websearch: missing query".to_string())?
            .to_string();

        let max_results = match args.get("max_results") {
            None | Some(Value::Null) => DEFAULT_MAX_RESULTS,
            Some(value) => value
                .as_u64()
                .filter(|count| (1..=MAX_RESULTS).contains(count))
                .ok_or_else(|| {
                    "websearch: max_results must be an integer between 1 and 20".to_string()
                })?,
        };

        let search_depth = match args.get("search_depth") {
            None | Some(Value::Null) => "basic",
            Some(value) => match value.as_str() {
                Some("basic") => "basic",
                Some("advanced") => "advanced",
                _ => {
                    return Err(
                        "websearch: search_depth must be \"basic\" or \"advanced\"".to_string()
                    );
                }
            },
        };

        let include_answer = match args.get("include_answer") {
            None | Some(Value::Null) => true,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| "websearch: include_answer must be a boolean".to_string())?,
        };

        Ok(Self {
            query,
            max_results,
            search_depth,
            include_answer,
        })
    }

    fn request_body(&self) -> Value {
        json!({
            "query": self.query,
            "max_results": self.max_results,
            "search_depth": self.search_depth,
            "include_answer": self.include_answer,
            "topic": "general",
            "include_usage": true,
        })
    }
}

#[derive(Debug, Default, Deserialize)]
struct TavilyResponse {
    #[serde(default)]
    answer: Option<String>,
    #[serde(default)]
    results: Vec<TavilyResult>,
}

#[derive(Debug, Default, Deserialize)]
struct TavilyResult {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    score: Option<f64>,
}

#[async_trait]
impl ToolExecutor for WebSearchTool {
    fn spec(&self) -> &ToolSpec {
        static SPEC: OnceLock<ToolSpec> = OnceLock::new();
        SPEC.get_or_init(|| {
            ToolSpec::new(
                "websearch",
                "Search the live web through Tavily. Returns a synthesized answer and \
                 numbered source snippets with titles and URLs.",
                json!({
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "The search query."
                        },
                        "max_results": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 20,
                            "description": "Number of sources to return (default 5)."
                        },
                        "search_depth": {
                            "type": "string",
                            "enum": ["basic", "advanced"],
                            "description": "Tavily search depth (default basic)."
                        },
                        "include_answer": {
                            "type": "boolean",
                            "description": "Include Tavily's synthesized answer (default true)."
                        }
                    },
                    "required": ["query"]
                }),
            )
            .group("web")
        })
    }

    async fn execute(&self, _ctx: &ToolContext, _call_id: &str, args: Value) -> ToolResult {
        let params = match SearchParams::parse(&args) {
            Ok(params) => params,
            Err(error) => return ToolResult::error(error),
        };

        let key = match resolve_secret(SECRET_NAME) {
            Ok(Some(key)) => key,
            Ok(None) => return ToolResult::error(MISSING_KEY),
            Err(error) => return ToolResult::error(format!("websearch: {error}")),
        };

        let base_url = base_url();
        let url = format!("{base_url}/search");
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(config::user_agent())
            .build()
        {
            Ok(client) => client,
            Err(error) => return ToolResult::error(format!("websearch: {error}")),
        };

        let response = match client
            .post(&url)
            .bearer_auth(&key)
            .json(&params.request_body())
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => return ToolResult::error(format!("websearch: {error}")),
        };

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let excerpt = truncate_chars(&collapse_whitespace(&body), MAX_ERROR_BODY_CHARS);
            let excerpt = redact(&excerpt, &key);
            return ToolResult::error(format!(
                "websearch: Tavily returned HTTP {status}: {excerpt}"
            ));
        }

        let bytes = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(error) => return ToolResult::error(format!("websearch: {error}")),
        };
        let parsed: TavilyResponse = match serde_json::from_slice(&bytes) {
            Ok(parsed) => parsed,
            Err(error) => {
                return ToolResult::error(format!(
                    "websearch: could not parse the Tavily response: {error}"
                ));
            }
        };

        let answer = parsed
            .answer
            .as_deref()
            .map(str::trim)
            .filter(|answer| !answer.is_empty());
        let output = cap_output(format_response(&parsed), MAX_OUTPUT_BYTES, &key);
        let scores: Vec<Option<f64>> = parsed.results.iter().map(|result| result.score).collect();
        ToolResult::text(output).with_details(json!({
            "query": params.query,
            "results": parsed.results.len(),
            "hadAnswer": answer.is_some(),
            "scores": scores,
            "provider": "tavily",
        }))
    }
}

/// Render a compact answer and numbered sources.
fn format_response(response: &TavilyResponse) -> String {
    let answer = response
        .answer
        .as_deref()
        .map(str::trim)
        .filter(|answer| !answer.is_empty());
    let mut output = String::new();
    match answer {
        Some(answer) => {
            output.push_str("Answer:\n");
            output.push_str(answer);
            output.push_str("\n\n");
        }
        None => output.push_str("No synthesized answer.\n\n"),
    }
    if response.results.is_empty() {
        output.push_str("No sources returned.");
        return output;
    }
    output.push_str("Sources:\n");
    for (index, result) in response.results.iter().enumerate() {
        let title = if result.title.trim().is_empty() {
            result.url.as_str()
        } else {
            result.title.trim()
        };
        output.push_str(&format!("{}. {title}\n", index + 1));
        if !result.url.trim().is_empty() {
            output.push_str(&format!("   {}\n", result.url.trim()));
        }
        let snippet = truncate_chars(&collapse_whitespace(&result.content), MAX_SNIPPET_CHARS);
        if !snippet.is_empty() {
            output.push_str(&format!("   {snippet}\n"));
        }
        output.push('\n');
    }
    output.trim_end().to_string()
}

fn base_url() -> String {
    std::env::var("TAVILY_BASE_URL")
        .ok()
        .map(|url| url.trim().trim_end_matches('/').to_string())
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
}

/// Collapse newlines and repeated spaces so one source stays one compact block.
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Truncate on a character boundary, marking the cut with an ellipsis.
fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

/// Keep the whole tool result bounded. The tail is dropped, not the answer, and
/// the cut never splits a UTF-8 sequence.
fn cap_output(mut text: String, limit: usize, key: &str) -> String {
    if text.len() > limit {
        let marker = "\n…[output truncated]";
        let budget = limit.saturating_sub(marker.len());
        let mut cut = budget.min(text.len());
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str(marker);
    }
    redact(&text, key)
}

/// Remove a key that a provider or a proxy might echo back. The key is never
/// part of a successful response, but an error body is untrusted.
fn redact(text: &str, key: &str) -> String {
    if key.is_empty() {
        return text.to_string();
    }
    text.replace(key, "[redacted]")
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Mutex, MutexGuard};

    use super::*;

    /// Process-wide environment variables need serialized tests.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvGuard {
        _guard: MutexGuard<'static, ()>,
    }

    impl EnvGuard {
        fn new() -> Self {
            let guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
            // SAFETY: the lock serializes every test that touches these names.
            unsafe {
                std::env::remove_var("TAVILY_API_KEY");
                std::env::remove_var("TAVILY_BASE_URL");
                std::env::remove_var("XDG_CONFIG_HOME");
            }
            Self { _guard: guard }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            // SAFETY: the lock is still held during the drop body.
            unsafe {
                std::env::remove_var("TAVILY_API_KEY");
                std::env::remove_var("TAVILY_BASE_URL");
                std::env::remove_var("XDG_CONFIG_HOME");
            }
        }
    }

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    /// A one-shot HTTP server that records the request head and body.
    fn canned_server(
        status: &'static str,
        response_body: &'static str,
    ) -> (String, std::thread::JoinHandle<(String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test listener");
        let address = listener.local_addr().expect("listener address");
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept one request");
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            let body_start = loop {
                let read = stream.read(&mut chunk).expect("read request");
                if read == 0 {
                    break find(&request, b"\r\n\r\n").map(|index| index + 4);
                }
                request.extend_from_slice(&chunk[..read]);
                if let Some(head_end) = find(&request, b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&request[..head_end]);
                    let length = head
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if request.len() >= head_end + 4 + length {
                        break Some(head_end + 4);
                    }
                }
            };
            let body_start = body_start.expect("request has headers");
            let head = String::from_utf8_lossy(&request[..body_start]).to_string();
            let body = String::from_utf8_lossy(&request[body_start..]).to_string();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                response_body.len()
            );
            stream
                .write_all(response.as_bytes())
                .expect("write response");
            (head, body)
        });
        (format!("http://{address}"), handle)
    }

    #[test]
    fn parameters_are_validated_and_defaulted() {
        let params = SearchParams::parse(&json!({"query": "  rust async  "})).expect("defaults");
        assert_eq!(params.query, "rust async");
        assert_eq!(params.max_results, 5);
        assert_eq!(params.search_depth, "basic");
        assert!(params.include_answer);

        let body = params.request_body();
        assert_eq!(body["query"], "rust async");
        assert_eq!(body["max_results"], 5);
        assert_eq!(body["search_depth"], "basic");
        assert_eq!(body["include_answer"], true);
        assert_eq!(body["topic"], "general");
        assert_eq!(body["include_usage"], true);

        let params = SearchParams::parse(&json!({
            "query": "q",
            "max_results": 20,
            "search_depth": "advanced",
            "include_answer": false
        }))
        .expect("explicit options");
        assert_eq!(params.max_results, 20);
        assert_eq!(params.search_depth, "advanced");
        assert!(!params.include_answer);

        assert!(SearchParams::parse(&json!({})).is_err());
        assert!(SearchParams::parse(&json!({"query": "  "})).is_err());
        assert!(SearchParams::parse(&json!({"query": "q", "max_results": 0})).is_err());
        assert!(SearchParams::parse(&json!({"query": "q", "max_results": 21})).is_err());
        assert!(SearchParams::parse(&json!({"query": "q", "max_results": 2.5})).is_err());
        assert!(SearchParams::parse(&json!({"query": "q", "search_depth": "deep"})).is_err());
        assert!(SearchParams::parse(&json!({"query": "q", "include_answer": "yes"})).is_err());
    }

    #[test]
    fn a_response_is_formatted_with_an_answer_and_numbered_sources() {
        let response: TavilyResponse = serde_json::from_value(json!({
            "answer": "Tavily is a search API.",
            "results": [
                {
                    "title": "Tavily",
                    "url": "https://tavily.com",
                    "content": "A\nsearch   API for agents.",
                    "score": 0.97
                },
                {
                    "title": "Docs",
                    "url": "https://docs.tavily.com",
                    "content": "Search, extract and crawl.",
                    "score": 0.9
                }
            ]
        }))
        .expect("parse response");

        let output = format_response(&response);
        assert!(
            output.contains("Answer:\nTavily is a search API."),
            "{output}"
        );
        assert!(
            output.contains("1. Tavily\n   https://tavily.com"),
            "{output}"
        );
        assert!(output.contains("A search API for agents."), "{output}");
        assert!(
            output.contains("2. Docs\n   https://docs.tavily.com"),
            "{output}"
        );
    }

    #[test]
    fn snippets_and_the_whole_output_are_capped() {
        let long = "x".repeat(2_000);
        let response = TavilyResponse {
            answer: None,
            results: vec![TavilyResult {
                title: "Long".to_string(),
                url: "https://example.com".to_string(),
                content: long,
                score: None,
            }],
        };
        let output = format_response(&response);
        assert!(output.contains('…'));
        assert!(output.contains("No synthesized answer."));

        let capped = cap_output("a".repeat(MAX_OUTPUT_BYTES + 100), MAX_OUTPUT_BYTES, "key");
        assert!(capped.len() <= MAX_OUTPUT_BYTES);
        assert!(capped.ends_with("[output truncated]"));
    }

    #[tokio::test]
    async fn a_search_posts_the_body_and_sends_the_bearer_key() {
        let _env = EnvGuard::new();
        let (url, server) = canned_server(
            "200 OK",
            r#"{"answer":"Tavily searches the web.","results":[{"title":"Tavily","url":"https://tavily.com","content":"Search API","score":0.9}]}"#,
        );
        // SAFETY: EnvGuard serializes these variables.
        unsafe {
            std::env::set_var("TAVILY_API_KEY", "test-key");
            std::env::set_var("TAVILY_BASE_URL", &url);
        }

        let ctx = ToolContext::new(std::env::temp_dir(), "test");
        let result = WebSearchTool
            .execute(
                &ctx,
                "call",
                json!({"query": "Tavily API", "max_results": 3}),
            )
            .await;

        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("Tavily searches the web."));
        assert!(result.content.contains("https://tavily.com"));
        assert!(!result.content.contains("test-key"));

        let (head, body) = server.join().expect("server thread");
        assert!(head.starts_with("POST /search "), "{head}");
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("authorization: bearer test-key"), "{head}");
        let sent: Value = serde_json::from_str(&body).expect("request JSON");
        assert_eq!(sent["query"], "Tavily API");
        assert_eq!(sent["max_results"], 3);
        assert_eq!(sent["search_depth"], "basic");
        assert_eq!(sent["include_answer"], true);
        assert_eq!(sent["topic"], "general");
        assert_eq!(sent["include_usage"], true);
    }

    #[tokio::test]
    async fn a_provider_error_is_bounded_and_redacts_the_key() {
        let _env = EnvGuard::new();
        let (url, server) = canned_server("401 Unauthorized", r#"{"detail":"bad key test-key"}"#);
        // SAFETY: EnvGuard serializes these variables.
        unsafe {
            std::env::set_var("TAVILY_API_KEY", "test-key");
            std::env::set_var("TAVILY_BASE_URL", &url);
        }

        let ctx = ToolContext::new(std::env::temp_dir(), "test");
        let result = WebSearchTool
            .execute(&ctx, "call", json!({"query": "q"}))
            .await;
        server.join().expect("server thread");

        assert!(result.is_error);
        assert!(result.content.contains("401"), "{}", result.content);
        assert!(!result.content.contains("test-key"), "{}", result.content);
    }

    #[tokio::test]
    async fn a_missing_key_names_the_command_without_contacting_tavily() {
        let _env = EnvGuard::new();
        let config = tempfile::tempdir().expect("temp config");
        // SAFETY: EnvGuard serializes these variables; there is no manifest in
        // the temporary XDG directory, so resolution returns None.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", config.path()) };
        // A base URL no server listens on would fail transport if it were used.
        // SAFETY: EnvGuard serializes these variables.
        unsafe { std::env::set_var("TAVILY_BASE_URL", "http://127.0.0.1:9") };

        let ctx = ToolContext::new(std::env::temp_dir(), "test");
        let result = WebSearchTool
            .execute(&ctx, "call", json!({"query": "q"}))
            .await;

        assert!(result.is_error);
        assert_eq!(result.content, MISSING_KEY);
        assert!(result.content.contains("intron auth set-secret tavily"));
    }
}
