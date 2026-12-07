//! Background subagents: child sessions, their runs, and the synthetic
//! `<background-result>` message delivered to the parent when a child goes idle.
//!
//! The manager holds a [`Weak<Inner>`] rather than a strong parent handle. The
//! parent `Inner` owns `Arc<SubagentManager>` so the tool can reach the host,
//! and a strong child-to-parent edge would form a cycle: `Inner` -> manager ->
//! `Inner`. A weak edge also means a child that outlives its worker cannot keep
//! the worker alive; it sees the parent gone and reports nothing.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use tokio::sync::Notify;

use intron_agent::Agent;
use intron_core::agent::RunEndReason;
use intron_core::error::{Error, Result};
use intron_core::event::AgentEvent;
use intron_core::message::Message;
use intron_core::prompt::PromptSections;
use intron_core::selection::choice_effort;
use intron_core::session::Session;
use intron_core::session_index::SessionIndex;
use intron_core::settings::Settings;
use intron_core::subagent::{
    SubagentHandle, SubagentHost, SubagentInfo, SubagentRequest, SubagentState,
};
use intron_core::tool::{ToolContext, ToolRegistry};
use intron_scheme::hooks::SchemeHooks;
use intron_scheme::scope::Scope;

use crate::{Inner, Worker, WorkerHooks};

/// The result body when a completed child produced no prose.
pub const NO_TEXT: &str = "Subagent completed without a text response.";

/// A running or queued child. The join handle is retained so shutdown and
/// cancellation can reach it; the result itself is delivered by the task.
struct ChildHandle {
    parent_session_id: String,
    /// The label, profile and resolved model/effort are captured at spawn so
    /// the overview does not have to re-read the index or guess the parent's
    /// selection while the child is live.
    description: String,
    agent: String,
    model: String,
    effort: Option<String>,
    depth: u32,
    /// False until the concurrency permit is acquired. A child waiting for a
    /// permit is queued, not running.
    running: Arc<AtomicBool>,
    started_at: std::time::Instant,
    abort: Arc<AtomicBool>,
    /// Set only by an explicit cancel. A child that aborts on its own still
    /// delivers an error result; a child the parent cancelled does not start a
    /// fresh parent run.
    cancelled: Arc<AtomicBool>,
    join: tokio::task::JoinHandle<()>,
}

/// A small dynamic concurrency limiter. `subagentConcurrency` can be changed
/// with `,set`, so a fixed semaphore would need a restart. Waiting tasks are
/// woken on release; the tool itself never awaits this.
struct Limiter {
    active: Mutex<usize>,
    notify: Notify,
}

impl Limiter {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            active: Mutex::new(0),
            notify: Notify::new(),
        })
    }

    async fn acquire(self: &Arc<Self>, limit: usize) -> Permit {
        loop {
            let notified = self.notify.notified();
            {
                let mut active = self.active.lock().expect("subagent limiter poisoned");
                if *active < limit.max(1) {
                    *active += 1;
                    return Permit {
                        limiter: Arc::clone(self),
                    };
                }
            }
            notified.await;
        }
    }
}

struct Permit {
    limiter: Arc<Limiter>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        if let Ok(mut active) = self.limiter.active.lock() {
            *active = active.saturating_sub(1);
        }
        self.limiter.notify.notify_one();
    }
}

pub struct SubagentManager {
    parent: Weak<Inner>,
    limiter: Arc<Limiter>,
    children: Mutex<HashMap<String, ChildHandle>>,
    /// One async lock per child session that is being woken by a nested
    /// child's background result. Two results for the same grandparent must
    /// not run its agent concurrently.
    delivery_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl SubagentManager {
    pub(crate) fn new(parent: Weak<Inner>) -> Self {
        Self {
            parent,
            limiter: Limiter::new(),
            children: Mutex::new(HashMap::new()),
            delivery_locks: Mutex::new(HashMap::new()),
        }
    }

    fn parent(&self) -> Result<Arc<Inner>> {
        self.parent
            .upgrade()
            .ok_or_else(|| Error::message("the parent worker is gone; the child cannot start"))
    }

    /// Cancel a session's running children and, recursively, their children.
    /// A cancelled child records `run_end: aborted` but does not deliver a
    /// background result, because the parent run the result belongs to was
    /// itself cancelled.
    pub fn cancel_tree(&self, parent_session_id: &str) -> usize {
        let Ok(children) = self.children.lock() else {
            return 0;
        };
        let mut cancelled_ids = vec![parent_session_id.to_string()];
        let mut count = 0;
        let mut index = 0;
        while index < cancelled_ids.len() {
            let parent = cancelled_ids[index].clone();
            index += 1;
            for (id, handle) in children.iter() {
                if handle.parent_session_id == parent && !handle.cancelled.load(Ordering::Relaxed) {
                    handle.cancelled.store(true, Ordering::Relaxed);
                    handle.abort.store(true, Ordering::Relaxed);
                    cancelled_ids.push(id.clone());
                    count += 1;
                }
            }
        }
        count
    }

    /// How many children are running or queued. The status row can show this
    /// without opening the child transcripts.
    pub fn running(&self) -> usize {
        self.children
            .lock()
            .map(|children| {
                children
                    .values()
                    .filter(|handle| !handle.join.is_finished())
                    .count()
            })
            .unwrap_or(0)
    }

    /// A point-in-time snapshot of every live child (queued or running). A
    /// terminal child is removed from the manager before its event is sent;
    /// the UI merges this snapshot with the event tracker and the session
    /// index, which is the audit record.
    pub fn snapshot(&self) -> Vec<SubagentInfo> {
        let Ok(children) = self.children.lock() else {
            return Vec::new();
        };
        let mut rows: Vec<SubagentInfo> = children
            .iter()
            .map(|(session_id, handle)| SubagentInfo {
                session_id: session_id.clone(),
                parent_session_id: handle.parent_session_id.clone(),
                description: handle.description.clone(),
                agent: handle.agent.clone(),
                model: handle.model.clone(),
                effort: handle.effort.clone(),
                depth: handle.depth,
                state: if handle.running.load(Ordering::Relaxed) {
                    SubagentState::Running
                } else {
                    SubagentState::Queued
                },
                started_at: Some(handle.started_at),
            })
            .collect();
        // Active rows first; within a group, the newest child first. A stable
        // order keeps a selected row from jumping while the list refreshes.
        rows.sort_by(|a, b| {
            b.state
                .is_active()
                .cmp(&a.state.is_active())
                .then_with(|| b.started_at.cmp(&a.started_at))
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        rows
    }

    /// Cancel a selected child and every descendant it has in this manager.
    /// Unlike [`SubagentManager::cancel_tree`], the selected child itself is
    /// included. Returns how many handles were newly cancelled.
    pub fn cancel_subtree(&self, session_id: &str) -> usize {
        let Ok(children) = self.children.lock() else {
            return 0;
        };
        let mut count = 0;
        if let Some(handle) = children.get(session_id) {
            if !handle.cancelled.swap(true, Ordering::Relaxed) {
                handle.abort.store(true, Ordering::Relaxed);
                count += 1;
            }
        }
        let mut cancelled_ids = vec![session_id.to_string()];
        let mut index = 0;
        while index < cancelled_ids.len() {
            let parent = cancelled_ids[index].clone();
            index += 1;
            for (id, handle) in children.iter() {
                if handle.parent_session_id == parent
                    && !handle.cancelled.swap(true, Ordering::Relaxed)
                {
                    handle.abort.store(true, Ordering::Relaxed);
                    cancelled_ids.push(id.clone());
                    count += 1;
                }
            }
        }
        count
    }

    fn remove(&self, session_id: &str) {
        if let Ok(mut children) = self.children.lock() {
            children.remove(session_id);
        }
    }

    /// Whether this exact child has a live handle. A queued child is active.
    pub fn is_active(&self, session_id: &str) -> bool {
        self.children
            .lock()
            .map(|children| {
                children
                    .get(session_id)
                    .is_some_and(|handle| !handle.join.is_finished())
            })
            .unwrap_or(false)
    }

    fn delivery_lock(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .delivery_locks
            .lock()
            .expect("subagent delivery locks poisoned");
        locks
            .entry(session_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Wake a child session that is itself the parent of a nested child. The
    /// root session has a real `Worker`; a nested parent has only its
    /// transcript, so this appends the envelope and runs one agent for that
    /// session. Two results for one session are serialized by its delivery
    /// lock.
    async fn deliver_to_child(
        self: &Arc<Self>,
        parent: Arc<Inner>,
        session_id: String,
        text: String,
    ) {
        let lock = self.delivery_lock(&session_id);
        let _guard = lock.lock().await;
        // If the TUI is attached to this nested parent, it already owns the
        // session handle. Append through that handle instead of opening a
        // second writer and running an agent the UI cannot see.
        let attached_here = parent
            .attached
            .read()
            .ok()
            .and_then(|attached| attached.as_ref().map(|attached| attached.id.clone()))
            .as_deref()
            == Some(session_id.as_str());
        if attached_here {
            let current = match parent.session.read() {
                Ok(current) => Arc::clone(&current),
                Err(poisoned) => Arc::clone(&poisoned.into_inner()),
            };
            if let Ok(mut session) = current.lock() {
                let _ = session.append_message(Message::user(text));
            }
            if let Ok(mut index) = parent.session_index.lock() {
                index.touch(&session_id, None);
                let _ = index.save();
            }
            return;
        }
        let path = SessionIndex::path_for(&session_id);
        let mut session = match Session::open(&path) {
            Ok(session) => session,
            Err(error) => {
                tracing::warn!(%error, session = %session_id, "could not open a child session for delivery");
                return;
            }
        };
        if let Err(error) = session.append_message(Message::user(text)) {
            tracing::warn!(%error, session = %session_id, "could not append a nested background result");
            return;
        }
        if let Ok(mut index) = parent.session_index.lock() {
            index.touch(&session_id, None);
            let _ = index.save();
        }
        let session = Arc::new(Mutex::new(session));
        let depth = depth_of(&parent, &session_id);
        let settings = settings_for(&parent);
        let max_depth = max_depth(&parent);
        let tools = tools_for_depth(&parent.tools, depth, max_depth);
        let (model, effort) = child_model_and_effort(
            &parent,
            &SubagentRequest {
                parent_session_id: root_session_id(&parent),
                project_id: parent.project_id.clone(),
                cwd: parent.cwd.clone(),
                description: "background result".to_string(),
                prompt: String::new(),
                agent: "general".to_string(),
                model: None,
                effort: None,
                depth: depth.saturating_sub(1),
                resume_session_id: Some(session_id.clone()),
            },
            &settings,
        );
        let messages = session
            .lock()
            .map(|session| session.context_messages())
            .unwrap_or_default();
        let mut prompt = Worker {
            inner: parent.clone(),
        }
        .build_root_prompt();
        prompt.set(
            "subagent",
            85,
            format!(
                "You are a subagent running in child session {session_id}.\n\
                 A nested child finished and its `<background-result>` is the latest user message.\n\
                 Continue your task, then return one concise final answer for your parent."
            ),
        );
        let abort = Arc::new(AtomicBool::new(false));
        let tool_context = ToolContext {
            cwd: parent.cwd.clone(),
            session_id: session_id.clone(),
            project_id: parent.project_id.clone(),
            abort: abort.clone(),
            reads: Arc::new(Mutex::new(HashMap::new())),
            cwd_override: Some(parent.runtime.cwd_override()),
            subagents: Some(self.clone() as Arc<dyn SubagentHost>),
            subagent_depth: depth,
            agent_id: session_id.clone(),
        };
        let session_for_message = session.clone();
        let index_for_message = parent.session_index.clone();
        let id_for_message = session_id.clone();
        let on_message: Arc<dyn Fn(&Message) + Send + Sync> = Arc::new(move |message: &Message| {
            if let Ok(mut session) = session_for_message.lock() {
                let _ = session.append_message(message.clone());
            }
            if let Ok(mut index) = index_for_message.lock() {
                index.touch(&id_for_message, None);
            }
        });
        let session_for_end = session.clone();
        let index_for_end = parent.session_index.clone();
        let id_for_end = session_id.clone();
        let on_run_end: Arc<dyn Fn(RunEndReason, u32) + Send + Sync> =
            Arc::new(move |reason: RunEndReason, turns: u32| {
                if let Ok(mut session) = session_for_end.lock() {
                    let _ = session.append_run_end(reason.as_str(), turns);
                }
                if let Ok(mut index) = index_for_end.lock() {
                    index.touch(&id_for_end, None);
                }
            });
        let hooks = Arc::new(WorkerHooks {
            scheme: SchemeHooks::new(parent.scheme.host.clone()),
            steering: Arc::new(Mutex::new(Vec::new())),
            follow_up: Arc::new(Mutex::new(Vec::new())),
            abort: abort.clone(),
        });
        let provider = match parent.provider.read() {
            Ok(provider) => provider.clone(),
            Err(_) => return,
        };
        let (events, _) = tokio::sync::mpsc::unbounded_channel();
        let mut agent = Agent {
            provider,
            tools,
            hooks,
            settings,
            session_id: session_id.clone(),
            model,
            effort,
            messages,
            prompt,
            tool_context,
            abort,
            events,
            on_message,
            on_run_end,
        };
        let _outcome = agent.run().await;
        parent
            .scheme
            .host
            .clear_scope_tree(&Scope::agent(&session_id));
        if let Ok(mut index) = parent.session_index.lock() {
            index.touch(&session_id, None);
            let _ = index.save();
        }
    }
}

fn root_session_id(parent: &Inner) -> String {
    parent.root_session_id.clone()
}

fn depth_of(parent: &Arc<Inner>, session_id: &str) -> u32 {
    let Ok(index) = parent.session_index.lock() else {
        return 1;
    };
    let mut depth = 0;
    let mut current = index.get(session_id).cloned();
    while let Some(info) = current {
        let Some(parent_id) = info.parent_id else {
            break;
        };
        depth += 1;
        current = index.get(&parent_id).cloned();
    }
    depth
}

/// Build the registry a child at `depth` should see. At the limit the
/// `subagent` tool is removed, so a nested spawn is impossible even if a model
/// remembers the name.
pub fn tools_for_depth(tools: &ToolRegistry, depth: u32, max_depth: u32) -> ToolRegistry {
    if depth >= max_depth {
        tools.without(&["subagent"])
    } else {
        tools.clone()
    }
}

impl SubagentHost for SubagentManager {
    fn spawn(&self, request: SubagentRequest) -> Result<SubagentHandle> {
        let parent = self.parent()?;
        let manager = parent
            .subagents
            .get()
            .cloned()
            .ok_or_else(|| Error::message("the subagent manager is not installed"))?;

        let parent_session_id = request.parent_session_id.clone();
        let child_depth = request.depth.saturating_add(1);
        let max_depth = max_depth(&parent);
        let settings = settings_for(&parent);
        let (model, effort) = child_model_and_effort(&parent, &request, &settings);

        // Continue an existing child only when it really belongs to this
        // parent. A session id from another tree is rejected instead of being
        // silently adopted.
        let (child_id, mut child_file, resumed) = if let Some(session_id) =
            &request.resume_session_id
        {
            let info = parent
                .session_index
                .lock()
                .map_err(|_| Error::message("session index poisoned"))?
                .get(session_id)
                .cloned()
                .ok_or_else(|| Error::message(format!("no such child session: {session_id}")))?;
            if info.parent_id.as_deref() != Some(parent_session_id.as_str()) {
                return Err(Error::message(format!(
                    "session {session_id} is not a child of {parent_session_id}"
                )));
            }
            let path = SessionIndex::path_for(session_id);
            if !path.is_file() {
                return Err(Error::message(format!(
                    "child session file is missing: {}",
                    path.display()
                )));
            }
            let session = Session::open(&path)?;
            (session_id.clone(), session, true)
        } else {
            let (info, path) = {
                let mut index = parent
                    .session_index
                    .lock()
                    .map_err(|_| Error::message("session index poisoned"))?;
                let info = index.create_child(
                    request.project_id.clone(),
                    request.cwd.clone(),
                    parent_session_id.clone(),
                    request.agent.clone(),
                    request.description.clone(),
                    request.description.clone(),
                );
                index.set_child_model(&info.id, &model, effort.as_deref());
                let path = SessionIndex::path_for(&info.id);
                index.save()?;
                (info, path)
            };
            let session = match Session::create_child_with_model(
                &path,
                info.id.clone(),
                request.cwd.display().to_string(),
                parent_session_id.clone(),
                request.agent.clone(),
                request.description.clone(),
                Some(model.clone()),
                effort.clone(),
            ) {
                Ok(session) => session,
                Err(error) => {
                    // Do not leave an index entry whose transcript never
                    // appeared.
                    if let Ok(mut index) = parent.session_index.lock() {
                        index.sessions.retain(|entry| entry.id != info.id);
                        let _ = index.save();
                    }
                    return Err(error);
                }
            };
            (info.id, session, false)
        };

        // The task is a real user message, never only a system-prompt section.
        // Providers reject a request whose context has no user or assistant
        // message, and the child transcript must carry its own task so the
        // child can be inspected and resumed. A resumed child gets the
        // follow-up as its newest user message, after the existing
        // conversation.
        let task = child_task_message(&request, resumed);
        if let Err(error) = child_file.append_message(task) {
            if !resumed {
                // Do not leave an index entry whose transcript never became
                // usable.
                if let Ok(mut index) = parent.session_index.lock() {
                    index.sessions.retain(|entry| entry.id != child_id);
                    let _ = index.save();
                }
            }
            return Err(error);
        }
        let child_session = Arc::new(Mutex::new(child_file));
        let child_messages = child_session
            .lock()
            .map(|session| session.context_messages())
            .unwrap_or_default();

        let child_abort = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(false));
        let child_tools = tools_for_depth(&parent.tools, child_depth, max_depth);
        let handle_description = request.description.clone();
        let handle_agent = request.agent.clone();
        let handle_model = model.clone();
        let handle_effort = effort.clone();
        let handle_started_at = std::time::Instant::now();
        let prompt = child_prompt(
            &parent,
            &request,
            &child_id,
            &parent_session_id,
            child_depth,
            max_depth,
        );

        let tool_context = ToolContext {
            cwd: request.cwd.clone(),
            session_id: child_id.clone(),
            project_id: request.project_id.clone(),
            abort: child_abort.clone(),
            reads: Arc::new(Mutex::new(HashMap::new())),
            cwd_override: Some(parent.runtime.cwd_override()),
            subagents: Some(manager.clone() as Arc<dyn SubagentHost>),
            subagent_depth: child_depth,
            agent_id: child_id.clone(),
        };

        let provider = parent
            .provider
            .read()
            .map_err(|_| Error::message("provider poisoned"))?
            .clone();
        let hooks = Arc::new(WorkerHooks {
            scheme: SchemeHooks::new(parent.scheme.host.clone()),
            steering: Arc::new(Mutex::new(Vec::new())),
            follow_up: Arc::new(Mutex::new(Vec::new())),
            abort: child_abort.clone(),
        });

        let session_for_message = child_session.clone();
        let index_for_message = parent.session_index.clone();
        let message_id = child_id.clone();
        let on_message: Arc<dyn Fn(&Message) + Send + Sync> = Arc::new(move |message: &Message| {
            if let Ok(mut session) = session_for_message.lock() {
                let _ = session.append_message(message.clone());
            }
            if let Ok(mut index) = index_for_message.lock() {
                index.touch(&message_id, None);
            }
        });
        let session_for_end = child_session.clone();
        let index_for_end = parent.session_index.clone();
        let end_id = child_id.clone();
        let on_run_end: Arc<dyn Fn(RunEndReason, u32) + Send + Sync> =
            Arc::new(move |reason: RunEndReason, turns: u32| {
                if let Ok(mut session) = session_for_end.lock() {
                    let _ = session.append_run_end(reason.as_str(), turns);
                }
                if let Ok(mut index) = index_for_end.lock() {
                    index.touch(&end_id, None);
                }
            });

        // Child events deliberately do not enter the parent's broadcast: the
        // TUI renders one transcript. A compact Subagent event reports the
        // lifecycle instead.
        let (events, _) = tokio::sync::mpsc::unbounded_channel();
        let mut agent = Agent {
            provider,
            tools: child_tools,
            hooks,
            settings,
            session_id: child_id.clone(),
            model,
            effort,
            messages: child_messages,
            prompt,
            tool_context,
            abort: child_abort.clone(),
            events,
            on_message,
            on_run_end,
        };

        let concurrency = concurrency(&parent);
        let limiter = self.limiter.clone();
        let manager_for_task = manager.clone();
        let parent_for_task = parent.clone();
        let child_for_task = child_id.clone();
        let description = request.description.clone();
        let cancelled_for_task = cancelled.clone();
        let running_for_task = running.clone();
        let agent_session = child_session.clone();
        let parent_session_for_task = parent_session_id.clone();
        let join = tokio::spawn(async move {
            // The tool returned before this point. A queued child waits here
            // without blocking the parent.
            let _permit = limiter.acquire(concurrency).await;
            running_for_task.store(true, Ordering::Relaxed);
            let outcome = if cancelled_for_task.load(Ordering::Relaxed) {
                if let Ok(mut session) = agent_session.lock() {
                    let _ = session.append_run_end("aborted", 0);
                }
                None
            } else {
                Some(agent.run().await)
            };
            manager_for_task.remove(&child_for_task);
            // A child's Agent(id) registrations do not outlive it. The Scheme
            // host is process-wide, so this clears what the child registered
            // under its own session id; turn-scoped eval registrations still
            // use the root host session and are documented as shared.
            parent_for_task
                .scheme
                .host
                .clear_scope_tree(&Scope::agent(&child_for_task));
            if let Ok(mut index) = parent_for_task.session_index.lock() {
                index.touch(&child_for_task, None);
                let _ = index.save();
            }

            let cancelled = cancelled_for_task.load(Ordering::Relaxed);
            let (state, body) = match &outcome {
                None => (
                    SubagentState::Cancelled,
                    "Subagent was cancelled.".to_string(),
                ),
                Some(outcome) => {
                    let body = outcome
                        .final_message
                        .as_ref()
                        .map(Message::answer_text)
                        .unwrap_or_default();
                    let body = if body.trim().is_empty() {
                        NO_TEXT.to_string()
                    } else {
                        body
                    };
                    // The overview and the background envelope share this
                    // mapping: a run that hit its limit did not complete.
                    (SubagentState::from_run_end(outcome.reason.as_str()), body)
                }
            };
            let state_word = match state {
                SubagentState::Completed => "completed",
                SubagentState::Cancelled => "cancelled",
                _ => "error",
            };
            let _ = parent_for_task.events.send(AgentEvent::Subagent {
                session_id: child_for_task.clone(),
                parent_session_id: parent_session_for_task.clone(),
                description: description.clone(),
                state: state_word.to_string(),
            });
            if cancelled {
                // The parent aborted its whole tree. The child transcript
                // records the abort; starting a new parent run to report it
                // would undo the abort.
                return;
            }
            let envelope = background_result(
                &child_for_task,
                if state == SubagentState::Completed {
                    "completed"
                } else {
                    "error"
                },
                &description,
                &body,
            );
            if parent_session_for_task == root_session_id(&parent_for_task) {
                let worker = Worker {
                    inner: parent_for_task,
                };
                if let Err(error) = worker.deliver_background(envelope).await {
                    tracing::warn!(%error, child = %child_for_task, "could not deliver a background result");
                }
            } else {
                manager_for_task
                    .deliver_to_child(
                        parent_for_task.clone(),
                        parent_session_for_task.clone(),
                        envelope,
                    )
                    .await;
            }
        });

        if let Ok(mut children) = self.children.lock() {
            children.insert(
                child_id.clone(),
                ChildHandle {
                    parent_session_id,
                    description: handle_description,
                    agent: handle_agent,
                    model: handle_model,
                    effort: handle_effort,
                    depth: child_depth,
                    running,
                    started_at: handle_started_at,
                    abort: child_abort,
                    cancelled,
                    join,
                },
            );
        }
        let _ = parent.events.send(AgentEvent::Subagent {
            session_id: child_id.clone(),
            parent_session_id: request.parent_session_id,
            description: request.description,
            state: "started".to_string(),
        });
        Ok(SubagentHandle {
            session_id: child_id,
        })
    }

    fn cancel(&self, session_id: &str) -> bool {
        let Ok(children) = self.children.lock() else {
            return false;
        };
        let Some(handle) = children.get(session_id) else {
            return false;
        };
        handle.cancelled.store(true, Ordering::Relaxed);
        handle.abort.store(true, Ordering::Relaxed);
        true
    }

    fn cancel_all(&self) -> usize {
        let Ok(children) = self.children.lock() else {
            return 0;
        };
        for handle in children.values() {
            handle.cancelled.store(true, Ordering::Relaxed);
            handle.abort.store(true, Ordering::Relaxed);
        }
        children.len()
    }

    fn max_depth(&self) -> u32 {
        self.parent
            .upgrade()
            .map(|parent| max_depth(&parent))
            .unwrap_or(1)
    }
}

fn settings_for(parent: &Inner) -> Settings {
    // `,set` writes the Scheme host copy; it is the live settings the UI and
    // the manager should both see.
    parent
        .scheme
        .host
        .settings
        .read()
        .map(|settings| settings.clone())
        .or_else(|_| {
            parent
                .settings
                .lock()
                .map(|settings| settings.clone())
                .map_err(|_| ())
        })
        .unwrap_or_default()
}

fn max_depth(parent: &Inner) -> u32 {
    settings_for(parent).subagent_depth
}

fn concurrency(parent: &Inner) -> usize {
    settings_for(parent).subagent_concurrency.max(1)
}

fn stored_effort(parent: &Inner, model: &str) -> Option<String> {
    parent
        .scheme
        .host
        .settings
        .read()
        .ok()
        .and_then(|settings| settings.effort_for(model).map(str::to_string))
        .or_else(|| {
            parent
                .settings
                .lock()
                .ok()
                .and_then(|settings| settings.effort_for(model).map(str::to_string))
        })
}

fn effort_for(parent: &Inner, model: &str) -> Option<String> {
    let stored = stored_effort(parent, model);
    let metadata = parent.model_metadata.read().ok()?;
    match metadata.iter().find(|choice| choice.id == model) {
        Some(choice) if choice.efforts.is_empty() => None,
        Some(choice) => choice_effort(stored.as_deref(), choice),
        None => stored,
    }
}

fn child_model_and_effort(
    parent: &Arc<Inner>,
    request: &SubagentRequest,
    settings: &Settings,
) -> (String, Option<String>) {
    let parent_worker = Worker {
        inner: Arc::clone(parent),
    };
    match request.model.as_deref().filter(|model| !model.is_empty()) {
        Some(model) => (
            model.to_string(),
            request.effort.clone().or_else(|| effort_for(parent, model)),
        ),
        None => (
            settings.model.clone(),
            request.effort.clone().or_else(|| parent_worker.effort()),
        ),
    }
}

/// The user message that starts or continues a child. A new child gets the
/// label and the full task; a resumed child gets only the follow-up, because
/// its earlier task and answers are already in its transcript.
fn child_task_message(request: &SubagentRequest, resumed: bool) -> Message {
    if resumed {
        Message::user(request.prompt.clone())
    } else {
        Message::user(format!(
            "Task: {}\n\n{}",
            request.description, request.prompt
        ))
    }
}

fn child_prompt(
    parent: &Arc<Inner>,
    request: &SubagentRequest,
    child_id: &str,
    parent_session_id: &str,
    depth: u32,
    max_depth: u32,
) -> PromptSections {
    let worker = Worker {
        inner: Arc::clone(parent),
    };
    let mut prompt = worker.build_prompt();
    // The task itself lives in the child's first user message. The system
    // prompt only carries identity, the parent link, and the final-answer
    // contract, so the task is not duplicated.
    let mut body = format!(
        "You are a subagent running in child session {child_id}, spawned by session {parent_session_id}.\n\
         Label: {}\n\
         The user messages in this session carry your task and any follow-up. Work autonomously with the tools available. The parent receives only your final text, not your transcript, so include the concrete result, paths and any remaining work. Return one concise final answer.",
        request.description
    );
    if depth >= max_depth {
        body.push_str("\nYou cannot spawn subagents at this depth.");
    }
    prompt.set("subagent", 85, body);
    prompt
}

/// Render the synthetic message the parent receives. The body is the child's
/// final text or an error, never its whole transcript.
pub fn background_result(session_id: &str, state: &str, description: &str, body: &str) -> String {
    let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let description = description.replace('"', "'");
    format!(
        "<background-result kind=\"subagent\" sessionID=\"{session_id}\" state=\"{state}\" description=\"{description}\">\n{body}\n</background-result>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use intron_core::tool::{ToolExecutor, ToolSpec};
    use serde_json::{Value, json};

    struct Stub {
        spec: ToolSpec,
    }

    #[async_trait::async_trait]
    impl ToolExecutor for Stub {
        fn spec(&self) -> &ToolSpec {
            &self.spec
        }

        async fn execute(
            &self,
            _ctx: &ToolContext,
            _call_id: &str,
            _args: Value,
        ) -> intron_core::tool::ToolResult {
            intron_core::tool::ToolResult::text("stub")
        }
    }

    #[test]
    fn a_child_at_the_depth_limit_loses_the_subagent_tool() {
        let tools = ToolRegistry::new();
        tools.register(Arc::new(Stub {
            spec: ToolSpec::new("read", "read", json!({"type": "object", "properties": {}})),
        }));
        tools.register(Arc::new(Stub {
            spec: ToolSpec::new(
                "subagent",
                "spawn",
                json!({"type": "object", "properties": {}}),
            ),
        }));

        let root = tools_for_depth(&tools, 0, 1);
        assert_eq!(
            root.names(),
            vec!["read".to_string(), "subagent".to_string()]
        );

        let child = tools_for_depth(&tools, 1, 1);
        assert_eq!(child.names(), vec!["read".to_string()]);
        assert!(child.get("subagent").is_none());
        // The parent registry is untouched.
        assert!(tools.get("subagent").is_some());
    }

    #[test]
    fn the_envelope_has_the_documented_shape() {
        let text = background_result(
            "ses_child",
            "completed",
            "review  parser",
            "the parser is fine",
        );
        assert!(text.starts_with(
            "<background-result kind=\"subagent\" sessionID=\"ses_child\" state=\"completed\" description=\"review parser\">"
        ));
        assert!(text.ends_with("</background-result>"));
        assert!(text.contains("\nthe parser is fine\n"));
    }

    #[test]
    fn a_description_cannot_break_the_attribute_quotes() {
        let text = background_result("s", "error", "a \"quoted\" label", "x");
        assert!(text.contains("description=\"a 'quoted' label\""));
    }

    fn request(prompt: &str) -> SubagentRequest {
        SubagentRequest {
            parent_session_id: "intr_parent".to_string(),
            project_id: "project".to_string(),
            cwd: std::path::PathBuf::from("/tmp"),
            description: "review parser".to_string(),
            prompt: prompt.to_string(),
            agent: "general".to_string(),
            model: None,
            effort: None,
            depth: 0,
            resume_session_id: None,
        }
    }

    #[test]
    fn a_new_child_task_is_a_user_message_with_the_label_and_prompt() {
        let message = child_task_message(&request("find the bug"), false);
        assert_eq!(message.role, intron_core::message::Role::User);
        assert_eq!(
            message.text(),
            "Task: review parser\n\nfind the bug",
            "the child task was not a labelled user message"
        );
    }

    #[test]
    fn a_resumed_child_gets_only_the_follow_up() {
        let message = child_task_message(&request("check the fix"), true);
        assert_eq!(message.role, intron_core::message::Role::User);
        assert_eq!(message.text(), "check the fix");
    }
}
