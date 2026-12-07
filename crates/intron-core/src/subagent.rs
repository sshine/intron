//! The contract between the `subagent` tool and the process that owns child
//! sessions.
//!
//! A spawn is deliberately synchronous and immediate: it creates or resumes a
//! child session, starts its work on a background task, and returns the child
//! id. The tool result is not the child's answer; the answer arrives later as a
//! `<background-result>` message in the parent session.

use std::path::PathBuf;
use std::time::Instant;

use crate::error::Result;

/// The lifecycle of a background child as the overview shows it.
///
/// The manager knows `Queued` and `Running` directly. `Completed`, `Failed`
/// and `Cancelled` come from a terminal `AgentEvent::Subagent` or from the
/// last `run_end` entry in a child's transcript. `Unknown` is an audit record
/// whose ending was never recorded (for example a child from an older run that
/// was interrupted before it wrote a terminal entry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
    Unknown,
}

impl SubagentState {
    /// Map a `run_end` reason to the overview state. The mapping is shared by
    /// the manager's synthetic event and by historical rows so a `limit` child
    /// cannot be reported as completed in one place and failed in another.
    pub fn from_run_end(reason: &str) -> Self {
        match reason {
            "done" | "hook" | "terminated" | "steering" => Self::Completed,
            "limit" | "error" | "truncated" => Self::Failed,
            "aborted" => Self::Cancelled,
            _ => Self::Unknown,
        }
    }

    /// Map an `AgentEvent::Subagent` state string. The manager never sends a
    /// queued transition; that state only comes from the live snapshot.
    pub fn from_event_state(state: &str) -> Self {
        match state {
            "started" => Self::Running,
            "completed" => Self::Completed,
            "cancelled" => Self::Cancelled,
            "error" | "failed" => Self::Failed,
            _ => Self::Unknown,
        }
    }

    /// Whether a child can still be interrupted or a full switch must wait.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }

    /// The short word a row prints on the right.
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }
}

/// One row of the subagent overview.
///
/// `started_at` is an in-process clock: a historical row from the session
/// index has no reliable elapsed time and leaves it `None`. Likewise, `model`
/// and `effort` are only known while the child is live; an index-only row
/// prints `—` rather than guessing from the parent's selection.
#[derive(Debug, Clone)]
pub struct SubagentInfo {
    pub session_id: String,
    pub parent_session_id: String,
    pub description: String,
    pub agent: String,
    pub model: String,
    pub effort: Option<String>,
    pub depth: u32,
    pub state: SubagentState,
    pub started_at: Option<Instant>,
}

/// Everything the child manager needs to start one background child.
#[derive(Debug, Clone)]
pub struct SubagentRequest {
    /// The session that asked for the child.
    pub parent_session_id: String,
    pub project_id: String,
    pub cwd: PathBuf,
    /// A short 3-5 word label shown to the user and used as the child title.
    pub description: String,
    /// The full task and context for the child.
    pub prompt: String,
    /// A profile name such as `general`. Intron has no profile registry yet,
    /// so this is recorded as metadata and used in the prompt.
    pub agent: String,
    /// A full `<provider>/<model>` id; `None` inherits the parent's model.
    pub model: Option<String>,
    /// `None` inherits the parent's effective effort.
    pub effort: Option<String>,
    /// The parent's depth. The child runs at `depth + 1`.
    pub depth: u32,
    /// Continue an existing child session instead of creating a new one.
    pub resume_session_id: Option<String>,
}

/// The immediate answer to a spawn. The child keeps running after this is
/// returned.
#[derive(Debug, Clone)]
pub struct SubagentHandle {
    pub session_id: String,
}

/// The host capability the `subagent` tool calls. It is object-safe so a
/// `ToolContext` can hold `Arc<dyn SubagentHost>` without knowing the worker.
pub trait SubagentHost: Send + Sync {
    /// Create or resume a child and start it in the background. This returns
    /// before the child has done any work.
    fn spawn(&self, request: SubagentRequest) -> Result<SubagentHandle>;

    /// Ask a child to stop. Returns whether a matching child was running.
    fn cancel(&self, session_id: &str) -> bool;

    /// Ask every running child to stop. The default keeps simple test hosts
    /// working; the worker overrides it to cancel a session's children.
    fn cancel_all(&self) -> usize {
        0
    }

    /// The configured nesting limit. A context at this depth may not spawn.
    fn max_depth(&self) -> u32 {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_run_end_reason_has_one_overview_state() {
        assert_eq!(
            SubagentState::from_run_end("done"),
            SubagentState::Completed
        );
        assert_eq!(
            SubagentState::from_run_end("hook"),
            SubagentState::Completed
        );
        assert_eq!(
            SubagentState::from_run_end("terminated"),
            SubagentState::Completed
        );
        assert_eq!(
            SubagentState::from_run_end("steering"),
            SubagentState::Completed
        );
        // A run that hit its turn limit did not complete its task. The
        // manager's background envelope uses this same mapping, so the event
        // and the row cannot disagree.
        assert_eq!(SubagentState::from_run_end("limit"), SubagentState::Failed);
        assert_eq!(SubagentState::from_run_end("error"), SubagentState::Failed);
        assert_eq!(
            SubagentState::from_run_end("truncated"),
            SubagentState::Failed
        );
        assert_eq!(
            SubagentState::from_run_end("aborted"),
            SubagentState::Cancelled
        );
        assert_eq!(SubagentState::from_run_end(""), SubagentState::Unknown);
    }

    #[test]
    fn event_states_and_run_ends_agree_on_the_terminal_words() {
        assert_eq!(
            SubagentState::from_event_state("started"),
            SubagentState::Running
        );
        assert_eq!(
            SubagentState::from_event_state("completed"),
            SubagentState::Completed
        );
        assert_eq!(
            SubagentState::from_event_state("cancelled"),
            SubagentState::Cancelled
        );
        assert_eq!(
            SubagentState::from_event_state("error"),
            SubagentState::Failed
        );
        assert_eq!(
            SubagentState::from_event_state("failed"),
            SubagentState::Failed
        );
        assert_eq!(
            SubagentState::from_event_state("anything"),
            SubagentState::Unknown
        );
        assert!(SubagentState::Queued.is_active());
        assert!(SubagentState::Running.is_active());
        assert!(!SubagentState::Failed.is_active());
    }
}
