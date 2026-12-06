//! A transcript renderer with the OpenCode look: transparent background,
//! generous outer margins, prose with no per-message rail, and a panel only
//! where a surface is useful (the user's message and the composer).
//!
//! `MessageList` remains the block store and the mutation surface; this module
//! owns only how those blocks are measured and painted. Keeping it here means a
//! promptui update cannot silently reintroduce a full-window background.

use std::cell::RefCell;
use std::collections::HashMap;

use promptui_core::widgets::message_list::{ContentBlock, MessageList, Role};
use promptui_core::widgets::scroll_box::Scrollable;
use promptui_core::widgets::turn_activity::TurnActivity;
use promptui_core::widgets::word_wrap::count_wrapped_lines;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Widget, Wrap};

use promptui_core::theme::Theme;

/// One blank row between blocks, matching the airy OpenCode transcript.
const BLOCK_GAP: u16 = 1;
/// Horizontal inset of the text inside a user panel.
const PANEL_INSET: u16 = 2;
/// Vertical padding above and below the text inside a user panel.
const PANEL_PAD_Y: u16 = 1;

/// A scrollable view over [`MessageList`].
pub struct Transcript<'a> {
    messages: &'a MessageList,
    activities: &'a RefCell<HashMap<usize, TurnActivity>>,
    /// Compact `!` output panels, keyed by their placeholder block.
    shell_blocks: &'a RefCell<HashMap<usize, crate::shell_block::ShellBlock>>,
    /// Where each activity block was drawn last; the app uses it for clicks.
    activity_areas: &'a RefCell<HashMap<usize, crate::activity::ActivityArea>>,
    theme: Theme,
    /// The accent rail on a user message. Kept separate from `theme.secondary`
    /// so tool borders can be muted without dulling the user panel.
    user_rail: ratatui::style::Color,
    /// Wrapped heights computed during the most recent `content_height` call.
    /// `render_scrolled` runs immediately afterwards and would otherwise do the
    /// same wrapping a second time.
    cache: std::cell::RefCell<HashMap<(usize, u16), u16>>,
}

impl<'a> Transcript<'a> {
    pub fn new(
        messages: &'a MessageList,
        activities: &'a RefCell<HashMap<usize, TurnActivity>>,
        shell_blocks: &'a RefCell<HashMap<usize, crate::shell_block::ShellBlock>>,
        activity_areas: &'a RefCell<HashMap<usize, crate::activity::ActivityArea>>,
        theme: Theme,
        user_rail: ratatui::style::Color,
    ) -> Self {
        Self {
            messages,
            activities,
            shell_blocks,
            activity_areas,
            theme,
            user_rail,
            cache: std::cell::RefCell::new(HashMap::new()),
        }
    }

    fn block_height(&self, index: usize, block: &ContentBlock, width: u16) -> u16 {
        if let Some(shell) = self.shell_blocks.borrow().get(&index) {
            return crate::shell_block::height(shell, width);
        }
        if let Some(activity) = self.activities.borrow().get(&index) {
            return crate::activity::height(activity, width);
        }
        let text_width = width.max(1);
        match block {
            ContentBlock::Message { role, content } => {
                if *role != Role::User && text_is_empty(content) {
                    return 0;
                }
                let width = if *role == Role::User {
                    width.saturating_sub(PANEL_INSET)
                } else {
                    width
                };
                let lines = text_height(content, width);
                if *role == Role::User {
                    lines.saturating_add(2 * PANEL_PAD_Y)
                } else {
                    lines
                }
            }
            ContentBlock::ToolCall { content, .. } => {
                1u16.saturating_add(content.required_height(text_width))
            }
            ContentBlock::QuestionnaireSummary { .. } | ContentBlock::TodoList { .. } => 1,
        }
    }

    fn total_height(&self, width: u16) -> u16 {
        let mut total = 0u16;
        let mut cache = self.cache.borrow_mut();
        cache.clear();
        for (index, block) in self.messages.blocks().iter().enumerate() {
            let height = self.block_height(index, block, width);
            cache.insert((index, width), height);
            if height == 0 {
                continue;
            }
            total = total.saturating_add(height);
            total = total.saturating_add(BLOCK_GAP);
        }
        total
    }

    fn cached_height(&self, index: usize, block: &ContentBlock, width: u16) -> u16 {
        if let Some(height) = self.cache.borrow().get(&(index, width)) {
            return *height;
        }
        let height = self.block_height(index, block, width);
        self.cache.borrow_mut().insert((index, width), height);
        height
    }
}

fn text_is_empty(content: &Text) -> bool {
    content
        .lines
        .iter()
        .all(|line| line.spans.iter().all(|span| span.content.is_empty()))
}

fn text_height(content: &Text, width: u16) -> u16 {
    let width = width.max(1);
    let mut total = 0u16;
    for line in content.lines.iter() {
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        total = total.saturating_add(count_wrapped_lines(&text, width));
    }
    total.max(1)
}

impl Scrollable for Transcript<'_> {
    fn content_height(&self, width: u16) -> u16 {
        self.total_height(width)
    }

    fn render_scrolled(&self, area: Rect, buf: &mut Buffer, scroll_offset: u16) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let total = self.total_height(area.width);
        self.activity_areas.borrow_mut().clear();
        let top = total
            .saturating_sub(area.height)
            .saturating_sub(scroll_offset);
        let bottom = top.saturating_add(area.height);

        let mut y = 0u16;
        for (index, block) in self.messages.blocks().iter().enumerate() {
            let height = self.cached_height(index, block, area.width);
            if height == 0 {
                continue;
            }
            let block_top = y;
            let block_bottom = y.saturating_add(height);
            y = block_bottom.saturating_add(BLOCK_GAP);
            if block_bottom <= top || block_top >= bottom {
                continue;
            }
            let visible_top = block_top.max(top);
            let visible_bottom = block_bottom.min(bottom);
            let screen_top = area.y + visible_top.saturating_sub(top);
            let screen_height = visible_bottom.saturating_sub(visible_top);
            if screen_height == 0 {
                continue;
            }
            let skip = visible_top.saturating_sub(block_top);
            let rect = Rect {
                x: area.x,
                y: screen_top,
                width: area.width,
                height: screen_height,
            };
            if let Some(shell) = self.shell_blocks.borrow().get(&index) {
                crate::shell_block::render(shell, rect, buf, skip, self.theme);
                continue;
            }
            if let Some(activity) = self.activities.borrow().get(&index) {
                let area = crate::activity::render(activity, rect, buf, skip, self.theme);
                self.activity_areas.borrow_mut().insert(index, area);
                continue;
            }
            match block {
                ContentBlock::Message { role, content } => render_message(
                    buf,
                    rect,
                    *role,
                    content,
                    skip,
                    self.theme,
                    self.user_rail,
                    area.width,
                ),
                ContentBlock::ToolCall { name, content } => {
                    render_tool(buf, rect, name, content, skip, self.theme)
                }
                ContentBlock::QuestionnaireSummary {
                    summary_text,
                    progress,
                } => {
                    let text = format!("Survey: {summary_text} · {}/{}", progress.0, progress.1);
                    render_muted_line(buf, rect, &text, self.theme);
                }
                ContentBlock::TodoList { title, items } => {
                    let done = items.iter().filter(|(_, done)| *done).count();
                    let text = format!("{title} ({done}/{})", items.len());
                    render_muted_line(buf, rect, &text, self.theme);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_message(
    buf: &mut Buffer,
    rect: Rect,
    role: Role,
    content: &Text,
    skip: u16,
    theme: Theme,
    user_rail: ratatui::style::Color,
    width: u16,
) {
    let text_width = if role == Role::User {
        width.saturating_sub(PANEL_INSET)
    } else {
        width
    };
    let lines = text_height(content, text_width);
    // Where the text starts inside the block, and the visible intersection.
    let (text_start, text_style) = match role {
        Role::User => (
            PANEL_PAD_Y,
            Style::default().fg(theme.text).bg(theme.element_bg),
        ),
        Role::Assistant => (0, Style::default().fg(theme.text).bg(theme.bg)),
        Role::System => (0, Style::default().fg(theme.text_muted).bg(theme.bg)),
    };
    let text_end = text_start.saturating_add(lines);
    let visible_start = skip.max(text_start);
    let visible_end = skip.saturating_add(rect.height).min(text_end);
    let text_x = if role == Role::User {
        rect.x.saturating_add(PANEL_INSET)
    } else {
        rect.x
    };

    if role == Role::User {
        // A panel only for the user's own message, like OpenCode. The accent
        // rail sits on the panel edge, not on every block.
        let style = Style::default().bg(theme.element_bg);
        for y in rect.y..rect.y.saturating_add(rect.height) {
            for x in rect.x..rect.x.saturating_add(rect.width) {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_char(' ');
                    cell.set_style(style);
                }
            }
            if let Some(cell) = buf.cell_mut((rect.x, y)) {
                cell.set_symbol("┃");
                cell.set_style(Style::default().fg(user_rail).bg(theme.element_bg));
            }
        }
    }

    if visible_end > visible_start {
        let text_rect = Rect {
            x: text_x,
            y: rect.y + visible_start.saturating_sub(skip),
            width: rect.width.saturating_sub(text_x.saturating_sub(rect.x)),
            height: visible_end.saturating_sub(visible_start),
        };
        let paragraph = Paragraph::new(content.clone())
            .style(text_style)
            .wrap(Wrap { trim: false })
            .scroll((visible_start.saturating_sub(text_start), 0));
        paragraph.render(text_rect, buf);
    }
}

fn render_tool(
    buf: &mut Buffer,
    rect: Rect,
    name: &str,
    content: &promptui_core::widgets::truncated_block::TruncatedBlock,
    skip: u16,
    theme: Theme,
) {
    if skip == 0 {
        let label = Line::from(Span::styled(
            format!("Tool: {name}"),
            Style::default()
                .fg(theme.text_muted)
                .bg(theme.bg)
                .add_modifier(Modifier::BOLD),
        ));
        Paragraph::new(label)
            .style(Style::default().bg(theme.bg))
            .render(
                Rect {
                    y: rect.y,
                    height: 1,
                    ..rect
                },
                buf,
            );
    }
    let content_top = if skip == 0 {
        rect.y.saturating_add(1)
    } else {
        rect.y
    };
    if content_top >= rect.y.saturating_add(rect.height) {
        return;
    }
    let content_rect = Rect {
        x: rect.x,
        y: content_top,
        width: rect.width,
        height: rect
            .y
            .saturating_add(rect.height)
            .saturating_sub(content_top),
    };
    content.render(content_rect, buf);
}

fn render_muted_line(buf: &mut Buffer, rect: Rect, text: &str, theme: Theme) {
    Paragraph::new(Line::from(Span::styled(
        text,
        Style::default().fg(theme.text_muted).bg(theme.bg),
    )))
    .style(Style::default().bg(theme.bg))
    .render(Rect { height: 1, ..rect }, buf);
}
