//! Project and session tools over the shared runtime registry.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};

use intron_core::project::ProjectRegistry;
use intron_core::session::Session;
use intron_core::session_index::SessionIndex;
use intron_core::tool::{ToolContext, ToolExecutor, ToolRegistry, ToolResult, ToolSpec};

#[derive(Debug, Clone)]
pub struct Focus {
    pub project_id: String,
    pub session_id: String,
}

#[derive(Clone)]
pub struct RuntimeState {
    pub projects: Arc<Mutex<ProjectRegistry>>,
    pub sessions: Arc<Mutex<SessionIndex>>,
    pub focus: Arc<Mutex<Focus>>,
    /// The directory the session was started in. It is the relative root
    /// unless a registered project is explicitly focused.
    pub root: PathBuf,
}

impl RuntimeState {
    pub fn new(
        projects: Arc<Mutex<ProjectRegistry>>,
        sessions: Arc<Mutex<SessionIndex>>,
        focus: Focus,
        root: PathBuf,
    ) -> Self {
        Self {
            projects,
            sessions,
            focus: Arc::new(Mutex::new(focus)),
            root,
        }
    }

    pub fn current_dir(&self) -> PathBuf {
        let focus = self
            .focus
            .lock()
            .map(|focus| focus.clone())
            .unwrap_or(Focus {
                project_id: "scratchpad".to_string(),
                session_id: String::new(),
            });
        // Scratchpad is the absence of a project. The session directory is the
        // default root; only an explicitly focused registered project overrides it.
        if focus.project_id == "scratchpad" {
            return self.root.clone();
        }
        let projects = self.projects.lock().ok();
        projects
            .as_deref()
            .and_then(|projects| projects.get(&focus.project_id))
            .and_then(|project| project.root().map(Path::to_path_buf))
            .unwrap_or_else(|| self.root.clone())
    }

    pub fn cwd_override(&self) -> Arc<dyn Fn() -> PathBuf + Send + Sync> {
        let state = self.clone();
        Arc::new(move || state.current_dir())
    }

    /// Move the focused session without touching its project. The TUI calls
    /// this after a real session handoff so session tools agree with what is
    /// on screen; it is not a substitute for switching the worker's session.
    pub fn set_focus_session(&self, session_id: &str) {
        if let Ok(mut focus) = self.focus.lock() {
            focus.session_id = session_id.to_string();
        }
    }
}

pub struct ProjectListTool(pub RuntimeState);
pub struct ProjectRegisterTool(pub RuntimeState);
pub struct ProjectUnregisterTool(pub RuntimeState);
pub struct ProjectFocusTool(pub RuntimeState);
pub struct SessionListTool(pub RuntimeState);
pub struct SessionNewTool(pub RuntimeState);
pub struct SessionFocusTool(pub RuntimeState);
pub struct SessionMoveTool(pub RuntimeState);

fn spec(name: &str, description: &str, parameters: Value) -> ToolSpec {
    ToolSpec::new(name, description, parameters).group("project")
}

#[async_trait]
impl ToolExecutor for ProjectListTool {
    fn spec(&self) -> &ToolSpec {
        static ONCE: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| {
            spec(
                "project_list",
                "List projects, roots, session counts and the focused project.",
                json!({"type": "object", "properties": {}, "required": []}),
            )
        })
    }

    async fn execute(&self, _ctx: &ToolContext, _id: &str, _args: Value) -> ToolResult {
        let projects = match self.0.projects.lock() {
            Ok(projects) => projects,
            Err(_) => return ToolResult::error("project_list: registry poisoned"),
        };
        let focus = self
            .0
            .focus
            .lock()
            .map(|focus| focus.project_id.clone())
            .unwrap_or_default();
        let sessions = self.0.sessions.lock().ok();
        let mut out = String::new();
        for project in &projects.projects {
            let count = sessions
                .as_deref()
                .map(|sessions| {
                    sessions
                        .sessions
                        .iter()
                        .filter(|session| session.project_id == project.id)
                        .count()
                })
                .unwrap_or(0);
            let marker = if project.id == focus { "*" } else { "-" };
            out.push_str(&format!(
                "{marker} {} ({}) — {} session(s)\n",
                project.id, project.name, count
            ));
            for root in &project.roots {
                out.push_str(&format!("    {}\n", root.display()));
            }
        }
        ToolResult::text(out)
    }
}

#[async_trait]
impl ToolExecutor for ProjectRegisterTool {
    fn spec(&self) -> &ToolSpec {
        static ONCE: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| {
            spec(
                "project_register",
                "Register or replace a project with one or more roots.",
                json!({
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "name": {"type": "string"},
                        "roots": {"type": "array", "items": {"type": "string"}}
                    },
                    "required": ["id", "roots"]
                }),
            )
        })
    }

    async fn execute(&self, _ctx: &ToolContext, _id: &str, args: Value) -> ToolResult {
        let Some(id) = args.get("id").and_then(|value| value.as_str()) else {
            return ToolResult::error("project_register: missing id");
        };
        let name = args
            .get("name")
            .and_then(|value| value.as_str())
            .unwrap_or(id);
        let roots: Vec<PathBuf> = args
            .get("roots")
            .and_then(|value| value.as_array())
            .map(|roots| {
                roots
                    .iter()
                    .filter_map(|root| root.as_str().map(PathBuf::from))
                    .collect()
            })
            .unwrap_or_default();
        if roots.is_empty() {
            return ToolResult::error("project_register: roots is empty");
        }
        let Ok(mut projects) = self.0.projects.lock() else {
            return ToolResult::error("project_register: registry poisoned");
        };
        let project = projects.register(id, name, roots);
        if let Err(error) = projects.save() {
            return ToolResult::error(format!("project_register: {error}"));
        }
        ToolResult::text(format!("registered {}", project.id))
            .with_details(serde_json::to_value(project).unwrap_or(Value::Null))
    }
}

#[async_trait]
impl ToolExecutor for ProjectUnregisterTool {
    fn spec(&self) -> &ToolSpec {
        static ONCE: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| {
            spec(
                "project_unregister",
                "Remove a project from the registry; directories stay.",
                json!({"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}),
            )
        })
    }

    async fn execute(&self, _ctx: &ToolContext, _id: &str, args: Value) -> ToolResult {
        let Some(id) = args.get("id").and_then(|value| value.as_str()) else {
            return ToolResult::error("project_unregister: missing id");
        };
        let Ok(mut projects) = self.0.projects.lock() else {
            return ToolResult::error("project_unregister: registry poisoned");
        };
        let removed = projects.unregister(id);
        if removed && let Err(error) = projects.save() {
            return ToolResult::error(format!("project_unregister: {error}"));
        }
        ToolResult::text(if removed {
            format!("unregistered {id}")
        } else {
            format!("not registered or protected: {id}")
        })
    }
}

#[async_trait]
impl ToolExecutor for ProjectFocusTool {
    fn spec(&self) -> &ToolSpec {
        static ONCE: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| {
            spec(
                "project_focus",
                "Focus a project; relative tools use its root without chdir.",
                json!({"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}),
            )
        })
    }

    async fn execute(&self, _ctx: &ToolContext, _id: &str, args: Value) -> ToolResult {
        let Some(id) = args.get("id").and_then(|value| value.as_str()) else {
            return ToolResult::error("project_focus: missing id");
        };
        let known = self
            .0
            .projects
            .lock()
            .map(|projects| projects.get(id).is_some())
            .unwrap_or(false);
        if !known {
            return ToolResult::error(format!("project_focus: no such project: {id}"));
        }
        if let Ok(mut focus) = self.0.focus.lock() {
            focus.project_id = id.to_string();
        }
        ToolResult::text(format!("focused {id}"))
    }
}

#[async_trait]
impl ToolExecutor for SessionListTool {
    fn spec(&self) -> &ToolSpec {
        static ONCE: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| {
            spec(
                "session_list",
                "List sessions in the central overview, optionally for one project.",
                json!({"type": "object", "properties": {"project": {"type": "string"}}, "required": []}),
            )
        })
    }

    async fn execute(&self, _ctx: &ToolContext, _id: &str, args: Value) -> ToolResult {
        let project = args.get("project").and_then(|value| value.as_str());
        let Ok(sessions) = self.0.sessions.lock() else {
            return ToolResult::error("session_list: index poisoned");
        };
        let mut out = String::new();
        for info in sessions.list() {
            if let Some(project) = project
                && info.project_id != project
            {
                continue;
            }
            out.push_str(&format!(
                "{}  {}  {}\n",
                info.id, info.project_id, info.title
            ));
        }
        ToolResult::text(out)
    }
}

#[async_trait]
impl ToolExecutor for SessionNewTool {
    fn spec(&self) -> &ToolSpec {
        static ONCE: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| {
            spec(
                "session_new",
                "Create a session in a project (default: the focused project).",
                json!({"type": "object", "properties": {"project": {"type": "string"}}, "required": []}),
            )
        })
    }

    async fn execute(&self, ctx: &ToolContext, _id: &str, args: Value) -> ToolResult {
        let project = args
            .get("project")
            .and_then(|value| value.as_str())
            .map(str::to_string)
            .or_else(|| {
                self.0
                    .focus
                    .lock()
                    .ok()
                    .map(|focus| focus.project_id.clone())
            })
            .unwrap_or_else(|| "scratchpad".to_string());
        let cwd = self.0.current_dir();
        let Ok(mut sessions) = self.0.sessions.lock() else {
            return ToolResult::error("session_new: index poisoned");
        };
        let info = sessions.create(project, cwd.clone());
        if let Err(error) = sessions.save() {
            return ToolResult::error(format!("session_new: {error}"));
        }
        let path = SessionIndex::path_for(&info.id);
        if let Err(error) = Session::create(&path, info.id.clone(), cwd.display().to_string()) {
            return ToolResult::error(format!("session_new: {error}"));
        }
        let _ = ctx;
        ToolResult::text(format!("created {} at {}", info.id, path.display()))
            .with_details(json!({"id": info.id, "file": path}))
    }
}

#[async_trait]
impl ToolExecutor for SessionFocusTool {
    fn spec(&self) -> &ToolSpec {
        static ONCE: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| {
            spec(
                "session_focus",
                "Focus a session and its owning project.",
                json!({"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}),
            )
        })
    }

    async fn execute(&self, _ctx: &ToolContext, _id: &str, args: Value) -> ToolResult {
        let Some(id) = args.get("id").and_then(|value| value.as_str()) else {
            return ToolResult::error("session_focus: missing id");
        };
        let project = self
            .0
            .sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(id).map(|info| info.project_id.clone()));
        let Some(project) = project else {
            return ToolResult::error(format!("session_focus: no such session: {id}"));
        };
        if let Ok(mut focus) = self.0.focus.lock() {
            focus.project_id = project;
            focus.session_id = id.to_string();
        }
        ToolResult::text(format!("focused session {id}"))
    }
}

#[async_trait]
impl ToolExecutor for SessionMoveTool {
    fn spec(&self) -> &ToolSpec {
        static ONCE: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| {
            spec(
                "session_move",
                "Move a session to another project, Scratchpad included.",
                json!({
                    "type": "object",
                    "properties": {"id": {"type": "string"}, "project": {"type": "string"}},
                    "required": ["id", "project"]
                }),
            )
        })
    }

    async fn execute(&self, _ctx: &ToolContext, _id: &str, args: Value) -> ToolResult {
        let (Some(id), Some(project)) = (
            args.get("id").and_then(|value| value.as_str()),
            args.get("project").and_then(|value| value.as_str()),
        ) else {
            return ToolResult::error("session_move: needs id and project");
        };
        let known = self
            .0
            .projects
            .lock()
            .map(|projects| projects.get(project).is_some())
            .unwrap_or(false);
        if !known {
            return ToolResult::error(format!("session_move: no such project: {project}"));
        }
        let Ok(mut sessions) = self.0.sessions.lock() else {
            return ToolResult::error("session_move: index poisoned");
        };
        let moved = sessions.move_to(id, project);
        if moved && let Err(error) = sessions.save() {
            return ToolResult::error(format!("session_move: {error}"));
        }
        ToolResult::text(if moved {
            format!("moved {id} to {project}")
        } else {
            format!("no such session: {id}")
        })
    }
}

pub fn register(registry: &ToolRegistry, state: RuntimeState) {
    registry.register(Arc::new(ProjectListTool(state.clone())));
    registry.register(Arc::new(ProjectRegisterTool(state.clone())));
    registry.register(Arc::new(ProjectUnregisterTool(state.clone())));
    registry.register(Arc::new(ProjectFocusTool(state.clone())));
    registry.register(Arc::new(SessionListTool(state.clone())));
    registry.register(Arc::new(SessionNewTool(state.clone())));
    registry.register(Arc::new(SessionFocusTool(state.clone())));
    registry.register(Arc::new(SessionMoveTool(state)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use intron_core::session_index::SessionIndex;

    fn runtime(root: &Path, project: &str) -> RuntimeState {
        let mut projects = ProjectRegistry::default();
        projects.ensure_scratchpad();
        projects.register("proj", "Project", vec![PathBuf::from("/tmp/project-root")]);
        RuntimeState::new(
            Arc::new(Mutex::new(projects)),
            Arc::new(Mutex::new(SessionIndex::default())),
            Focus {
                project_id: project.to_string(),
                session_id: "s1".to_string(),
            },
            root.to_path_buf(),
        )
    }

    #[test]
    fn scratchpad_resolves_to_the_session_directory() {
        let runtime = runtime(Path::new("/tmp/session-root"), "scratchpad");
        assert_eq!(runtime.current_dir(), PathBuf::from("/tmp/session-root"));
    }

    #[test]
    fn a_focused_project_resolves_to_its_root() {
        let runtime = runtime(Path::new("/tmp/session-root"), "proj");
        assert_eq!(runtime.current_dir(), PathBuf::from("/tmp/project-root"));
    }

    #[test]
    fn a_missing_project_falls_back_to_the_session_directory() {
        let runtime = runtime(Path::new("/tmp/session-root"), "gone");
        assert_eq!(runtime.current_dir(), PathBuf::from("/tmp/session-root"));
    }
}
