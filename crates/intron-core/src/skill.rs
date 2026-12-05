use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config;
use crate::error::Result;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub directory: PathBuf,
    pub path: PathBuf,
    #[serde(rename = "disableModelInvocation", default)]
    pub disable_model_invocation: bool,
    #[serde(default)]
    pub diagnostics: Vec<String>,
}

impl Skill {
    pub fn body(&self) -> Result<String> {
        let text = std::fs::read_to_string(&self.path)?;
        Ok(strip_frontmatter(&text))
    }

    pub fn bundled_dirs(&self) -> Vec<(String, usize)> {
        ["scripts", "references", "assets"]
            .into_iter()
            .filter_map(|name| {
                let dir = self.directory.join(name);
                if !dir.is_dir() {
                    return None;
                }
                let count = std::fs::read_dir(dir).ok()?.count();
                Some((name.to_string(), count))
            })
            .collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct SkillSet {
    pub skills: Vec<Skill>,
    pub diagnostics: Vec<String>,
}

impl SkillSet {
    pub fn visible(&self) -> impl Iterator<Item = &Skill> {
        self.skills
            .iter()
            .filter(|skill| !skill.disable_model_invocation)
    }

    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.iter().find(|skill| skill.name == name)
    }

    pub fn prompt_text(&self) -> String {
        let mut out = String::new();
        for skill in self.visible() {
            out.push_str(&format!(
                "<skill name=\"{}\" location=\"{}\" directory=\"{}\">\n{}\n</skill>\n",
                skill.name,
                skill.path.display(),
                skill.directory.display(),
                skill.description
            ));
        }
        out.trim().to_string()
    }

    /// Discover skills from .agents/skills up to the git root, then the config
    /// directory, then ~/.agents/skills. The first directory to claim a name
    /// keeps it.
    pub fn discover(start: &Path) -> Self {
        let mut roots = Vec::new();
        if let Ok(explicit) = std::env::var("INTRON_SKILL_PATH") {
            roots.extend(
                explicit
                    .split(':')
                    .filter(|entry| !entry.is_empty())
                    .map(PathBuf::from),
            );
        } else {
            let mut current = Some(start.to_path_buf());
            while let Some(dir) = current {
                roots.push(dir.join(".agents/skills"));
                if dir.join(".git").exists() {
                    break;
                }
                current = dir.parent().map(Path::to_path_buf);
            }
            roots.push(config::config_dir().join("skills"));
            if let Some(home) = std::env::var_os("HOME") {
                roots.push(PathBuf::from(home).join(".agents/skills"));
            }
        }

        let mut set = Self::default();
        let mut seen = HashSet::new();
        for root in roots {
            discover_root(&root, &mut set, &mut seen);
        }
        set.skills.sort_by(|a, b| a.name.cmp(&b.name));
        set
    }
}

fn discover_root(root: &Path, set: &mut SkillSet, seen: &mut HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    dirs.sort();
    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        let file = dir.join("SKILL.md");
        if !file.is_file() {
            continue;
        }
        let canonical = std::fs::canonicalize(&file).unwrap_or_else(|_| file.clone());
        if !seen.insert(canonical.display().to_string()) {
            continue;
        }
        match parse_skill(&file) {
            Ok(skill) => set.skills.push(skill),
            Err(error) => set
                .diagnostics
                .push(format!("{}: {error}", file.display())),
        }
    }
}

fn parse_skill(path: &Path) -> Result<Skill> {
    let text = std::fs::read_to_string(path)?;
    let (front, rest) = split_frontmatter(&text)
        .ok_or_else(|| crate::Error::message("missing YAML frontmatter"))?;
    let mut name = None;
    let mut description = None;
    let mut disable_model_invocation = false;
    let mut diagnostics = Vec::new();
    let lines: Vec<&str> = front.lines().collect();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        index += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            diagnostics.push(format!("line {}: expected key: value", index));
            continue;
        };
        let value = value.trim();
        let value = if value == "|" || value == ">" {
            let mut block = String::new();
            while index < lines.len() && (lines[index].starts_with(' ') || lines[index].is_empty()) {
                let line = lines[index].trim_start();
                block.push_str(line);
                block.push('\n');
                index += 1;
            }
            block.trim_end().to_string()
        } else {
            unquote(value)
        };
        match key {
            "name" => name = Some(value),
            "description" => description = Some(value),
            "disable-model-invocation" => disable_model_invocation = value == "true",
            _ => diagnostics.push(format!("line {index}: unknown key {key}")),
        }
    }
    let name = name.ok_or_else(|| crate::Error::message("missing name"))?;
    let description = description.filter(|description| !description.trim().is_empty())
        .ok_or_else(|| crate::Error::message("missing description"))?;
    let directory = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let _ = rest;
    Ok(Skill {
        name,
        description,
        directory,
        path: path.to_path_buf(),
        disable_model_invocation,
        diagnostics,
    })
}

fn unquote(value: &str) -> String {
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        value[1..value.len() - 1].to_string()
    } else {
        value.to_string()
    }
}

fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let start = text.find('\n')? + 1;
    let rest = &text[start..];
    let end = rest.find("\n---")?;
    let front = &rest[..end];
    let after = &rest[end + 4..];
    Some((front, after.trim_start_matches(['\r', '\n'])))
}

pub fn strip_frontmatter(text: &str) -> String {
    split_frontmatter(text)
        .map(|(_, rest)| rest.to_string())
        .unwrap_or_else(|| text.to_string())
}
