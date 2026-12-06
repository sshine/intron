//! Who owns a registration, and for how long.
//!
//! A registration is not just "from init" or "from a plugin". It belongs to a
//! scope, and clearing a scope removes everything it owns. Scopes nest:
//! `Init` outlives everything, a `Plugin` lives until a reload, a `Session`
//! lives until the session ends, and a `Turn` is cleaned up when the agent run
//! that opened it finishes. A turn belongs to its session, so clearing the
//! session clears its turns too.

use std::fmt;

/// The lifetime a registration belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// `init.scm` and the boot defaults. Never cleared by a reload.
    Init,
    /// A plugin's setup. Cleared when that plugin is torn down or reloaded.
    Plugin(String),
    /// Everything the user or the agent did during one conversation.
    Session(String),
    /// One agent run. Cleared on every exit, including an abort or an error.
    Turn { session: String, turn: u64 },
}

impl Scope {
    pub fn init() -> Self {
        Self::Init
    }

    pub fn plugin(id: impl Into<String>) -> Self {
        Self::Plugin(id.into())
    }

    pub fn session(id: impl Into<String>) -> Self {
        Self::Session(id.into())
    }

    pub fn turn(session: impl Into<String>, turn: u64) -> Self {
        Self::Turn {
            session: session.into(),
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

    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Session(id) => Some(id),
            Self::Turn { session, .. } => Some(session),
            _ => None,
        }
    }

    /// How specific the scope is: `Init` 0, `Plugin` 1, `Session` 2, `Turn` 3.
    pub fn depth(&self) -> u8 {
        match self {
            Self::Init => 0,
            Self::Plugin(_) => 1,
            Self::Session(_) => 2,
            Self::Turn { .. } => 3,
        }
    }

    /// Whether `self` owns `other`: the same scope, or an ancestor of it.
    ///
    /// `Init` owns only itself; a `Session` owns its turns.
    pub fn owns(&self, other: &Scope) -> bool {
        match (self, other) {
            (Self::Init, Self::Init) => true,
            (Self::Plugin(a), Self::Plugin(b)) => a == b,
            (Self::Session(a), Self::Session(b)) => a == b,
            (Self::Session(a), Self::Turn { session, .. }) => a == session,
            (
                Self::Turn {
                    session: a,
                    turn: x,
                },
                Self::Turn {
                    session: b,
                    turn: y,
                },
            ) => a == b && x == y,
            _ => false,
        }
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Init => formatter.write_str("init"),
            Self::Plugin(id) => write!(formatter, "plugin:{id}"),
            Self::Session(id) => write!(formatter, "session:{id}"),
            Self::Turn { session, turn } => write!(formatter, "turn:{session}:{turn}"),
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
        let session = Scope::session("s1");
        let turn = Scope::turn("s1", 7);

        assert!(init.owns(&init));
        assert!(!init.owns(&plugin));
        assert!(plugin.owns(&plugin));
        assert!(!plugin.owns(&init));
        assert!(session.owns(&session));
        assert!(session.owns(&turn), "a session clears its turns");
        assert!(!turn.owns(&session));
        assert!(!session.owns(&Scope::turn("s2", 7)));
        assert!(!session.owns(&plugin));
        assert!(turn.owns(&Scope::turn("s1", 7)));
        assert!(!turn.owns(&Scope::turn("s1", 8)));
    }

    #[test]
    fn depth_orders_the_hierarchy() {
        assert!(Scope::init().depth() < Scope::plugin("p").depth());
        assert!(Scope::plugin("p").depth() < Scope::session("s").depth());
        assert!(Scope::session("s").depth() < Scope::turn("s", 1).depth());
    }

    #[test]
    fn display_is_a_flat_tag() {
        assert_eq!(Scope::init().to_string(), "init");
        assert_eq!(Scope::plugin("p").to_string(), "plugin:p");
        assert_eq!(Scope::session("s").to_string(), "session:s");
        assert_eq!(Scope::turn("s", 3).to_string(), "turn:s:3");
    }
}
