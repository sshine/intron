//! Who owns a registration, and for how long.
//!
//! A registration is not just "from init" or "from a plugin". It belongs to a
//! scope, and clearing a scope removes everything it owns. Scopes nest:
//! `Init` outlives everything, a `Plugin` lives until a reload, an `Agent`
//! lives until that agent ends, and a `Turn` is cleaned up when the agent run
//! that opened it finishes. A turn belongs to its agent, so clearing the agent
//! clears its turns too.
//!
//! The root conversation agent uses the session id as its agent id. A child
//! agent has its own id, so its registrations never touch the parent's.

use std::fmt;

/// The lifetime a registration belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// `init.scm` and the boot defaults. Never cleared by a reload.
    Init,
    /// A plugin's setup. Cleared when that plugin is torn down or reloaded.
    Plugin(String),
    /// Everything one agent did. The root agent is the conversation; a child
    /// agent is a subagent with its own id.
    Agent(String),
    /// One agent run. Cleared on every exit, including an abort or an error.
    Turn { agent: String, turn: u64 },
}

impl Scope {
    pub fn init() -> Self {
        Self::Init
    }

    pub fn plugin(id: impl Into<String>) -> Self {
        Self::Plugin(id.into())
    }

    pub fn agent(id: impl Into<String>) -> Self {
        Self::Agent(id.into())
    }

    pub fn turn(agent: impl Into<String>, turn: u64) -> Self {
        Self::Turn {
            agent: agent.into(),
            turn,
        }
    }

    pub fn is_init(&self) -> bool {
        matches!(self, Self::Init)
    }

    pub fn is_plugin(&self) -> bool {
        matches!(self, Self::Plugin(_))
    }

    pub fn plugin_id(&self) -> Option<&str> {
        match self {
            Self::Plugin(id) => Some(id),
            _ => None,
        }
    }

    pub fn agent_id(&self) -> Option<&str> {
        match self {
            Self::Agent(id) => Some(id),
            Self::Turn { agent, .. } => Some(agent),
            _ => None,
        }
    }

    /// How specific the scope is: `Init` 0, `Plugin` 1, `Agent` 2, `Turn` 3.
    pub fn depth(&self) -> u8 {
        match self {
            Self::Init => 0,
            Self::Plugin(_) => 1,
            Self::Agent(_) => 2,
            Self::Turn { .. } => 3,
        }
    }

    /// Whether `self` owns `other`: the same scope, or an ancestor of it.
    ///
    /// `Init` owns only itself; an `Agent` owns its turns.
    pub fn owns(&self, other: &Scope) -> bool {
        match (self, other) {
            (Self::Init, Self::Init) => true,
            (Self::Plugin(a), Self::Plugin(b)) => a == b,
            (Self::Agent(a), Self::Agent(b)) => a == b,
            (Self::Agent(a), Self::Turn { agent, .. }) => a == agent,
            (Self::Turn { agent: a, turn: x }, Self::Turn { agent: b, turn: y }) => {
                a == b && x == y
            }
            _ => false,
        }
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Init => formatter.write_str("init"),
            Self::Plugin(id) => write!(formatter, "plugin:{id}"),
            Self::Agent(id) => write!(formatter, "agent:{id}"),
            Self::Turn { agent, turn } => write!(formatter, "turn:{agent}:{turn}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_owns_itself_and_its_descendants_only() {
        let init = Scope::init();
        let plugin = Scope::plugin("spinner");
        let agent = Scope::agent("a1");
        let turn = Scope::turn("a1", 7);

        assert!(init.owns(&init));
        assert!(!init.owns(&plugin));
        assert!(plugin.owns(&plugin));
        assert!(!plugin.owns(&init));
        assert!(agent.owns(&agent));
        assert!(agent.owns(&turn), "an agent clears its turns");
        assert!(!turn.owns(&agent));
        assert!(!agent.owns(&Scope::turn("a2", 7)));
        assert!(!agent.owns(&plugin));
        assert!(turn.owns(&Scope::turn("a1", 7)));
        assert!(!turn.owns(&Scope::turn("a1", 8)));
    }

    #[test]
    fn depth_orders_the_hierarchy() {
        assert!(Scope::init().depth() < Scope::plugin("p").depth());
        assert!(Scope::plugin("p").depth() < Scope::agent("a").depth());
        assert!(Scope::agent("a").depth() < Scope::turn("a", 1).depth());
    }

    #[test]
    fn display_is_a_flat_tag() {
        assert_eq!(Scope::init().to_string(), "init");
        assert_eq!(Scope::plugin("p").to_string(), "plugin:p");
        assert_eq!(Scope::agent("a").to_string(), "agent:a");
        assert_eq!(Scope::turn("a", 3).to_string(), "turn:a:3");
    }
}
