//! Snapshot indexes over the harness-only tags on a session path.
//!
//! A tag is a [`crate::session::History`] note with `tags` set. The index owns
//! copies of the metadata and never borrows the session, so the worker can
//! hand a snapshot to the UI or an aggregator without holding the session lock.

use std::collections::HashMap;

use crate::session::{Entry, TagTarget, Tags};

/// One tagged note on the current path.
#[derive(Debug, Clone, PartialEq)]
pub struct TagNote {
    pub entry_id: String,
    pub tags: Tags,
    pub title: String,
    pub text: String,
    pub source: Option<String>,
}

impl TagNote {
    pub fn kind(&self) -> Option<&str> {
        self.tags.kind.as_deref()
    }
}

/// A path-ordered snapshot of the tagged notes in a session.
#[derive(Debug, Clone, Default)]
pub struct TagIndex {
    path: Vec<String>,
    notes: Vec<TagNote>,
    /// The path position of each note, parallel to `notes`.
    note_positions: Vec<usize>,
    /// Entry id to position in `notes`.
    by_entry: HashMap<String, usize>,
}

impl TagIndex {
    /// Build an index from the entries of the current leaf path. A note on a
    /// forked-away branch is not in the path and is therefore not indexed.
    pub fn from_path(entries: &[&Entry]) -> Self {
        let mut path = Vec::with_capacity(entries.len());
        let mut notes = Vec::new();
        let mut note_positions = Vec::new();
        let mut by_entry = HashMap::new();
        for entry in entries {
            let position = path.len();
            path.push(entry.id.clone());
            let Some(history) = entry.history.as_ref() else {
                continue;
            };
            let Some(tags) = history.tags.as_ref() else {
                continue;
            };
            by_entry.insert(entry.id.clone(), notes.len());
            note_positions.push(position);
            notes.push(TagNote {
                entry_id: entry.id.clone(),
                tags: tags.clone(),
                title: history.title.clone(),
                text: history.text.clone(),
                source: history.source.clone(),
            });
        }
        Self {
            path,
            notes,
            note_positions,
            by_entry,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.notes.is_empty()
    }

    pub fn len(&self) -> usize {
        self.notes.len()
    }

    pub fn notes(&self) -> &[TagNote] {
        &self.notes
    }

    pub fn of_kind(&self, kind: &str) -> Vec<&TagNote> {
        self.notes
            .iter()
            .filter(|note| note.kind() == Some(kind))
            .collect()
    }

    pub fn latest(&self, kind: &str) -> Option<&TagNote> {
        self.notes
            .iter()
            .rev()
            .find(|note| note.kind() == Some(kind))
    }

    /// Notes after `cursor` in path order. An absent cursor returns every note.
    /// An off-path cursor also returns every note: the caller's cursor belonged
    /// to a branch that is no longer current, so the current path is the only
    /// safe thing to aggregate.
    pub fn since(&self, cursor: Option<&str>) -> Vec<&TagNote> {
        let Some(cursor) = cursor else {
            return self.notes.iter().collect();
        };
        let Some(position) = self.path.iter().position(|entry| entry == cursor) else {
            return self.notes.iter().collect();
        };
        self.notes
            .iter()
            .zip(self.note_positions.iter())
            .filter(|(_, note_position)| **note_position > position)
            .map(|(note, _)| note)
            .collect()
    }

    /// Notes whose target covers `entry_id`. A tag with no target fields does
    /// not target anything and is not returned.
    pub fn targeting(&self, entry_id: &str) -> Vec<&TagNote> {
        let Some(entry_position) = self.path.iter().position(|entry| entry == entry_id) else {
            return Vec::new();
        };
        self.notes
            .iter()
            .filter(|note| {
                note.tags
                    .target
                    .as_ref()
                    .is_some_and(|target| covers(target, &self.path, entry_position))
            })
            .collect()
    }

    /// Body text for notes of `kind`, skipping bodyless harness tags.
    pub fn bodies(&self, kind: &str) -> Vec<&str> {
        self.of_kind(kind)
            .into_iter()
            .filter(|note| !note.text.is_empty())
            .map(|note| note.text.as_str())
            .collect()
    }

    /// The index position of a note by its entry id, if it is tagged.
    pub fn position(&self, entry_id: &str) -> Option<usize> {
        self.by_entry.get(entry_id).copied()
    }
}

fn covers(target: &TagTarget, path: &[String], entry_position: usize) -> bool {
    if let Some(entry) = target.entry.as_deref() {
        return entry
            == path
                .get(entry_position)
                .map(String::as_str)
                .unwrap_or_default();
    }
    if target.from.is_none() && target.to.is_none() {
        return false;
    }
    let from = target
        .from
        .as_deref()
        .and_then(|id| path.iter().position(|entry| entry == id))
        .unwrap_or(0);
    let to = target
        .to
        .as_deref()
        .and_then(|id| path.iter().position(|entry| entry == id))
        .unwrap_or_else(|| path.len().saturating_sub(1));
    from <= entry_position && entry_position <= to
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Message;
    use crate::session::{History, Session, Visibility};

    fn tagged_session() -> Session {
        let mut session = Session::new("s1", "/tmp");
        let first = session
            .append_message(Message::user("first"))
            .expect("append first");
        session
            .append_history(History::tag(Tags::new("progress").with_scope("session:s1")))
            .expect("append progress");
        session
            .append_message(Message::assistant("answer"))
            .expect("append answer");
        let second = session
            .append_message(Message::user("second"))
            .expect("append second");
        session
            .append_history(
                History::new("Brief", "the turn changed the parser")
                    .with_source("turn-brief")
                    .with_tags(
                        Tags::new("turn_brief")
                            .with_visibility(Visibility::Transcript)
                            .with_target(crate::session::TagTarget {
                                entry: Some(first.id.clone()),
                                from: None,
                                to: None,
                            }),
                    ),
            )
            .expect("append brief");
        session
            .append_history(History::tag(Tags::new("cumulative").with_target(
                crate::session::TagTarget {
                    entry: None,
                    from: Some(first.id.clone()),
                    to: Some(second.id.clone()),
                },
            )))
            .expect("append cumulative");
        session
    }

    #[test]
    fn indexes_only_path_tags_and_queries_them_in_order() {
        let session = tagged_session();
        let path = session.path();
        let index = TagIndex::from_path(&path);
        assert_eq!(index.len(), 3);
        assert_eq!(index.of_kind("progress").len(), 1);
        assert_eq!(index.of_kind("turn_brief").len(), 1);
        assert_eq!(
            index.bodies("turn_brief"),
            vec!["the turn changed the parser"]
        );
        assert_eq!(
            index.latest("progress").and_then(TagNote::kind),
            Some("progress")
        );
    }

    #[test]
    fn since_starts_after_the_cursor_and_an_off_path_cursor_returns_all() {
        let session = tagged_session();
        let path = session.path();
        let index = TagIndex::from_path(&path);
        let first = &path[0].id;
        assert_eq!(index.since(Some(first)).len(), 3);
        assert_eq!(index.since(Some("not-on-this-path")).len(), 3);
        assert_eq!(index.since(None).len(), 3);
    }

    #[test]
    fn targeting_accepts_a_single_entry_or_a_range() {
        let session = tagged_session();
        let path = session.path();
        let index = TagIndex::from_path(&path);
        let first = &path[0].id;
        let second_message = &path[2].id;
        assert_eq!(index.targeting(first).len(), 2);
        assert_eq!(index.targeting(second_message).len(), 1);
        assert!(index.targeting("missing").is_empty());
    }

    #[test]
    fn a_new_visibility_still_parses_as_unknown() {
        let value = serde_json::json!({
            "title": "",
            "text": "",
            "tags": {"kind": "future", "visibility": "sidebar"}
        });
        let history: History = serde_json::from_value(value).expect("history parses");
        let tags = history.tags.expect("tags");
        assert_eq!(tags.visibility, Visibility::Unknown);
    }
}
