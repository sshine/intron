//! The subagent overview panel.
//!
//! The panel replaces the composer panel while it is open and pushes the
//! transcript up; it is not an overlay. A single list is deliberate: intron
//! has no shell registry and no PTY subsystem, so OpenCode's Shell and
//! Terminals tabs have no data source here.
//!
//! # Key map
//!
//! `Down` at the visual end of the composer (cursor after the last character)
//! opens the panel. An empty composer counts as the visual end, so the gesture
//! opens the empty-state panel instead of doing nothing; that is how the
//! feature is discovered. Mid-line and mid-history `Down` still moves the
//! cursor or browses history.
//!
//! While the list is open:
//!
//! | Key | Action |
//! |---|---|
//! | `Esc` | Close the panel; the composer draft is untouched |
//! | `Up` / `Down` | Move the selection; stops at the ends |
//! | `PgUp` / `PgDn` | Jump five rows |
//! | `Enter` | Open the selected child's read-only transcript |
//! | `^D` | Interrupt the selected active child and its subtree |
//! | `^A` | Toggle active-only / all children |
//! | `^C` | Close the panel, never abort the parent |
//! | printable | Close the panel and swallow the key |
//!
//! In the preview `Esc` returns to the list, `Up`/`Down` and `PgUp`/`PgDn`
//! scroll one line / one page, and `r` retries a transcript that was caught
//! mid-write. Full session switching is not implemented; the preview is
//! intentionally read-only rather than pretending the whole TUI moved.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use intron_core::message::{ContentBlock, Message as SessionMessage, Role as SessionRole};
use intron_core::session_index::{SessionIndex, SessionInfo};
use intron_core::subagent::{SubagentInfo, SubagentState};
use promptui_core::theme::Theme;
use promptui_core::widgets::message_list::{Message as UiMessage, MessageList, Role};
use promptui_core::widgets::scroll_box::{ScrollBox, Scrollable};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use unicode_width::UnicodeWidthStr;

use crate::truncate_width;

/// The list is capped like OpenCode's subagent list; more rows are reachable by
/// moving the selection.
pub(crate) const MAX_LIST_ROWS: usize = 5;
/// A preview grows to fit its transcript but never past this many rows.
const MAX_PREVIEW_ROWS: u16 = 12;
/// One top and one bottom half-block edge.
const PANEL_EDGE_ROWS: u16 = 2;
/// The top edge only. Offsets inside the panel start after this row.
const PANEL_TOP_EDGE_ROWS: u16 = 1;
const PANEL_HEADER_ROWS: u16 = 1;
const PANEL_HINT_ROWS: u16 = 1;
const PANEL_CHROME: u16 = PANEL_EDGE_ROWS + PANEL_HEADER_ROWS + PANEL_HINT_ROWS;
/// A description shorter than this is not useful; columns are dropped first.
const MIN_DESCRIPTION_WIDTH: usize = 10;
/// How many rows `PgUp` / `PgDn` jump in the list.
const PAGE_JUMP: usize = 5;

/// Tool output inside a preview is clipped per block, not per line, so one
/// runaway command cannot make the panel allocate an unbounded Text.
const PREVIEW_BLOCK_LIMIT: usize = 2_000;

/// One overview row. It merges the live manager snapshot, terminal events and
/// the session index; fields that only a live child knows are `None` for a
/// historical row and render as `—`.
#[derive(Debug, Clone)]
pub(crate) struct SubagentRow {
    pub(crate) session_id: String,
    pub(crate) parent_session_id: String,
    pub(crate) description: String,
    pub(crate) agent: String,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
    pub(crate) depth: u32,
    pub(crate) state: SubagentState,
    pub(crate) started_at: Option<Instant>,
    /// Set when the row becomes terminal so the elapsed time stops ticking.
    pub(crate) elapsed: Option<Duration>,
    pub(crate) created_at: Option<String>,
    /// Whether a terminal event or a `run_end` has already decided the state.
    /// A later live snapshot may start a new run on a resumed session.
    pub(crate) terminal: bool,
}

impl SubagentRow {
    pub(crate) fn from_info(info: SubagentInfo) -> Self {
        Self {
            session_id: info.session_id,
            parent_session_id: info.parent_session_id,
            description: info.description,
            agent: info.agent,
            model: Some(info.model),
            effort: info.effort,
            depth: info.depth,
            state: info.state,
            started_at: info.started_at,
            elapsed: None,
            created_at: None,
            terminal: !info.state.is_active(),
        }
    }

    pub(crate) fn from_history(depth: u32, info: &SessionInfo, state: SubagentState) -> Self {
        Self {
            session_id: info.id.clone(),
            parent_session_id: info.parent_id.clone().unwrap_or_default(),
            description: info
                .description
                .clone()
                .unwrap_or_else(|| info.title.clone()),
            agent: info.agent.clone().unwrap_or_else(|| "—".to_string()),
            model: info.model.clone(),
            effort: info.effort.clone(),
            depth,
            state,
            started_at: None,
            elapsed: None,
            created_at: Some(info.created_at.clone()),
            terminal: state != SubagentState::Unknown,
        }
    }

    fn refresh_from_info(&mut self, info: SubagentInfo) {
        self.parent_session_id = info.parent_session_id;
        self.description = info.description;
        self.agent = info.agent;
        self.model = Some(info.model);
        self.effort = info.effort;
        self.depth = info.depth;
        self.state = info.state;
        self.started_at = info.started_at;
        self.elapsed = None;
        self.terminal = !info.state.is_active();
    }

    fn elapsed_at(&self, now: Instant) -> Option<Duration> {
        self.elapsed.or_else(|| {
            self.started_at
                .map(|started| now.saturating_duration_since(started))
        })
    }
}

/// A loaded child transcript. The preview is read-only and never creates a
/// second `Worker`.
struct SubagentPreview {
    row: SubagentRow,
    messages: MessageList,
    scroll: ScrollBox,
    error: Option<PreviewError>,
}

impl std::fmt::Debug for SubagentPreview {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SubagentPreview")
            .field("session_id", &self.row.session_id)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// Why a transcript could not be shown. Every variant is retryable: the child
/// may simply not have flushed its first line or its final one yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewError {
    Missing,
    PartialWrite,
    Unreadable,
}

impl PreviewError {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Missing => "transcript is not available yet; press r to retry",
            Self::PartialWrite => "transcript is being written; press r to retry",
            Self::Unreadable => "transcript could not be read; press r to retry",
        }
    }
}

/// The panel's own state: rows, selection, filter and the optional preview.
#[derive(Debug, Default)]
pub(crate) struct SubagentPanel {
    open: bool,
    show_inactive: bool,
    rows: Vec<SubagentRow>,
    /// Selection is keyed by session id so a refresh cannot silently move it
    /// to a different child.
    selected: Option<String>,
    preview: Option<SubagentPreview>,
}

impl SubagentPanel {
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn is_preview(&self) -> bool {
        self.preview.is_some()
    }

    pub(crate) fn open(&mut self) {
        self.open = true;
        self.show_inactive = false;
        self.preview = None;
        self.ensure_selection(0);
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.preview = None;
    }

    /// Forget the previous session's rows after a real session handoff. Reopen
    /// the panel to load the new session's direct children.
    pub(crate) fn reset(&mut self) {
        self.open = false;
        self.show_inactive = false;
        self.rows.clear();
        self.selected = None;
        self.preview = None;
    }

    pub(crate) fn close_preview(&mut self) {
        self.preview = None;
    }

    pub(crate) fn toggle_filter(&mut self) {
        let previous = self.selected_position();
        self.show_inactive = !self.show_inactive;
        self.ensure_selection(previous);
    }

    /// Merge the live manager snapshot. The manager removes a child before its
    /// terminal event is sent, so a row that is absent here is kept until an
    /// event or the session index decides its state.
    pub(crate) fn refresh_live(&mut self, live: &[SubagentInfo]) {
        for info in live {
            if let Some(row) = self
                .rows
                .iter_mut()
                .find(|row| row.session_id == info.session_id)
            {
                row.refresh_from_info(info.clone());
            } else {
                self.rows.push(SubagentRow::from_info(info.clone()));
            }
        }
        sort_rows(&mut self.rows);
        self.ensure_selection(0);
    }

    /// Record a terminal `AgentEvent::Subagent`. An unseen child only enters
    /// the list while the panel is open; otherwise the session index is the
    /// audit record and the row arrives with its history.
    pub(crate) fn note_terminal(
        &mut self,
        session_id: &str,
        parent_session_id: &str,
        description: &str,
        state: SubagentState,
        now: Instant,
    ) {
        if let Some(row) = self
            .rows
            .iter_mut()
            .find(|row| row.session_id == session_id)
        {
            if !row.terminal {
                row.elapsed = row.elapsed_at(now);
            }
            row.state = state;
            row.terminal = true;
            if row.description.is_empty() {
                row.description = description.to_string();
            }
            let previous = self.selected_position();
            sort_rows(&mut self.rows);
            self.ensure_selection(previous);
            return;
        }
        if !self.open {
            return;
        }
        self.rows.push(SubagentRow {
            session_id: session_id.to_string(),
            parent_session_id: parent_session_id.to_string(),
            description: description.to_string(),
            agent: "—".to_string(),
            model: None,
            effort: None,
            depth: 0,
            state,
            started_at: None,
            elapsed: None,
            created_at: None,
            terminal: true,
        });
        sort_rows(&mut self.rows);
        self.ensure_selection(0);
    }

    /// Merge index-only rows. A live child wins; an event-terminal row keeps
    /// its state but still gains the metadata only the index has (its depth,
    /// agent and description).
    pub(crate) fn merge_history(
        &mut self,
        history: Vec<(u32, SessionInfo, SubagentState)>,
        live_ids: &HashSet<String>,
        now: Instant,
    ) {
        for (depth, info, state) in history {
            if live_ids.contains(&info.id) {
                continue;
            }
            if let Some(row) = self.rows.iter_mut().find(|row| row.session_id == info.id) {
                row.depth = depth;
                row.parent_session_id = info.parent_id.clone().unwrap_or_default();
                if row.description.is_empty() || row.description == "—" {
                    row.description = info
                        .description
                        .clone()
                        .unwrap_or_else(|| info.title.clone());
                }
                if row.agent == "—"
                    && let Some(agent) = &info.agent
                {
                    row.agent = agent.clone();
                }
                row.created_at = Some(info.created_at.clone());
                if !row.terminal {
                    row.elapsed = row.elapsed_at(now);
                    row.state = state;
                    row.terminal = state != SubagentState::Unknown;
                }
            } else {
                self.rows
                    .push(SubagentRow::from_history(depth, &info, state));
            }
        }
        sort_rows(&mut self.rows);
        self.ensure_selection(0);
    }

    pub(crate) fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn active_count(&self) -> usize {
        self.rows.iter().filter(|row| row.state.is_active()).count()
    }

    pub(crate) fn visible_rows(&self) -> Vec<&SubagentRow> {
        self.rows
            .iter()
            .filter(|row| self.show_inactive || row.state.is_active())
            .collect()
    }

    pub(crate) fn selected_row(&self) -> Option<&SubagentRow> {
        let selected = self.selected.as_deref()?;
        self.rows.iter().find(|row| row.session_id == selected)
    }

    pub(crate) fn selected_position(&self) -> usize {
        let Some(selected) = self.selected.as_deref() else {
            return 0;
        };
        self.visible_rows()
            .iter()
            .position(|row| row.session_id == selected)
            .unwrap_or(0)
    }

    pub(crate) fn select_next(&mut self) {
        self.move_selection(1);
    }

    pub(crate) fn select_previous(&mut self) {
        self.move_selection(-1);
    }

    pub(crate) fn select_page(&mut self, direction: i32) {
        let visible = self.visible_rows();
        if visible.is_empty() {
            self.selected = None;
            return;
        }
        let current = self.selected_position();
        let target = if direction > 0 {
            current.saturating_add(PAGE_JUMP)
        } else {
            current.saturating_sub(PAGE_JUMP)
        }
        .min(visible.len().saturating_sub(1));
        self.selected = Some(visible[target].session_id.clone());
    }

    fn move_selection(&mut self, direction: i32) {
        let visible = self.visible_rows();
        if visible.is_empty() {
            self.selected = None;
            return;
        }
        let current = self.selected_position();
        let target = if direction > 0 {
            current.saturating_add(1).min(visible.len() - 1)
        } else {
            current.saturating_sub(1)
        };
        self.selected = Some(visible[target].session_id.clone());
    }

    /// Select the old id when it is still visible; otherwise fall back to the
    /// remembered position, clamped into the new list.
    fn ensure_selection(&mut self, previous_position: usize) {
        let visible = self.visible_rows();
        if visible.is_empty() {
            self.selected = None;
            return;
        }
        if let Some(selected) = self.selected.as_deref()
            && visible.iter().any(|row| row.session_id == selected)
        {
            return;
        }
        let position = previous_position.min(visible.len() - 1);
        self.selected = Some(visible[position].session_id.clone());
    }

    pub(crate) fn desired_height(&self, width: u16) -> u16 {
        if let Some(preview) = &self.preview {
            let content = preview.messages.content_height(width.saturating_sub(2));
            let rows = content.clamp(3, MAX_PREVIEW_ROWS);
            PANEL_CHROME + rows
        } else {
            let rows = self.visible_rows().len().clamp(1, MAX_LIST_ROWS) as u16;
            PANEL_CHROME + rows
        }
    }

    pub(crate) fn open_preview(&mut self, row: &SubagentRow, theme: Theme) {
        let preview = SubagentPreview {
            row: row.clone(),
            messages: MessageList::new(theme),
            scroll: ScrollBox::new(),
            error: None,
        };
        self.preview = Some(load_preview(preview, theme));
    }

    /// Reload the current preview. Returns the error so the caller can add a
    /// transcript note; the panel keeps the error row either way.
    pub(crate) fn retry_preview(&mut self, theme: Theme) -> Option<PreviewError> {
        let preview = self.preview.take()?;
        let row = preview.row.clone();
        let mut reloaded = SubagentPreview {
            row,
            messages: MessageList::new(theme),
            scroll: ScrollBox::new(),
            error: None,
        };
        reloaded = load_preview(reloaded, theme);
        let error = reloaded.error;
        self.preview = Some(reloaded);
        error
    }

    pub(crate) fn preview_scroll_up(&mut self) {
        if let Some(preview) = self.preview.as_mut() {
            preview.scroll.scroll_up(1);
        }
    }

    pub(crate) fn preview_scroll_down(&mut self) {
        if let Some(preview) = self.preview.as_mut() {
            preview.scroll.scroll_down(1);
        }
    }

    pub(crate) fn preview_page_up(&mut self) {
        if let Some(preview) = self.preview.as_mut() {
            preview.scroll.page_up();
        }
    }

    pub(crate) fn preview_page_down(&mut self) {
        if let Some(preview) = self.preview.as_mut() {
            preview.scroll.page_down();
        }
    }

    pub(crate) fn render(&mut self, area: Rect, buf: &mut Buffer, theme: Theme) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        fill_panel(area, buf, theme);
        render_edge(area, Edge::Top, buf, theme);
        render_edge(area, Edge::Bottom, buf, theme);
        if self.preview.is_none() {
            render_rail(area, buf, theme);
        }
        if area.height >= 3 {
            let header = if let Some(preview) = &self.preview {
                preview.header(area.width as usize, theme)
            } else {
                self.header(area.width as usize, theme)
            };
            Paragraph::new(header)
                .style(Style::default().bg(theme.element_bg))
                .render(
                    Rect {
                        y: area.y + PANEL_TOP_EDGE_ROWS,
                        height: 1,
                        ..area
                    },
                    buf,
                );
        }
        if area.height >= 4 {
            let hint = if self.preview.is_some() {
                preview_hint(area.width as usize)
            } else {
                list_hint(area.width as usize, self.show_inactive)
            };
            Paragraph::new(Line::from(Span::styled(
                truncate_width(&hint, area.width.saturating_sub(2) as usize),
                Style::default().fg(theme.text_muted),
            )))
            .style(Style::default().bg(theme.element_bg))
            .render(
                Rect {
                    y: area.y + area.height - 2,
                    height: 1,
                    x: area.x + 1,
                    width: area.width.saturating_sub(2),
                },
                buf,
            );
        }
        let content = Rect {
            x: area.x + 1,
            y: area.y + PANEL_TOP_EDGE_ROWS + PANEL_HEADER_ROWS,
            width: area.width.saturating_sub(2),
            height: area.height.saturating_sub(PANEL_CHROME),
        };
        if content.height == 0 || content.width == 0 {
            return;
        }
        if self.preview.is_some() {
            self.render_preview(content, buf, theme);
        } else {
            self.render_list(content, buf, theme);
        }
    }

    fn header(&self, width: usize, theme: Theme) -> Line<'static> {
        let left = "Subagents".to_string();
        let active = self.active_count();
        let total = self.row_count();
        let right = format!("{active} active · {total} total");
        let fitted = fit_header(&left, &right, width.saturating_sub(2));
        Line::from(vec![
            Span::styled(
                format!(" {}", fitted.0),
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(fitted.1, Style::default().fg(theme.text_muted)),
        ])
    }

    fn render_list(&mut self, area: Rect, buf: &mut Buffer, theme: Theme) {
        let visible = self.visible_rows();
        if visible.is_empty() {
            let text = self.empty_state();
            Paragraph::new(Line::from(Span::styled(
                format!(
                    " {}",
                    truncate_width(&text, area.width.saturating_sub(1) as usize)
                ),
                Style::default().fg(theme.text_muted),
            )))
            .style(Style::default().bg(theme.element_bg))
            .render(Rect { height: 1, ..area }, buf);
            return;
        }
        let selected = self.selected_position();
        let height = area.height as usize;
        let start = window_start(selected, visible.len(), height);
        let now = Instant::now();
        let layout = ColumnLayout::for_rows(&visible, area.width as usize, now);
        for (offset, row) in visible.iter().skip(start).take(height).enumerate() {
            let selected = self
                .selected
                .as_deref()
                .is_some_and(|id| id == row.session_id);
            let line = row_line_with_layout(row, &layout, selected, now, theme);
            Paragraph::new(line)
                .style(Style::default().bg(theme.element_bg))
                .render(
                    Rect {
                        y: area.y + offset as u16,
                        height: 1,
                        ..area
                    },
                    buf,
                );
        }
    }

    fn empty_state(&self) -> String {
        if self.rows.is_empty() {
            "No subagents".to_string()
        } else if self.show_inactive {
            "No subagents to show".to_string()
        } else {
            "No active subagents · ^A shows inactive".to_string()
        }
    }

    fn render_preview(&mut self, area: Rect, buf: &mut Buffer, theme: Theme) {
        let Some(preview) = self.preview.as_mut() else {
            return;
        };
        if let Some(error) = preview.error {
            let style = Style::default().fg(theme.warning).bg(theme.element_bg);
            Paragraph::new(Line::from(Span::styled(
                truncate_width(error.message(), area.width as usize),
                style,
            )))
            .style(Style::default().bg(theme.element_bg))
            .render(Rect { height: 1, ..area }, buf);
            return;
        }
        preview.scroll.render(area, buf, &preview.messages);
    }
}

/// Load a child transcript from disk. The panel is read-only; the writer that
/// `Session::open` keeps is never used to append.
fn load_preview(preview: SubagentPreview, theme: Theme) -> SubagentPreview {
    let path = SessionIndex::path_for(&preview.row.session_id);
    load_preview_at(&path, preview, theme)
}

fn load_preview_at(
    path: &std::path::Path,
    mut preview: SubagentPreview,
    theme: Theme,
) -> SubagentPreview {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => {
            preview.error = Some(PreviewError::Missing);
            return preview;
        }
    };
    // A live child appends whole lines with a trailing newline. A file without
    // one was caught between `write` and `flush`, or a process died; show the
    // retry state rather than a silently incomplete transcript.
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        preview.error = Some(PreviewError::PartialWrite);
        return preview;
    }
    let session = match intron_core::session::Session::open(path) {
        Ok(session) => session,
        Err(_) => {
            preview.error = Some(PreviewError::Unreadable);
            return preview;
        }
    };
    preview.messages = MessageList::new(theme);
    for message in session.context_messages() {
        let text = preview_text(&message);
        if text.is_empty() {
            continue;
        }
        let role = match message.role {
            SessionRole::User => Role::User,
            SessionRole::Assistant => Role::Assistant,
            SessionRole::System | SessionRole::ToolResult => Role::System,
        };
        preview.messages.push(UiMessage::plain(role, text));
    }
    preview.error = None;
    preview
}

/// Convert one session message to preview text. The preview is an audit view,
/// so tool calls and results are kept; the session-switch replay deliberately
/// renders prose only and lives in `App::replay_session`.
fn preview_text(message: &SessionMessage) -> String {
    let mut lines = Vec::new();
    for block in &message.content {
        match block {
            ContentBlock::Text { text } => lines.push(text.clone()),
            ContentBlock::Thinking { .. } => {}
            ContentBlock::ToolCall {
                name, arguments, ..
            } => {
                let arguments = serde_json::to_string(arguments).unwrap_or_default();
                lines.push(format!("→ {name} {arguments}"));
            }
            ContentBlock::ToolResult {
                content, is_error, ..
            } => {
                let mut text = String::new();
                for block in content {
                    if let ContentBlock::Text { text: part } = block {
                        text.push_str(part);
                    }
                }
                let text: String = text.chars().take(PREVIEW_BLOCK_LIMIT).collect();
                let marker = if *is_error { "[error] " } else { "" };
                lines.push(format!("{marker}{text}"));
            }
        }
    }
    lines
        .into_iter()
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .take(PREVIEW_BLOCK_LIMIT)
        .collect()
}

fn sort_rows(rows: &mut [SubagentRow]) {
    rows.sort_by(|a, b| {
        b.state
            .is_active()
            .cmp(&a.state.is_active())
            .then_with(|| b.started_at.cmp(&a.started_at))
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
}

/// The first visible row when `selected` must stay on screen in `height`
/// rows. It only moves when the selection leaves the window.
fn window_start(selected: usize, total: usize, height: usize) -> usize {
    if height == 0 || total <= height {
        return 0;
    }
    selected
        .saturating_add(1)
        .saturating_sub(height)
        .min(total - height)
}

/// The panel height that leaves at least three transcript rows.
pub(crate) fn clamp_panel_height(desired: u16, screen_height: u16, other_fixed: u16) -> u16 {
    let available = screen_height.saturating_sub(3 + other_fixed);
    desired.min(available).max(PANEL_CHROME.min(desired))
}

/// Fixed widths for one tabular row. Columns are dropped in the documented
/// order when the table cannot fit; the remaining values always start at the
/// same cell so the list reads as columns rather than a dot-separated line.
#[derive(Debug, Clone)]
struct ColumnLayout {
    lead: usize,
    description: usize,
    agent: Option<usize>,
    model: Option<usize>,
    effort: Option<usize>,
    elapsed: Option<usize>,
    status: Option<usize>,
    separator: usize,
}

impl ColumnLayout {
    fn for_rows(rows: &[&SubagentRow], width: usize, now: Instant) -> Self {
        let indent = rows
            .iter()
            .map(|row| {
                usize::try_from(row.depth.saturating_sub(1))
                    .unwrap_or(3)
                    .min(3)
                    * 2
            })
            .max()
            .unwrap_or(0);
        let lead = (2 + indent + 2).min(width);
        let agent = rows
            .iter()
            .map(|row| agent_text(row).width())
            .max()
            .unwrap_or(1);
        let model = rows
            .iter()
            .map(|row| model_text(row).width())
            .max()
            .unwrap_or(1);
        let effort = rows
            .iter()
            .map(|row| effort_text(row).width())
            .max()
            .unwrap_or(1);
        let elapsed = rows
            .iter()
            .map(|row| elapsed_text(row, now).width())
            .max()
            .unwrap_or(1);
        let status = rows
            .iter()
            .map(|row| row.state.label().width())
            .max()
            .unwrap_or(1);
        let mut layout = Self {
            lead,
            description: 1,
            agent: Some(agent),
            model: Some(model),
            effort: Some(effort),
            elapsed: Some(elapsed),
            status: Some(status),
            separator: 2,
        };
        loop {
            let other = layout.other_width();
            if lead + MIN_DESCRIPTION_WIDTH + other <= width {
                break;
            }
            if layout.effort.is_some() {
                layout.effort = None;
            } else if layout.model.is_some() {
                layout.model = None;
            } else if layout.agent.is_some() {
                layout.agent = None;
            } else if layout.status.is_some() {
                layout.status = None;
            } else if layout.elapsed.is_some() {
                layout.elapsed = None;
            } else {
                break;
            }
        }
        layout.description = width.saturating_sub(lead + layout.other_width()).max(1);
        layout
    }

    fn other_width(&self) -> usize {
        let widths = [
            self.agent,
            self.model,
            self.effort,
            self.elapsed,
            self.status,
        ];
        let count = widths.iter().filter(|width| width.is_some()).count();
        widths.iter().flatten().sum::<usize>() + count * self.separator
    }
}

fn description_text(row: &SubagentRow) -> String {
    if row.description.is_empty() {
        "—".to_string()
    } else {
        row.description.clone()
    }
}

fn agent_text(row: &SubagentRow) -> String {
    if row.agent.is_empty() {
        "—".to_string()
    } else {
        row.agent.clone()
    }
}

fn model_text(row: &SubagentRow) -> String {
    row.model.clone().unwrap_or_else(|| "—".to_string())
}

fn effort_text(row: &SubagentRow) -> String {
    row.effort.clone().unwrap_or_else(|| "—".to_string())
}

fn pad_right(text: &str, width: usize) -> String {
    let text = truncate_width(text, width);
    let padding = width.saturating_sub(text.width());
    format!("{text}{}", " ".repeat(padding))
}

fn pad_left(text: &str, width: usize) -> String {
    let text = truncate_width(text, width);
    let padding = width.saturating_sub(text.width());
    format!("{}{text}", " ".repeat(padding))
}

/// A single-row layout for rendering tests.
#[cfg(test)]
fn row_line(
    row: &SubagentRow,
    width: usize,
    selected: bool,
    now: Instant,
    theme: Theme,
) -> Line<'static> {
    let layout = ColumnLayout::for_rows(&[row], width, now);
    row_line_with_layout(row, &layout, selected, now, theme)
}

fn row_line_with_layout(
    row: &SubagentRow,
    layout: &ColumnLayout,
    selected: bool,
    now: Instant,
    theme: Theme,
) -> Line<'static> {
    let (glyph, glyph_color) = status_glyph(row.state, theme);
    let indent = "  ".repeat(
        usize::try_from(row.depth.saturating_sub(1))
            .unwrap_or(3)
            .min(3),
    );
    let lead_padding = layout.lead.saturating_sub(2 + indent.width() + 2);
    let description = pad_right(&description_text(row), layout.description);
    let elapsed = elapsed_text(row, now);
    let status = row.state.label();

    let mut spans = Vec::new();
    spans.push(Span::styled(
        if selected { "› " } else { "  " },
        Style::default().fg(theme.accent),
    ));
    if !indent.is_empty() {
        spans.push(Span::raw(indent));
    }
    spans.push(Span::styled(
        format!("{glyph} "),
        Style::default().fg(glyph_color),
    ));
    if lead_padding > 0 {
        spans.push(Span::raw(" ".repeat(lead_padding)));
    }
    let mut description_style = Style::default().fg(theme.text);
    if selected {
        description_style = description_style.add_modifier(Modifier::BOLD);
    }
    spans.push(Span::styled(description, description_style));
    if let Some(width) = layout.agent {
        spans.push(Span::raw(" ".repeat(layout.separator)));
        spans.push(Span::styled(
            pad_right(&agent_text(row), width),
            Style::default().fg(theme.text_muted),
        ));
    }
    if let Some(width) = layout.model {
        spans.push(Span::raw(" ".repeat(layout.separator)));
        spans.push(Span::styled(
            pad_right(&model_text(row), width),
            Style::default().fg(theme.text_muted),
        ));
    }
    if let Some(width) = layout.effort {
        spans.push(Span::raw(" ".repeat(layout.separator)));
        spans.push(Span::styled(
            pad_right(&effort_text(row), width),
            Style::default().fg(theme.text_muted),
        ));
    }
    if let Some(width) = layout.elapsed {
        spans.push(Span::raw(" ".repeat(layout.separator)));
        spans.push(Span::styled(
            pad_left(&elapsed, width),
            Style::default().fg(theme.text_muted),
        ));
    }
    if let Some(width) = layout.status {
        spans.push(Span::raw(" ".repeat(layout.separator)));
        spans.push(Span::styled(
            pad_right(status, width),
            Style::default().fg(glyph_color),
        ));
    }
    Line::from(spans)
}

fn elapsed_text(row: &SubagentRow, now: Instant) -> String {
    match row.elapsed_at(now) {
        Some(duration) if duration.as_secs() < 60 => format!("{}s", duration.as_secs()),
        Some(duration) if duration.as_secs() < 3600 => {
            format!(
                "{}m {:02}s",
                duration.as_secs() / 60,
                duration.as_secs() % 60
            )
        }
        Some(duration) => format!(
            "{}h {:02}m",
            duration.as_secs() / 3600,
            (duration.as_secs() % 3600) / 60
        ),
        None => "—".to_string(),
    }
}

fn status_glyph(state: SubagentState, theme: Theme) -> (&'static str, ratatui::style::Color) {
    match state {
        SubagentState::Queued => ("◐", theme.warning),
        SubagentState::Running => ("●", theme.accent),
        SubagentState::Completed => ("✓", theme.success),
        SubagentState::Failed => ("✗", theme.error),
        SubagentState::Cancelled => ("⊘", theme.text_muted),
        SubagentState::Unknown => ("?", theme.text_muted),
    }
}

fn list_hint(width: usize, show_inactive: bool) -> String {
    let filter = if show_inactive {
        "^A active only"
    } else {
        "^A show inactive"
    };
    let wide = format!(" ↑↓ select · Enter open · ^D interrupt · {filter} · Esc close");
    if wide.width() <= width {
        return wide.trim_start().to_string();
    }
    let medium = " ↑↓ · Enter · ^D · ^A · Esc";
    if medium.width() <= width {
        return medium.trim_start().to_string();
    }
    "↑↓ enter ^D ^A esc".to_string()
}

fn preview_hint(width: usize) -> String {
    let wide = " ↑↓ scroll · PgUp/PgDn page · r retry · Esc back";
    if wide.width() <= width {
        return wide.trim_start().to_string();
    }
    let medium = " ↑↓ · r · Esc";
    if medium.width() <= width {
        return medium.trim_start().to_string();
    }
    "↑↓ r esc".to_string()
}

impl SubagentPreview {
    fn header(&self, width: usize, theme: Theme) -> Line<'static> {
        let description = if self.row.description.is_empty() {
            "Subagent".to_string()
        } else {
            self.row.description.clone()
        };
        let model = self.row.model.clone().unwrap_or_else(|| "—".to_string());
        let effort = self.row.effort.clone().unwrap_or_else(|| "—".to_string());
        let right = format!("{} · {model} · {effort}", self.row.state.label());
        let (left, right) = fit_header(&description, &right, width.saturating_sub(2));
        Line::from(vec![
            Span::styled(
                format!(" {left}"),
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(right, Style::default().fg(theme.text_muted)),
        ])
    }
}

/// Left-aligned title and right-aligned detail, with one space between them
/// when both fit. The detail is dropped before the title is truncated.
fn fit_header(left: &str, right: &str, width: usize) -> (String, String) {
    let left_width = left.width();
    let right_width = right.width();
    if left_width + right_width < width {
        return (
            left.to_string(),
            format!("{}{}", " ".repeat(width - left_width - right_width), right),
        );
    }
    (truncate_width(left, width), String::new())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    Top,
    Bottom,
}

fn fill_panel(area: Rect, buf: &mut Buffer, theme: Theme) {
    let style = Style::default().bg(theme.element_bg);
    for y in area.y..area.y.saturating_add(area.height) {
        for x in area.x..area.x.saturating_add(area.width) {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_char(' ');
                cell.set_style(style);
            }
        }
    }
}

fn render_edge(area: Rect, edge: Edge, buf: &mut Buffer, theme: Theme) {
    if area.height < PANEL_EDGE_ROWS {
        return;
    }
    let y = match edge {
        Edge::Top => area.y,
        Edge::Bottom => area.y + area.height - 1,
    };
    let glyph = match edge {
        Edge::Top => '▄',
        Edge::Bottom => '▀',
    };
    let style = Style::default().fg(theme.element_bg);
    for x in area.x..area.x.saturating_add(area.width) {
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_char(glyph);
            cell.set_style(style);
        }
    }
}

fn render_rail(area: Rect, buf: &mut Buffer, theme: Theme) {
    if area.height < PANEL_EDGE_ROWS {
        return;
    }
    let style = Style::default().fg(theme.primary).bg(theme.element_bg);
    for y in area.y + PANEL_TOP_EDGE_ROWS..area.y + area.height - 1 {
        if let Some(cell) = buf.cell_mut((area.x, y)) {
            cell.set_char('┃');
            cell.set_style(style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use intron_core::message::Message as SessionMessage;
    use std::path::PathBuf;

    fn info(id: &str, description: &str, state: SubagentState) -> SubagentInfo {
        SubagentInfo {
            session_id: id.to_string(),
            parent_session_id: "root".to_string(),
            description: description.to_string(),
            agent: "general".to_string(),
            model: "mock/scripted".to_string(),
            effort: Some("high".to_string()),
            depth: 1,
            state,
            started_at: Some(Instant::now()),
        }
    }

    fn history(id: &str, description: &str, depth: u32) -> (u32, SessionInfo, SubagentState) {
        (
            depth,
            SessionInfo {
                id: id.to_string(),
                project_id: "p".to_string(),
                created_at: "2026-12-07T10:00:00.000Z".to_string(),
                updated_at: "2026-12-07T10:00:00.000Z".to_string(),
                title: description.to_string(),
                start_directory: PathBuf::from("/tmp"),
                parent_id: Some("root".to_string()),
                agent: Some("general".to_string()),
                description: Some(description.to_string()),
                model: None,
                effort: None,
            },
            SubagentState::Completed,
        )
    }

    #[test]
    fn active_is_the_default_and_inactive_rows_are_one_toggle_away() {
        let mut panel = SubagentPanel::default();
        panel.open();
        panel.refresh_live(&[
            info("running", "review parser", SubagentState::Running),
            info("done", "fix clippy", SubagentState::Completed),
        ]);
        assert_eq!(panel.visible_rows().len(), 1);
        assert_eq!(panel.visible_rows()[0].session_id, "running");
        assert!(!panel.show_inactive);
        panel.toggle_filter();
        assert!(panel.show_inactive);
        assert_eq!(panel.visible_rows().len(), 2);
        assert_eq!(panel.active_count(), 1);
        assert_eq!(panel.row_count(), 2);
    }

    #[test]
    fn selection_stays_on_the_same_child_across_refreshes_and_filters() {
        let mut panel = SubagentPanel::default();
        panel.open();
        panel.refresh_live(&[
            info("a", "one", SubagentState::Running),
            info("b", "two", SubagentState::Running),
        ]);
        // Both are active; the newest child sorts first and opens selected.
        assert_eq!(panel.selected_row().expect("selection").session_id, "b");
        panel.select_next();
        assert_eq!(panel.selected_row().expect("selection").session_id, "a");
        panel.select_previous();
        assert_eq!(panel.selected_row().expect("selection").session_id, "b");
        // A refresh with the same rows keeps b selected even if the snapshot
        // no longer lists it (a terminal event has not arrived yet).
        panel.refresh_live(&[info("a", "one", SubagentState::Running)]);
        assert_eq!(panel.selected_row().expect("selection").session_id, "b");
        // When b leaves the visible list, the selection falls back to a.
        panel.note_terminal("b", "root", "two", SubagentState::Completed, Instant::now());
        assert_eq!(panel.selected_row().expect("selection").session_id, "a");
        panel.select_previous();
        assert_eq!(panel.selected_row().expect("selection").session_id, "a");
        panel.select_next();
        assert_eq!(panel.selected_row().expect("selection").session_id, "a");
    }

    #[test]
    fn history_fills_depth_and_metadata_without_overwriting_an_event_state() {
        let mut panel = SubagentPanel::default();
        panel.open();
        let now = Instant::now();
        panel.note_terminal("child", "root", "child label", SubagentState::Failed, now);
        panel.merge_history(
            vec![history("child", "child label", 2)],
            &HashSet::new(),
            now,
        );
        let row = panel
            .rows
            .iter()
            .find(|row| row.session_id == "child")
            .expect("child row");
        assert_eq!(row.state, SubagentState::Failed);
        assert_eq!(row.depth, 2);
        assert_eq!(row.agent, "general");
        assert_eq!(row.model, None);
        assert_eq!(row.elapsed, None);
    }

    #[test]
    fn an_index_only_row_renders_unknown_model_and_elapsed_as_dashes() {
        let mut panel = SubagentPanel::default();
        panel.open();
        panel.merge_history(
            vec![history("old", "old child", 1)],
            &HashSet::new(),
            Instant::now(),
        );
        panel.toggle_filter();
        let row = panel.selected_row().expect("history row");
        assert_eq!(row.model, None);
        assert_eq!(row.effort, None);
        assert_eq!(row.started_at, None);
        let line = row_line(row, 100, true, Instant::now(), Theme::default());
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(text.contains("—"), "{text}");
        assert!(text.contains("done"), "{text}");
    }

    #[test]
    fn columns_line_up_across_rows() {
        let first = SubagentRow {
            session_id: "a".to_string(),
            parent_session_id: "root".to_string(),
            description: "short".to_string(),
            agent: "general".to_string(),
            model: Some("mock/a".to_string()),
            effort: Some("high".to_string()),
            depth: 1,
            state: SubagentState::Running,
            started_at: None,
            elapsed: Some(Duration::from_secs(7)),
            created_at: None,
            terminal: false,
        };
        let second = SubagentRow {
            session_id: "b".to_string(),
            parent_session_id: "root".to_string(),
            description: "a much longer description".to_string(),
            agent: "general".to_string(),
            model: Some("mock/scripted".to_string()),
            effort: Some("max".to_string()),
            depth: 1,
            state: SubagentState::Completed,
            started_at: None,
            elapsed: Some(Duration::from_secs(84)),
            created_at: None,
            terminal: true,
        };
        let now = Instant::now();
        let rows = [&first, &second];
        let layout = ColumnLayout::for_rows(&rows, 120, now);
        let text = |row: &SubagentRow| {
            row_line_with_layout(row, &layout, false, now, Theme::default())
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        };
        let a = text(&first);
        let b = text(&second);
        assert_eq!(a.find("short"), b.find("a much"), "{a}\n{b}");
        for (left, right) in [
            ("general", "general"),
            ("mock/", "mock/"),
            ("high", "max"),
            ("running", "done"),
        ] {
            assert_eq!(a.find(left), b.find(right), "columns must align:\n{a}\n{b}");
        }
    }

    #[test]
    fn the_rows_drop_columns_in_the_documented_order() {
        let row = SubagentRow {
            session_id: "s".to_string(),
            parent_session_id: "root".to_string(),
            description: "a description that is clearly too long for the row".to_string(),
            agent: "general".to_string(),
            model: Some("mock/scripted".to_string()),
            effort: Some("high".to_string()),
            depth: 1,
            state: SubagentState::Running,
            started_at: None,
            elapsed: Some(Duration::from_secs(84)),
            created_at: None,
            terminal: false,
        };
        let wide = row_text(&row, 120);
        assert!(wide.contains("general"), "{wide}");
        assert!(wide.contains("mock/scripted"), "{wide}");
        assert!(wide.contains("high"), "{wide}");
        assert!(
            !wide.contains('·'),
            "the table no longer uses dot separators: {wide}"
        );
        let agent = wide.find("general").expect("agent column");
        let model = wide.find("mock/scripted").expect("model column");
        let effort = wide.find("high").expect("effort column");
        assert!(agent < model && model < effort, "{wide}");
        let medium = row_text(&row, 60);
        assert!(medium.width() <= 60, "{medium:?}");
        assert!(!medium.contains("high"), "{medium}");
        assert!(medium.contains("mock/scripted"), "{medium}");
        let narrower = row_text(&row, 50);
        assert!(narrower.width() <= 50, "{narrower:?}");
        assert!(!narrower.contains("mock/scripted"), "{narrower}");
        assert!(narrower.contains("general"), "{narrower}");
        let narrow = row_text(&row, 34);
        assert!(narrow.width() <= 34, "{narrow:?}");
        assert!(!narrow.contains("general"), "{narrow}");
        assert!(narrow.contains("1m 24s"), "{narrow}");
        assert!(narrow.contains('…'), "{narrow}");
    }

    fn row_text(row: &SubagentRow, width: usize) -> String {
        let line = row_line(row, width, false, Instant::now(), Theme::default());
        line.spans
            .into_iter()
            .map(|span| span.content.into_owned())
            .collect()
    }

    #[test]
    fn the_panel_height_is_clamped_to_leave_three_transcript_rows() {
        // 34 rows, 2 panes, 1 below-status, 2 footer, 0 composer slots.
        let other = 2 + 1 + 2;
        assert_eq!(clamp_panel_height(9, 34, other), 9);
        // 24 rows: 24 - 3 - 5 = 16, so the list still fits.
        assert_eq!(clamp_panel_height(9, 24, other), 9);
        // A tall preview is clamped, never the transcript below three rows.
        assert_eq!(clamp_panel_height(16, 24, other), 16);
        assert_eq!(clamp_panel_height(40, 24, other), 16);
        // A screen too small for even the chrome still gets a drawable panel
        // instead of an underflow or a zero-height composer slot.
        assert_eq!(clamp_panel_height(9, 8, other), 4);
    }

    #[test]
    fn hints_are_short_enough_for_sixty_columns() {
        assert!(list_hint(60, false).width() <= 60);
        assert!(list_hint(40, true).width() <= 40);
        assert!(preview_hint(60).width() <= 60);
        assert!(preview_hint(30).width() <= 30);
    }

    #[test]
    fn the_empty_state_names_the_filter() {
        let mut panel = SubagentPanel::default();
        panel.open();
        assert_eq!(panel.empty_state(), "No subagents");
        panel.refresh_live(&[info("done", "done child", SubagentState::Completed)]);
        assert_eq!(
            panel.empty_state(),
            "No active subagents · ^A shows inactive"
        );
        panel.toggle_filter();
        assert_eq!(panel.visible_rows().len(), 1);
    }

    #[test]
    fn the_rendered_panel_shows_every_state_and_the_selected_marker() {
        let mut panel = SubagentPanel::default();
        panel.open();
        panel.refresh_live(&[
            info("running", "review parser", SubagentState::Running),
            info("queued", "write tests", SubagentState::Queued),
        ]);
        panel.note_terminal(
            "done",
            "root",
            "fix clippy",
            SubagentState::Completed,
            Instant::now(),
        );
        panel.note_terminal(
            "failed",
            "root",
            "failing child",
            SubagentState::Failed,
            Instant::now(),
        );
        panel.note_terminal(
            "cancelled",
            "root",
            "cancelled child",
            SubagentState::Cancelled,
            Instant::now(),
        );
        let (depth, info, _) = history("old", "old child", 1);
        panel.merge_history(
            vec![(depth, info, SubagentState::Unknown)],
            &HashSet::new(),
            Instant::now(),
        );
        panel.toggle_filter();
        let area = Rect::new(0, 0, 80, 10);
        let mut buffer = Buffer::empty(area);
        panel.render(area, &mut buffer, Theme::default());
        let text = buffer_text(&buffer, area);
        for glyph in ["●", "◐", "✓", "✗", "⊘", "?"] {
            assert!(text.contains(glyph), "missing {glyph} in {text:?}");
        }
        assert!(text.contains("Subagents"), "{text:?}");
        assert!(text.contains("review parser"), "{text:?}");
        assert!(text.contains("›"), "no selected marker in {text:?}");
        assert!(text.contains("active only"), "{text:?}");
        assert!(text.contains("Esc close"), "{text:?}");
        let hint_y = area.y + area.height - 2;
        assert_eq!(
            buffer
                .cell((area.x + area.width - 1, hint_y))
                .expect("hint row")
                .symbol(),
            " ",
            "the hint drew past the panel's right edge"
        );

        // The panel keeps its edges, header, one hint row and no cursor even
        // when the terminal is narrow.
        let area = Rect::new(0, 0, 60, 8);
        let mut buffer = Buffer::empty(area);
        panel.render(area, &mut buffer, Theme::default());
        let text = buffer_text(&buffer, area);
        assert!(text.contains("Subagents"), "{text:?}");
        assert!(text.contains("Esc"), "{text:?}");
    }

    fn buffer_text(buffer: &Buffer, area: Rect) -> String {
        let mut text = String::new();
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                if let Some(cell) = buffer.cell((x, y)) {
                    text.push_str(cell.symbol());
                }
            }
            text.push('\n');
        }
        text
    }

    #[test]
    fn a_preview_renders_its_messages_and_the_back_hint() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("child.jsonl");
        let mut session = intron_core::session::Session::create(
            &path,
            "child",
            directory.path().display().to_string(),
        )
        .expect("session");
        session
            .append_message(SessionMessage::user("Task: review parser"))
            .expect("user");
        session
            .append_message(SessionMessage::assistant("child answer"))
            .expect("assistant");
        let mut panel = SubagentPanel::default();
        panel.open();
        let row = SubagentRow {
            session_id: "child".to_string(),
            parent_session_id: "root".to_string(),
            description: "review parser".to_string(),
            agent: "general".to_string(),
            model: Some("mock/scripted".to_string()),
            effort: Some("high".to_string()),
            depth: 1,
            state: SubagentState::Running,
            started_at: None,
            elapsed: None,
            created_at: None,
            terminal: false,
        };
        panel.preview = Some(load_for_test(&path, "child"));
        panel.preview.as_mut().expect("preview").row = row;
        let area = Rect::new(0, 0, 80, 10);
        let mut buffer = Buffer::empty(area);
        panel.render(area, &mut buffer, Theme::default());
        let text = buffer_text(&buffer, area);
        assert!(text.contains("review parser"), "{text:?}");
        assert!(text.contains("child answer"), "{text:?}");
        assert!(text.contains("Esc back"), "{text:?}");
    }

    #[test]
    fn a_preview_renders_user_assistant_and_tool_text() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("child.jsonl");
        let mut session = intron_core::session::Session::create(
            &path,
            "child",
            directory.path().display().to_string(),
        )
        .expect("session");
        session
            .append_message(SessionMessage::user("Task: review parser\n\nfind the bug"))
            .expect("user");
        session
            .append_message(SessionMessage::assistant("I will read the file."))
            .expect("assistant");
        session
            .append_message(SessionMessage::tool_results(
                "call-1",
                "parser.rs is fine",
                false,
            ))
            .expect("tool");
        let loaded = load_for_test(&path, "child");
        assert!(loaded.error.is_none(), "{:?}", loaded.error);
        let text = preview_blocks(&loaded);
        assert!(text.contains("review parser"), "{text}");
        assert!(text.contains("read the file"), "{text}");
        assert!(text.contains("parser.rs is fine"), "{text}");
    }

    #[test]
    fn a_partially_written_final_line_asks_for_a_retry_then_loads() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("child.jsonl");
        let mut session = intron_core::session::Session::create(
            &path,
            "child",
            directory.path().display().to_string(),
        )
        .expect("session");
        session
            .append_message(SessionMessage::user("Task: review parser"))
            .expect("user");
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("append");
        use std::io::Write;
        write!(file, "{{\"id\":\"half\"").expect("partial line");
        file.flush().expect("flush");

        let loaded = load_for_test(&path, "child");
        assert_eq!(loaded.error, Some(PreviewError::PartialWrite));
        assert!(loaded.messages.is_empty());

        writeln!(file, "}}").expect("finish line");
        file.flush().expect("flush");
        // The completed line is valid JSON but not a session entry; the loader
        // still shows the messages it already had and clears the retry state.
        let loaded = load_for_test(&path, "child");
        assert_eq!(loaded.error, None);
        let text = preview_blocks(&loaded);
        assert!(text.contains("review parser"), "{text}");
    }

    fn preview_blocks(preview: &SubagentPreview) -> String {
        use promptui_core::widgets::message_list::ContentBlock as UiBlock;
        preview
            .messages
            .blocks()
            .iter()
            .map(|block| match block {
                UiBlock::Message { content, .. } => content
                    .lines
                    .iter()
                    .flat_map(|line| line.spans.iter())
                    .map(|span| span.content.as_ref())
                    .collect::<String>(),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn load_for_test(path: &std::path::Path, id: &str) -> SubagentPreview {
        let row = SubagentRow {
            session_id: id.to_string(),
            parent_session_id: "root".to_string(),
            description: "review parser".to_string(),
            agent: "general".to_string(),
            model: Some("mock/scripted".to_string()),
            effort: Some("high".to_string()),
            depth: 1,
            state: SubagentState::Running,
            started_at: None,
            elapsed: None,
            created_at: None,
            terminal: false,
        };
        let preview = SubagentPreview {
            row,
            messages: MessageList::new(Theme::default()),
            scroll: ScrollBox::new(),
            error: None,
        };
        load_preview_at(path, preview, Theme::default())
    }
}
