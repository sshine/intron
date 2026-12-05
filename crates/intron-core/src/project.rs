use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config;
use crate::error::Result;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub roots: Vec<PathBuf>,
}

impl Project {
    pub fn root(&self) -> Option<&Path> {
        self.roots.first().map(PathBuf::as_path)
    }
}

/// The central project registry. Scratchpad is always present and cannot be
/// removed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectRegistry {
    #[serde(default)]
    pub projects: Vec<Project>,
}

impl ProjectRegistry {
    pub fn load() -> Result<Self> {
        let path = config::projects_file();
        let Ok(text) = std::fs::read_to_string(path) else {
            let mut registry = Self::default();
            registry.ensure_scratchpad();
            return Ok(registry);
        };
        let mut registry: Self = serde_json::from_str(&text)?;
        registry.ensure_scratchpad();
        Ok(registry)
    }

    pub fn save(&self) -> Result<()> {
        crate::config::ensure_layout()?;
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(config::projects_file(), format!("{text}\n"))?;
        Ok(())
    }

    pub fn ensure_scratchpad(&mut self) {
        if self
            .projects
            .iter()
            .any(|project| project.id == "scratchpad")
        {
            return;
        }
        self.projects.insert(
            0,
            Project {
                id: "scratchpad".to_string(),
                name: "Scratchpad".to_string(),
                roots: vec![config::scratchpad_dir()],
            },
        );
    }

    pub fn register(
        &mut self,
        id: impl Into<String>,
        name: impl Into<String>,
        roots: Vec<PathBuf>,
    ) -> Project {
        let project = Project {
            id: id.into(),
            name: name.into(),
            roots,
        };
        if let Some(slot) = self.projects.iter_mut().find(|item| item.id == project.id) {
            *slot = project.clone();
        } else {
            self.projects.push(project.clone());
        }
        project
    }

    pub fn unregister(&mut self, id: &str) -> bool {
        if id == "scratchpad" {
            return false;
        }
        let before = self.projects.len();
        self.projects.retain(|project| project.id != id);
        self.projects.len() != before
    }

    pub fn get(&self, id: &str) -> Option<&Project> {
        self.projects.iter().find(|project| project.id == id)
    }

    /// The registered project with the longest root containing `cwd`.
    pub fn discover(&self, cwd: &Path) -> Option<&Project> {
        self.projects
            .iter()
            .filter(|project| project.id != "scratchpad")
            .flat_map(|project| {
                project
                    .roots
                    .iter()
                    .filter(|root| cwd.starts_with(root))
                    .map(move |root| (root.as_os_str().len(), project))
            })
            .max_by_key(|(length, _)| *length)
            .map(|(_, project)| project)
    }

    pub fn scratchpad(&self) -> &Project {
        self.projects
            .iter()
            .find(|project| project.id == "scratchpad")
            .expect("scratchpad is always present")
    }
}
