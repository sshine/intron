//! Aborting the parent cancels the running child, records `run_end: aborted`,
//! and does not start a fresh parent run for the cancelled result.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use common::*;
use intron_core::event::AgentEvent;

#[tokio::test]
async fn aborting_the_parent_cancels_its_children() {
    let directory = tempfile::tempdir().expect("tempdir");
    isolate_xdg(directory.path());
    let worker = mock_worker(directory.path()).await;
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let (finished_tx, mut _finished_rx) = mpsc::unbounded_channel();
    let (_many_tx, many_rx) = mpsc::unbounded_channel();
    let provider = FakeProvider::new(started_tx, finished_tx, many_rx);
    worker.install_provider(provider.clone());
    provider.set_parent(&worker.session_id());
    let mut events = worker.subscribe();

    let (cancel_release_tx, cancel_release_rx) = oneshot::channel();
    provider.set_cancel_release(cancel_release_rx);

    worker
        .prompt("spawn cancel".to_string())
        .await
        .expect("cancel prompt");
    let started = started_rx.recv().await.expect("cancel child started");
    let child = index_child("cancel child");
    assert_eq!(started.session_id, child.id);
    assert_eq!(
        child.parent_id.as_deref(),
        Some(worker.session_id().as_str())
    );
    let requests_before_abort = provider.parent_requests.load(Ordering::SeqCst);

    worker.abort();
    let _ = cancel_release_tx.send(());
    wait_until("the cancelled child run_end", || {
        session_has_run_end(&child.id, "aborted")
    })
    .await;

    // The manager emits one cancelled lifecycle event and skips the envelope.
    let cancelled = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Ok(AgentEvent::Subagent {
                    session_id, state, ..
                }) if session_id == child.id && state == "cancelled" => return true,
                Ok(_) => continue,
                Err(_) => return false,
            }
        }
    })
    .await
    .expect("a cancelled event arrived");
    assert!(cancelled);
    assert!(
        !parent_envelopes(&worker)
            .iter()
            .any(|text| text.contains(&child.id)),
        "a cancelled child delivered a background result"
    );
    assert_eq!(
        provider.parent_requests.load(Ordering::SeqCst),
        requests_before_abort,
        "the cancellation started a fresh parent run"
    );

    // The parent remains usable after the abort.
    worker
        .prompt("say something".to_string())
        .await
        .expect("after abort");
    assert!(!worker.is_busy());
}
