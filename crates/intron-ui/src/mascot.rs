//! The splash mascot: a green pixel creature traced from the original mockup.
//!
//! The grid is logical pixels, one per half terminal cell, so the creature has
//! square pixels. `#` is body, `o` is an eye, and `.` is transparent. A blink
//! closes the top half of each eye for a few frames; the bottom half stays
//! empty, which reads as a horizontal slit rather than a vanished eye.

use std::time::Duration;

use promptui_core::theme::Theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

/// Terminal rows occupied by the grid (the grid is twice as tall in pixels).
pub(crate) const HEIGHT: u16 = 10;
/// Terminal columns occupied by the widest pixel row.
pub(crate) const WIDTH: u16 = 30;

const GRID: [&str; 20] = [
    "............######............",
    "...........########...........",
    ".........############.........",
    ".........############.........",
    "......#..############..#......",
    ".....##..############..##.....",
    ".....##..##oo####oo##..##.....",
    "....####.##oo####oo##.####....",
    "....######################....",
    "....######################....",
    "....######################....",
    "......##.############.##......",
    "......#.##############.#......",
    "......##################......",
    ".......################.......",
    "......####..######..####......",
    "......##..##..##..##..##......",
    ".....##...##..##..##...##.....",
    "....##....##..##..##....##....",
    "....##....##..##..##....##....",
];

/// Blink for `BLINK_MS` at the end of every five-second period.
const PERIOD_MS: u128 = 5_000;
const BLINK_MS: u128 = 180;

pub(crate) fn blink(elapsed: Duration) -> bool {
    let millis = elapsed.as_millis();
    millis >= PERIOD_MS && millis % PERIOD_MS < BLINK_MS
}

/// Paint the mascot with its top row at `area.y`, centred on `center_x`.
pub(crate) fn render(area: Rect, buf: &mut Buffer, theme: Theme, center_x: u16, blink: bool) {
    if area.height < HEIGHT || area.width < WIDTH {
        return;
    }
    let left = center_x.saturating_sub(WIDTH / 2);
    let left = left.clamp(area.x, area.right().saturating_sub(WIDTH));

    for row in 0..HEIGHT {
        let top = GRID[usize::from(row) * 2];
        let bottom = GRID[usize::from(row) * 2 + 1];
        for col in 0..WIDTH {
            let top_on = pixel(top, usize::from(col), true, blink);
            let bottom_on = pixel(bottom, usize::from(col), false, blink);
            let symbol = match (top_on, bottom_on) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => continue,
            };
            if let Some(cell) = buf.cell_mut((left + col, area.y + row)) {
                cell.set_char(symbol)
                    .set_style(Style::default().fg(theme.success));
            }
        }
    }
}

/// One logical pixel. An eye is open (empty) unless the blink closes its top
/// half, which makes the eye cell a green upper half block over a dark slit.
fn pixel(row: &str, col: usize, top: bool, blink: bool) -> bool {
    match row.as_bytes().get(col).copied() {
        Some(b'#') => true,
        Some(b'o') => blink && top,
        _ => false,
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

    #[test]
    fn the_grid_is_rectangular_and_has_two_eyes() {
        assert_eq!(GRID.len(), usize::from(HEIGHT) * 2);
        for row in GRID {
            assert_eq!(row.len(), usize::from(WIDTH), "{row:?}");
        }
        let eyes: usize = GRID.iter().map(|row| row.matches('o').count()).sum();
        assert_eq!(eyes, 8, "two 2x2 eyes");
    }

    #[test]
    fn the_silhouette_is_symmetric() {
        for row in GRID {
            for (left, right) in row.chars().zip(row.chars().rev()) {
                let left = if left == 'o' { '.' } else { left };
                let right = if right == 'o' { '.' } else { right };
                assert_eq!(left, right, "{row:?}");
            }
        }
    }

    #[test]
    fn blinking_closes_the_top_of_each_eye() {
        let area = Rect::new(0, 0, 40, 12);
        let mut open = Buffer::empty(area);
        render(area, &mut open, theme(), 20, false);
        let mut closed = Buffer::empty(area);
        render(area, &mut closed, theme(), 20, true);

        // The eyes are logical rows 6 and 7, i.e. terminal row 3.
        let left = 20 - WIDTH / 2;
        let eye = (left + 11, area.y + 3);
        assert_eq!(open.cell(eye).map(|cell| cell.symbol()), Some(" "));
        assert_eq!(closed.cell(eye).map(|cell| cell.symbol()), Some("▀"));
        assert_eq!(closed.cell(eye).map(|cell| cell.fg), Some(theme().success));
    }

    #[test]
    fn the_blink_is_a_short_pulse_every_five_seconds() {
        assert!(!blink(Duration::from_millis(0)));
        assert!(!blink(Duration::from_millis(4_999)));
        assert!(blink(Duration::from_millis(5_000)));
        assert!(blink(Duration::from_millis(5_179)));
        assert!(!blink(Duration::from_millis(5_180)));
        assert!(blink(Duration::from_millis(10_000)));
    }
}
