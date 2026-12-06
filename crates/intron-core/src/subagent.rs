//! The contract between the `subagent` tool and the process that owns child
//! sessions.
//!
//! A spawn is deliberately synchronous and immediate: it creates or resumes a
//! child session, starts its work on a background task, and returns the child
//! id. The tool result is not the child's answer; the answer arrives later as a
//! `<background-result>` message in the parent session.

use std::path::PathBuf;

use crate::error::Result;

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
