//! A child that completes while the parent is mid-run joins the existing
//! steering path: the result is queued, not appended as a second delivery, and
//! the parent processes it in the same run.

mod common;

use std::sync::atomic::Ordering;

use tokio::sync::{mpsc, oneshot};

use common::*;

#[tokio::test]
async fn a_background_result_queues_behind_a_busy_parent() {
    let directory = tempfile::tempdir().expect("tempdir");
    isolate_xdg(directory.path());
    let worker = mock_worker(directory.path()).await;
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let (finished_tx, mut finished_rx) = mpsc::unbounded_channel();
    let (_many_tx, many_rx) = mpsc::unbounded_channel();
    let provider = FakeProvider::new(started_tx, finished_tx, many_rx);
    worker.install_provider(provider.clone());
    provider.set_parent(&worker.session_id());

    let (parent_entered_tx, parent_entered_rx) = oneshot::channel();
    provider.set_parent_wait(parent_entered_tx);
    let (busy_release_tx, busy_release_rx) = oneshot::channel();
    provider.set_busy_release(busy_release_rx);

    let spawned = {
        let worker = worker.clone();
        tokio::spawn(async move { worker.prompt("spawn busy".to_string()).await })
    };
    let started = started_rx.recv().await.expect("busy child started");
    assert_eq!(started.label, "busy child");
    // The parent is provably mid-run: it has entered its gate.
    parent_entered_rx.await.expect("parent entered its gate");
    let child_id = started.session_id;

    // The child finishes while the parent still owns the run.
    let _ = busy_release_tx.send(());
    let finished = finished_rx.recv().await.expect("busy child finished");
    assert_eq!(finished, child_id);
    assert!(
        !parent_envelopes(&worker)
            .iter()
            .any(|text| text.contains(&child_id)),
        "a busy parent appended the envelope instead of steering it"
    );

    provider.open_parent_wait();
    spawned.await.expect("parent task").expect("parent prompt");

    wait_until("the queued envelope", || {
        parent_envelopes(&worker)
            .iter()
            .any(|text| text.contains(&child_id))
    })
    .await;
    wait_until("the parent to go idle", || !worker.is_busy()).await;

    let envelopes: Vec<_> = parent_envelopes(&worker)
        .into_iter()
        .filter(|text| text.contains(&child_id))
        .collect();
    assert_eq!(envelopes.len(), 1, "the result was delivered twice");
    assert!(envelopes[0].contains("state=\"completed\""));
    assert!(envelopes[0].contains("busy child result"));
    // The busy parent's current run consumed the steering message and then
    // answered the envelope.
    assert!(
        worker.messages().iter().any(|message| message.role
            == intron_core::message::Role::Assistant
            && message.answer_text().contains("parent ok")),
        "the parent did not answer the queued envelope"
    );
    assert!(provider.parent_requests.load(Ordering::SeqCst) >= 3);
}
