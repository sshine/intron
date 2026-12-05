use serde::{Deserialize, Serialize};

use crate::session::Entry;

/// Facts computed from a transcript whenever a recap is needed. The prose is
/// written separately by the model; these facts are always available.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecapFacts {
    pub prompts: Vec<String>,
    pub files: Vec<String>,
    pub commands: Vec<String>,
    pub tool_counts: Vec<(String, u64)>,
    pub stop_reason: Option<String>,
    pub turns: u32,
    pub tool_calls: u64,
}

impl RecapFacts {
    pub fn from_path(entries: &[Entry]) -> Self {
        let mut facts = Self::default();
        for entry in entries {
            let Some(message) = &entry.message else {
                continue;
            };
            if message.role == crate::message::Role::User {
                let text = message.text();
                if !text.trim().is_empty() {
                    facts.prompts.push(crate::util::shorten(text.trim(), 200));
                }
            }
            for block in &message.content {
                match block {
                    crate::message::ContentBlock::ToolCall { name, arguments, .. } => {
                        facts.tool_calls += 1;
                        match facts.tool_counts.iter_mut().find(|(tool, _)| tool == name) {
                            Some((_, count)) => *count += 1,
                            None => facts.tool_counts.push((name.clone(), 1)),
                        }
                        if let Some(path) = arguments.get("path").and_then(|value| value.as_str())
                            && (name == "write" || name == "edit")
                        {
                            facts.files.push(path.to_string());
                        }
                        if name == "bash"
                            && let Some(command) =
                                arguments.get("command").and_then(|value| value.as_str())
                        {
                            facts.commands.push(command.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }
        facts.files.sort();
        facts.files.dedup();
        facts.commands.sort();
        facts.commands.dedup();
        facts.commands.truncate(10);
        facts
    }

    pub fn apply_run_end(&mut self, entry: &Entry) {
        if entry.kind == "run_end" {
            self.stop_reason = entry.stop_reason.clone();
            self.turns = entry.turns.unwrap_or(0);
        }
    }

    pub fn sentence(&self) -> String {
        let prompt = self
            .prompts
            .last()
            .cloned()
            .unwrap_or_else(|| "an empty session".to_string());
        let files = if self.files.is_empty() {
            "no files".to_string()
        } else {
            format!("{} file(s)", self.files.len())
        };
        format!(
            "{prompt}; {files}, {} tool call(s), stopped {}",
            self.tool_calls,
            self.stop_reason.as_deref().unwrap_or("unrecorded")
        )
    }
}
