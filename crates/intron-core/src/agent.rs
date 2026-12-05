use crate::message::Message;

/// A run's exit vocabulary. Every run names why it stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEndReason {
    Done,
    Limit,
    Error,
    Aborted,
    Terminated,
    Hook,
    Truncated,
    Steering,
}

impl RunEndReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Limit => "limit",
            Self::Error => "error",
            Self::Aborted => "aborted",
            Self::Terminated => "terminated",
            Self::Hook => "hook",
            Self::Truncated => "truncated",
            Self::Steering => "steering",
        }
    }

    pub fn phrase(&self) -> &'static str {
        match self {
            Self::Done => "finished",
            Self::Limit => "ran out of autonomy",
            Self::Error => "stopped on an error",
            Self::Aborted => "aborted",
            Self::Terminated => "the tools ended the run",
            Self::Hook => "a hook ended the run",
            Self::Truncated => "the response was truncated",
            Self::Steering => "steered",
        }
    }
}

/// The messages and tool scope for one run. A `None` tool list means "whatever
/// is registered at request time", which is what makes a mid-run registration
/// visible on the next turn.
#[derive(Debug, Clone)]
pub struct AgentContext {
    pub messages: Vec<Message>,
    pub tools: Option<Vec<String>>,
}

impl AgentContext {
    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            messages,
            tools: None,
        }
    }

    pub fn with_tools(mut self, tools: Vec<String>) -> Self {
        self.tools = Some(tools);
        self
    }
}
