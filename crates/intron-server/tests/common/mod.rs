//! Shared deterministic provider and helpers for the subagent integration
//! tests. Every test binary owns one Worker because the Scheme host is
//! process-wide, so each `tests/subagents_*.rs` file holds exactly one test.

#![allow(dead_code)]

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::json;
use tokio::sync::{Notify, mpsc::UnboundedSender, oneshot};

use intron_core::error::Result;
use intron_core::message::{ContentBlock, Message, Role, StopReason};
use intron_core::provider::{Provider, ProviderEvent, ProviderRequest};
use intron_core::selection::ModelChoice;
use intron_core::session::Session;
use intron_core::session_index::{SessionIndex, SessionInfo};
use intron_server::{Worker, WorkerOptions};

/// A child start signal, sent as soon as the fake child enters its scenario.
#[derive(Debug, Clone)]
pub struct ChildSignal {
    pub label: String,
    pub session_id: String,
}

/// One child request, so a test can assert inherited model and effort, the
/// task the child actually received, and the identity in its system prompt.
#[derive(Debug, Clone)]
pub struct ChildRequest {
    pub session_id: String,
    pub label: String,
    pub model: String,
    pub effort: Option<String>,
    pub system: String,
    pub user_texts: Vec<String>,
}

pub struct FakeProvider {
    parent: RwLock<Option<String>>,
    pub parent_requests: AtomicUsize,
    pub child_requests: Mutex<Vec<ChildRequest>>,
    finished: Mutex<HashSet<String>>,
    finished_tx: UnboundedSender<String>,
    started_tx: UnboundedSender<ChildSignal>,
    pub many_started: AtomicUsize,
    many_release: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<()>>,
    slow_release: Mutex<Option<oneshot::Receiver<()>>>,
    grandchild_release: Mutex<Option<oneshot::Receiver<()>>>,
    busy_release: Mutex<Option<oneshot::Receiver<()>>>,
    cancel_release: Mutex<Option<oneshot::Receiver<()>>>,
    parent_wait_entered: Mutex<Option<oneshot::Sender<()>>>,
    parent_wait_release: Notify,
    parent_wait_open: AtomicBool,
    continue_target: RwLock<Option<String>>,
}

impl FakeProvider {
    pub fn new(
        started_tx: UnboundedSender<ChildSignal>,
        finished_tx: UnboundedSender<String>,
        many_release: tokio::sync::mpsc::UnboundedReceiver<()>,
    ) -> Arc<Self> {
        Arc::new(Self {
            parent: RwLock::new(None),
            parent_requests: AtomicUsize::new(0),
            child_requests: Mutex::new(Vec::new()),
            finished: Mutex::new(HashSet::new()),
            finished_tx,
            started_tx,
            many_started: AtomicUsize::new(0),
            many_release: tokio::sync::Mutex::new(many_release),
            slow_release: Mutex::new(None),
            grandchild_release: Mutex::new(None),
            busy_release: Mutex::new(None),
            cancel_release: Mutex::new(None),
            parent_wait_entered: Mutex::new(None),
            parent_wait_release: Notify::new(),
            parent_wait_open: AtomicBool::new(false),
            continue_target: RwLock::new(None),
        })
    }

    pub fn set_parent(&self, session_id: &str) {
        if let Ok(mut parent) = self.parent.write() {
            *parent = Some(session_id.to_string());
        }
    }

    pub fn parent_id(&self) -> Option<String> {
        self.parent.read().ok().and_then(|parent| parent.clone())
    }

    pub fn child_finished(&self, session_id: &str) -> bool {
        self.finished
            .lock()
            .map(|finished| finished.contains(session_id))
            .unwrap_or(false)
    }

    pub fn child_request(&self, label: &str) -> Option<ChildRequest> {
        self.child_requests.lock().ok().and_then(|requests| {
            requests
                .iter()
                .rev()
                .find(|request| request.label == label)
                .cloned()
        })
    }

    pub fn set_slow_release(&self, receiver: oneshot::Receiver<()>) {
        if let Ok(mut slot) = self.slow_release.lock() {
            *slot = Some(receiver);
        }
    }

    /// Hold a depth-2 grandchild at its first request so an overview test can
    /// observe its live row. Other test binaries leave it open.
    pub fn set_grandchild_release(&self, receiver: oneshot::Receiver<()>) {
        if let Ok(mut slot) = self.grandchild_release.lock() {
            *slot = Some(receiver);
        }
    }

    pub fn set_busy_release(&self, receiver: oneshot::Receiver<()>) {
        if let Ok(mut slot) = self.busy_release.lock() {
            *slot = Some(receiver);
        }
    }

    pub fn set_cancel_release(&self, receiver: oneshot::Receiver<()>) {
        if let Ok(mut slot) = self.cancel_release.lock() {
            *slot = Some(receiver);
        }
    }

    pub fn set_parent_wait(&self, sender: oneshot::Sender<()>) {
        if let Ok(mut slot) = self.parent_wait_entered.lock() {
            *slot = Some(sender);
        }
    }

    pub fn open_parent_wait(&self) {
        self.parent_wait_open.store(true, Ordering::SeqCst);
        self.parent_wait_release.notify_waiters();
    }

    pub fn set_continue_target(&self, session_id: &str) {
        if let Ok(mut target) = self.continue_target.write() {
            *target = Some(session_id.to_string());
        }
    }

    fn note_started(&self, label: &str, session_id: &str) {
        let _ = self.started_tx.send(ChildSignal {
            label: label.to_string(),
            session_id: session_id.to_string(),
        });
    }

    fn note_finished(&self, session_id: &str) {
        if let Ok(mut finished) = self.finished.lock() {
            finished.insert(session_id.to_string());
        }
        let _ = self.finished_tx.send(session_id.to_string());
    }

    async fn parent_reply(&self, request: &ProviderRequest) -> Message {
        self.parent_requests.fetch_add(1, Ordering::SeqCst);
        let last_user = request
            .messages
            .iter()
            .rposition(|message| message.role == Role::User);
        let has_result_after_user = last_user.is_some_and(|index| {
            request.messages[index + 1..]
                .iter()
                .any(|message| message.role == Role::ToolResult)
        });
        let last_user_text = last_user
            .map(|index| request.messages[index].text())
            .unwrap_or_default();

        if has_result_after_user {
            if last_user_text.contains("spawn busy") {
                let entered = self
                    .parent_wait_entered
                    .lock()
                    .ok()
                    .and_then(|mut slot| slot.take());
                if let Some(entered) = entered {
                    let _ = entered.send(());
                }
                while !self.parent_wait_open.load(Ordering::SeqCst) {
                    self.parent_wait_release.notified().await;
                }
                return reply(request, "parent busy turn done", StopReason::Stop);
            }
            return reply(request, "parent ok", StopReason::Stop);
        }

        if last_user_text.contains("spawn slow") {
            return tool_call(request, "slow child", "work slowly", None, None);
        }
        if last_user_text.contains("spawn empty") {
            return tool_call(request, "empty answer", "say nothing", None, None);
        }
        if last_user_text.contains("spawn depth") {
            return tool_call(request, "depth probe", "try to nest", None, None);
        }
        if last_user_text.contains("spawn cancel") {
            return tool_call(request, "cancel child", "run until cancelled", None, None);
        }
        if last_user_text.contains("spawn failing") {
            return tool_call(request, "failing child", "fail", None, None);
        }
        if last_user_text.contains("spawn override") {
            return tool_call(
                request,
                "override child",
                "use the override model",
                Some("fake/other"),
                None,
            );
        }
        if last_user_text.contains("spawn busy") {
            return tool_call(
                request,
                "busy child",
                "wait while the parent works",
                None,
                None,
            );
        }
        if last_user_text.contains("spawn grandparent") {
            return tool_call(request, "grandparent", "spawn a grandchild", None, None);
        }
        if last_user_text.contains("continue child") {
            let target = self
                .continue_target
                .read()
                .ok()
                .and_then(|target| target.clone());
            return tool_call(
                request,
                "continued child",
                "continue the existing child",
                None,
                target.as_deref(),
            );
        }
        if last_user_text.contains("bad resume") {
            let parent = self.parent_id();
            return tool_call(
                request,
                "bad child",
                "resume a non-child",
                None,
                parent.as_deref(),
            );
        }
        if last_user_text.contains("spawn many") {
            return multi_tool_call(
                request,
                &[
                    ("many one", "first parallel task"),
                    ("many two", "second parallel task"),
                    ("many three", "third parallel task"),
                ],
            );
        }
        reply(request, "parent ok", StopReason::Stop)
    }

    async fn child_reply(&self, request: &ProviderRequest, session_id: &str) -> Message {
        let system = request
            .messages
            .iter()
            .find(|message| message.role == Role::System)
            .map(Message::text)
            .unwrap_or_default();
        let label = [
            "slow child",
            "empty answer",
            "depth probe",
            "cancel child",
            "failing child",
            "override child",
            "busy child",
            "grandparent",
            "grandchild",
            "continued child",
            "many one",
            "many two",
            "many three",
        ]
        .into_iter()
        .find(|label| system.contains(&format!("Label: {label}")))
        .unwrap_or("unknown")
        .to_string();
        let user_texts = request
            .messages
            .iter()
            .filter(|message| message.role == Role::User)
            .map(Message::text)
            .collect();
        if let Ok(mut requests) = self.child_requests.lock() {
            requests.push(ChildRequest {
                session_id: session_id.to_string(),
                label: label.clone(),
                model: request.model.clone(),
                effort: request.effort.clone(),
                system,
                user_texts,
            });
        }
        match label.as_str() {
            "empty answer" => {
                self.note_finished(session_id);
                reply(request, "", StopReason::Stop)
            }
            "depth probe" => {
                let attempted = request
                    .messages
                    .iter()
                    .any(|message| message.role == Role::ToolResult);
                if attempted {
                    self.note_finished(session_id);
                    reply(request, "child depth done", StopReason::Stop)
                } else {
                    tool_call(request, "nested probe", "try a nested child", None, None)
                }
            }
            "failing child" => {
                self.note_finished(session_id);
                reply(request, "child exploded", StopReason::Error)
            }
            "cancel child" => {
                self.note_started(&label, session_id);
                let release = self
                    .cancel_release
                    .lock()
                    .ok()
                    .and_then(|mut slot| slot.take());
                if let Some(release) = release {
                    let _ = release.await;
                }
                self.note_finished(session_id);
                if request
                    .abort
                    .as_ref()
                    .is_some_and(|abort| abort.load(Ordering::Relaxed))
                {
                    aborted(request)
                } else {
                    reply(request, "cancel child was not aborted", StopReason::Stop)
                }
            }
            "busy child" => {
                self.note_started(&label, session_id);
                let release = self
                    .busy_release
                    .lock()
                    .ok()
                    .and_then(|mut slot| slot.take());
                if let Some(release) = release {
                    let _ = release.await;
                }
                self.note_finished(session_id);
                reply(request, "busy child result", StopReason::Stop)
            }
            "slow child" => {
                self.note_started(&label, session_id);
                let release = self
                    .slow_release
                    .lock()
                    .ok()
                    .and_then(|mut slot| slot.take());
                if let Some(release) = release {
                    let _ = release.await;
                }
                self.note_finished(session_id);
                reply(request, "slow child result", StopReason::Stop)
            }
            "grandparent" => {
                self.note_started(&label, session_id);
                let attempted = request
                    .messages
                    .iter()
                    .any(|message| message.role == Role::ToolResult);
                if attempted {
                    self.note_finished(session_id);
                    reply(request, "grandparent done", StopReason::Stop)
                } else {
                    tool_call(request, "grandchild", "nested task", None, None)
                }
            }
            "many one" | "many two" | "many three" => {
                self.many_started.fetch_add(1, Ordering::SeqCst);
                self.note_started(&label, session_id);
                let mut release = self.many_release.lock().await;
                let _ = release.recv().await;
                drop(release);
                self.note_finished(session_id);
                reply(request, "many result", StopReason::Stop)
            }
            "continued child" => {
                self.note_started(&label, session_id);
                self.note_finished(session_id);
                reply(request, "continued result", StopReason::Stop)
            }
            "override child" => {
                self.note_finished(session_id);
                reply(request, "override result", StopReason::Stop)
            }
            "grandchild" => {
                self.note_started(&label, session_id);
                let release = self
                    .grandchild_release
                    .lock()
                    .ok()
                    .and_then(|mut slot| slot.take());
                if let Some(release) = release {
                    let _ = release.await;
                }
                let attempted = request
                    .messages
                    .iter()
                    .any(|message| message.role == Role::ToolResult);
                if attempted {
                    self.note_finished(session_id);
                    reply(request, "grandchild done", StopReason::Stop)
                } else {
                    tool_call(request, "great-grandchild", "too deep", None, None)
                }
            }
            _ => {
                self.note_finished(session_id);
                reply(request, "child result", StopReason::Stop)
            }
        }
    }
}

fn reply(request: &ProviderRequest, text: &str, stop: StopReason) -> Message {
    let content = if text.is_empty() {
        Vec::new()
    } else {
        vec![ContentBlock::text(text)]
    };
    let mut message = Message::new(Role::Assistant, content);
    message.stop_reason = Some(stop);
    message.model = Some(request.model.clone());
    message
}

fn aborted(request: &ProviderRequest) -> Message {
    reply(request, "aborted", StopReason::Aborted)
}

fn tool_call(
    request: &ProviderRequest,
    description: &str,
    prompt: &str,
    model: Option<&str>,
    session: Option<&str>,
) -> Message {
    let mut arguments = json!({"description": description, "prompt": prompt});
    if let Some(model) = model {
        arguments["model"] = json!(model);
    }
    if let Some(session) = session {
        arguments["sessionID"] = json!(session);
    }
    let mut message = Message::new(
        Role::Assistant,
        vec![ContentBlock::ToolCall {
            id: format!("call-{description}"),
            name: "subagent".to_string(),
            arguments,
            arguments_error: None,
        }],
    );
    message.stop_reason = Some(StopReason::ToolCalls);
    message.model = Some(request.model.clone());
    message
}

fn multi_tool_call(request: &ProviderRequest, tasks: &[(&str, &str)]) -> Message {
    let content = tasks
        .iter()
        .map(|(description, prompt)| ContentBlock::ToolCall {
            id: format!("call-{description}"),
            name: "subagent".to_string(),
            arguments: json!({"description": description, "prompt": prompt}),
            arguments_error: None,
        })
        .collect();
    let mut message = Message::new(Role::Assistant, content);
    message.stop_reason = Some(StopReason::ToolCalls);
    message.model = Some(request.model.clone());
    message
}

#[async_trait]
impl Provider for FakeProvider {
    fn name(&self) -> &str {
        "fake"
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        Ok(vec!["fake/scripted".to_string()])
    }

    async fn model_choices(&self) -> Result<Vec<ModelChoice>> {
        Ok(vec![
            ModelChoice {
                id: "mock/scripted".to_string(),
                current: false,
                efforts: vec!["low".to_string(), "medium".to_string(), "high".to_string()],
                default_effort: Some("medium".to_string()),
                effort: None,
            },
            ModelChoice {
                id: "fake/other".to_string(),
                current: false,
                efforts: vec!["low".to_string(), "high".to_string()],
                default_effort: Some("high".to_string()),
                effort: None,
            },
        ])
    }

    async fn stream(
        &self,
        request: ProviderRequest,
        _tx: UnboundedSender<ProviderEvent>,
    ) -> Result<Message> {
        let session_id = request.session_id.clone();
        if self.parent_id().as_deref() == Some(session_id.as_str()) {
            Ok(self.parent_reply(&request).await)
        } else {
            Ok(self.child_reply(&request, &session_id).await)
        }
    }
}

pub fn isolate_xdg(root: &std::path::Path) {
    for (name, dir) in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_RUNTIME_DIR", "runtime"),
    ] {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).expect("xdg dir");
        // This is the only test in the binary.
        unsafe {
            std::env::set_var(name, path);
        }
    }
    unsafe {
        std::env::remove_var("OPENCODE_API_KEY");
        std::env::remove_var("OPENCODE_GO_API_KEY");
    }
}

pub async fn mock_worker(root: &std::path::Path) -> Worker {
    Worker::new(WorkerOptions {
        cwd: Some(root.to_path_buf()),
        provider: Some("mock".to_string()),
        no_init: true,
        no_skills: true,
        ..WorkerOptions::default()
    })
    .await
    .expect("mock worker")
}

pub async fn wait_until<F>(label: &str, mut condition: F)
where
    F: FnMut() -> bool,
{
    let started = Instant::now();
    while !condition() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "timed out waiting for {label}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub fn index_child(description: &str) -> SessionInfo {
    SessionIndex::load()
        .expect("session index")
        .sessions
        .into_iter()
        .find(|info| info.description.as_deref() == Some(description))
        .unwrap_or_else(|| panic!("no child described {description}"))
}

pub fn index_children(description: &str) -> Vec<SessionInfo> {
    SessionIndex::load()
        .expect("session index")
        .sessions
        .into_iter()
        .filter(|info| info.description.as_deref() == Some(description))
        .collect()
}

pub fn session_has_run_end(session_id: &str, reason: &str) -> bool {
    Session::open(SessionIndex::path_for(session_id))
        .map(|session| {
            session.entries().iter().any(|entry| {
                entry.kind == "run_end" && entry.stop_reason.as_deref() == Some(reason)
            })
        })
        .unwrap_or(false)
}

pub fn session_message_text(session_id: &str, needle: &str) -> bool {
    Session::open(SessionIndex::path_for(session_id))
        .map(|session| {
            session
                .context_messages()
                .iter()
                .any(|message| message.text().contains(needle))
        })
        .unwrap_or(false)
}

pub fn parent_envelopes(worker: &Worker) -> Vec<String> {
    worker
        .messages()
        .into_iter()
        .filter(|message| {
            message.role == Role::User
                && message
                    .text()
                    .starts_with("<background-result kind=\"subagent\"")
        })
        .map(|message| message.text())
        .collect()
}

pub fn parent_tool_result(worker: &Worker, needle: &str) -> bool {
    worker
        .messages()
        .iter()
        .any(|message| message.role == Role::ToolResult && message.text().contains(needle))
}
