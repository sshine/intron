//! intron's promptui theme, derived from the host's four base colours.
//!
//! `intron-core::palette` owns the mapping from orange/green/blue/purple to
//! semantic names; this module is the only place that converts those values to
//! ratatui colours. Keep raw hex out of the widget code: when a new surface
//! needs a colour, add it to the palette instead.

use intron_core::palette::{Palette, Rgb};
use promptui_core::theme::Theme;
use ratatui::style::Color;

/// Build the promptui theme for one palette.
///
/// `bg` and `panel_bg` stay transparent so the terminal background shows
/// through, matching intron's OpenCode look. Only surfaces that should read as
/// a panel (the composer, a user message, a popup) paint `element_bg`.
pub fn theme_from_palette(palette: Palette) -> Theme {
    let colors = palette.colors();
    Theme {
        bg: Color::Reset,
        panel_bg: Color::Reset,
        element_bg: color(colors.element_bg),
        text: color(colors.text),
        text_muted: color(colors.text_muted),
        primary: color(colors.primary),
        secondary: color(colors.secondary),
        accent: color(colors.accent),
        error: color(colors.error),
        warning: color(colors.warning),
        success: color(colors.success),
        info: color(colors.info),
        border: color(colors.border),
    }
}

pub fn color(rgb: Rgb) -> Color {
    Color::Rgb(rgb.r, rgb.g, rgb.b)
}

/// The two colours a fenced-code panel derives from the palette: its surface
/// and its left rail. The code surface is a real panel, distinct from the
/// transparent transcript and from the user prompt's `element_bg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeSurface {
    pub bg: Color,
    pub rail: Color,
}

pub fn code_surface(palette: Palette) -> CodeSurface {
    let colors = palette.colors();
    CodeSurface {
        bg: color(colors.code_bg),
        rail: color(colors.accent),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_palette_matches_the_established_theme() {
        let theme = theme_from_palette(Palette::default());
        assert_eq!(theme.primary, Color::Rgb(250, 178, 131));
        assert_eq!(theme.success, Color::Rgb(127, 216, 143));
        assert_eq!(theme.secondary, Color::Rgb(92, 156, 245));
        assert_eq!(theme.accent, Color::Rgb(157, 124, 216));
        assert_eq!(theme.error, Color::Rgb(224, 108, 117));
        assert_eq!(theme.text, Color::Rgb(238, 238, 238));
        assert_eq!(theme.bg, Color::Reset);
        assert_eq!(theme.panel_bg, Color::Reset);
    }

    #[test]
    fn changing_a_base_colour_changes_every_derived_slot() {
        let palette = Palette {
            orange: Rgb::new(0xff, 0x88, 0x00),
            green: Rgb::new(0x00, 0xcc, 0x66),
            blue: Rgb::new(0x33, 0x66, 0xff),
            purple: Rgb::new(0xbb, 0x44, 0xee),
        };
        let theme = theme_from_palette(palette);
        assert_eq!(theme.primary, Color::Rgb(0xff, 0x88, 0x00));
        assert_eq!(theme.warning, Color::Rgb(0xff, 0x88, 0x00));
        assert_eq!(theme.success, Color::Rgb(0x00, 0xcc, 0x66));
        assert_eq!(theme.secondary, Color::Rgb(0x33, 0x66, 0xff));
        assert_eq!(theme.accent, Color::Rgb(0xbb, 0x44, 0xee));
        // Info is a lighter blue, not an independent cyan.
        assert_eq!(theme.info, Color::Rgb(108, 145, 255));
        // Red remains the semantic failure colour.
        assert_eq!(theme.error, Color::Rgb(0xe0, 0x6c, 0x75));
    }

    #[test]
    fn the_code_surface_is_its_own_panel_with_a_palette_rail() {
        let palette = Palette::default();
        let surface = code_surface(palette);
        assert_ne!(surface.bg, theme_from_palette(palette).element_bg);
        assert_eq!(surface.bg, color(palette.colors().code_bg));
        assert_eq!(surface.rail, color(palette.colors().accent));
    }
}
