//! The subagent overview's data plumbing: a live snapshot of queued and
//! running children, terminal state from each child's transcript, metadata,
//! depth, parent links and subtree cancellation. One Worker per binary because
//! the Scheme host is process-wide.

mod common;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot};

use common::*;
use intron_core::event::AgentEvent;
use intron_core::session::Session;
use intron_core::session_index::SessionIndex;
use intron_core::subagent::{SubagentInfo, SubagentState};

#[tokio::test]
async fn the_manager_snapshot_tracks_queueing_running_and_terminal_children() {
    let directory = tempfile::tempdir().expect("tempdir");
    isolate_xdg(directory.path());
    let worker = mock_worker(directory.path()).await;
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let (finished_tx, mut _finished_rx) = mpsc::unbounded_channel();
    let (many_tx, many_rx) = mpsc::unbounded_channel();
    let provider = FakeProvider::new(started_tx, finished_tx, many_rx);
    worker.install_provider(provider.clone());
    provider.set_parent(&worker.session_id());
    worker.list_models().await.expect("model metadata");
    let mut events = worker.subscribe();
    let parent_id = worker.session_id();

    let set = worker.eval(",set subagentConcurrency 1").await;
    assert!(set.ok, "{set:?}");

    // Three children with one permit: the snapshot must show one running and
    // two queued, not three running.
    worker
        .prompt("spawn many".to_string())
        .await
        .expect("many prompt");
    let first = started_rx.recv().await.expect("first child started");
    wait_until("one running child", || {
        running_rows(&worker.subagent_snapshot()) == 1
    })
    .await;
    let snapshot = worker.subagent_snapshot();
    assert_eq!(snapshot.len(), 3, "{snapshot:#?}");
    assert_eq!(running_rows(&snapshot), 1);
    assert_eq!(queued_rows(&snapshot), 2);
    for row in &snapshot {
        assert_eq!(row.parent_session_id, parent_id);
        assert_eq!(row.agent, "general");
        assert_eq!(row.model, "mock/scripted");
        assert_eq!(row.effort.as_deref(), Some("medium"));
        assert_eq!(row.depth, 1);
        assert!(row.started_at.is_some());
        assert!(matches!(
            row.state,
            SubagentState::Queued | SubagentState::Running
        ));
    }
    let first_row = snapshot
        .iter()
        .find(|row| row.session_id == first.session_id)
        .expect("the started child is in the snapshot");
    assert_eq!(first_row.state, SubagentState::Running);
    assert_eq!(first_row.description, first.label);
    let elapsed = first_row
        .started_at
        .expect("a live child has a start instant")
        .elapsed();
    assert!(elapsed < Duration::from_secs(30), "{elapsed:?}");

    // Release the permit once per child. The snapshot's active set rotates.
    let _ = many_tx.send(());
    let second = started_rx.recv().await.expect("second child started");
    let _ = many_tx.send(());
    let third = started_rx.recv().await.expect("third child started");
    let _ = many_tx.send(());
    assert_ne!(first.session_id, second.session_id);
    assert_ne!(second.session_id, third.session_id);

    wait_until("all children to finish", || {
        worker.subagent_snapshot().is_empty()
    })
    .await;
    wait_until("three envelopes", || parent_envelopes(&worker).len() >= 3).await;
    wait_until("the parent to go idle", || !worker.is_busy()).await;
    for description in ["many one", "many two", "many three"] {
        let child = index_child(description);
        assert_eq!(
            worker.session_status(&child.id),
            SubagentState::Completed,
            "{description} was not completed"
        );
        assert_eq!(child.model.as_deref(), Some("mock/scripted"));
        assert_eq!(child.effort.as_deref(), Some("medium"));
        let header = Session::open(SessionIndex::path_for(&child.id))
            .expect("child header")
            .header;
        assert_eq!(header.model.as_deref(), Some("mock/scripted"));
        assert_eq!(header.effort.as_deref(), Some("medium"));
    }

    // The locked index exposes the same children and their depth.
    let children = worker.session_children(&parent_id);
    assert_eq!(children.len(), 3, "{children:#?}");
    assert!(
        children
            .iter()
            .all(|info| info.parent_id.as_deref() == Some(parent_id.as_str()))
    );
    let descendants = worker.session_descendants(&parent_id);
    assert_eq!(descendants.len(), 3);
    assert!(descendants.iter().all(|(depth, _)| *depth == 1));

    // A child that fails on its own is failed, not completed, in both the
    // event and the transcript.
    worker
        .prompt("spawn failing".to_string())
        .await
        .expect("failing prompt");
    let failing = index_child("failing child");
    wait_until("the failing run_end", || {
        session_has_run_end(&failing.id, "error")
    })
    .await;
    assert_eq!(worker.session_status(&failing.id), SubagentState::Failed);
    let failed_event = timeout_event(&mut events, |event| {
        matches!(
            event,
            AgentEvent::Subagent {
                session_id,
                state,
                ..
            } if session_id == &failing.id && state == "error"
        )
    })
    .await;
    assert!(failed_event, "a failed child did not emit state=error");
    wait_until("the parent after the failure", || !worker.is_busy()).await;

    // An explicit cancel marks the selected child and records aborted.
    let (cancel_release_tx, cancel_release_rx) = oneshot::channel();
    provider.set_cancel_release(cancel_release_rx);
    worker
        .prompt("spawn cancel".to_string())
        .await
        .expect("cancel prompt");
    let cancel_started = started_rx.recv().await.expect("cancel child started");
    wait_until("the cancel child in the snapshot", || {
        worker
            .subagent_snapshot()
            .iter()
            .any(|row| row.session_id == cancel_started.session_id)
    })
    .await;
    assert!(
        worker.cancel_subagent(&cancel_started.session_id),
        "cancel_subagent found no live child"
    );
    // A second cancel is not a new cancellation.
    assert!(!worker.cancel_subagent(&cancel_started.session_id));
    let _ = cancel_release_tx.send(());
    wait_until("the cancelled run_end", || {
        session_has_run_end(&cancel_started.session_id, "aborted")
    })
    .await;
    assert_eq!(
        worker.session_status(&cancel_started.session_id),
        SubagentState::Cancelled
    );
    let cancelled_event = timeout_event(&mut events, |event| {
        matches!(
            event,
            AgentEvent::Subagent {
                session_id,
                state,
                ..
            } if session_id == &cancel_started.session_id && state == "cancelled"
        )
    })
    .await;
    assert!(cancelled_event, "a cancelled child did not emit its event");

    // Nested children carry the grandparent link and depth 2, both live and in
    // the locked index after they finish.
    let _ = worker.eval(",set subagentDepth 2").await;
    let (grandchild_release_tx, grandchild_release_rx) = oneshot::channel();
    provider.set_grandchild_release(grandchild_release_rx);
    worker
        .prompt("spawn grandparent".to_string())
        .await
        .expect("grandparent prompt");
    let grandparent = index_child("grandparent");
    wait_until("the grandchild session", || {
        !index_children("grandchild").is_empty()
    })
    .await;
    wait_until("the nested running snapshot", || {
        worker
            .subagent_snapshot()
            .iter()
            .any(|row| row.depth == 2 && row.state == SubagentState::Running)
    })
    .await;
    let nested: Vec<SubagentInfo> = worker
        .subagent_snapshot()
        .into_iter()
        .filter(|row| row.depth == 2)
        .collect();
    assert_eq!(nested.len(), 1, "{nested:#?}");
    assert_eq!(
        nested[0].parent_session_id, grandparent.id,
        "the nested row did not link to its direct parent"
    );
    assert_eq!(nested[0].state, SubagentState::Running);
    let _ = grandchild_release_tx.send(());
    wait_until("the nested run_end", || {
        session_has_run_end(&grandparent.id, "done")
    })
    .await;
    wait_until("all nested children to finish", || {
        worker.subagent_snapshot().is_empty()
    })
    .await;
    wait_until("the parent to go idle again", || !worker.is_busy()).await;
    let descendants = worker.session_descendants(&parent_id);
    assert!(
        descendants
            .iter()
            .any(|(depth, info)| *depth == 2 && info.description.as_deref() == Some("grandchild")),
        "{descendants:#?}"
    );
    assert_eq!(
        worker.state_json()["subagentsRunning"],
        serde_json::json!(0)
    );
    assert!(
        provider.parent_requests.load(Ordering::SeqCst) > 0,
        "the parent never ran"
    );
}

fn running_rows(rows: &[SubagentInfo]) -> usize {
    rows.iter()
        .filter(|row| row.state == SubagentState::Running)
        .count()
}

fn queued_rows(rows: &[SubagentInfo]) -> usize {
    rows.iter()
        .filter(|row| row.state == SubagentState::Queued)
        .count()
}

async fn timeout_event<F>(
    events: &mut tokio::sync::broadcast::Receiver<AgentEvent>,
    mut matches: F,
) -> bool
where
    F: FnMut(&AgentEvent) -> bool,
{
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        match tokio::time::timeout(Duration::from_millis(100), events.recv()).await {
            Ok(Ok(event)) if matches(&event) => return true,
            Ok(Ok(_)) | Err(_) => continue,
            Ok(Err(_)) => return false,
        }
    }
    false
}
