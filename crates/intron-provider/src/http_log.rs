//! A JSONL log of failed provider HTTP interactions.
//!
//! A failure is recorded before the provider turns it into an `Error` or a
//! synthetic assistant message. The log keeps the status, the full lowercased
//! response headers and a body excerpt so rate-limit headers can be inspected
//! after the fact. Logging never fails a request: an append error is a warning.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use intron_core::config;
use intron_core::message::now_iso8601;
use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use serde::Serialize;

/// The log file name under `$XDG_STATE_HOME/intron`.
pub const FILE_NAME: &str = "http-errors.jsonl";

/// Rotate once the current file reaches this size.
pub const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;

/// The longest body excerpt kept in a record.
pub const MAX_BODY_BYTES: usize = 8 * 1024;

const REDACTED: &str = "[REDACTED]";

/// Header names whose values must never be written. Names are matched
/// case-insensitively.
const SENSITIVE_HEADERS: [&str; 6] = [
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "api-key",
    "cookie",
    "set-cookie",
];

/// Request id headers in preference order.
const REQUEST_ID_HEADERS: [&str; 3] = ["x-request-id", "request-id", "x-opencode-request-id"];

/// Serialises appends so two tasks cannot interleave a line or race a rotation.
static APPEND_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HttpErrorKind {
    /// An HTTP response with a non-success status.
    Response,
    /// A send, body or stream failure with no usable response.
    Transport,
}

/// The request that produced the failure. Fields are copied into the record so
/// the caller does not have to keep the request alive on the error path.
#[derive(Debug, Clone)]
pub struct HttpRequestInfo {
    pub provider: String,
    pub base_url: String,
    pub path: String,
    pub method: String,
    pub model: Option<String>,
    /// Reserved for the retry loop. Every failure is attempt 0 today.
    pub attempt: u32,
}

/// One line in `http-errors.jsonl`.
#[derive(Debug, Clone, Serialize)]
pub struct HttpErrorRecord {
    pub timestamp: String,
    pub kind: HttpErrorKind,
    pub provider: String,
    pub base_url: String,
    pub path: String,
    pub method: String,
    pub model: Option<String>,
    pub status: Option<u16>,
    pub reason: Option<String>,
    /// The first present `x-request-id`, `request-id` or
    /// `x-opencode-request-id` header.
    pub request_id: Option<String>,
    pub retry_after: Option<String>,
    /// Every `x-ratelimit-*` response header, lowercased.
    pub rate_limit_headers: BTreeMap<String, String>,
    /// The full response header map, lowercased, with secrets redacted.
    pub headers: BTreeMap<String, String>,
    pub body_excerpt: Option<String>,
    pub body_bytes: usize,
    pub body_truncated: bool,
    pub elapsed_ms: Option<u64>,
    pub attempt: u32,
    /// The transport error, when there was no HTTP response.
    pub error: Option<String>,
}

impl HttpErrorRecord {
    pub fn response(
        info: &HttpRequestInfo,
        status: StatusCode,
        headers: &HeaderMap,
        body: &str,
        elapsed: Option<Duration>,
        secret: Option<&str>,
    ) -> Self {
        let headers = collect_headers(headers, secret);
        let request_id = REQUEST_ID_HEADERS
            .iter()
            .find_map(|name| headers.get(*name).cloned());
        let retry_after = headers.get("retry-after").cloned();
        let rate_limit_headers = headers
            .iter()
            .filter(|(name, _)| name.starts_with("x-ratelimit-"))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        let (body_excerpt, body_truncated) = body_excerpt(body, secret);
        Self {
            timestamp: now_iso8601(),
            kind: HttpErrorKind::Response,
            provider: info.provider.clone(),
            base_url: redact_secret(&info.base_url, secret),
            path: redact_secret(&info.path, secret),
            method: info.method.clone(),
            model: info.model.clone(),
            status: Some(status.as_u16()),
            reason: status.canonical_reason().map(str::to_string),
            request_id,
            retry_after,
            rate_limit_headers,
            headers,
            body_excerpt: Some(body_excerpt),
            body_bytes: body.len(),
            body_truncated,
            elapsed_ms: elapsed_ms(elapsed),
            attempt: info.attempt,
            error: None,
        }
    }

    pub fn transport(
        info: &HttpRequestInfo,
        error: impl Into<String>,
        elapsed: Option<Duration>,
        secret: Option<&str>,
    ) -> Self {
        let error = error.into();
        Self {
            timestamp: now_iso8601(),
            kind: HttpErrorKind::Transport,
            provider: info.provider.clone(),
            base_url: redact_secret(&info.base_url, secret),
            path: redact_secret(&info.path, secret),
            method: info.method.clone(),
            model: info.model.clone(),
            status: None,
            reason: None,
            request_id: None,
            retry_after: None,
            rate_limit_headers: BTreeMap::new(),
            headers: BTreeMap::new(),
            body_excerpt: None,
            body_bytes: 0,
            body_truncated: false,
            elapsed_ms: elapsed_ms(elapsed),
            attempt: info.attempt,
            error: Some(redact_secret(&error, secret)),
        }
    }
}

/// The append-only error log. A provider holds one for its lifetime.
///
/// `HttpErrorLog::default()` resolves lazily to `$XDG_STATE_HOME/intron`, or
/// `$XDG_CONFIG_HOME/intron` when the state directory cannot be written.
#[derive(Debug, Clone, Default)]
pub struct HttpErrorLog {
    path: Option<PathBuf>,
}

impl HttpErrorLog {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
        }
    }

    /// Append one record. Returns the path actually written, or `None` when
    /// logging failed. The caller only uses this for a short transcript hint.
    pub fn record(&self, record: &HttpErrorRecord) -> Option<PathBuf> {
        let line = match serde_json::to_string(record) {
            Ok(line) => line,
            Err(error) => {
                tracing::warn!(%error, "could not serialise an HTTP error record");
                return None;
            }
        };
        let paths = match &self.path {
            Some(path) => vec![path.clone()],
            None => default_paths(),
        };
        for path in paths {
            match append_line(&path, &line) {
                Ok(()) => return Some(path),
                Err(error) => tracing::warn!(
                    path = %path.display(),
                    %error,
                    "could not append to the HTTP error log"
                ),
            }
        }
        None
    }
}

/// `~/...` for paths under `$HOME`, so the transcript hint stays short.
pub fn display_path(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && let Ok(rest) = path.strip_prefix(&home)
    {
        if rest.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

/// State first, config second. When the two resolve to the same directory,
/// keep one candidate.
fn default_paths() -> Vec<PathBuf> {
    let mut paths = vec![
        config::state_dir().join(FILE_NAME),
        config::config_dir().join(FILE_NAME),
    ];
    paths.dedup();
    paths
}

fn append_line(path: &Path, line: &str) -> std::io::Result<()> {
    let _guard = APPEND_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(parent) = path.parent() {
        config::ensure_dir(parent)?;
    }
    rotate_if_needed(path);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(line.as_bytes())?;
    file.write_all(b"\n")?;
    file.flush()
}

/// Keep one old file. A failed rename is a warning, not a reason to drop the
/// new record: the file simply grows until the next attempt.
fn rotate_if_needed(path: &Path) {
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    if metadata.len() < MAX_FILE_BYTES {
        return;
    }
    let backup = backup_path(path);
    if let Err(error) = std::fs::rename(path, &backup) {
        tracing::warn!(
            path = %path.display(),
            backup = %backup.display(),
            %error,
            "could not rotate the HTTP error log"
        );
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

/// Lowercase header names, keep every value, and drop secret values.
pub fn collect_headers(headers: &HeaderMap, secret: Option<&str>) -> BTreeMap<String, String> {
    let mut collected = BTreeMap::new();
    for (name, value) in headers {
        let name = name.as_str().to_ascii_lowercase();
        let value = if is_sensitive_header(&name) {
            REDACTED.to_string()
        } else {
            let value = value
                .to_str()
                .map(str::to_string)
                .unwrap_or_else(|_| String::from_utf8_lossy(value.as_bytes()).into_owned());
            redact_secret(&value, secret)
        };
        collected
            .entry(name)
            .and_modify(|existing: &mut String| {
                existing.push_str(", ");
                existing.push_str(&value);
            })
            .or_insert(value);
    }
    collected
}

pub fn is_sensitive_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    SENSITIVE_HEADERS.contains(&name.as_str())
}

fn redact_secret(text: &str, secret: Option<&str>) -> String {
    match secret.filter(|secret| !secret.is_empty()) {
        Some(secret) => text.replace(secret, REDACTED),
        None => text.to_string(),
    }
}

fn body_excerpt(body: &str, secret: Option<&str>) -> (String, bool) {
    let mut end = body.len().min(MAX_BODY_BYTES);
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = end < body.len();
    (redact_secret(&body[..end], secret), truncated)
}

fn elapsed_ms(elapsed: Option<Duration>) -> Option<u64> {
    elapsed.map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderName, HeaderValue};

    fn info() -> HttpRequestInfo {
        HttpRequestInfo {
            provider: "opencode-go".to_string(),
            base_url: "https://opencode.ai/zen/go/v1".to_string(),
            path: "/chat/completions".to_string(),
            method: "POST".to_string(),
            model: Some("glm-5.3".to_string()),
            attempt: 0,
        }
    }

    fn header_map(values: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in values {
            headers.append(
                HeaderName::from_bytes(name.as_bytes()).expect("valid header name"),
                HeaderValue::from_str(value).expect("valid header value"),
            );
        }
        headers
    }

    #[test]
    fn response_record_has_the_expected_keys_and_values() {
        let headers = header_map(&[
            ("Retry-After", "42"),
            ("X-RateLimit-Remaining", "0"),
            ("X-RateLimit-Limit-Requests", "100"),
            ("X-Request-Id", "req-abc123"),
            ("Content-Type", "application/json"),
        ]);
        let body = r#"{"error":"rate limited"}"#;
        let record = HttpErrorRecord::response(
            &info(),
            StatusCode::TOO_MANY_REQUESTS,
            &headers,
            body,
            Some(Duration::from_millis(12)),
            None,
        );
        let value = serde_json::to_value(&record).expect("serialise a record");

        assert!(value.get("timestamp").and_then(|v| v.as_str()).is_some());
        chrono::DateTime::parse_from_rfc3339(
            value["timestamp"].as_str().expect("timestamp string"),
        )
        .expect("timestamp is RFC 3339");
        assert_eq!(value["kind"], "response");
        assert_eq!(value["provider"], "opencode-go");
        assert_eq!(value["base_url"], "https://opencode.ai/zen/go/v1");
        assert_eq!(value["path"], "/chat/completions");
        assert_eq!(value["method"], "POST");
        assert_eq!(value["model"], "glm-5.3");
        assert_eq!(value["status"], 429);
        assert_eq!(value["reason"], "Too Many Requests");
        assert_eq!(value["request_id"], "req-abc123");
        assert_eq!(value["retry_after"], "42");
        assert_eq!(value["rate_limit_headers"]["x-ratelimit-remaining"], "0");
        assert_eq!(
            value["rate_limit_headers"]["x-ratelimit-limit-requests"],
            "100"
        );
        assert_eq!(value["headers"]["content-type"], "application/json");
        assert_eq!(value["headers"]["x-request-id"], "req-abc123");
        assert_eq!(value["body_excerpt"], body);
        assert_eq!(value["body_bytes"], body.len());
        assert_eq!(value["body_truncated"], false);
        assert_eq!(value["elapsed_ms"], 12);
        assert_eq!(value["attempt"], 0);
        assert!(value["error"].is_null());
    }

    #[test]
    fn headers_are_lowercased_and_sensitive_values_are_redacted() {
        let headers = header_map(&[
            ("Authorization", "Bearer sk-fake-token"),
            ("Proxy-Authorization", "Basic abc"),
            ("X-API-Key", "sk-header-key"),
            ("API-Key", "another-key"),
            ("Cookie", "session=abc"),
            ("Set-Cookie", "session=def"),
            ("X-Request-Id", "req-1"),
            ("X-Request-Id", "req-2"),
        ]);
        let collected = collect_headers(&headers, None);

        assert_eq!(collected["authorization"], REDACTED);
        assert_eq!(collected["proxy-authorization"], REDACTED);
        assert_eq!(collected["x-api-key"], REDACTED);
        assert_eq!(collected["api-key"], REDACTED);
        assert_eq!(collected["cookie"], REDACTED);
        assert_eq!(collected["set-cookie"], REDACTED);
        assert_eq!(collected["x-request-id"], "req-1, req-2");
    }

    #[test]
    fn secret_is_redacted_from_headers_body_and_url() {
        const SECRET: &str = "sk-live-fake-bearer-token";
        let headers = header_map(&[
            ("Authorization", &format!("Bearer {SECRET}")),
            ("X-Echo", SECRET),
            ("Retry-After", "30"),
        ]);
        let record = HttpErrorRecord::response(
            &HttpRequestInfo {
                base_url: format!("https://example.test/{SECRET}"),
                path: format!("/chat/{SECRET}"),
                ..info()
            },
            StatusCode::TOO_MANY_REQUESTS,
            &headers,
            &format!(r#"{{"token":"{SECRET}"}}"#),
            None,
            Some(SECRET),
        );
        let line = serde_json::to_string(&record).expect("serialise a record");

        assert!(
            !line.contains(SECRET),
            "the API key leaked into the record: {line}"
        );
        assert!(line.contains(REDACTED), "{line}");
        assert!(line.contains("retry-after"), "{line}");
        assert!(line.contains("30"), "{line}");
    }

    #[test]
    fn body_excerpt_truncates_on_a_utf8_boundary() {
        let mut body = "a".repeat(MAX_BODY_BYTES - 1);
        body.push('é');
        body.push_str("tail");
        let (excerpt, truncated) = body_excerpt(&body, None);
        assert!(truncated);
        assert_eq!(excerpt.len(), MAX_BODY_BYTES - 1);
        assert!(excerpt.is_char_boundary(excerpt.len()));
        assert!(body.starts_with(&excerpt));
    }

    #[test]
    fn a_body_at_the_limit_is_not_truncated() {
        let body = "x".repeat(MAX_BODY_BYTES);
        let (excerpt, truncated) = body_excerpt(&body, None);
        assert_eq!(excerpt.len(), MAX_BODY_BYTES);
        assert!(!truncated);
    }

    #[test]
    fn transport_record_has_no_response_metadata() {
        let record = HttpErrorRecord::transport(
            &info(),
            "request failed: connection reset by peer",
            Some(Duration::from_millis(3)),
            None,
        );
        let value = serde_json::to_value(&record).expect("serialise a record");
        assert_eq!(value["kind"], "transport");
        assert!(value["status"].is_null());
        assert!(
            value["headers"]
                .as_object()
                .is_some_and(|map| map.is_empty())
        );
        assert_eq!(value["body_bytes"], 0);
        assert_eq!(value["elapsed_ms"], 3);
        assert_eq!(value["error"], "request failed: connection reset by peer");
    }

    #[test]
    fn rotation_moves_the_old_file_to_dot_one() {
        let dir = tempfile::tempdir().expect("temporary log directory");
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, vec![b'x'; MAX_FILE_BYTES as usize]).expect("seed the log");
        let log = HttpErrorLog::new(&path);
        let record = HttpErrorRecord::transport(&info(), "request failed", None, None);

        let written = log.record(&record).expect("the record is appended");
        assert_eq!(written, path);

        let backup = backup_path(&path);
        assert_eq!(
            std::fs::metadata(&backup).expect("backup exists").len(),
            MAX_FILE_BYTES
        );
        let current = std::fs::read_to_string(&path).expect("current log");
        assert_eq!(current.lines().count(), 1);
        assert!(current.len() < MAX_FILE_BYTES as usize);
    }

    #[test]
    fn appends_one_valid_json_line() {
        let dir = tempfile::tempdir().expect("temporary log directory");
        let path = dir.path().join(FILE_NAME);
        let log = HttpErrorLog::new(&path);
        let record = HttpErrorRecord::response(
            &info(),
            StatusCode::TOO_MANY_REQUESTS,
            &header_map(&[("Retry-After", "42")]),
            "{\"error\":\"rate limited\"}",
            Some(Duration::from_millis(5)),
            None,
        );

        log.record(&record).expect("the record is appended");

        let text = std::fs::read_to_string(&path).expect("read the log");
        let line = text.lines().next().expect("one line");
        assert_eq!(text.lines().count(), 1);
        let value: serde_json::Value = serde_json::from_str(line).expect("valid JSON");
        assert_eq!(value["status"], 429);
        assert_eq!(value["retry_after"], "42");
        assert_eq!(value["timestamp"].as_str().map(str::len).unwrap_or(0), 24);
    }

    #[test]
    fn a_bad_log_path_is_a_warning_not_a_failure() {
        let dir = tempfile::tempdir().expect("temporary log directory");
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"x").expect("create the blocker");
        let log = HttpErrorLog::new(blocker.join(FILE_NAME));
        let record = HttpErrorRecord::transport(&info(), "request failed", None, None);

        assert!(
            log.record(&record).is_none(),
            "a failed append is reported as None, not a panic"
        );
    }
}
