//! JSONL framing and the command/event vocabulary shared by every client.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;

use intron_core::error::{Error, Result};

pub const PROTOCOL_VERSION: u32 = 1;

/// A line is one JSON object. The protocol stays JSON-shaped so a Scheme
/// extension and a shell client can both speak it.
pub async fn read_value<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<Value>> {
    let mut line = String::new();
    let read = reader.read_line(&mut line).await?;
    if read == 0 {
        return Ok(None);
    }
    if line.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&line)?))
}

pub async fn write_value<W: AsyncWrite + Unpin>(stream: &mut W, value: &Value) -> Result<()> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    stream.write_all(line.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Command {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(flatten)]
    pub data: Value,
}

impl Command {
    pub fn new(kind: impl Into<String>, data: Value) -> Self {
        Self {
            id: intron_core::util::new_id(),
            kind: kind.into(),
            data,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: String,
    #[serde(rename = "type", default = "response_kind")]
    pub kind: String,
    pub command: String,
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn response_kind() -> String {
    "response".to_string()
}

impl Response {
    pub fn ok(command: &Command, data: Value) -> Self {
        Self {
            id: command.id.clone(),
            kind: response_kind(),
            command: command.kind.clone(),
            success: true,
            data: Some(data),
            error: None,
        }
    }

    pub fn error(command: &Command, error: impl Into<String>) -> Self {
        Self {
            id: command.id.clone(),
            kind: response_kind(),
            command: command.kind.clone(),
            success: false,
            data: None,
            error: Some(error.into()),
        }
    }
}

pub fn decode_command(value: Value) -> Result<Command> {
    let id = value
        .get("id")
        .and_then(|value| value.as_str())
        .ok_or_else(|| Error::message("command has no id"))?;
    let kind = value
        .get("type")
        .and_then(|value| value.as_str())
        .ok_or_else(|| Error::message("command has no type"))?;
    Ok(Command {
        id: id.to_string(),
        kind: kind.to_string(),
        data: value,
    })
}

pub async fn connect(path: impl AsRef<std::path::Path>) -> Result<UnixStream> {
    UnixStream::connect(path).await.map_err(Into::into)
}
