//! A persisted transcript note appended by a plugin or `init.scm`.
//!
//! Unlike `(host/notify ...)`, which is a transient system line, a history
//! note is stored in the session and replayed. It scrolls with the transcript.
//! The whole body is persisted; this renderer draws a muted system-style note
//! with an accent title and caps the block at [`MAX_ROWS`] rows. When the body
//! is longer, the last visible row ends with an ellipsis.
//!
//! There is no border or rail: every drawn cell is text and stays selectable.

use intron_core::session::History;
use promptui_core::theme::Theme;
use promptui_core::widgets::word_wrap::wrap_line_strs;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};

/// A history block never grows past three screen rows. The title takes the
/// first row when present, leaving at most two body rows.
pub(crate) const MAX_ROWS: usize = 3;
/// Keep the note clear of the scrollbar.
const RIGHT_GAP: u16 = 2;
/// Below this width there is no room for a note body.
const MIN_WIDTH: u16 = 4;

enum Row {
    Title(String),
    Body(String),
}

fn text_width(width: u16) -> u16 {
    width.saturating_sub(RIGHT_GAP)
}

/// The rows the block draws, after the three-row cap and ellipsis. An empty
/// note has no rows, so its placeholder block collapses.
fn rows(history: &History, width: u16) -> Vec<Row> {
    if width < MIN_WIDTH {
        return Vec::new();
    }
    let width = text_width(width);
    if width == 0 {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let title = history.title.trim();
    if !title.is_empty() {
        rows.push(Row::Title(crate::truncate_width(title, usize::from(width))));
    }
    let limit = MAX_ROWS.saturating_sub(rows.len());
    if limit > 0 && !history.text.trim().is_empty() {
        let mut body = Vec::new();
        for line in history.text.lines() {
            if line.is_empty() {
                body.push(String::new());
                continue;
            }
            for piece in wrap_line_strs(line, width) {
                // `wrap_line_strs` keeps whitespace at a break opportunity and
                // a newline character in the piece; neither belongs in a row.
                body.push(piece.trim_end_matches(['\n', '\r']).trim_end().to_string());
            }
        }
        let clipped = body.len() > limit;
        body.truncate(limit);
        if clipped && let Some(last) = body.last_mut() {
            let max = usize::from(width.saturating_sub(1));
            *last = format!("{}…", crate::truncate_width(last, max));
        }
        rows.extend(body.into_iter().map(Row::Body));
    }
    rows
}

/// Height of a history block at `width`, in screen rows.
pub(crate) fn height(history: &History, width: u16) -> u16 {
    u16::try_from(rows(history, width).len()).unwrap_or(u16::MAX)
}

/// Render the visible slice of a history block. `skip` is the number of rows
/// scrolled off the top of the block. There is no chrome to exclude from the
/// selection mask: every drawn cell is text.
pub(crate) fn render(history: &History, area: Rect, buf: &mut Buffer, skip: u16, theme: Theme) {
    let rows = rows(history, area.width);
    let title_style = Style::default()
        .fg(theme.accent)
        .bg(theme.bg)
        .add_modifier(Modifier::BOLD);
    let body_style = Style::default().fg(theme.text_muted).bg(theme.bg);
    for (offset, row) in rows
        .iter()
        .skip(usize::from(skip))
        .take(usize::from(area.height))
        .enumerate()
    {
        let y = area
            .y
            .saturating_add(u16::try_from(offset).unwrap_or(u16::MAX));
        let (text, style) = match row {
            Row::Title(text) => (text.as_str(), title_style),
            Row::Body(text) => (text.as_str(), body_style),
        };
        Paragraph::new(Line::from(Span::styled(text.to_string(), style)))
            .style(Style::default().bg(theme.bg))
            .render(
                Rect {
                    y,
                    height: 1,
                    ..area
                },
                buf,
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_note_is_title_plus_two_body_rows_with_an_ellipsis() {
        let history = History::new(
            "Brief",
            "The turn changed the parser, its tests, the docs and the example. ".repeat(8),
        );
        let rows = rows(&history, 80);
        assert_eq!(rows.len(), MAX_ROWS, "title plus two body rows");
        assert!(matches!(&rows[0], Row::Title(title) if title == "Brief"));
        let last = match &rows[2] {
            Row::Body(text) => text,
            Row::Title(_) => panic!("the last row is body text"),
        };
        assert!(last.ends_with('…'), "{last:?}");
        let width = text_width(80);
        for row in &rows {
            let text = match row {
                Row::Title(text) | Row::Body(text) => text,
            };
            assert!(
                crate::display_width(text) <= usize::from(width),
                "row {text:?} exceeds width {width}"
            );
        }
    }

    #[test]
    fn a_short_note_is_one_title_row_and_one_body_row() {
        let history = History::new("Note", "Deploy finished");
        assert_eq!(height(&history, 80), 2);
        assert!(matches!(
            rows(&history, 80).as_slice(),
            [Row::Title(_), Row::Body(_)]
        ));
    }

    #[test]
    fn a_note_without_a_title_gets_three_body_rows() {
        let history = History::new("", "word ".repeat(200));
        let rows = rows(&history, 60);
        assert_eq!(rows.len(), MAX_ROWS);
        assert!(rows.iter().all(|row| matches!(row, Row::Body(_))));
    }

    #[test]
    fn explicit_lines_are_capped_and_clipped_with_an_ellipsis() {
        let rows = rows(&History::new("Title", "one\ntwo\nthree\nfour"), 80);
        assert_eq!(rows.len(), MAX_ROWS);
        assert!(matches!(&rows[2], Row::Body(text) if text == "two…"));
    }

    #[test]
    fn an_empty_note_has_no_rows() {
        assert!(rows(&History::new("", "   "), 80).is_empty());
        assert_eq!(height(&History::new("", "   "), 80), 0);
    }
}
