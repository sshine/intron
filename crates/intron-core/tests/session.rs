use intron_core::message::Message;
use intron_core::session::{History, Session, SessionHeader, Tags, Visibility};

#[test]
fn append_fork_and_reopen_a_session_tree() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("s.jsonl");
    let mut session = Session::create(&path, "s1", "/tmp").expect("create");
    let user = session
        .append_message(Message::user("first"))
        .expect("append user");
    let assistant = session
        .append_message(Message::assistant("answer"))
        .expect("append assistant");
    assert_eq!(session.leaf(), Some(assistant.id.as_str()));

    session.fork(&user.id).expect("fork");
    assert_eq!(session.path().len(), 1);
    let branch = session
        .append_message(Message::assistant("branch"))
        .expect("append branch");
    assert_eq!(branch.parent_id.as_deref(), Some(user.id.as_str()));
    assert_eq!(session.path().len(), 2);

    let reopened = Session::open(&path).expect("reopen");
    assert_eq!(reopened.path().len(), 2);
    assert_eq!(reopened.context_messages().len(), 2);
    let entries: Vec<_> = reopened.path_entries();
    assert_eq!(
        entries.last().map(|entry| entry.id.as_str()),
        Some(branch.id.as_str())
    );
}

#[test]
fn a_child_session_records_its_parent_agent_and_description() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("child.jsonl");
    let session = Session::create_child(
        &path,
        "child-1",
        "/tmp",
        "parent-1",
        "general",
        "review parser",
    )
    .expect("create child");
    assert_eq!(session.header.parent_id.as_deref(), Some("parent-1"));
    assert_eq!(session.header.agent.as_deref(), Some("general"));
    assert_eq!(session.header.description.as_deref(), Some("review parser"));
    assert_eq!(session.header.model, None);

    let reopened = Session::open(&path).expect("reopen");
    assert_eq!(reopened.header.parent_id.as_deref(), Some("parent-1"));
    assert_eq!(reopened.header.agent.as_deref(), Some("general"));
    assert_eq!(
        reopened.header.description.as_deref(),
        Some("review parser")
    );
}

#[test]
fn a_child_header_persists_its_model_and_effort() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("child.jsonl");
    let session = Session::create_child_with_model(
        &path,
        "child-1",
        "/tmp",
        "parent-1",
        "general",
        "review parser",
        Some("mock/scripted".to_string()),
        Some("high".to_string()),
    )
    .expect("create child");
    assert_eq!(session.header.model.as_deref(), Some("mock/scripted"));
    assert_eq!(session.header.effort.as_deref(), Some("high"));

    let json = serde_json::to_value(&session.header).expect("serialize header");
    assert_eq!(json["model"], "mock/scripted");
    assert_eq!(json["effort"], "high");

    let reopened = Session::open(&path).expect("reopen");
    assert_eq!(reopened.header.model.as_deref(), Some("mock/scripted"));
    assert_eq!(reopened.header.effort.as_deref(), Some("high"));
}

#[test]
fn history_entries_round_trip_and_stay_out_of_the_provider_context() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("history.jsonl");
    let mut session = Session::create(&path, "s1", "/tmp").expect("create");
    session
        .append_message(Message::user("hello"))
        .expect("append user");
    let entry = session
        .append_history(
            History::new("Brief", "The turn changed the parser and its tests")
                .with_source("turn-brief"),
        )
        .expect("append history");
    assert_eq!(entry.kind, "history");
    let history = entry.history.as_ref().expect("history payload");
    assert_eq!(history.title, "Brief");
    assert_eq!(history.source.as_deref(), Some("turn-brief"));

    // A note is on the path, but only a message reaches the model.
    assert_eq!(session.path().len(), 2);
    assert_eq!(session.context_messages().len(), 1);
    assert_eq!(session.history_entries().len(), 1);

    let reopened = Session::open(&path).expect("reopen");
    assert_eq!(reopened.context_messages().len(), 1);
    let entries = reopened.history_entries();
    assert_eq!(entries.len(), 1);
    let history = entries[0].history.as_ref().expect("replayed history");
    assert_eq!(history.title, "Brief");
    assert_eq!(history.text, "The turn changed the parser and its tests");

    let last = std::fs::read_to_string(&path)
        .expect("session file")
        .lines()
        .last()
        .expect("a history line")
        .to_string();
    let value: serde_json::Value = serde_json::from_str(&last).expect("history json");
    assert_eq!(value["type"], "history");
    assert_eq!(value["history"]["title"], "Brief");
    assert_eq!(
        value["history"]["text"],
        "The turn changed the parser and its tests"
    );
    assert!(value.get("message").is_none());
}

#[test]
fn tagged_history_persists_and_stays_out_of_the_provider_context() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tags.jsonl");
    let mut session = Session::create(&path, "s1", "/tmp").expect("create");
    session
        .append_message(Message::user("hello"))
        .expect("append user");
    let entry = session
        .append_history(
            History::new("Progress", "Parser split")
                .with_source("progress-brief")
                .with_tags(
                    Tags::new("progress")
                        .with_visibility(Visibility::Transcript)
                        .with_scope("session:s1")
                        .with_extra("files", serde_json::json!(["a.rs"])),
                ),
        )
        .expect("append tagged history");
    assert_eq!(session.tagged_entries().len(), 1);
    assert_eq!(session.tag_index().len(), 1);
    assert_eq!(session.context_messages().len(), 1);

    let reopened = Session::open(&path).expect("reopen");
    let tagged = reopened.tagged_entries();
    assert_eq!(tagged.len(), 1);
    assert_eq!(tagged[0].id, entry.id);
    let history = tagged[0].history.as_ref().expect("history payload");
    let tags = history.tags.as_ref().expect("tags");
    assert_eq!(tags.kind.as_deref(), Some("progress"));
    assert_eq!(tags.scope.as_deref(), Some("session:s1"));
    assert_eq!(tags.visibility, Visibility::Transcript);
    assert_eq!(tags.extra.get("files"), Some(&serde_json::json!(["a.rs"])));
    assert_eq!(reopened.context_messages().len(), 1);

    let line = std::fs::read_to_string(&path)
        .expect("session file")
        .lines()
        .last()
        .expect("a tag line")
        .to_string();
    let value: serde_json::Value = serde_json::from_str(&line).expect("tag json");
    assert_eq!(value["type"], "history");
    assert_eq!(value["history"]["tags"]["kind"], "progress");
    assert!(value.get("message").is_none());
}

#[test]
fn old_history_without_tags_still_loads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("old-history.jsonl");
    let mut session = Session::create(&path, "s1", "/tmp").expect("create");
    session
        .append_history(History::new("Brief", "old note"))
        .expect("append history");
    let reopened = Session::open(&path).expect("reopen");
    let history = reopened.history_entries()[0]
        .history
        .as_ref()
        .expect("history payload");
    assert!(history.tags.is_none());
    assert!(reopened.tagged_entries().is_empty());
    assert_eq!(reopened.tag_index().len(), 0);
}

#[test]
fn history_on_a_forked_away_branch_is_not_replayed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("fork.jsonl");
    let mut session = Session::create(&path, "s1", "/tmp").expect("create");
    let user = session
        .append_message(Message::user("first"))
        .expect("append user");
    session
        .append_history(History::new("Note", "branch note"))
        .expect("append history");
    session.fork(&user.id).expect("fork");
    session
        .append_message(Message::assistant("branch"))
        .expect("append assistant");
    assert!(session.history_entries().is_empty());
}

#[test]
fn a_session_written_before_history_still_loads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("old.jsonl");
    std::fs::write(
        &path,
        concat!(
            r#"{"type":"session","version":1,"id":"old","timestamp":"2026-01-01T00:00:00.000Z","cwd":"/tmp","providerSessionId":"old"}"#,
            "\n",
            r#"{"id":"e1","timestamp":"2026-01-01T00:00:01.000Z","type":"message","message":{"id":"m1","role":"user","content":[{"type":"text","text":"hello"}],"timestamp":"2026-01-01T00:00:01.000Z"}}"#,
            "\n",
        ),
    )
    .expect("write old session");
    let session = Session::open(&path).expect("old session loads");
    assert_eq!(session.context_messages().len(), 1);
    assert!(session.history_entries().is_empty());
    assert!(session.entries()[0].history.is_none());
}

#[test]
fn a_session_header_without_child_metadata_still_loads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("old.jsonl");
    // The shape written before parentId, agent and description existed.
    std::fs::write(
        &path,
        r#"{"type":"session","version":1,"id":"old","timestamp":"2026-01-01T00:00:00.000Z","cwd":"/tmp","providerSessionId":"old"}
"#,
    )
    .expect("write old header");
    let session = Session::open(&path).expect("old session loads");
    let header: &SessionHeader = &session.header;
    assert_eq!(header.id, "old");
    assert!(header.parent_id.is_none());
    assert!(header.agent.is_none());
    assert!(header.description.is_none());
}
