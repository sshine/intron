//! A real session handoff: attach an inactive child, prompt it with its own
//! persisted model/effort, keep background results for the root, and return.
//! One Worker per binary because the Scheme host is process-wide.

mod common;

use tokio::sync::{mpsc, oneshot};

use common::*;
use intron_core::message::Role;
use intron_core::session::Session;
use intron_core::session_index::SessionIndex;

#[tokio::test]
async fn attaching_a_child_is_a_real_session_handoff_and_the_root_resumes() {
    let directory = tempfile::tempdir().expect("tempdir");
    isolate_xdg(directory.path());
    let worker = mock_worker(directory.path()).await;
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let (finished_tx, mut _finished_rx) = mpsc::unbounded_channel();
    let (_many_tx, many_rx) = mpsc::unbounded_channel();
    let provider = FakeProvider::new(started_tx, finished_tx, many_rx);
    worker.install_provider(provider.clone());
    provider.set_parent(&worker.session_id());
    worker.list_models().await.expect("model metadata");
    let root_id = worker.session_id();
    let root_cwd = worker.state_json()["cwd"].clone();
    let root_project = worker.state_json()["projectId"].clone();
    let root_model = worker.model();
    let root_effort = worker.effort();

    // B stays running while A finishes and is attached.
    let (slow_release_tx, slow_release_rx) = oneshot::channel();
    provider.set_slow_release(slow_release_rx);
    worker
        .prompt("spawn slow".to_string())
        .await
        .expect("slow prompt");
    let slow_signal = started_rx.recv().await.expect("slow child started");
    let slow = index_child("slow child");
    assert_eq!(slow_signal.session_id, slow.id);

    worker
        .prompt("spawn empty".to_string())
        .await
        .expect("empty prompt");
    let empty = index_child("empty answer");
    wait_until("the empty child run_end", || {
        session_has_run_end(&empty.id, "done")
    })
    .await;
    wait_until("the empty child envelope", || {
        parent_envelopes(&worker)
            .iter()
            .any(|text| text.contains(&empty.id))
    })
    .await;
    wait_until("the parent after the empty child", || !worker.is_busy()).await;

    // A running child is not a safe target: it still owns its writer.
    let error = worker
        .attach_session(&slow.id)
        .expect_err("a running child was attached");
    assert!(error.to_string().contains("still running"), "{error}");

    // A completed child is a real handoff.
    let view = worker.attach_session(&empty.id).expect("attach child");
    assert!(view.attached);
    assert_eq!(view.id, empty.id);
    assert_eq!(view.parent_id.as_deref(), Some(root_id.as_str()));
    assert_eq!(view.agent, "general");
    assert_eq!(view.depth, 1);
    assert_eq!(worker.session_id(), empty.id);
    assert_eq!(worker.root_session_id(), root_id);
    assert!(worker.is_attached());
    assert_eq!(worker.scheme().host.session_id(), empty.id);
    let state = worker.state_json();
    assert_eq!(state["attached"], serde_json::json!(true));
    assert_eq!(state["sessionId"], serde_json::json!(empty.id));
    assert_eq!(state["sessionParentId"], serde_json::json!(root_id));
    assert_eq!(state["rootSessionId"], serde_json::json!(root_id));
    // The project and cwd stay the same; only the session changes.
    assert_eq!(state["cwd"], root_cwd);
    assert_eq!(state["projectId"], root_project);
    assert_eq!(worker.agent(), "general");

    // The child's persisted model and effort win over the root's selection.
    let header = Session::open(SessionIndex::path_for(&empty.id))
        .expect("child header")
        .header;
    assert_eq!(header.model.as_deref(), Some("mock/scripted"));
    assert_eq!(header.effort.as_deref(), Some("medium"));
    assert_eq!(worker.model(), "mock/scripted");
    assert_eq!(worker.effort().as_deref(), Some("medium"));

    // Prompting the child appends to the child session, not the parent.
    let root_messages_before = Session::open(SessionIndex::path_for(&root_id))
        .expect("root session")
        .context_messages()
        .len();
    worker
        .prompt("continue here".to_string())
        .await
        .expect("child prompt");
    wait_until("the attached child to go idle", || !worker.is_busy()).await;
    assert!(
        worker
            .messages()
            .iter()
            .any(|message| message.text().contains("continue here")),
        "the child prompt did not land in the attached transcript"
    );
    assert!(
        worker
            .messages()
            .iter()
            .any(|message| message.role == Role::Assistant
                && message.text().contains("child result")),
        "the attached child did not answer in its own session"
    );
    assert_eq!(
        Session::open(SessionIndex::path_for(&root_id))
            .expect("root session")
            .context_messages()
            .len(),
        root_messages_before,
        "the child prompt leaked into the root transcript"
    );

    // A background result for the root is appended there, not to the child,
    // and does not start a run the attached view cannot see.
    let _ = slow_release_tx.send(());
    wait_until("the slow child run_end", || {
        session_has_run_end(&slow.id, "done")
    })
    .await;
    wait_until("the deferred root envelope", || {
        worker.pending_background() >= 1
    })
    .await;
    assert!(!worker.is_busy(), "a deferred envelope started a run");
    assert!(
        !worker
            .messages()
            .iter()
            .any(|message| message.text().contains("slow child result")),
        "the root envelope leaked into the attached child"
    );
    let root_session = Session::open(SessionIndex::path_for(&root_id)).expect("root session");
    assert!(
        root_session
            .context_messages()
            .iter()
            .any(|message| message.text().contains("slow child result")),
        "the deferred envelope was not recorded in the root transcript"
    );

    // Return to the root and answer the deferred envelope.
    let view = worker.attach_session(&root_id).expect("attach root");
    assert!(!view.attached);
    assert_eq!(worker.session_id(), root_id);
    assert_eq!(worker.model(), root_model);
    assert_eq!(worker.effort(), root_effort);
    assert_eq!(worker.scheme().host.session_id(), root_id);
    let resumed = worker
        .resume_root_background()
        .await
        .expect("resume root background");
    assert!(resumed, "the deferred envelope was not answered");
    wait_until("the root to go idle", || !worker.is_busy()).await;
    assert_eq!(worker.pending_background(), 0);
    let messages = worker.messages();
    let envelope = messages
        .iter()
        .position(|message| message.text().contains("slow child result"))
        .expect("the slow envelope in the root transcript");
    assert!(
        messages[envelope + 1..]
            .iter()
            .any(|message| message.role == Role::Assistant && message.text().contains("parent ok")),
        "the root did not answer after returning"
    );
    assert!(!worker.is_attached());
    assert_eq!(worker.session_id(), root_id);
}
