//! Built-in tools. The eval and skill-specific tools live where their state
//! lives; everything here is filesystem, process or network work.

pub mod runtime;
pub mod subagent;
pub mod websearch;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use intron_core::skill::SkillSet;
use intron_core::tool::{ToolContext, ToolExecutor, ToolRegistry, ToolResult, ToolSpec};

const MAX_BASH_BYTES: usize = 65_536;
/// Per-stream capture ceiling. The pipes must be drained while the child runs;
/// reading only after `wait` deadlocks a command that fills a pipe buffer.
/// Capturing at most this much keeps a chatty command from eating all memory.
const MAX_CAPTURE_BYTES: u64 = 1024 * 1024;

pub struct ReadTool;
pub struct WriteTool;
pub struct EditTool;
pub struct BashTool;

#[async_trait]
impl ToolExecutor for ReadTool {
    fn spec(&self) -> &ToolSpec {
        static SPEC: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        SPEC.get_or_init(|| {
            ToolSpec::new(
                "read",
                "Read a text file. Relative paths are resolved against the focused project root.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "offset": {"type": "number", "description": "1-based first line (default 1)"},
                        "limit": {"type": "number", "description": "maximum lines (default 2000)"}
                    },
                    "required": ["path"]
                }),
            )
        })
    }

    async fn execute(&self, ctx: &ToolContext, _call_id: &str, args: Value) -> ToolResult {
        let Some(path) = args.get("path").and_then(|value| value.as_str()) else {
            return ToolResult::error("read: missing path");
        };
        let path = ctx.resolve(path);
        let offset = args
            .get("offset")
            .and_then(|value| value.as_u64())
            .unwrap_or(1)
            .max(1) as usize;
        let limit = args
            .get("limit")
            .and_then(|value| value.as_u64())
            .unwrap_or(2000)
            .max(1) as usize;
        if !path.exists() {
            return ToolResult::error(format!("read: no such file: {}", path.display()));
        }
        if path.is_dir() {
            return ToolResult::error(format!("read: is a directory: {}", path.display()));
        }
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(error) => return ToolResult::error(format!("read: {error}")),
        };
        if bytes.iter().take(1024).any(|byte| *byte == 0) {
            return ToolResult::error(format!("read: looks binary: {}", path.display()));
        }
        let text = String::from_utf8_lossy(&bytes);
        let selected: Vec<&str> = text.lines().skip(offset - 1).take(limit).collect();
        let total = text.lines().count();
        let mut out = selected.join("\n");
        if offset - 1 + selected.len() < total {
            out.push_str(&format!(
                "\n[showing lines {}-{} of {total}. Use offset={} to continue.]",
                offset,
                offset - 1 + selected.len(),
                offset + selected.len()
            ));
        }
        ctx.note_read(path.clone());
        ToolResult::text(out).with_details(json!({
            "path": path.display().to_string(),
            "lines": total,
            "shown": selected.len(),
        }))
    }
}

#[async_trait]
impl ToolExecutor for WriteTool {
    fn spec(&self) -> &ToolSpec {
        static SPEC: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        SPEC.get_or_init(|| {
            ToolSpec::new(
                "write",
                "Write a whole file. An existing file must be read first.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "content": {"type": "string"}
                    },
                    "required": ["path", "content"]
                }),
            )
        })
    }

    async fn execute(&self, ctx: &ToolContext, _call_id: &str, args: Value) -> ToolResult {
        let Some(path) = args.get("path").and_then(|value| value.as_str()) else {
            return ToolResult::error("write: missing path");
        };
        let Some(content) = args.get("content").and_then(|value| value.as_str()) else {
            return ToolResult::error("write: missing content");
        };
        let path = ctx.resolve(path);
        if path.exists() && !ctx.was_read(&path) {
            return ToolResult::error(format!("write: read {} before writing it", path.display()));
        }
        if let Some(parent) = path.parent()
            && let Err(error) = tokio::fs::create_dir_all(parent).await
        {
            return ToolResult::error(format!("write: {error}"));
        }
        match tokio::fs::write(&path, content).await {
            Ok(()) => {
                ctx.note_read(path.clone());
                ToolResult::text(format!(
                    "wrote {} bytes to {}",
                    content.len(),
                    path.display()
                ))
                .with_details(json!({"path": path.display().to_string(), "bytes": content.len()}))
            }
            Err(error) => ToolResult::error(format!("write: {error}")),
        }
    }
}

#[async_trait]
impl ToolExecutor for EditTool {
    fn spec(&self) -> &ToolSpec {
        static SPEC: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        SPEC.get_or_init(|| {
            ToolSpec::new(
                "edit",
                "Replace an exact string in a file that was read first.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "old_string": {"type": "string"},
                        "new_string": {"type": "string"},
                        "replace_all": {"type": "boolean"}
                    },
                    "required": ["path", "old_string", "new_string"]
                }),
            )
        })
    }

    async fn execute(&self, ctx: &ToolContext, _call_id: &str, args: Value) -> ToolResult {
        let Some(path) = args.get("path").and_then(|value| value.as_str()) else {
            return ToolResult::error("edit: missing path");
        };
        let Some(old) = args.get("old_string").and_then(|value| value.as_str()) else {
            return ToolResult::error("edit: missing old_string");
        };
        let Some(new) = args.get("new_string").and_then(|value| value.as_str()) else {
            return ToolResult::error("edit: missing new_string");
        };
        let replace_all = args
            .get("replace_all")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let path = ctx.resolve(path);
        if !path.exists() {
            return ToolResult::error(format!("edit: no such file: {}", path.display()));
        }
        if !ctx.was_read(&path) {
            return ToolResult::error(format!("edit: read {} before editing it", path.display()));
        }
        let text = match tokio::fs::read_to_string(&path).await {
            Ok(text) => text,
            Err(error) => return ToolResult::error(format!("edit: {error}")),
        };
        let matches = text.matches(old).count();
        if matches == 0 {
            return ToolResult::error("edit: old_string not found");
        }
        if matches > 1 && !replace_all {
            return ToolResult::error(format!(
                "edit: old_string matches {matches} times; pass replace_all"
            ));
        }
        let updated = if replace_all {
            text.replace(old, new)
        } else {
            text.replacen(old, new, 1)
        };
        match tokio::fs::write(&path, updated).await {
            Ok(()) => {
                ctx.note_read(path.clone());
                ToolResult::text(format!(
                    "replaced {} occurrence(s) in {}",
                    if replace_all { matches } else { 1 },
                    path.display()
                ))
                .with_details(json!({"path": path.display().to_string(), "replacements": if replace_all { matches } else { 1 }}))
            }
            Err(error) => ToolResult::error(format!("edit: {error}")),
        }
    }
}

#[async_trait]
impl ToolExecutor for BashTool {
    fn spec(&self) -> &ToolSpec {
        static SPEC: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        SPEC.get_or_init(|| {
            ToolSpec::new(
                "bash",
                "Run a shell command in the focused project root.",
                json!({
                    "type": "object",
                    "properties": {"command": {"type": "string"}},
                    "required": ["command"]
                }),
            )
        })
    }

    async fn execute(&self, ctx: &ToolContext, _call_id: &str, args: Value) -> ToolResult {
        let Some(command) = args.get("command").and_then(|value| value.as_str()) else {
            return ToolResult::error("bash: missing command");
        };
        let mut child = match tokio::process::Command::new("sh")
            .arg("-c")
            .arg(command)
            .current_dir(ctx.current_dir())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(child) => child,
            Err(error) => return ToolResult::error(format!("bash: {error}")),
        };
        // Drain both pipes while the child runs. Waiting first would deadlock
        // as soon as the command writes more than a pipe buffer: the child
        // blocks writing, so it never exits, so `wait` never returns.
        let stdout_task = tokio::spawn(read_capped(child.stdout.take()));
        let stderr_task = tokio::spawn(read_capped(child.stderr.take()));

        let status = tokio::select! {
            status = child.wait() => status,
            _ = wait_for_abort(ctx) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                return ToolResult::error("[aborted]");
            }
        };
        let status = match status {
            Ok(status) => status,
            Err(error) => return ToolResult::error(format!("bash: {error}")),
        };
        let mut output = stdout_task.await.unwrap_or_default();
        output.extend(stderr_task.await.unwrap_or_default());
        let text = cap_output(&String::from_utf8_lossy(&output));
        let mut result = ToolResult::text(text);
        if !status.success() {
            result
                .content
                .push_str(&format!("\nexit status {}", status.code().unwrap_or(-1)));
            result.is_error = true;
        }
        result.details = Some(json!({"exitStatus": status.code()}));
        result
    }
}

async fn wait_for_abort(ctx: &ToolContext) {
    loop {
        if ctx.abort() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Read one child pipe to the capture ceiling. Both pipes are drained
/// concurrently with `wait`, so the child never blocks on a full pipe buffer.
async fn read_capped<R>(pipe: Option<R>) -> Vec<u8>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;
    let Some(pipe) = pipe else {
        return Vec::new();
    };
    let mut buffer = Vec::new();
    let _ = pipe.take(MAX_CAPTURE_BYTES).read_to_end(&mut buffer).await;
    buffer
}

fn cap_output(text: &str) -> String {
    if text.len() <= MAX_BASH_BYTES {
        return text.to_string();
    }
    let head = &text[..MAX_BASH_BYTES / 2];
    let tail = &text[text.len() - MAX_BASH_BYTES / 2..];
    format!("{head}\n…[output truncated]…\n{tail}")
}

/// Skill tools share one discovered set.
#[derive(Clone)]
pub struct SkillTools {
    pub skills: Arc<std::sync::RwLock<SkillSet>>,
}

pub struct SkillLoadTool(pub SkillTools);
pub struct SkillListTool(pub SkillTools);
pub struct SkillReloadTool(pub SkillTools);

#[async_trait]
impl ToolExecutor for SkillLoadTool {
    fn spec(&self) -> &ToolSpec {
        static SPEC: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        SPEC.get_or_init(|| {
            ToolSpec::new(
                "skill_load",
                "Load one skill's instructions and directory.",
                json!({
                    "type": "object",
                    "properties": {"name": {"type": "string"}},
                    "required": ["name"]
                }),
            )
            .group("skill")
        })
    }

    async fn execute(&self, ctx: &ToolContext, _call_id: &str, args: Value) -> ToolResult {
        let Some(name) = args.get("name").and_then(|value| value.as_str()) else {
            return ToolResult::error("skill_load: missing name");
        };
        let skill = self
            .0
            .skills
            .read()
            .ok()
            .and_then(|skills| skills.get(name).cloned());
        let Some(skill) = skill else {
            return ToolResult::error(format!("skill_load: no such skill: {name}"));
        };
        match skill.body() {
            Ok(body) => {
                ctx.note_read(skill.path.clone());
                let mut out = format!("# {}\n\n{}\n\n", skill.name, body.trim());
                let bundled = skill.bundled_dirs();
                if !bundled.is_empty() {
                    out.push_str("Bundled:\n");
                    for (name, count) in bundled {
                        out.push_str(&format!(
                            "- {} ({count} entries) at {}\n",
                            name,
                            skill.directory.join(&name).display()
                        ));
                    }
                }
                ToolResult::text(out).with_details(json!({
                    "name": skill.name,
                    "directory": skill.directory.display().to_string(),
                }))
            }
            Err(error) => ToolResult::error(format!("skill_load: {error}")),
        }
    }
}

#[async_trait]
impl ToolExecutor for SkillListTool {
    fn spec(&self) -> &ToolSpec {
        static SPEC: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        SPEC.get_or_init(|| {
            ToolSpec::new(
                "skill_list",
                "List discovered skills and any diagnostics.",
                json!({"type": "object", "properties": {}, "required": []}),
            )
            .group("skill")
        })
    }

    async fn execute(&self, _ctx: &ToolContext, _call_id: &str, _args: Value) -> ToolResult {
        let Ok(skills) = self.0.skills.read() else {
            return ToolResult::error("skill_list: skills poisoned");
        };
        let mut out = String::new();
        for skill in &skills.skills {
            out.push_str(&format!(
                "{} — {} ({})\n",
                skill.name,
                skill.description,
                skill.directory.display()
            ));
        }
        for diagnostic in &skills.diagnostics {
            out.push_str(&format!("diagnostic: {diagnostic}\n"));
        }
        ToolResult::text(out)
    }
}

#[async_trait]
impl ToolExecutor for SkillReloadTool {
    fn spec(&self) -> &ToolSpec {
        static SPEC: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        SPEC.get_or_init(|| {
            ToolSpec::new(
                "skill_reload",
                "Re-discover skills from the current project.",
                json!({"type": "object", "properties": {}, "required": []}),
            )
            .group("skill")
        })
    }

    async fn execute(&self, ctx: &ToolContext, _call_id: &str, _args: Value) -> ToolResult {
        let fresh = SkillSet::discover(Path::new(&ctx.current_dir()));
        let count = fresh.skills.len();
        if let Ok(mut skills) = self.0.skills.write() {
            *skills = fresh;
        }
        ToolResult::text(format!("loaded {count} skill(s)"))
    }
}

/// Register the filesystem, process, web and skill tools.
pub fn register_defaults(registry: &ToolRegistry, cwd: &Path) -> SkillTools {
    registry.register(Arc::new(ReadTool));
    registry.register(Arc::new(WriteTool));
    registry.register(Arc::new(EditTool));
    registry.register(Arc::new(BashTool));
    registry.register(Arc::new(subagent::SubagentTool));
    registry.register(Arc::new(websearch::WebSearchTool));
    let state = SkillTools {
        skills: Arc::new(std::sync::RwLock::new(SkillSet::discover(cwd))),
    };
    registry.register(Arc::new(SkillLoadTool(state.clone())));
    registry.register(Arc::new(SkillListTool(state.clone())));
    registry.register(Arc::new(SkillReloadTool(state.clone())));
    state
}

pub fn project_root_from(cwd: &Path) -> PathBuf {
    cwd.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_tool_has_a_valid_schema_without_repairs() {
        let tools = ToolRegistry::new();
        register_defaults(&tools, Path::new("/tmp"));
        assert!(
            tools.invalid_tools().is_empty(),
            "{:?}",
            tools.invalid_tools()
        );
        assert!(
            tools.schema_warnings().is_empty(),
            "{:?}",
            tools.schema_warnings()
        );
        assert_eq!(tools.schemas().len(), tools.names().len());
    }

    /// A command whose output exceeds the OS pipe buffer must not deadlock.
    /// Before the pipes were drained alongside `wait`, this hung until the
    /// agent's tool timeout.
    #[tokio::test]
    async fn bash_drains_output_larger_than_a_pipe_buffer() {
        let ctx = ToolContext::new(std::env::temp_dir(), "test");
        let tool = BashTool;
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tool.execute(
                &ctx,
                "call",
                json!({"command": "head -c 262144 /dev/zero | tr '\\0' 'x'"}),
            ),
        )
        .await
        .expect("a large pipe must not deadlock the tool");
        assert!(!result.is_error, "{}", result.content);
        assert!(
            result.content.starts_with("xxxx"),
            "missing captured output"
        );
        assert!(
            result.content.contains("output truncated"),
            "the capture should still be capped"
        );
    }
}
