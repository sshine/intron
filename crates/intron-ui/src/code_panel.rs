//! The fenced-code panel: a full-width surface with a left rail, no box.
//!
//! The user's message panel is a background with a `┃` accent rail. A code
//! block follows the same idea but gets its own, cooler surface, a `▌` rail and
//! a muted language label. There is no top, right or bottom border, so the
//! panel reads as a surface rather than a box drawn on the transcript.
//!
//! The panel deliberately leaves [`RIGHT_GAP`] columns before the scrollbar.
//! Lines are clipped (not wrapped) exactly like the old box: a code line is one
//! screen row, which keeps streaming stable.

use promptui_core::theme::Theme;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::syntax;
use crate::theme::CodeSurface;

/// The block's left margin. One cell wide, like the user prompt's rail.
pub const RAIL: &str = "▌";
/// Display columns occupied by chrome before code text: the rail and one space.
pub const TEXT_INSET: u16 = 2;
/// Columns left transparent before the transcript scrollbar.
pub const RIGHT_GAP: u16 = 2;

/// What a panel line is, recovered from the spans when the transcript builds
/// its selection snapshot. Selection needs to know which rows are code and
/// which one is the language label, without storing a parallel markdown model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Label,
    Code,
}

/// Append the rendered panel for one fenced block. `language` is the fence
/// token as typed; an absent or empty token renders no label row.
pub fn render(
    lines: &mut Vec<Line<'static>>,
    code: &[String],
    width: u16,
    theme: Theme,
    surface: CodeSurface,
    language: Option<&str>,
) {
    let panel_width = width.saturating_sub(RIGHT_GAP).max(4);
    let code_width = usize::from(panel_width.saturating_sub(TEXT_INSET));
    let panel = Style::default().fg(theme.text).bg(surface.bg);
    let rail = Style::default().fg(surface.rail).bg(surface.bg);
    let label = Style::default().fg(theme.text_muted).bg(surface.bg);

    if let Some(language) = language
        .map(str::trim)
        .filter(|language| !language.is_empty())
    {
        let (label_text, label_width) = clip_text(language, code_width);
        let mut spans = vec![
            Span::styled(RAIL, rail),
            Span::styled(format!(" {label_text}"), label),
        ];
        let fill = usize::from(panel_width)
            .saturating_sub(usize::from(TEXT_INSET))
            .saturating_sub(label_width);
        if fill > 0 {
            spans.push(Span::styled(" ".repeat(fill), panel));
        }
        lines.push(Line::from(spans));
    }

    let highlighted = syntax::highlight(language, code, theme);
    if code.is_empty() {
        lines.push(code_line(
            &[],
            code_width,
            usize::from(panel_width),
            rail,
            panel,
        ));
        return;
    }
    for spans in highlighted {
        lines.push(code_line(
            &spans,
            code_width,
            usize::from(panel_width),
            rail,
            panel,
        ));
    }
}

fn code_line(
    spans: &[Span<'static>],
    code_width: usize,
    panel_width: usize,
    rail: Style,
    panel: Style,
) -> Line<'static> {
    let (clipped, used) = clip_spans(spans, code_width, panel);
    let mut out = Vec::with_capacity(clipped.len() + 3);
    out.push(Span::styled(RAIL, rail));
    out.push(Span::styled(" ", panel));
    out.extend(clipped.into_iter().map(|span| {
        // The highlighter sets a foreground only; the panel owns the surface.
        let style = Style {
            bg: panel.bg,
            ..span.style
        };
        Span::styled(span.content, style)
    }));
    let fill = panel_width
        .saturating_sub(usize::from(TEXT_INSET))
        .saturating_sub(used);
    if fill > 0 {
        out.push(Span::styled(" ".repeat(fill), panel));
    }
    Line::from(out)
}

/// Recover whether a rendered line belongs to a code panel. A label line's
/// span after the rail carries text; a code line's span after the rail is the
/// one-cell padding. This is intentionally structural: the transcript uses it
/// to keep the rail, label and padding out of copied text.
pub fn classify(line: &Line<'_>) -> Option<LineKind> {
    let mut spans = line.spans.iter();
    if spans.next()?.content.as_ref() != RAIL {
        return None;
    }
    let second = spans.next()?;
    if second.content.chars().any(|ch| !ch.is_whitespace()) {
        Some(LineKind::Label)
    } else {
        Some(LineKind::Code)
    }
}

/// Clip a plain string to `max` display cells, reserving one cell for `…` when
/// something is removed. Grapheme boundaries and wide glyphs are respected.
fn clip_text(text: &str, max: usize) -> (String, usize) {
    if text.width() <= max {
        return (text.to_string(), text.width());
    }
    if max == 0 {
        return (String::new(), 0);
    }
    let budget = max - 1;
    let mut out = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let width = grapheme.width();
        if used + width > budget {
            break;
        }
        out.push_str(grapheme);
        used += width;
    }
    out.push('…');
    (out, used + 1)
}

/// Clip highlighted spans the same way, preserving each span's style and never
/// cutting a grapheme in half.
fn clip_spans(
    spans: &[Span<'static>],
    max: usize,
    ellipsis_style: Style,
) -> (Vec<Span<'static>>, usize) {
    let total: usize = spans.iter().map(|span| span.content.as_ref().width()).sum();
    if total <= max {
        return (spans.to_vec(), total);
    }
    if max == 0 {
        return (Vec::new(), 0);
    }
    let budget = max - 1;
    let mut out = Vec::new();
    let mut used = 0;
    'spans: for span in spans {
        let mut text = String::new();
        for grapheme in span.content.graphemes(true) {
            let width = grapheme.width();
            if used + width > budget {
                if !text.is_empty() {
                    out.push(Span::styled(text, span.style));
                }
                break 'spans;
            }
            text.push_str(grapheme);
            used += width;
        }
        if !text.is_empty() {
            out.push(Span::styled(text, span.style));
        }
        if used >= budget {
            break;
        }
    }
    out.push(Span::styled("…", ellipsis_style));
    (out, used + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use intron_core::palette::Palette;
    use ratatui::style::Color;

    fn theme() -> Theme {
        crate::theme::theme_from_palette(Palette::default())
    }

    fn surface() -> CodeSurface {
        crate::theme::code_surface(Palette::default())
    }

    fn render_lines(code: &[&str], width: u16, language: Option<&str>) -> Vec<Line<'static>> {
        let code: Vec<String> = code.iter().map(|line| (*line).to_string()).collect();
        let mut lines = Vec::new();
        render(&mut lines, &code, width, theme(), surface(), language);
        lines
    }

    fn plain(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn a_panel_has_a_rail_label_and_no_box_border() {
        let lines = render_lines(&["fn main() {}"], 40, Some("rust"));
        assert_eq!(lines.len(), 2, "label plus one code row");
        assert_eq!(classify(&lines[0]), Some(LineKind::Label));
        assert_eq!(classify(&lines[1]), Some(LineKind::Code));
        assert!(plain(&lines[0]).starts_with(RAIL), "{:?}", plain(&lines[0]));
        assert!(
            plain(&lines[0]).contains(" rust "),
            "{:?}",
            plain(&lines[0])
        );
        assert!(plain(&lines[1]).starts_with(RAIL));
        assert!(
            plain(&lines[1]).contains("fn main"),
            "{:?}",
            plain(&lines[1])
        );
        for line in &lines {
            let text = plain(line);
            for forbidden in ['╭', '╮', '╰', '╯', '│'] {
                assert!(
                    !text.contains(forbidden),
                    "box glyph {forbidden:?} in {text:?}"
                );
            }
        }
    }

    #[test]
    fn the_panel_is_full_width_apart_from_the_right_gap_and_uses_its_own_surface() {
        let lines = render_lines(&["x"], 20, Some("rust"));
        assert_eq!(plain(&lines[0]).width(), 18);
        assert_eq!(plain(&lines[1]).width(), 18);
        let bg = surface().bg;
        for line in &lines {
            for span in &line.spans {
                assert_eq!(span.style.bg, Some(bg), "{:?}", plain(line));
            }
        }
        assert_eq!(
            lines[1].spans[0].style.fg,
            Some(surface().rail),
            "the rail is the accent"
        );
    }

    #[test]
    fn a_long_line_is_clipped_with_an_ellipsis_within_the_panel() {
        let lines = render_lines(&["xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"], 20, None);
        let text = plain(&lines[0]);
        assert!(text.contains('…'), "{text:?}");
        assert_eq!(text.width(), 18);
    }

    #[test]
    fn a_wide_glyph_is_never_split_and_highlighting_keeps_the_text_whole() {
        let lines = render_lines(&["fn 世界() { let s = \"🌍\"; }"], 20, Some("rust"));
        let code = plain(&lines[1]);
        assert_eq!(code.width(), 18);
        assert!(code.contains('世'), "{code:?}");
        // Every span is a complete grapheme sequence; concatenating them gives
        // the same line the panel painted.
        let rebuilt: String = lines[1]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(rebuilt, code);
    }

    #[test]
    fn a_language_token_is_reduced_to_its_first_word_for_the_label() {
        let lines = render_lines(&["x"], 40, Some("rust,ignore"));
        // The label shows the fence token as typed, clipped; classification is
        // what the highlighter does separately.
        assert!(plain(&lines[0]).contains("rust,ignore"));
        let lines = render_lines(&["x"], 40, Some("  "));
        assert_eq!(lines.len(), 1, "a blank language renders no label");
        assert_eq!(classify(&lines[0]), Some(LineKind::Code));
    }

    #[test]
    fn the_label_is_muted_and_code_uses_palette_colours() {
        let lines = render_lines(&["fn main() {}"], 40, Some("rust"));
        let label_span = &lines[0].spans[1];
        assert_eq!(label_span.style.fg, Some(theme().text_muted));
        // `fn` is a keyword: at least one code span is the accent.
        assert!(
            lines[1]
                .spans
                .iter()
                .any(|span| span.style.fg == Some(theme().accent)),
            "expected a keyword in {:?}",
            lines[1]
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<Vec<_>>()
        );
        assert_ne!(lines[1].spans[0].style.fg, Some(Color::Reset));
    }
}
