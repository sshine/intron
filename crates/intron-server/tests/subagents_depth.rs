//! With `subagentDepth = 2`, a child may spawn a grandchild, while the
//! grandchild has no `subagent` tool and its runtime attempt fails.

mod common;

use tokio::sync::mpsc;

use common::*;

#[tokio::test]
async fn a_higher_depth_allows_one_nested_generation_and_stops_there() {
    let directory = tempfile::tempdir().expect("tempdir");
    isolate_xdg(directory.path());
    let worker = mock_worker(directory.path()).await;
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let (finished_tx, mut _finished_rx) = mpsc::unbounded_channel();
    let (_many_tx, many_rx) = mpsc::unbounded_channel();
    let provider = FakeProvider::new(started_tx, finished_tx, many_rx);
    worker.install_provider(provider.clone());
    provider.set_parent(&worker.session_id());

    let _ = worker.eval(",set subagentDepth 2").await;
    worker
        .prompt("spawn grandparent".to_string())
        .await
        .expect("grandparent prompt");

    // The first child (depth 1) may spawn; that grandchild is depth 2.
    let grandparent_signal = started_rx.recv().await.expect("grandparent started");
    let grandparent = index_child("grandparent");
    assert_eq!(grandparent_signal.session_id, grandparent.id);
    assert_eq!(
        grandparent.parent_id.as_deref(),
        Some(worker.session_id().as_str())
    );

    wait_until("the grandchild envelope in the grandparent", || {
        let child = index_child("grandchild");
        session_message_text(&grandparent.id, "grandchild done")
            && session_has_run_end(&child.id, "done")
    })
    .await;
    let grandchild = index_child("grandchild");
    assert_eq!(
        grandchild.parent_id.as_deref(),
        Some(grandparent.id.as_str()),
        "the grandchild did not record the grandparent as its parent"
    );

    // The grandchild is at the limit: its attempt is a no-such-tool result.
    assert!(
        session_message_text(&grandchild.id, "no such tool: subagent"),
        "the depth-2 grandchild still had the subagent tool"
    );
    assert!(
        index_children("great-grandchild").is_empty(),
        "a child beyond the depth limit was created"
    );

    wait_until("the grandparent envelope", || {
        parent_envelopes(&worker)
            .iter()
            .any(|text| text.contains(&grandparent.id))
    })
    .await;
    wait_until("the parent to go idle", || !worker.is_busy()).await;
    assert!(
        parent_envelopes(&worker)
            .iter()
            .find(|text| text.contains(&grandparent.id))
            .is_some_and(|text| text.contains("grandparent done"))
    );
}
