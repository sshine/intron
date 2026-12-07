//! The extension contract shared by the Scheme plugin layer and the TUI.
//!
//! Scheme plugins register capabilities through the bridges; Rust owns the
//! pieces that must touch the terminal or the composer. Keeping the shared
//! types here means neither side has to know where a capability came from.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::Result;

/// The Unicode cells of the default spinner.
const BLIP_WIDTH: usize = 16;
const BLIP_TRAIL: usize = 8;
const BLIP_BLANK: usize = 3;
const BLIP_SWEEPS: usize = 1;
const BLIP_CYCLE_HOLD: usize = 5;
const BLIP_DOT: &str = "·";
/// The head and trail glyphs twinkle as the head moves, so a blip reads as a
/// spark rather than a solid square.
const BLIP_HEAD_GLYPHS: [&str; 4] = ["✦", "✧", "✶", "✷"];
const BLIP_TRAIL_GLYPHS: [&str; 3] = ["∗", "⋆", "·"];
/// The trail, brightest at the head and fading to dark orange behind it.
pub const BLIP_TRAIL_COLORS: [&str; 8] = [
    "#fab283", "#e8a077", "#d28c66", "#b97654", "#9c6042", "#7d4a32", "#5f3725", "#3f2518",
];
pub const BLIP_INACTIVE: &str = "#2a1a12";

/// The default spinner: an orange firework that sweeps once each way on a
/// sixteen-cell strip at a leisurely pace.
///
/// This is also what the `spinner-blips` example plugin registers. A user
/// plugin that calls `register-spinner!` replaces it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpinnerSpec {
    pub frames: Vec<String>,
    pub interval_ms: u64,
    /// A `#rrggbb` colour, or `None` for the theme's primary (orange) colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Per-cell colours matching `frames`; empty fall back to `color`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frame_colors: Vec<Vec<String>>,
}

impl Default for SpinnerSpec {
    fn default() -> Self {
        let (frames, frame_colors) = blip_frames();
        Self {
            frames,
            interval_ms: 80,
            color: Some(BLIP_TRAIL_COLORS[0].to_string()),
            frame_colors,
        }
    }
}

fn blip_glyph(head: i32, direction: i32, cell: i32) -> &'static str {
    for distance in 0..BLIP_TRAIL as i32 {
        if head - direction * distance == cell {
            if distance == 0 {
                return BLIP_HEAD_GLYPHS[(head + direction).rem_euclid(4) as usize];
            }
            return BLIP_TRAIL_GLYPHS[((distance - 1 + head.abs()) as usize) % 3];
        }
    }
    BLIP_DOT
}

fn blip_frame(head: i32, direction: i32) -> String {
    (0..BLIP_WIDTH)
        .map(|cell| blip_glyph(head, direction, cell as i32))
        .collect()
}

fn blip_colors(head: i32, direction: i32) -> Vec<String> {
    (0..BLIP_WIDTH)
        .map(|cell| {
            let cell = cell as i32;
            for distance in 0..BLIP_TRAIL as i32 {
                if head - direction * distance == cell {
                    return BLIP_TRAIL_COLORS
                        .get(distance as usize)
                        .copied()
                        .unwrap_or(BLIP_INACTIVE)
                        .to_string();
                }
            }
            BLIP_INACTIVE.to_string()
        })
        .collect()
}

fn blip_frames() -> (Vec<String>, Vec<Vec<String>>) {
    let mut frames = Vec::new();
    let mut colors = Vec::new();
    let mut sweep = |direction: i32| {
        let mut heads: Vec<i32> = (0..BLIP_WIDTH as i32).collect();
        if direction == -1 {
            heads.reverse();
        }
        for head in heads {
            frames.push(blip_frame(head, direction));
            colors.push(blip_colors(head, direction));
        }
        for step in 1..=BLIP_TRAIL as i32 {
            let head = if direction == -1 {
                -step
            } else {
                BLIP_WIDTH as i32 - 1 + step
            };
            frames.push(blip_frame(head, direction));
            colors.push(blip_colors(head, direction));
        }
        let off = if direction == -1 {
            -(BLIP_TRAIL as i32)
        } else {
            BLIP_WIDTH as i32 - 1 + BLIP_TRAIL as i32
        };
        for _ in 0..BLIP_BLANK {
            frames.push(blip_frame(off, direction));
            colors.push(blip_colors(off, direction));
        }
    };
    for _ in 0..BLIP_SWEEPS {
        sweep(-1);
    }
    for _ in 0..BLIP_SWEEPS {
        sweep(1);
    }
    let off = BLIP_WIDTH as i32 - 1 + BLIP_TRAIL as i32;
    for _ in 0..BLIP_CYCLE_HOLD {
        frames.push(blip_frame(off, 1));
        colors.push(blip_colors(off, 1));
    }
    (frames, colors)
}

impl SpinnerSpec {
    /// The index of the visible frame at `elapsed`, measured from the start of
    /// the run. Deriving the frame from the clock keeps the animation smooth
    /// even when the UI redraws on a different cadence.
    pub fn frame_index_at(&self, elapsed: std::time::Duration) -> Option<usize> {
        if self.frames.is_empty() || self.interval_ms == 0 {
            return None;
        }
        let step = elapsed.as_millis() / u128::from(self.interval_ms);
        Some(usize::try_from(step).unwrap_or(usize::MAX) % self.frames.len())
    }

    /// The visible frame at `elapsed`.
    pub fn frame_at(&self, elapsed: std::time::Duration) -> &str {
        self.frame_index_at(elapsed)
            .and_then(|index| self.frames.get(index))
            .map(String::as_str)
            .unwrap_or("")
    }

    /// The per-cell colours of the visible frame, when it has any.
    pub fn frame_colors_at(&self, elapsed: std::time::Duration) -> Option<&[String]> {
        let index = self.frame_index_at(elapsed)?;
        self.frame_colors.get(index).map(Vec::as_slice)
    }
}

/// What the UI knows about the composer at the moment a Scheme key binding
/// runs. The UI refreshes it after every edit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposerSnapshot {
    pub text: String,
    pub cursor_row: u16,
    pub cursor_col: u16,
    /// The selected text, when a non-empty selection is active.
    pub selection: Option<String>,
}

/// A composer edit a Scheme plugin asked for.
///
/// Actions are queued rather than applied by the bridge: the bridge may run on
/// an interpreter task, while the text field belongs to the UI task. The UI
/// drains the queue after the key handler returns and applies each action
/// through the same controller path as a physical key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerAction {
    Insert(String),
    SetText(String),
    KillToLineStart,
    KillToLineEnd,
    Yank,
    Clear,
}

/// A loaded plugin, for `/plugins` and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginInfo {
    pub id: String,
    pub description: String,
    pub loaded: bool,
    pub error: Option<String>,
}

/// A stateless text generation request from a plugin.
///
/// This is the equivalent of OpenCode's `generate.text`: it uses the current
/// provider and credentials, does not create a session, and adds nothing to
/// the conversation. The implementation is the worker, which already owns the
/// provider.
#[async_trait]
pub trait TextGenerator: Send + Sync {
    async fn generate_text(&self, prompt: &str, model: Option<&str>) -> Result<String>;
}

use crate::event::AgentEvent;
use crate::message::Message;
use crate::provider::{Provider, ProviderRequest};

/// The plugin-facing name and payload for an agent event.
///
/// The names mirror OpenCode's session events where the concepts line up, so a
/// port of an OpenCode plugin reads naturally: `run-start`/`run-end` are
/// `session.execution.started`/`succeeded|failed|interrupted`, and tool events
/// carry the same fields the TUI uses.
pub fn agent_event(event: &AgentEvent) -> (&'static str, serde_json::Value) {
    use serde_json::json;
    match event {
        AgentEvent::AgentStart { session_id } => ("run-start", json!({"sessionId": session_id})),
        AgentEvent::TurnStart { turn } => ("turn-start", json!({"turn": turn})),
        AgentEvent::MessageStart { message } => ("message-start", json!({"message": message})),
        AgentEvent::MessageUpdate { message_id, update } => (
            "message-update",
            json!({"messageId": message_id, "update": update}),
        ),
        AgentEvent::MessageEnd { message } => ("message-end", json!({"message": message})),
        AgentEvent::ToolExecutionStart {
            tool_call_id,
            name,
            arguments,
        } => (
            "tool-start",
            json!({"toolCallId": tool_call_id, "name": name, "arguments": arguments}),
        ),
        AgentEvent::ToolExecutionEnd {
            tool_call_id,
            name,
            result,
            duration_ms,
        } => (
            "tool-end",
            json!({
                "toolCallId": tool_call_id,
                "name": name,
                "result": result,
                "durationMs": duration_ms,
            }),
        ),
        AgentEvent::TurnEnd { turn } => ("turn-end", json!({"turn": turn})),
        AgentEvent::RunEnd {
            reason,
            turns,
            message,
        } => (
            "run-end",
            json!({
                "reason": reason,
                "turns": turns,
                "message": message,
                "outcome": outcome(reason),
            }),
        ),
        AgentEvent::LimitReached {
            turns,
            max_turns,
            message,
            hint,
        } => (
            "limit-reached",
            json!({
                "turns": turns,
                "maxTurns": max_turns,
                "message": message,
                "hint": hint,
                "outcome": "failed",
            }),
        ),
        AgentEvent::AgentEnd => ("agent-end", json!({})),
        AgentEvent::Error { message } => ("error", json!({"message": message})),
        AgentEvent::History { entry_id, history } => {
            ("history", json!({"entryId": entry_id, "history": history}))
        }
        AgentEvent::Subagent {
            session_id,
            parent_session_id,
            description,
            state,
        } => (
            "subagent",
            json!({
                "sessionId": session_id,
                "parentSessionId": parent_session_id,
                "description": description,
                "state": state,
            }),
        ),
    }
}

/// The OpenCode-style outcome a run-end reason maps to.
pub fn outcome(reason: &str) -> &'static str {
    match reason {
        "done" | "terminated" | "hook" => "succeeded",
        "aborted" => "interrupted",
        _ => "failed",
    }
}

/// The one-shot request used by plugins. It deliberately has no tools and a
/// small output budget: a plugin that wants more can call the model again.
pub fn generate_request(model: &str, session_id: &str, prompt: &str) -> ProviderRequest {
    let mut request = ProviderRequest::new(
        model.to_string(),
        session_id.to_string(),
        vec![Message::user(prompt)],
    );
    request.max_tokens = Some(1024);
    request
}

/// A convenience for implementations that stream through a provider.
pub async fn collect_text(provider: &dyn Provider, request: ProviderRequest) -> Result<String> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let stream = provider.stream(request, tx);
    let message = stream.await?;
    while rx.try_recv().is_ok() {}
    Ok(message.answer_text())
}
