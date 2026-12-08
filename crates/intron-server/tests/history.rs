//! A plugin's `(history/append! ...)` is queued by the Scheme host, drained by
//! the worker after the event dispatch, persisted once, and announced live.
//! One Worker per binary because the Scheme host is process-wide.

mod common;

use std::time::Duration;

use common::*;
use intron_core::event::AgentEvent;
use intron_core::session::{Session, Tags, Visibility};

#[tokio::test]
async fn plugin_history_is_persisted_once_and_announced_live() {
    let directory = tempfile::tempdir().expect("tempdir");
    isolate_xdg(directory.path());
    let plugins = directory.path().join("config/intron/plugins");
    std::fs::create_dir_all(&plugins).expect("plugins dir");
    std::fs::write(plugins.join(".seeded"), "1\n").expect("marker");
    std::fs::write(
        plugins.join("notes.scm"),
        r#"
(define-plugin "notes"
  "Persist a note at each run boundary"
  (begin
    (register-event! "run-end"
      (lambda (event)
        (history/append! "Run" "The last run ended as succeeded")
        #f))
    (register-command! "note"
      "Append a persisted note"
      (lambda (args)
        (history/append! "Note" args)
        "ok"))
    (lambda () #f)))
"#,
    )
    .expect("write plugin");

    let worker = mock_worker(directory.path()).await;
    let mut events = worker.subscribe();
    worker
        .prompt("hello".to_string())
        .await
        .expect("mock prompt");

    let (entry_id, history) = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Ok(AgentEvent::History { entry_id, history }) => return (entry_id, history),
                Ok(_) => continue,
                Err(error) => panic!("the event stream closed: {error}"),
            }
        }
    })
    .await
    .expect("the run-end note was announced");

    assert_eq!(history.title, "Run");
    assert_eq!(history.text, "The last run ended as succeeded");
    assert_eq!(history.source.as_deref(), Some("notes"));

    // The queue was consumed once. A later drain and the live event must not
    // add a second copy.
    assert_eq!(worker.flush_history(), 0);
    let entries = worker.history_entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, entry_id);
    let path = worker.session_file().expect("session file");
    let reopened = Session::open(&path).expect("reopen the session");
    assert_eq!(reopened.history_entries().len(), 1);
    assert_eq!(
        reopened.context_messages().len(),
        2,
        "only the user prompt and the assistant reply are provider context"
    );

    // A plugin command takes the same queued path and also persists once.
    worker
        .scheme()
        .run_command("note", "from a command")
        .await
        .expect("the note command is bound")
        .expect("the note command runs");
    assert_eq!(worker.flush_history(), 1);
    assert_eq!(worker.flush_history(), 0);
    let entries = worker.history_entries();
    assert_eq!(entries.len(), 2);
    let last = entries[1].history.as_ref().expect("history payload");
    assert_eq!(last.title, "Note");
    assert_eq!(last.text, "from a command");
    assert_eq!(last.source.as_deref(), Some("notes"));

    // A harness tag uses the same append-only path, is indexed, and never
    // joins the provider context.
    assert_eq!(worker.tag_index().len(), 0);
    let tag = worker
        .append_tag(
            Tags::new("progress")
                .with_visibility(Visibility::Transcript)
                .with_scope("session:test"),
        )
        .expect("append tag");
    let index = worker.tag_index();
    assert_eq!(index.len(), 1);
    assert_eq!(
        index.latest("progress").and_then(|note| note.kind()),
        Some("progress")
    );
    assert_eq!(
        index.latest("progress").map(|note| note.entry_id.as_str()),
        Some(tag.id.as_str())
    );

    let history = tag.history.as_ref().expect("history payload");
    assert!(history.text.is_empty());
    assert_eq!(
        history.tags.as_ref().map(|tags| tags.visibility),
        Some(Visibility::Transcript)
    );

    let path = worker.session_file().expect("session file");
    let reopened = Session::open(&path).expect("reopen the session");
    assert_eq!(reopened.tagged_entries().len(), 1);
    assert_eq!(reopened.tag_index().len(), 1);
    assert_eq!(
        reopened.context_messages().len(),
        2,
        "a tag is never provider context"
    );
}
