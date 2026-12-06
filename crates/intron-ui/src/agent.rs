//! The display-only agent catalog behind the composer statusline.
//!
//! An agent is a label for now: the catalog exists so the statusline can say
//! which agent a session is running as, and so the async-subagent work has one
//! place to supply a session's real agent id. Per-agent tools, models and
//! permissions deliberately do not live here yet; a full profile belongs with
//! that work rather than in a UI label list.

use intron_core::settings::{DEFAULT_AGENT, DEFAULT_AGENTS};

/// The default catalog plus any configured extras, in display order.
///
/// `DEFAULT_AGENTS` always come first because they are the two OpenCode
/// defaults a fresh install expects. A configured name that duplicates one of
/// them (case-insensitively) is dropped; an empty name is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCatalog {
    names: Vec<String>,
    current: String,
}

impl Default for AgentCatalog {
    fn default() -> Self {
        Self::new(Vec::new(), None)
    }
}

impl AgentCatalog {
    /// Build a catalog from the persisted extras and the selected name.
    pub fn new(configured: Vec<String>, current: Option<&str>) -> Self {
        let mut names: Vec<String> = DEFAULT_AGENTS
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        for name in configured {
            let name = name.trim();
            if !name.is_empty() && !names.iter().any(|known| known.eq_ignore_ascii_case(name)) {
                names.push(name.to_string());
            }
        }
        let current = current
            .and_then(|current| {
                names
                    .iter()
                    .find(|known| known.eq_ignore_ascii_case(current.trim()))
                    .cloned()
            })
            .unwrap_or_else(|| DEFAULT_AGENT.to_string());
        Self { names, current }
    }

    /// The catalog in display order.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The active agent label.
    pub fn current(&self) -> &str {
        &self.current
    }

    /// Select one of the catalog names, case-insensitively. Unknown names are
    /// rejected so the statusline never shows a label no picker would offer.
    pub fn select(&mut self, name: &str) -> Option<String> {
        let name = name.trim();
        let canonical = self
            .names
            .iter()
            .find(|known| known.eq_ignore_ascii_case(name))?
            .clone();
        self.current = canonical.clone();
        Some(canonical)
    }

    /// Refresh from persisted settings after a `,set agent` or a reload. The
    /// catalog keeps its configured extras and repairs an unknown current.
    pub fn refresh(&mut self, configured: Vec<String>, current: Option<&str>) {
        *self = Self::new(configured, current);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_catalog_is_build_and_plan_with_build_selected() {
        let catalog = AgentCatalog::default();
        assert_eq!(catalog.names(), ["Build", "Plan"]);
        assert_eq!(catalog.current(), "Build");
    }

    #[test]
    fn an_empty_or_missing_selection_repairs_to_build() {
        assert_eq!(AgentCatalog::new(Vec::new(), None).current(), "Build");
        assert_eq!(AgentCatalog::new(Vec::new(), Some("  ")).current(), "Build");
        assert_eq!(
            AgentCatalog::new(Vec::new(), Some("Missing")).current(),
            "Build"
        );
    }

    #[test]
    fn configured_extras_follow_the_defaults_without_duplicates() {
        let catalog = AgentCatalog::new(
            vec![
                "plan".to_string(),
                "Review".to_string(),
                "build".to_string(),
                String::new(),
            ],
            Some("review"),
        );
        assert_eq!(catalog.names(), ["Build", "Plan", "Review"]);
        assert_eq!(catalog.current(), "Review");
    }

    #[test]
    fn selection_is_case_insensitive_and_rejects_unknown_names() {
        let mut catalog = AgentCatalog::default();
        assert_eq!(catalog.select("plan").as_deref(), Some("Plan"));
        assert_eq!(catalog.current(), "Plan");
        assert_eq!(catalog.select("nope"), None);
        assert_eq!(
            catalog.current(),
            "Plan",
            "a failed selection changes nothing"
        );
    }
}
