use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptSection {
    pub name: String,
    pub order: i32,
    pub body: String,
}

/// Ordered system-prompt sections. `preamble` is emitted untagged; every other
/// non-empty section is wrapped in an XML-ish tag with its name.
#[derive(Debug, Clone, Default)]
pub struct PromptSections {
    sections: Vec<PromptSection>,
}

impl PromptSections {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, name: impl Into<String>, order: i32, body: impl Into<String>) {
        let name = name.into();
        if let Some(section) = self
            .sections
            .iter_mut()
            .find(|section| section.name == name)
        {
            section.order = order;
            section.body = body.into();
        } else {
            self.sections.push(PromptSection {
                name,
                order,
                body: body.into(),
            });
        }
    }

    pub fn remove(&mut self, name: &str) {
        self.sections.retain(|section| section.name != name);
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.sections
            .iter()
            .find(|section| section.name == name)
            .map(|section| section.body.as_str())
    }

    pub fn render(&self) -> String {
        let mut sections = self.sections.clone();
        sections.sort_by_key(|section| section.order);
        let mut out = String::new();
        for section in sections {
            if section.body.trim().is_empty() {
                continue;
            }
            if section.name == "preamble" {
                out.push_str(&section.body);
                out.push('\n');
            } else {
                out.push_str(&format!(
                    "\n<{}>\n{}\n</{}>\n",
                    section.name, section.body, section.name
                ));
            }
        }
        out.trim().to_string()
    }

    pub fn default_sections() -> Self {
        let mut sections = Self::new();
        sections.set(
            "preamble",
            0,
            "You are intron, a coding harness operating in a terminal. Be concise and concrete.",
        );
        sections.set(
            "rules",
            20,
            "- Read a file before editing it.\n\
             - Prefer the file tools over shell commands for reading and editing.\n\
             - Make independent tool calls together.\n\
             - Show paths relative to the project root.\n\
             - When work is done, say what changed and what remains.",
        );
        sections
    }
}
