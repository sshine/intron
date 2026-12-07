use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::message::{Message, Usage};
use crate::session::History;
use crate::tool::ToolResult;

/// Incremental updates while a provider streams one assistant message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum MessageUpdate {
    Delta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    ToolCallStart {
        id: String,
        name: String,
    },
    ToolCallDelta {
        id: String,
        chunk: String,
    },
    ToolCallEnd {
        id: String,
    },
    Usage {
        #[serde(flatten)]
        usage: Usage,
    },
    StopReason {
        value: String,
    },
    Unknown {
        value: Value,
    },
}

/// Everything the agent emits during a run. The protocol forwards these to
/// clients unchanged; the TUI is one such client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    AgentStart {
        session_id: String,
    },
    TurnStart {
        turn: u32,
    },
    MessageStart {
        message: Message,
    },
    MessageUpdate {
        message_id: String,
        update: MessageUpdate,
    },
    MessageEnd {
        message: Message,
    },
    ToolExecutionStart {
        tool_call_id: String,
        name: String,
        arguments: Value,
    },
    ToolExecutionEnd {
        tool_call_id: String,
        name: String,
        result: ToolResult,
        duration_ms: u64,
    },
    TurnEnd {
        turn: u32,
    },
    RunEnd {
        reason: String,
        turns: u32,
        message: String,
    },
    LimitReached {
        turns: u32,
        max_turns: u32,
        message: String,
        hint: String,
    },
    AgentEnd,
    Error {
        message: String,
    },
    /// A persisted transcript note was appended to the session. The UI draws
    /// it live; the session file replays it after a restart. `entry_id` lets
    /// the UI ignore the same note when both the live event and replay see it.
    History {
        entry_id: String,
        history: History,
    },
    /// A background child changed state. The parent transcript shows a compact
    /// line instead of a fake user message.
    Subagent {
        session_id: String,
        parent_session_id: String,
        description: String,
        /// `started`, `completed`, `cancelled` or `error`.
        state: String,
    },
}
