//! The core async contract, completion delivery, failure, empty text, metadata,
//! model inheritance, depth, and session continuation. One Worker per binary
//! because the Scheme host is process-wide.

mod common;

use std::sync::atomic::Ordering;

use tokio::sync::{mpsc, oneshot};

use common::*;
use intron_core::message::Role;
use intron_core::session::Session;
use intron_core::session_index::SessionIndex;

#[tokio::test]
async fn background_subagents_return_first_and_deliver_later() {
    let directory = tempfile::tempdir().expect("tempdir");
    isolate_xdg(directory.path());
    let worker = mock_worker(directory.path()).await;

    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let (finished_tx, mut _finished_rx) = mpsc::unbounded_channel();
    let (_many_tx, many_rx) = mpsc::unbounded_channel();
    let provider = FakeProvider::new(started_tx, finished_tx, many_rx);
    worker.install_provider(provider.clone());
    provider.set_parent(&worker.session_id());
    // The override model needs its advertised efforts in the metadata cache.
    worker.list_models().await.expect("model metadata");
    let parent_id = worker.session_id();

    // 1. The tool returns while the child is provably still running.
    let (slow_release_tx, slow_release_rx) = oneshot::channel();
    provider.set_slow_release(slow_release_rx);
    worker
        .prompt("spawn slow".to_string())
        .await
        .expect("prompt");
    let signal = started_rx.recv().await.expect("slow child started");
    assert_eq!(signal.label, "slow child");
    let slow = index_child("slow child");
    assert_eq!(signal.session_id, slow.id);
    assert!(
        !provider.child_finished(&slow.id),
        "the child gate was open when the tool returned"
    );
    assert!(
        parent_tool_result(&worker, &format!("sessionID: {}", slow.id)),
        "the tool result did not name the child session"
    );
    assert!(
        parent_envelopes(&worker).is_empty(),
        "the envelope arrived before the child finished"
    );

    // 2. The completed child delivers the exact envelope and the parent runs.
    let _ = slow_release_tx.send(());
    wait_until("the slow envelope", || {
        parent_envelopes(&worker)
            .iter()
            .any(|text| text.contains(&slow.id))
    })
    .await;
    wait_until("the parent follow-up", || !worker.is_busy()).await;
    let envelope = parent_envelopes(&worker)
        .into_iter()
        .find(|text| text.contains(&slow.id))
        .expect("slow envelope");
    assert_eq!(
        envelope,
        format!(
            "<background-result kind=\"subagent\" sessionID=\"{}\" state=\"completed\" description=\"slow child\">\nslow child result\n</background-result>",
            slow.id
        )
    );
    let messages = worker.messages();
    let envelope_index = messages
        .iter()
        .position(|message| message.text() == envelope)
        .expect("envelope in the transcript");
    assert!(
        messages[envelope_index + 1..]
            .iter()
            .any(
                |message| message.role == intron_core::message::Role::Assistant
                    && message.answer_text().contains("parent ok")
            ),
        "the parent did not answer after the envelope"
    );

    // Metadata is in both the index and the child header. The handle the tool
    // returned, the header, and the delivered envelope all name the child, not
    // the parent.
    assert_eq!(slow.parent_id.as_deref(), Some(parent_id.as_str()));
    assert_eq!(slow.agent.as_deref(), Some("general"));
    assert_eq!(slow.description.as_deref(), Some("slow child"));
    assert_ne!(slow.id, parent_id, "a child reused the parent session id");
    assert!(
        parent_tool_result(&worker, &format!("sessionID: {}", slow.id)),
        "the spawn handle did not name the child header id"
    );
    assert!(
        envelope.contains(&format!("sessionID=\"{}\"", slow.id)),
        "the delivery did not reference the child header id"
    );
    let child_session = Session::open(SessionIndex::path_for(&slow.id)).expect("child session");
    let header = &child_session.header;
    assert_eq!(
        header.id, slow.id,
        "the header id differs from the handle id"
    );
    assert_eq!(
        header.provider_session_id, header.id,
        "the child provider session borrowed another id"
    );
    assert_eq!(header.parent_id.as_deref(), Some(parent_id.as_str()));
    assert_eq!(header.agent.as_deref(), Some("general"));
    assert_eq!(header.description.as_deref(), Some("slow child"));

    // The child's transcript starts with its task as a user message.
    let child_user_texts: Vec<_> = child_session
        .context_messages()
        .into_iter()
        .filter(|message| message.role == Role::User)
        .map(|message| message.text())
        .collect();
    assert_eq!(child_user_texts.len(), 1, "{child_user_texts:?}");
    assert!(
        child_user_texts[0].contains("Task: slow child"),
        "{child_user_texts:?}"
    );
    assert!(
        child_user_texts[0].contains("work slowly"),
        "{child_user_texts:?}"
    );

    // The first child request carries the task as a user message and still
    // identifies the child and its parent in the system prompt.
    let request = provider.child_request("slow child").expect("slow request");
    assert!(
        request
            .user_texts
            .iter()
            .any(|text| text.contains("work slowly")),
        "the child request had no user task: {:?}",
        request.user_texts
    );
    assert!(
        request
            .system
            .contains("You are a subagent running in child session"),
        "{}",
        request.system
    );
    assert!(request.system.contains(&parent_id), "{}", request.system);
    assert!(
        request.system.contains("Label: slow child"),
        "{}",
        request.system
    );
    assert!(
        !request.system.contains("work slowly"),
        "the task was duplicated in the system prompt"
    );
    // The child inherited the parent's model and effective effort.
    assert_eq!(request.model, "mock/scripted");
    assert_eq!(request.effort.as_deref(), Some("medium"));

    // 3. A child with no prose gets the documented body.
    worker
        .prompt("spawn empty".to_string())
        .await
        .expect("empty prompt");
    let empty = index_child("empty answer");
    wait_until("the empty envelope", || {
        parent_envelopes(&worker)
            .iter()
            .any(|text| text.contains(&empty.id))
    })
    .await;
    let empty_envelope = parent_envelopes(&worker)
        .into_iter()
        .find(|text| text.contains(&empty.id))
        .expect("empty envelope");
    assert!(empty_envelope.contains("state=\"completed\""));
    assert!(empty_envelope.contains("completed without a text response"));

    // 4. A child error is an error result, not a fake success.
    worker
        .prompt("spawn failing".to_string())
        .await
        .expect("failing prompt");
    let failing = index_child("failing child");
    wait_until("the failing envelope", || {
        parent_envelopes(&worker)
            .iter()
            .any(|text| text.contains(&failing.id))
    })
    .await;
    let failing_envelope = parent_envelopes(&worker)
        .into_iter()
        .find(|text| text.contains(&failing.id))
        .expect("failing envelope");
    assert!(failing_envelope.contains("state=\"error\""));
    assert!(failing_envelope.contains("child exploded"));

    // 5. A model override changes the model and resolves its advertised effort.
    worker
        .prompt("spawn override".to_string())
        .await
        .expect("override prompt");
    let override_child = index_child("override child");
    wait_until("the override envelope", || {
        parent_envelopes(&worker)
            .iter()
            .any(|text| text.contains(&override_child.id))
    })
    .await;
    let request = provider
        .child_request("override child")
        .expect("override request");
    assert_eq!(request.model, "fake/other");
    assert_eq!(request.effort.as_deref(), Some("high"));

    // 6. At maxDepth 1 the child registry has no subagent tool.
    worker
        .prompt("spawn depth".to_string())
        .await
        .expect("depth prompt");
    let depth = index_child("depth probe");
    wait_until("the depth envelope", || {
        parent_envelopes(&worker)
            .iter()
            .any(|text| text.contains(&depth.id))
    })
    .await;
    assert!(
        session_message_text(&depth.id, "no such tool: subagent"),
        "the child could still see the subagent tool"
    );

    // 7. Continuing a child reuses its session and history, and only a real
    //    child may be continued.
    provider.set_continue_target(&slow.id);
    worker
        .prompt("continue child".to_string())
        .await
        .expect("continue prompt");
    wait_until("the continued envelope", || {
        parent_envelopes(&worker)
            .iter()
            .any(|text| text.contains(&slow.id) && text.contains("continued result"))
    })
    .await;
    assert_eq!(
        index_children("slow child").len(),
        1,
        "continuing created a second child session"
    );
    assert!(
        session_message_text(&slow.id, "slow child result"),
        "the resumed child lost its previous context"
    );
    let resumed_session =
        Session::open(SessionIndex::path_for(&slow.id)).expect("resumed child session");
    let resumed_user_texts: Vec<_> = resumed_session
        .context_messages()
        .into_iter()
        .filter(|message| message.role == Role::User)
        .map(|message| message.text())
        .collect();
    assert_eq!(resumed_user_texts.len(), 2, "{resumed_user_texts:?}");
    assert!(
        resumed_user_texts[0].contains("work slowly"),
        "the resumed child lost its original task: {resumed_user_texts:?}"
    );
    assert_eq!(
        resumed_user_texts[1], "continue the existing child",
        "the follow-up was not appended as a user message"
    );
    let continued = provider
        .child_request("continued child")
        .expect("continued request");
    assert_eq!(continued.session_id, slow.id);
    assert_eq!(
        continued.user_texts, resumed_user_texts,
        "the resumed request did not carry the child transcript"
    );

    worker
        .prompt("bad resume".to_string())
        .await
        .expect("bad resume prompt");
    assert!(
        parent_tool_result(&worker, "is not a child of"),
        "resuming the parent session as a child was not rejected"
    );
    assert!(
        index_children("bad child").is_empty(),
        "a rejected resume created a child"
    );

    wait_until("the parent to go idle", || !worker.is_busy()).await;
    assert!(provider.parent_requests.load(Ordering::SeqCst) > 0);
}
