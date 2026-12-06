//! Styled rendering for a turn's [`TurnActivity`].
//!
//! The promptui widget owns the activity state, counts and expansion; this
//! module owns the presentation intron wants: kind colours, a compact duration
//! next to the title (instead of pinned to the far right), and a bordered
//! details block for the expanded item.

use std::time::Duration;

use promptui_core::theme::Theme;
use promptui_core::widgets::turn_activity::{
    ActivityItem, ActivityKind, ActivityStatus, TurnActivity,
};
use promptui_core::widgets::word_wrap::wrap_line_strs;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use unicode_width::UnicodeWidthStr;

use crate::transcript::SelectionMask;

/// The details box is inset from the activity rows.
const BOX_INDENT: u16 = 4;
/// Leave a small gap before the scrollbar instead of touching it.
const BOX_RIGHT_GAP: u16 = 2;
/// Width of the kind column in an item row.
const KIND_WIDTH: usize = 8;

/// A clickable row inside an activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActivityHit {
    Summary,
    Item(usize),
}

/// The visible activity area and the hit target of each visible row.
#[derive(Debug, Clone)]
pub(crate) struct ActivityArea {
    pub rect: Rect,
    pub hits: Vec<Option<ActivityHit>>,
}

enum Row {
    Summary(String),
    Blank,
    Item(usize),
    BoxTop(usize),
    BoxLine(usize, String),
    BoxBottom(usize),
}

/// Height of an activity at `width`, in screen rows.
pub(crate) fn height(activity: &TurnActivity, width: u16) -> u16 {
    u16::try_from(rows(activity, width).len()).unwrap_or(u16::MAX)
}

/// Render the visible slice of an activity. `skip` is the number of rows
/// scrolled off the top of the block; `mask_row` is the index of `area.y` in
/// the transcript's selection mask.
pub(crate) fn render(
    activity: &TurnActivity,
    area: Rect,
    buf: &mut Buffer,
    skip: u16,
    theme: Theme,
    mask: &mut SelectionMask,
    mask_row: usize,
) -> ActivityArea {
    let rows = rows(activity, area.width);
    let box_width = box_width(area.width);
    let mut hits = Vec::with_capacity(area.height as usize);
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
        let hit = match row {
            Row::Summary(_) => Some(ActivityHit::Summary),
            Row::Item(index) => Some(ActivityHit::Item(*index)),
            Row::BoxTop(index) | Row::BoxLine(index, _) | Row::BoxBottom(index) => {
                Some(ActivityHit::Item(*index))
            }
            Row::Blank => None,
        };
        match row {
            Row::Summary(text) => render_summary(text, rect, buf, theme),
            Row::Blank => {}
            Row::Item(index) => {
                if let Some(item) = activity.items().get(*index) {
                    let line = item_line(item, area.width, theme);
                    render_line(line, rect, buf, theme);
                }
            }
            Row::BoxTop(index) => {
                if box_width.is_some() {
                    mask.exclude_row(row_index);
                }
                render_box_top(*index, area.width, rect, buf, activity, theme);
            }
            Row::BoxLine(index, text) => {
                if let Some(box_width) = box_width {
                    // The box is inset; `│ ` and ` │` are its border and one
                    // cell of padding. The details between them stay selectable,
                    // and the blank gutter before the box is chrome too.
                    let left = BOX_INDENT;
                    let right = BOX_INDENT.saturating_add(box_width);
                    mask.exclude_range(row_index, 0, left);
                    mask.exclude_range(row_index, left, left.saturating_add(2));
                    mask.exclude_range(row_index, right.saturating_sub(2), right);
                }
                render_box_line(*index, text, area.width, rect, buf, activity, theme);
            }
            Row::BoxBottom(index) => {
                if box_width.is_some() {
                    mask.exclude_row(row_index);
                }
                render_box_bottom(*index, area.width, rect, buf, activity, theme);
            }
        }
        hits.push(hit);
    }
    ActivityArea { rect: area, hits }
}

fn rows(activity: &TurnActivity, width: u16) -> Vec<Row> {
    let mut rows = vec![Row::Summary(summary_text(activity))];
    if !activity.is_expanded() {
        return rows;
    }
    rows.push(Row::Blank);
    for (index, item) in activity.items().iter().enumerate() {
        rows.push(Row::Item(index));
        if activity.expanded_item() != Some(index) {
            continue;
        }
        rows.push(Row::Blank);
        rows.push(Row::BoxTop(index));
        let inner = width.saturating_sub(BOX_INDENT + BOX_RIGHT_GAP + 4).max(1);
        let details = if item.details.trim().is_empty() {
            "(no details)"
        } else {
            item.details.as_str()
        };
        for line in details.lines() {
            if line.is_empty() {
                rows.push(Row::BoxLine(index, String::new()));
                continue;
            }
            for wrapped in wrap_line_strs(line, inner) {
                rows.push(Row::BoxLine(index, wrapped.to_string()));
            }
        }
        rows.push(Row::BoxBottom(index));
        rows.push(Row::Blank);
    }
    rows
}

fn render_summary(text: &str, rect: Rect, buf: &mut Buffer, theme: Theme) {
    let mut chars = text.chars();
    let marker = chars.next().unwrap_or('+').to_string();
    let rest = chars.collect::<String>();
    let rest = crate::truncate_width(&rest, usize::from(rect.width).saturating_sub(1));
    let line = Line::from(vec![
        Span::styled(
            marker,
            Style::default()
                .fg(theme.secondary)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(rest, Style::default().fg(theme.text_muted)),
    ]);
    render_line(line, rect, buf, theme);
}

/// The summary row, built from counts only.
///
/// `TurnActivity::summary_line` inserts a `●` running-item marker and a
/// `— Running command: …` suffix while an item is running. The status row
/// already says what is running, so repeating it here costs a row's worth of
/// attention and pushes the counts around. The marker stays (`+` collapsed,
/// `▾` expanded) because it is the click affordance.
fn summary_text(activity: &TurnActivity) -> String {
    let marker = if activity.is_expanded() { '▾' } else { '+' };
    let mut parts = Vec::new();
    let fixed = [
        ActivityKind::Command,
        ActivityKind::Edit,
        ActivityKind::Thought,
        ActivityKind::Read,
        ActivityKind::Tool,
        ActivityKind::Instruction,
    ];
    for kind in fixed {
        let count = activity
            .items()
            .iter()
            .filter(|item| item.kind == kind)
            .count();
        if count > 0 {
            parts.push(count_label(count, kind.label()));
        }
    }
    let mut others: Vec<(&str, usize)> = Vec::new();
    for item in activity.items() {
        let ActivityKind::Other(name) = &item.kind else {
            continue;
        };
        if let Some(entry) = others.iter_mut().find(|(existing, _)| *existing == name) {
            entry.1 += 1;
        } else {
            others.push((name, 1));
        }
    }
    for (name, count) in others {
        parts.push(count_label(count, name));
    }
    if parts.is_empty() {
        format!("{marker} no activity")
    } else {
        format!("{marker} {}", parts.join(", "))
    }
}

fn count_label(count: usize, label: &str) -> String {
    if count == 1 {
        format!("1 {label}")
    } else {
        format!("{count} {}", pluralize(label))
    }
}

fn pluralize(label: &str) -> String {
    let lower = label.to_lowercase();
    if lower.ends_with('s')
        || lower.ends_with("ch")
        || lower.ends_with("sh")
        || lower.ends_with('x')
        || lower.ends_with('z')
    {
        format!("{label}es")
    } else if lower.ends_with('y')
        && !matches!(
            lower.chars().rev().nth(1),
            Some('a' | 'e' | 'i' | 'o' | 'u')
        )
    {
        format!("{}ies", &label[..label.len() - 1])
    } else {
        format!("{label}s")
    }
}

fn item_line(item: &ActivityItem, width: u16, theme: Theme) -> Line<'static> {
    let (marker, marker_color) = match item.status {
        ActivityStatus::Running => ("●", theme.primary),
        ActivityStatus::Error => ("✗", theme.error),
        ActivityStatus::Done => ("•", theme.text_muted),
    };
    let kind = format!("{:<KIND_WIDTH$}", item.kind.label());
    let duration = item.duration.map(format_duration).unwrap_or_default();
    let suffix = if duration.is_empty() {
        String::new()
    } else {
        format!("  · {duration}")
    };
    // "  " + marker + " " + kind + "  " = 2 + 1 + 1 + 8 + 2.
    let prefix_width = 14usize;
    let budget = usize::from(width)
        .saturating_sub(prefix_width)
        .saturating_sub(suffix.width())
        .max(1);
    let title = crate::truncate_width(&item.title, budget);
    let mut spans = vec![
        Span::styled(format!("  {marker} "), Style::default().fg(marker_color)),
        Span::styled(kind, Style::default().fg(kind_color(&item.kind, theme))),
        Span::styled("  ", Style::default()),
        Span::styled(title, Style::default().fg(theme.text)),
    ];
    if !suffix.is_empty() {
        spans.push(Span::styled(suffix, Style::default().fg(theme.text_muted)));
    }
    Line::from(spans)
}

fn kind_color(kind: &ActivityKind, theme: Theme) -> Color {
    match kind {
        ActivityKind::Command => theme.primary,
        ActivityKind::Edit => theme.accent,
        ActivityKind::Thought => theme.info,
        ActivityKind::Read => theme.success,
        ActivityKind::Tool => theme.secondary,
        ActivityKind::Instruction | ActivityKind::Other(_) => theme.text_muted,
    }
}

fn format_duration(duration: Duration) -> String {
    let millis = duration.as_millis();
    if millis < 1_000 {
        format!("{millis} ms")
    } else if millis < 60_000 {
        format!("{:.1} s", duration.as_secs_f64())
    } else {
        let seconds = duration.as_secs();
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

fn render_box_top(
    index: usize,
    width: u16,
    rect: Rect,
    buf: &mut Buffer,
    activity: &TurnActivity,
    theme: Theme,
) {
    let Some(box_width) = box_width(width) else {
        return;
    };
    let color = activity
        .items()
        .get(index)
        .map(|item| kind_color(&item.kind, theme))
        .unwrap_or(theme.border);
    let line = Line::from(Span::styled(
        format!("╭{}╮", "─".repeat(usize::from(box_width.saturating_sub(2)))),
        Style::default().fg(color),
    ));
    render_inset(line, rect, buf, theme);
}

fn render_box_line(
    index: usize,
    text: &str,
    width: u16,
    rect: Rect,
    buf: &mut Buffer,
    activity: &TurnActivity,
    theme: Theme,
) {
    let Some(box_width) = box_width(width) else {
        return;
    };
    let color = activity
        .items()
        .get(index)
        .map(|item| kind_color(&item.kind, theme))
        .unwrap_or(theme.border);
    let inner = usize::from(box_width.saturating_sub(4));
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
    render_inset(line, rect, buf, theme);
}

fn render_box_bottom(
    index: usize,
    width: u16,
    rect: Rect,
    buf: &mut Buffer,
    activity: &TurnActivity,
    theme: Theme,
) {
    let Some(box_width) = box_width(width) else {
        return;
    };
    let color = activity
        .items()
        .get(index)
        .map(|item| kind_color(&item.kind, theme))
        .unwrap_or(theme.border);
    let line = Line::from(Span::styled(
        format!("╰{}╯", "─".repeat(usize::from(box_width.saturating_sub(2)))),
        Style::default().fg(color),
    ));
    render_inset(line, rect, buf, theme);
}

fn box_width(width: u16) -> Option<u16> {
    let width = width.saturating_sub(BOX_INDENT + BOX_RIGHT_GAP);
    (width >= 4).then_some(width)
}

fn render_inset(line: Line<'static>, rect: Rect, buf: &mut Buffer, theme: Theme) {
    let rect = Rect {
        x: rect.x.saturating_add(BOX_INDENT),
        width: rect.width.saturating_sub(BOX_INDENT),
        ..rect
    };
    render_line(line, rect, buf, theme);
}

fn render_line(line: Line<'static>, rect: Rect, buf: &mut Buffer, theme: Theme) {
    Paragraph::new(line)
        .style(Style::default().bg(theme.bg))
        .render(rect, buf);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activity() -> TurnActivity {
        let mut activity = TurnActivity::new(Theme::default());
        activity.push(
            ActivityItem::new(ActivityKind::Command, "cargo test")
                .with_duration(Duration::from_millis(12)),
        );
        activity.push(
            ActivityItem::new(ActivityKind::Thought, "checking the failure")
                .with_details("first line\nsecond line")
                .with_status(ActivityStatus::Done),
        );
        activity
    }

    #[test]
    fn a_collapsed_activity_is_one_summary_row() {
        assert_eq!(height(&activity(), 80), 1);
    }

    #[test]
    fn expanding_lists_items_and_reserves_space() {
        let mut activity = activity();
        activity.toggle_summary();
        assert_eq!(height(&activity, 80), 4, "summary, blank, two items");
    }

    #[test]
    fn expanding_an_item_adds_a_bordered_details_block() {
        let mut activity = activity();
        activity.toggle_summary();
        activity.toggle_item(1);
        // summary, blank, item 1, blank, top, two text lines, bottom, blank, item 2
        assert_eq!(height(&activity, 80), 10);
    }

    #[test]
    fn long_details_wrap_to_the_box_width() {
        let mut activity = TurnActivity::new(Theme::default());
        let details = "word ".repeat(200);
        activity.push(ActivityItem::new(ActivityKind::Thought, "long").with_details(details));
        activity.toggle_summary();
        activity.toggle_item(0);
        let wide = height(&activity, 80);
        let narrow = height(&activity, 20);
        assert!(narrow > wide, "narrow={narrow} wide={wide}");
    }

    #[test]
    fn the_summary_shows_counts_without_the_running_marker_or_verb() {
        let mut activity = TurnActivity::new(Theme::default());
        for _ in 0..7 {
            activity.push(
                ActivityItem::new(ActivityKind::Command, "cargo test")
                    .with_status(ActivityStatus::Running),
            );
        }
        for _ in 0..13 {
            activity.push(ActivityItem::new(ActivityKind::Thought, "thinking"));
        }
        for _ in 0..25 {
            activity.push(ActivityItem::new(ActivityKind::Tool, "skill_load"));
        }
        assert_eq!(
            summary_text(&activity),
            "+ 7 commands, 13 thoughts, 25 tools"
        );
        assert!(!summary_text(&activity).contains('●'));
        assert!(!summary_text(&activity).contains("Running"));
        activity.toggle_summary();
        assert_eq!(
            summary_text(&activity),
            "▾ 7 commands, 13 thoughts, 25 tools"
        );
    }

    #[test]
    fn the_summary_pluralizes_singular_and_other_kinds() {
        let mut activity = TurnActivity::new(Theme::default());
        activity.push(ActivityItem::new(ActivityKind::Command, "pwd"));
        activity.push(ActivityItem::new(ActivityKind::Other("patch".into()), "x"));
        activity.push(ActivityItem::new(ActivityKind::Other("patch".into()), "y"));
        assert_eq!(summary_text(&activity), "+ 1 command, 2 patches");
        assert_eq!(
            summary_text(&TurnActivity::new(Theme::default())),
            "+ no activity"
        );
    }

    #[test]
    fn durations_are_compact_and_follow_the_title() {
        let item = ActivityItem::new(ActivityKind::Command, "cargo test")
            .with_duration(Duration::from_millis(12));
        let line = item_line(&item, 80, Theme::default());
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(text.contains("cargo test"), "{text}");
        assert!(text.contains("12 ms"), "{text}");
    }

    #[test]
    fn duration_formatting_covers_ms_seconds_and_minutes() {
        assert_eq!(format_duration(Duration::ZERO), "0 ms");
        assert_eq!(format_duration(Duration::from_millis(999)), "999 ms");
        assert_eq!(format_duration(Duration::from_millis(1_200)), "1.2 s");
        assert_eq!(format_duration(Duration::from_secs(65)), "1m 05s");
    }

    #[test]
    fn the_duration_stays_visible_when_the_title_must_shrink() {
        let item = ActivityItem::new(ActivityKind::Command, "x".repeat(200))
            .with_duration(Duration::from_millis(12));
        let line = item_line(&item, 40, Theme::default());
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(text.contains("12 ms"), "{text}");
        assert!(text.width() <= 40, "{text:?} is {} wide", text.width());
    }
}
