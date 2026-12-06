//! More spawns than permits: every tool call returns, the extra children queue,
//! and no child is dropped. A permit release is a channel token, not a sleep.

mod common;

use tokio::sync::mpsc;

use common::*;

#[tokio::test]
async fn spawns_beyond_the_concurrency_limit_queue_without_dropping_a_child() {
    let directory = tempfile::tempdir().expect("tempdir");
    isolate_xdg(directory.path());
    let worker = mock_worker(directory.path()).await;
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let (finished_tx, mut finished_rx) = mpsc::unbounded_channel();
    let (many_tx, many_rx) = mpsc::unbounded_channel();
    let provider = FakeProvider::new(started_tx, finished_tx, many_rx);
    worker.install_provider(provider.clone());
    provider.set_parent(&worker.session_id());

    let set = worker.eval(",set subagentConcurrency 1").await;
    assert!(set.ok, "{set:?}");
    assert_eq!(
        worker.state_json()["settings"]["subagentConcurrency"],
        serde_json::json!(1)
    );

    worker
        .prompt("spawn many".to_string())
        .await
        .expect("many prompt");

    // All three tool calls returned and all three sessions exist, but only one
    // child may hold the single permit.
    let running = worker
        .messages()
        .into_iter()
        .filter(|message| message.role == intron_core::message::Role::ToolResult)
        .map(|message| message.text())
        .collect::<String>()
        .matches("working in the background")
        .count();
    assert_eq!(running, 3, "not every tool call returned a running child");
    for description in ["many one", "many two", "many three"] {
        assert_eq!(
            index_children(description).len(),
            1,
            "{description} was not created"
        );
    }

    let first = started_rx.recv().await.expect("first child started");
    // A yield gives a broken limiter a chance to start the others; with one
    // permit held and no release sent, none may pass.
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        provider
            .many_started
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert!(
        finished_rx.try_recv().is_err(),
        "a child finished without a permit release"
    );
    let _ = many_tx.send(());
    assert!(first.label.starts_with("many"));

    let second = started_rx.recv().await.expect("second child started");
    assert_ne!(second.session_id, first.session_id);
    let _ = many_tx.send(());

    let third = started_rx.recv().await.expect("third child started");
    assert_ne!(third.session_id, first.session_id);
    assert_ne!(third.session_id, second.session_id);
    let _ = many_tx.send(());

    let mut finished = Vec::new();
    for _ in 0..3 {
        finished.push(finished_rx.recv().await.expect("child finished"));
    }
    finished.sort();
    finished.dedup();
    assert_eq!(finished.len(), 3, "a child was dropped");

    for description in ["many one", "many two", "many three"] {
        let child = index_child(description);
        wait_until(&format!("{description} run_end"), || {
            session_has_run_end(&child.id, "done")
        })
        .await;
    }
    wait_until("three envelopes", || parent_envelopes(&worker).len() >= 3).await;
    wait_until("the parent to go idle", || !worker.is_busy()).await;
    let envelopes = parent_envelopes(&worker);
    assert_eq!(envelopes.len(), 3);
    assert!(
        envelopes
            .iter()
            .all(|text| text.contains("state=\"completed\""))
    );
    assert_eq!(
        worker.state_json()["subagentsRunning"],
        serde_json::json!(0)
    );
}
