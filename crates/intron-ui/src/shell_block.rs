//! A compact transcript block for a `!` shell command.
//!
//! A shell command is not model activity. Rendering it as a `TurnActivity`
//! gave it a summary row, a bulleted item row and a separate duration, all for
//! one line of output. This block is one rounded panel: the command sits in the
//! top rule (without the invisible `!` mode marker) and the output fills the
//! body, wrapping and clipping like an expanded activity's details.

use promptui_core::theme::Theme;
use promptui_core::widgets::word_wrap::wrap_line_strs;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use unicode_width::UnicodeWidthStr;

use crate::transcript::SelectionMask;

/// Leave a gap before the scrollbar instead of touching it, matching the
/// activity details boxes.
const RIGHT_GAP: u16 = 2;
/// Two border cells plus one space of padding on each side of the body.
const BODY_OVERHEAD: u16 = 4;
/// The smallest panel worth drawing: `╭ $ x ╮`.
const MIN_WIDTH: u16 = 8;

/// Lifecycle of a shell command, used only for the border colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShellStatus {
    Running,
    Done,
    Error,
}

/// One `!` command and its output, stored beside a placeholder block in the
/// `MessageList` so it stays in transcript order.
#[derive(Debug, Clone)]
pub(crate) struct ShellBlock {
    command: String,
    output: String,
    status: ShellStatus,
}

impl ShellBlock {
    /// A panel that is shown immediately, before the command has finished.
    pub(crate) fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            output: String::new(),
            status: ShellStatus::Running,
        }
    }

    /// Fill in the output the `ShellOutcome` carried.
    pub(crate) fn finish(&mut self, output: impl Into<String>, is_error: bool) {
        self.output = output.into();
        self.status = if is_error {
            ShellStatus::Error
        } else {
            ShellStatus::Done
        };
    }
}

enum Row {
    /// The top rule, with the command embedded: `╭─ $ pwd ─────╮`.
    Top(String),
    Body(String),
    Bottom,
}

fn rows(block: &ShellBlock, width: u16) -> Vec<Row> {
    let Some(box_width) = box_width(width) else {
        return Vec::new();
    };
    let inner = box_width.saturating_sub(BODY_OVERHEAD);
    let mut rows = vec![Row::Top(header(&block.command, box_width))];
    if block.output.is_empty() {
        rows.push(Row::Body(match block.status {
            ShellStatus::Running => "running…".to_string(),
            ShellStatus::Done | ShellStatus::Error => String::new(),
        }));
    } else {
        for line in block.output.lines() {
            if line.is_empty() {
                rows.push(Row::Body(String::new()));
                continue;
            }
            for wrapped in wrap_line_strs(line, inner) {
                rows.push(Row::Body(wrapped.to_string()));
            }
        }
    }
    rows.push(Row::Bottom);
    rows
}

/// Height of a shell block at `width`, in screen rows. At least the top rule,
/// one body row and the bottom rule.
pub(crate) fn height(block: &ShellBlock, width: u16) -> u16 {
    u16::try_from(rows(block, width).len()).unwrap_or(u16::MAX)
}

/// Render the visible slice of a shell block. `skip` is the number of rows
/// scrolled off the top of the block; `mask_row` is the index of `area.y` in
/// the transcript's selection mask.
pub(crate) fn render(
    block: &ShellBlock,
    area: Rect,
    buf: &mut Buffer,
    skip: u16,
    theme: Theme,
    mask: &mut SelectionMask,
    mask_row: usize,
) -> Rect {
    let Some(box_width) = box_width(area.width) else {
        return area;
    };
    let rows = rows(block, area.width);
    let color = border_color(block, theme);
    for (offset, row) in rows
        .iter()
        .skip(usize::from(skip))
        .take(usize::from(area.height))
        .enumerate()
    {
        let y = area
            .y
            .saturating_add(u16::try_from(offset).unwrap_or(u16::MAX));
        let row_index = mask_row.saturating_add(offset);
        let rect = Rect {
            y,
            height: 1,
            ..area
        };
        match row {
            Row::Top(text) => {
                // The top rule carries `$ command`; the command stays visible
                // but is chrome, not output.
                mask.exclude_row(row_index);
                render_line(
                    Line::from(Span::styled(text.clone(), Style::default().fg(color))),
                    rect,
                    buf,
                    theme,
                );
            }
            Row::Body(text) => {
                // `│ ` and ` │` are the border and one cell of padding on each
                // side. Everything between is output and stays selectable.
                mask.exclude_range(row_index, 0, 2);
                mask.exclude_range(row_index, box_width.saturating_sub(2), box_width);
                render_body(text, area.width, rect, buf, color, theme);
            }
            Row::Bottom => {
                mask.exclude_row(row_index);
                render_line(
                    Line::from(Span::styled(
                        format!("╰{}╯", "─".repeat(usize::from(box_width.saturating_sub(2)))),
                        Style::default().fg(color),
                    )),
                    rect,
                    buf,
                    theme,
                );
            }
        }
    }
    area
}

fn border_color(block: &ShellBlock, theme: Theme) -> Color {
    match block.status {
        ShellStatus::Error => theme.error,
        ShellStatus::Running | ShellStatus::Done => theme.accent,
    }
}

fn header(command: &str, box_width: u16) -> String {
    // A multi-line command is legal; the rule has one line, so name its first.
    let command = command.lines().next().unwrap_or_default();
    let inner = usize::from(box_width.saturating_sub(2));
    let prefix = format!("─ $ {command} ");
    if prefix.width() <= inner {
        return format!("╭{prefix}{}╮", "─".repeat(inner - prefix.width()));
    }
    // Keep "─ $ " and a corner; shrink the command so the rule still closes.
    let budget = inner.saturating_sub(5).max(1);
    let command = crate::truncate_width(command, budget);
    let prefix = format!("─ $ {command} ");
    let fill = inner.saturating_sub(prefix.width());
    format!("╭{prefix}{}╮", "─".repeat(fill))
}

fn render_body(text: &str, width: u16, rect: Rect, buf: &mut Buffer, color: Color, theme: Theme) {
    let Some(box_width) = box_width(width) else {
        return;
    };
    let inner = usize::from(box_width.saturating_sub(BODY_OVERHEAD));
    let mut content = text.to_string();
    let used = content.width();
    if used < inner {
        content.push_str(&" ".repeat(inner - used));
    }
    let line = Line::from(vec![
        Span::styled("│ ", Style::default().fg(color)),
        Span::styled(content, Style::default().fg(theme.text_muted)),
        Span::styled(" │", Style::default().fg(color)),
    ]);
    render_line(line, rect, buf, theme);
}

fn box_width(width: u16) -> Option<u16> {
    let width = width.saturating_sub(RIGHT_GAP);
    (width >= MIN_WIDTH).then_some(width)
}

fn render_line(line: Line<'static>, rect: Rect, buf: &mut Buffer, theme: Theme) {
    Paragraph::new(line)
        .style(Style::default().bg(theme.bg))
        .render(rect, buf);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_block_is_a_small_panel_with_the_command_in_the_rule() {
        let block = ShellBlock::new("pwd");
        assert_eq!(height(&block, 80), 3, "top rule, running body, bottom rule");
        let rows = rows(&block, 80);
        let Row::Top(header) = &rows[0] else {
            panic!("first row is not the rule");
        };
        assert!(header.contains("$ pwd"), "{header}");
        assert!(!header.contains('!'), "{header}");
        let Row::Body(body) = &rows[1] else {
            panic!("second row is not the body");
        };
        assert_eq!(body, "running…");
    }

    #[test]
    fn a_multiline_command_is_named_by_its_first_line_in_the_rule() {
        let block = ShellBlock::new("echo one\necho two");
        let rows = rows(&block, 80);
        let Row::Top(header) = &rows[0] else {
            panic!("first row is not the rule");
        };
        assert!(header.contains("$ echo one"), "{header}");
        assert!(!header.contains("echo two"), "{header}");
        assert!(!header.contains('\n'), "{header}");
    }

    #[test]
    fn output_fills_the_body_and_wraps_inside_the_panel() {
        let mut block = ShellBlock::new("seq 1 40");
        block.finish("1\n2\n3\n4\n5", false);
        assert_eq!(height(&block, 80), 7);
        let narrow = {
            let mut block = ShellBlock::new("seq 1 40");
            block.finish("word ".repeat(40), false);
            height(&block, 40)
        };
        assert!(narrow > 3, "narrow={narrow}");
    }

    #[test]
    fn an_error_uses_the_error_border_and_a_done_command_the_accent() {
        let theme = Theme::default();
        let mut done = ShellBlock::new("pwd");
        done.finish("/tmp", false);
        let mut failed = ShellBlock::new("false");
        failed.finish("exit status 1", true);
        assert_eq!(border_color(&done, theme), theme.accent);
        assert_eq!(border_color(&failed, theme), theme.error);
    }
}
