//! The startup scene: intron's block wordmark, with "in" muted and "tron" in
//! the palette green, under the pixel mascot and over a bracket caption.
//!
//! The mark uses the same cell vocabulary as OpenCode's wordmark: a glyph is
//! four terminal rows tall, and `_` is a shaded cell (ink over a darker shade),
//! `^` is an upper half block on a shade, `~` is a shade-coloured upper half
//! block, and a space is transparent. The letters are intron's own; only the
//! half-block vocabulary is borrowed.

use promptui_core::theme::Theme;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};

use crate::mascot;

/// One glyph is four rows tall. Every row of a glyph has the same width.
type Glyph = [&'static str; 4];

const I: Glyph = ["▀", "█", "█", "▀"];
/// The bottom row is open between the feet. A full bottom bar would read as
/// an `o`; the open bottom is what makes the letter an `n`.
const N: Glyph = ["    ", "█▀▀▄", "█__█", "▀  ▀"];
const T: Glyph = [" █  ", "▀█▀ ", " █  ", " ▀▀ "];
/// The shoulder is a bare top bar; a shaded interior under it reads as a
/// detached shadow at this size.
const R: Glyph = ["    ", "█▀▀▀", "█   ", "▀   "];
const O: Glyph = ["    ", "█▀▀█", "█__█", "▀▀▀▀"];

/// "in" is the muted half; "tron" is the mascot green.
const IN: [&Glyph; 2] = [&I, &N];
const TRON: [&Glyph; 4] = [&T, &R, &O, &N];

const HEIGHT: u16 = 4;
/// One blank column between letters, one more between the two words.
const GAP: usize = 1;

/// The captions under each run. Each label is exactly as wide as its run, so
/// the "in" bracket never reaches under the `t` and the "tron" bracket ends
/// under the final `n`.
const IN_LABEL: &str = "└ in ┘";
const TRON_LABEL: &str = "└───── tron ──────┘";
const LABEL_HEIGHT: u16 = 1;
const MASCOT_GAP: u16 = 1;

/// The mark in whole terminal cells, including the gap between the words.
pub(crate) fn mark_width() -> u16 {
    let width = run_width(&IN) + GAP + run_width(&TRON);
    u16::try_from(width).unwrap_or(u16::MAX)
}

fn run_width(glyphs: &[&Glyph]) -> usize {
    let letters: usize = glyphs.iter().map(|glyph| glyph[0].chars().count()).sum();
    letters + glyphs.len().saturating_sub(1) * GAP
}

/// The rows the splash content needs: mascot, a blank, the mark, the caption.
pub(crate) fn content_height() -> u16 {
    mascot::HEIGHT + MASCOT_GAP + HEIGHT + LABEL_HEIGHT
}

/// The short layout drops the blank and the caption so the mascot and mark
/// still fit on a 20-row terminal.
pub(crate) fn short_content_height() -> u16 {
    mascot::HEIGHT + HEIGHT
}

/// Paint the mascot, wordmark and caption into the content area. The scene's
/// composer is placed below this area by the app.
pub(crate) fn render(area: Rect, buf: &mut Buffer, theme: Theme, blink: bool) {
    if area.is_empty() {
        return;
    }
    let art = Art::new(area);
    if area.width < art.width {
        render_compact(area, buf, theme);
    } else if area.height >= content_height() {
        art.render_full(buf, theme, blink);
    } else if area.height >= short_content_height() {
        art.render_short(buf, theme, blink);
    } else {
        render_compact(area, buf, theme);
    }
}

/// Horizontal geometry shared by the mark, its two captions and the mascot.
struct Art {
    area: Rect,
    /// Left edge of the whole art, including the mascot and the "in" caption.
    left: u16,
    /// Left edge of the first glyph.
    mark_left: u16,
    width: u16,
    /// Left edge of the "tron" caption, relative to `left`.
    tron_caption_offset: u16,
}

impl Art {
    fn new(area: Rect) -> Self {
        let in_width = run_width(&IN) as i32;
        let tron_width = run_width(&TRON) as i32;
        let tron_label_width = TRON_LABEL.chars().count() as i32;
        let mark_width = in_width + GAP as i32 + tron_width;

        let in_caption_left = 0;
        // Each caption sits under its own run: the "in" label at the mark's
        // left edge and the "tron" label after the one-column gap between the
        // runs, so the caption row is exactly as wide as the wordmark.
        let tron_caption_left = (run_width(&IN) + GAP) as i32;
        // The mascot is centred on the wordmark and can be wider than it; the
        // art's bounds have to include whichever is widest.
        let mascot_width = i32::from(mascot::WIDTH);
        let mascot_left = mark_width / 2 - mascot_width / 2;
        let art_left_offset = in_caption_left.min(mascot_left);
        let art_right = (mark_width - 1)
            .max(tron_caption_left + tron_label_width - 1)
            .max(mascot_left + mascot_width - 1);
        let width = u16::try_from(art_right - art_left_offset + 1).unwrap_or(u16::MAX);
        let left = area.x + area.width.saturating_sub(width) / 2;

        Self {
            area,
            left,
            mark_left: left.saturating_add_signed(-art_left_offset as i16),
            width,
            tron_caption_offset: u16::try_from(tron_caption_left - art_left_offset)
                .unwrap_or(u16::MAX),
        }
    }

    fn render_full(&self, buf: &mut Buffer, theme: Theme, blink: bool) {
        let center = self.mark_left + mark_width() / 2;
        mascot::render(
            Rect {
                y: self.area.y,
                height: mascot::HEIGHT,
                ..self.area
            },
            buf,
            theme,
            center,
            blink,
        );

        let top = self.area.y + mascot::HEIGHT + MASCOT_GAP;
        self.render_mark(top, buf, theme);
        self.render_captions(top + HEIGHT, buf, theme);
    }

    /// The 20-row fallback: the same mascot and mark, with no blank and no
    /// caption, so the composer still fits below.
    fn render_short(&self, buf: &mut Buffer, theme: Theme, blink: bool) {
        let center = self.mark_left + mark_width() / 2;
        mascot::render(
            Rect {
                y: self.area.y,
                height: mascot::HEIGHT,
                ..self.area
            },
            buf,
            theme,
            center,
            blink,
        );
        self.render_mark(self.area.y + mascot::HEIGHT, buf, theme);
    }

    fn render_mark(&self, top: u16, buf: &mut Buffer, theme: Theme) {
        let mut x = self.mark_left;
        for (glyphs, ink) in [(&IN[..], theme.text_muted), (&TRON[..], theme.success)] {
            let shadow = shade(ink);
            for glyph in glyphs {
                paint_glyph(glyph, x, top, ink, shadow, buf);
                let advance = u16::try_from(glyph[0].chars().count() + GAP).unwrap_or(u16::MAX);
                x = x.saturating_add(advance);
            }
        }
    }

    fn render_captions(&self, y: u16, buf: &mut Buffer, theme: Theme) {
        buf.set_string(
            self.mark_left,
            y,
            IN_LABEL,
            Style::default().fg(theme.text_muted),
        );
        buf.set_string(
            self.left.saturating_add(self.tron_caption_offset),
            y,
            TRON_LABEL,
            Style::default().fg(theme.success),
        );
    }
}

fn paint_glyph(glyph: &Glyph, x: u16, top: u16, ink: Color, shadow: Color, buf: &mut Buffer) {
    for (row, cells) in glyph.iter().enumerate() {
        let y = top + row as u16;
        for (col, mark) in cells.chars().enumerate() {
            let x = x + col as u16;
            let (symbol, style) = match mark {
                // Transparent: leave the terminal background alone.
                ' ' => continue,
                // A shaded interior cell.
                '_' => (' ', Style::default().fg(ink).bg(shadow)),
                // Ink on top, shade below.
                '^' => ('▀', Style::default().fg(ink).bg(shadow)),
                // Shade on top only.
                '~' => ('▀', Style::default().fg(shadow)),
                // Outlines and half blocks: ink.
                other => (other, Style::default().fg(ink)),
            };
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_char(symbol).set_style(style);
            }
        }
    }
}

/// A one-line fallback for terminals too narrow or too short for the block
/// art. It keeps the two-tone spelling rather than dropping the brand.
fn render_compact(area: Rect, buf: &mut Buffer, theme: Theme) {
    if area.width < 6 || area.height == 0 {
        return;
    }
    let line = Line::from(vec![
        Span::styled("in", Style::default().fg(theme.text_muted)),
        Span::styled("tron", Style::default().fg(theme.success)),
    ]);
    let row = Rect {
        y: area.y + area.height / 2,
        height: 1,
        ..area
    };
    Paragraph::new(line)
        .alignment(Alignment::Center)
        .render(row, buf);
}

/// A darker version of the ink for the mark's interiors. The palette is
/// always RGB in the app; a named colour (as in a bare `Theme::default`) gets
/// the nearest neutral shade.
fn shade(color: Color) -> Color {
    match color {
        Color::Rgb(r, g, b) => {
            let dim = |channel: u8| ((u16::from(channel) * 40) / 100) as u8;
            Color::Rgb(dim(r), dim(g), dim(b))
        }
        _ => Color::DarkGray,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::theme_from_palette;
    use intron_core::palette::Palette;

    fn theme() -> Theme {
        theme_from_palette(Palette::default())
    }

    fn row_text(buf: &Buffer, area: Rect, y: u16) -> String {
        (area.x..area.right())
            .map(|x| {
                buf.cell((x, y))
                    .map_or(" ", |cell| cell.symbol())
                    .to_string()
            })
            .collect()
    }

    /// `str::find` returns a byte offset; the caption assertions are in cells.
    fn char_position(haystack: &str, needle: &str) -> Option<usize> {
        haystack
            .find(needle)
            .map(|byte| haystack[..byte].chars().count())
    }

    #[test]
    fn every_glyph_row_is_the_same_width() {
        for glyph in [&I, &N, &T, &R, &O] {
            let width = glyph[0].chars().count();
            assert!(width > 0);
            for row in glyph {
                assert_eq!(row.chars().count(), width, "{row:?}");
            }
        }
        assert_eq!(mark_width(), 26);
        assert_eq!(HEIGHT, 4);
        assert_eq!(IN_LABEL.chars().count(), run_width(&IN));
        assert_eq!(TRON_LABEL.chars().count(), run_width(&TRON));
        assert_eq!(
            run_width(&IN) + GAP + run_width(&TRON),
            usize::from(mark_width())
        );
    }

    #[test]
    fn the_n_is_open_at_the_bottom_so_it_does_not_read_as_an_o() {
        assert_eq!(N[3], "▀  ▀");
        assert_ne!(N[3], O[3], "the n and o must not share a bottom bar");
    }

    #[test]
    fn the_art_is_centred_and_uses_the_two_inks() {
        let area = Rect::new(0, 0, 80, content_height());
        let mut buf = Buffer::empty(area);
        render(area, &mut buf, theme(), false);

        let art = Art::new(area);
        let mark_top = area.y + mascot::HEIGHT + MASCOT_GAP;
        assert_eq!(
            buf.cell((art.mark_left, mark_top + 1)).map(|cell| cell.fg),
            Some(theme().text_muted),
            "in starts muted"
        );
        assert_eq!(
            buf.cell((art.mark_left + mark_width() - 1, mark_top + 1))
                .map(|cell| cell.fg),
            Some(theme().success),
            "tron ends in the mascot green"
        );

        // The caption row is left-aligned with the wordmark and part of the
        // centred art, not a separately centred line.
        let caption_y = mark_top + HEIGHT;
        let captions = row_text(&buf, area, caption_y);
        assert!(
            captions.contains(&format!("{IN_LABEL} {TRON_LABEL}")),
            "{captions:?}"
        );
        let in_left = usize::from(art.mark_left - area.x);
        let tron_left = in_left + run_width(&IN) + GAP;
        assert_eq!(char_position(&captions, IN_LABEL), Some(in_left));
        assert_eq!(
            char_position(&captions, TRON_LABEL),
            Some(tron_left),
            "the tron bracket starts under its own run"
        );
        assert_eq!(
            in_left + IN_LABEL.chars().count() + GAP,
            tron_left,
            "the in bracket ends before the gap"
        );
        assert_eq!(
            tron_left + TRON_LABEL.chars().count(),
            in_left + usize::from(mark_width()),
            "the tron bracket ends under the final n"
        );
        assert_eq!(
            buf.cell((art.mark_left, caption_y)).map(|cell| cell.fg),
            Some(theme().text_muted)
        );
        assert_eq!(
            buf.cell((art.left + art.tron_caption_offset, caption_y))
                .map(|cell| cell.fg),
            Some(theme().success)
        );
    }

    #[test]
    fn a_narrow_terminal_falls_back_to_one_line() {
        let area = Rect::new(0, 0, 20, content_height());
        let mut buf = Buffer::empty(area);
        render(area, &mut buf, theme(), false);

        let text: String = (area.y..area.bottom())
            .map(|y| row_text(&buf, area, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("intron"), "{text:?}");
        assert!(!text.contains('▀'), "{text:?}");
        assert!(!text.contains('█'), "{text:?}");
    }
}
