use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::message::{Message, now_iso8601};

/// The first line of a session file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionHeader {
    #[serde(rename = "type", default = "session_kind")]
    pub kind: String,
    pub version: u32,
    pub id: String,
    pub timestamp: String,
    pub cwd: String,
    #[serde(rename = "providerSessionId")]
    pub provider_session_id: String,
    /// The session that spawned this one. This is a child-session link, not
    /// the message-tree `Entry.parent_id` used for forking.
    #[serde(rename = "parentId", default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// The subagent profile this session was started with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The short label the parent gave this child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The effective model the child ran with. Absent for a session created
    /// before this field existed; opening it then inherits the current model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effective effort the child ran with, when its model advertised one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

fn session_kind() -> String {
    "session".to_string()
}

impl SessionHeader {
    pub fn new(id: impl Into<String>, cwd: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            kind: session_kind(),
            version: 1,
            timestamp: now_iso8601(),
            provider_session_id: id.clone(),
            id,
            cwd: cwd.into(),
            parent_id: None,
            agent: None,
            description: None,
            model: None,
            effort: None,
        }
    }

    /// A header for a child session. The parent link lives here, never in the
    /// message tree.
    pub fn child(
        id: impl Into<String>,
        cwd: impl Into<String>,
        parent_id: impl Into<String>,
        agent: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self::child_with_model(id, cwd, parent_id, agent, description, None, None)
    }

    /// A child header that also records the effective model and effort, so an
    /// inactive overview row and a later session switch do not have to inherit
    /// silently.
    #[allow(clippy::too_many_arguments)]
    pub fn child_with_model(
        id: impl Into<String>,
        cwd: impl Into<String>,
        parent_id: impl Into<String>,
        agent: impl Into<String>,
        description: impl Into<String>,
        model: Option<String>,
        effort: Option<String>,
    ) -> Self {
        let mut header = Self::new(id, cwd);
        header.parent_id = Some(parent_id.into());
        header.agent = Some(agent.into());
        header.description = Some(description.into());
        header.model = model;
        header.effort = effort;
        header
    }
}

/// Harness-only metadata on a persisted history note.
///
/// A tag never becomes a [`Message`]. It describes the session for the
/// harness: progress, a turn brief, a cumulative summary, an agent identity or
/// cache metrics. [`Session::context_messages`] ignores every history entry, so
/// a tag cannot reach a provider request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tags {
    /// Tag schema version. A reader must not interpret a newer version.
    #[serde(default = "default_tag_schema")]
    pub schema: u16,
    /// `progress`, `turn_brief`, `cumulative`, `agent`, `cache`, ...
    /// Kept as a string so a newer kind still parses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The entry this tag annotates, or the range it covers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<TagTarget>,
    /// `session:<id>`, `agent:<id>`, `project:<id>` or `root:<id>`.
    /// `source` on [`History`] names the writer; `scope` names the subject.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Where the tag may surface. Never a provider context.
    #[serde(default)]
    pub visibility: Visibility,
    /// Unknown keys from a newer writer, preserved verbatim.
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, Value>,
}

fn default_tag_schema() -> u16 {
    1
}

/// All fields optional so an unknown future shape still parses.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TagTarget {
    /// A single annotated entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    /// An inclusive range of entries, in path order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// Draw as a history block and replay it. The default preserves the
    /// behaviour of an untagged note.
    #[default]
    Transcript,
    /// Available to the overview / `/whatsup`, not drawn inline.
    Panel,
    /// Harness bookkeeping only.
    Hidden,
    /// A visibility a newer writer invented. Treat as hidden; never draw and
    /// never forward.
    #[serde(other)]
    Unknown,
}

impl Tags {
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            schema: default_tag_schema(),
            kind: Some(kind.into()),
            target: None,
            scope: None,
            visibility: Visibility::Hidden,
            extra: BTreeMap::new(),
        }
    }

    pub fn with_visibility(mut self, visibility: Visibility) -> Self {
        self.visibility = visibility;
        self
    }

    pub fn with_scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    pub fn with_target(mut self, target: TagTarget) -> Self {
        self.target = Some(target);
        self
    }

    pub fn with_extra(mut self, key: impl Into<String>, value: Value) -> Self {
        self.extra.insert(key.into(), value);
        self
    }
}

/// A persisted transcript note. It is part of the session history and scrolls
/// with it, but it is never sent to the model: [`Session::context_messages`]
/// keeps only message entries.
///
/// The whole body is stored. The transcript's three-row cap is a draw-time
/// decision, so a later, wider layout can still show more of the note.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct History {
    /// A short accent label such as `Brief`.
    #[serde(default)]
    pub title: String,
    pub text: String,
    /// The plugin that appended the note. A note from `init.scm` has no
    /// source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Harness-only metadata. A note without tags is an ordinary transcript
    /// note and keeps the old behaviour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Tags>,
}

impl History {
    pub fn new(title: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            text: text.into(),
            source: None,
            tags: None,
        }
    }

    /// A bodyless harness tag. It is hidden unless the caller opts into a
    /// transcript or panel visibility.
    pub fn tag(tags: Tags) -> Self {
        Self {
            title: String::new(),
            text: String::new(),
            source: None,
            tags: Some(tags),
        }
    }

    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }

    pub fn with_tags(mut self, tags: Tags) -> Self {
        self.tags = Some(tags);
        self
    }
}

/// One line after the header. Unknown fields and unknown entry types are kept
/// as `Value` so a future entry kind does not make an old reader lose the line.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    #[serde(rename = "parentId", default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub timestamp: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<History>,
    #[serde(
        rename = "stopReason",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

impl Entry {
    pub fn message(id: impl Into<String>, parent_id: Option<String>, message: Message) -> Self {
        Self {
            id: id.into(),
            parent_id,
            timestamp: now_iso8601(),
            kind: "message".to_string(),
            message: Some(message),
            history: None,
            stop_reason: None,
            turns: None,
            detail: None,
            key: None,
            summary: None,
            extra: HashMap::new(),
        }
    }

    pub fn run_end(
        id: impl Into<String>,
        parent_id: Option<String>,
        reason: impl Into<String>,
        turns: u32,
    ) -> Self {
        Self {
            id: id.into(),
            parent_id,
            timestamp: now_iso8601(),
            kind: "run_end".to_string(),
            message: None,
            history: None,
            stop_reason: Some(reason.into()),
            turns: Some(turns),
            detail: None,
            key: None,
            summary: None,
            extra: HashMap::new(),
        }
    }

    pub fn recap(
        id: impl Into<String>,
        parent_id: Option<String>,
        key: impl Into<String>,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            parent_id,
            timestamp: now_iso8601(),
            kind: "recap".to_string(),
            message: None,
            history: None,
            stop_reason: None,
            turns: None,
            detail: None,
            key: Some(key.into()),
            summary: Some(summary.into()),
            extra: HashMap::new(),
        }
    }

    /// A persisted transcript note. It participates in the message-tree path
    /// so replay sees it in order, but it has no `message` and therefore never
    /// reaches the provider.
    pub fn history(id: impl Into<String>, parent_id: Option<String>, history: History) -> Self {
        Self {
            id: id.into(),
            parent_id,
            timestamp: now_iso8601(),
            kind: "history".to_string(),
            message: None,
            history: Some(history),
            stop_reason: None,
            turns: None,
            detail: None,
            key: None,
            summary: None,
            extra: HashMap::new(),
        }
    }
}

/// An append-only conversation tree. A fork is a move of the leaf; the next
/// append branches there and nothing is copied.
pub struct Session {
    pub header: SessionHeader,
    entries: Vec<Entry>,
    index: HashMap<String, usize>,
    leaf: Option<String>,
    writer: Option<File>,
    path: Option<PathBuf>,
}

impl Session {
    pub fn new(id: impl Into<String>, cwd: impl Into<String>) -> Self {
        Self {
            header: SessionHeader::new(id, cwd),
            entries: Vec::new(),
            index: HashMap::new(),
            leaf: None,
            writer: None,
            path: None,
        }
    }

    pub fn create(
        path: impl Into<PathBuf>,
        id: impl Into<String>,
        cwd: impl Into<String>,
    ) -> Result<Self> {
        Self::create_with_header(path, SessionHeader::new(id, cwd))
    }

    /// Create a child session file. Its header records the parent link, the
    /// agent profile and the short description; the message tree still starts
    /// empty.
    pub fn create_child(
        path: impl Into<PathBuf>,
        id: impl Into<String>,
        cwd: impl Into<String>,
        parent_id: impl Into<String>,
        agent: impl Into<String>,
        description: impl Into<String>,
    ) -> Result<Self> {
        Self::create_with_header(
            path,
            SessionHeader::child(id, cwd, parent_id, agent, description),
        )
    }

    /// Create a child session whose header records the effective model and
    /// effort. A resumed child already has them in its header.
    #[allow(clippy::too_many_arguments)]
    pub fn create_child_with_model(
        path: impl Into<PathBuf>,
        id: impl Into<String>,
        cwd: impl Into<String>,
        parent_id: impl Into<String>,
        agent: impl Into<String>,
        description: impl Into<String>,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<Self> {
        Self::create_with_header(
            path,
            SessionHeader::child_with_model(id, cwd, parent_id, agent, description, model, effort),
        )
    }

    fn create_with_header(path: impl Into<PathBuf>, header: SessionHeader) -> Result<Self> {
        let path = path.into();
        if path.exists() {
            return Err(Error::message(format!(
                "session file already exists: {}",
                path.display()
            )));
        }
        if let Some(parent) = path.parent() {
            crate::config::ensure_dir(parent)?;
        }
        let mut session = Self::new(header.id.clone(), header.cwd.clone());
        session.header = header;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)?;
        writeln!(file, "{}", serde_json::to_string(&session.header)?)?;
        file.flush()?;
        session.writer = Some(file);
        session.path = Some(path);
        Ok(session)
    }

    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let file = File::open(&path)?;
        let reader = BufReader::new(file);
        let mut lines = reader.lines();
        let header_line = lines
            .next()
            .ok_or_else(|| Error::message(format!("empty session file: {}", path.display())))??;
        let header: SessionHeader = serde_json::from_str(&header_line)?;
        if header.kind != "session" {
            return Err(Error::message("first line is not a session header"));
        }
        let mut session = Self {
            header,
            entries: Vec::new(),
            index: HashMap::new(),
            leaf: None,
            writer: None,
            path: Some(path.clone()),
        };
        for line in lines {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Entry>(&line) {
                Ok(entry) => session.insert(entry),
                Err(error) => tracing::warn!(%error, "skipping malformed session entry"),
            }
        }
        session.leaf = session.entries.last().map(|entry| entry.id.clone());
        let writer = OpenOptions::new().append(true).open(path)?;
        session.writer = Some(writer);
        Ok(session)
    }

    fn insert(&mut self, entry: Entry) {
        let id = entry.id.clone();
        let position = self.entries.len();
        self.entries.push(entry);
        self.index.insert(id, position);
    }

    pub fn append_message(&mut self, message: Message) -> Result<Entry> {
        let id = crate::util::new_id();
        let entry = Entry::message(id, self.leaf.clone(), message);
        self.append(entry)
    }

    pub fn append_run_end(&mut self, reason: impl Into<String>, turns: u32) -> Result<Entry> {
        let id = crate::util::new_id();
        let entry = Entry::run_end(id, self.leaf.clone(), reason, turns);
        self.append(entry)
    }

    pub fn append_recap(
        &mut self,
        key: impl Into<String>,
        summary: impl Into<String>,
    ) -> Result<Entry> {
        let id = crate::util::new_id();
        let entry = Entry::recap(id, self.leaf.clone(), key, summary);
        self.append(entry)
    }

    pub fn append_history(&mut self, history: History) -> Result<Entry> {
        let id = crate::util::new_id();
        let entry = Entry::history(id, self.leaf.clone(), history);
        self.append(entry)
    }

    pub fn append(&mut self, entry: Entry) -> Result<Entry> {
        if let Some(writer) = self.writer.as_mut() {
            let line = serde_json::to_string(&entry)?;
            writeln!(writer, "{line}")?;
            writer.flush()?;
        }
        self.leaf = Some(entry.id.clone());
        self.insert(entry.clone());
        Ok(entry)
    }

    pub fn fork(&mut self, entry_id: &str) -> Result<()> {
        if !self.index.contains_key(entry_id) {
            return Err(Error::message(format!("unknown entry: {entry_id}")));
        }
        self.leaf = Some(entry_id.to_string());
        Ok(())
    }

    pub fn leaf(&self) -> Option<&str> {
        self.leaf.as_deref()
    }

    pub fn set_leaf(&mut self, leaf: Option<String>) {
        self.leaf = leaf;
    }

    pub fn path(&self) -> Vec<&Entry> {
        let mut out = Vec::new();
        let mut current = self.leaf.clone();
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = current {
            if !seen.insert(id.clone()) {
                tracing::warn!("session path contains a cycle at {id}");
                break;
            }
            let Some(position) = self.index.get(&id).copied() else {
                break;
            };
            let entry = &self.entries[position];
            out.push(entry);
            current = entry.parent_id.clone();
        }
        out.reverse();
        out
    }

    pub fn context_messages(&self) -> Vec<Message> {
        self.path()
            .into_iter()
            .filter(|entry| entry.kind == "message")
            .filter_map(|entry| entry.message.clone())
            .collect()
    }

    /// Persisted notes on the current path, in transcript order. A note on a
    /// forked-away branch is not replayed.
    pub fn history_entries(&self) -> Vec<&Entry> {
        self.path()
            .into_iter()
            .filter(|entry| entry.kind == "history")
            .collect()
    }

    /// Persisted notes on the current path that carry harness tags.
    pub fn tagged_entries(&self) -> Vec<&Entry> {
        self.path()
            .into_iter()
            .filter(|entry| {
                entry.kind == "history"
                    && entry
                        .history
                        .as_ref()
                        .and_then(|history| history.tags.as_ref())
                        .is_some()
            })
            .collect()
    }

    /// A snapshot of the tags on the current path. The index owns copies, so
    /// it can outlive a lock on the session.
    pub fn tag_index(&self) -> crate::tags::TagIndex {
        crate::tags::TagIndex::from_path(&self.path())
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn path_entries(&self) -> Vec<Entry> {
        self.path().into_iter().cloned().collect()
    }

    pub fn path_has(&self, id: &str) -> bool {
        self.path().iter().any(|entry| entry.id == id)
    }

    pub fn file(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn last_recap(&self) -> Option<&Entry> {
        self.path()
            .into_iter()
            .rev()
            .find(|entry| entry.kind == "recap")
    }
}
