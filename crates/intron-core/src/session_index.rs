use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config;
use crate::error::Result;
use crate::message::now_iso8601;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    #[serde(rename = "projectId")]
    pub project_id: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    pub title: String,
    #[serde(rename = "startDirectory")]
    pub start_directory: PathBuf,
    /// The session that spawned this one, for a child session.
    #[serde(rename = "parentId", default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// The subagent profile, when this session is a child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The short label the parent gave this child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The child's effective model at spawn, so an inactive row and a session
    /// switch use the same model instead of guessing from the parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The child's effective reasoning effort at spawn. `Some` with no model
    /// would be meaningless; a child created before this field simply inherits
    /// the current model and effort when it is opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// The navigation index, separate from the transcript files.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionIndex {
    #[serde(default)]
    pub sessions: Vec<SessionInfo>,
}

impl SessionIndex {
    pub fn load() -> Result<Self> {
        let Ok(text) = std::fs::read_to_string(config::session_index_file()) else {
            return Ok(Self::default());
        };
        Ok(serde_json::from_str(&text)?)
    }

    pub fn save(&self) -> Result<()> {
        crate::config::ensure_layout()?;
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(config::session_index_file(), format!("{text}\n"))?;
        Ok(())
    }

    pub fn create(
        &mut self,
        project_id: impl Into<String>,
        start_directory: PathBuf,
    ) -> SessionInfo {
        let id = crate::util::new_session_id();
        let now = now_iso8601();
        let info = SessionInfo {
            id,
            project_id: project_id.into(),
            created_at: now.clone(),
            updated_at: now,
            title: "new session".to_string(),
            start_directory,
            parent_id: None,
            agent: None,
            description: None,
            model: None,
            effort: None,
        };
        self.sessions.push(info.clone());
        info
    }

    /// Record the resolved model and effort on a child after
    /// [`SessionIndex::create_child`]. A child created before these fields
    /// existed keeps `None` and inherits the parent's selection when opened.
    pub fn set_child_model(&mut self, id: &str, model: &str, effort: Option<&str>) {
        if let Some(info) = self.sessions.iter_mut().find(|info| info.id == id) {
            info.model = Some(model.to_string());
            info.effort = effort.map(str::to_string);
        }
    }

    /// Add a child session to the index. The parent link is stored alongside
    /// the title so a later overview can group children without opening every
    /// transcript.
    pub fn create_child(
        &mut self,
        project_id: impl Into<String>,
        start_directory: PathBuf,
        parent_id: impl Into<String>,
        agent: impl Into<String>,
        description: impl Into<String>,
        title: impl Into<String>,
    ) -> SessionInfo {
        let id = crate::util::new_session_id();
        let now = now_iso8601();
        let info = SessionInfo {
            id,
            project_id: project_id.into(),
            created_at: now.clone(),
            updated_at: now,
            title: title.into(),
            start_directory,
            parent_id: Some(parent_id.into()),
            agent: Some(agent.into()),
            description: Some(description.into()),
            model: None,
            effort: None,
        };
        self.sessions.push(info.clone());
        info
    }

    pub fn touch(&mut self, id: &str, title: Option<&str>) {
        if let Some(info) = self.sessions.iter_mut().find(|info| info.id == id) {
            info.updated_at = now_iso8601();
            if let Some(title) = title {
                info.title = crate::util::shorten(title, 60);
            }
        }
    }

    pub fn move_to(&mut self, id: &str, project_id: &str) -> bool {
        if let Some(info) = self.sessions.iter_mut().find(|info| info.id == id) {
            info.project_id = project_id.to_string();
            info.updated_at = now_iso8601();
            true
        } else {
            false
        }
    }

    pub fn get(&self, id: &str) -> Option<&SessionInfo> {
        self.sessions.iter().find(|info| info.id == id)
    }

    /// The direct children of `parent_id`, oldest first. The index is the
    /// source of identity and history; live state belongs to the subagent
    /// manager, not to this file.
    pub fn children(&self, parent_id: &str) -> Vec<&SessionInfo> {
        let mut children: Vec<_> = self
            .sessions
            .iter()
            .filter(|info| info.parent_id.as_deref() == Some(parent_id))
            .collect();
        children.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        children
    }

    /// Every descendant of `root_id` with its depth below the root (direct
    /// children are depth 1), shallowest first. The parent chain is the only
    /// tree the index stores; a malformed cycle is visited once, not forever.
    pub fn descendants(&self, root_id: &str) -> Vec<(u32, &SessionInfo)> {
        let mut descendants = Vec::new();
        let mut seen = std::collections::HashSet::new();
        seen.insert(root_id.to_string());
        let mut frontier = vec![(root_id.to_string(), 0u32)];
        let mut index = 0;
        while index < frontier.len() {
            let (parent_id, depth) = frontier[index].clone();
            index += 1;
            for child in self.children(&parent_id) {
                if !seen.insert(child.id.clone()) {
                    tracing::warn!("session index contains a parent cycle at {}", child.id);
                    continue;
                }
                descendants.push((depth + 1, child));
                frontier.push((child.id.clone(), depth + 1));
            }
        }
        descendants
    }

    pub fn list(&self) -> Vec<&SessionInfo> {
        let mut sessions: Vec<_> = self.sessions.iter().collect();
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        sessions
    }

    pub fn path_for(id: &str) -> PathBuf {
        config::sessions_dir().join(format!("{id}.jsonl"))
    }
}
