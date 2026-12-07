use intron_core::message::Message;
use intron_core::session::{Session, SessionHeader};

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
