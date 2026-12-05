use intron_core::message::Message;
use intron_core::session::Session;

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
