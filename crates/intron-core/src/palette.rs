//! The four configurable base colours the whole interface is built from.
//!
//! intron's look is a small derivation of four accents: an orange, a green, a
//! blue and a purple. Every semantic colour in the TUI is one of those four or a
//! neutral, with red kept as a deliberate exception: a failure must read as a
//! failure even when the user's palette is purple and green.
//!
//! `intron-core` has no UI dependency, so this module describes the mapping in
//! UI-neutral [`ThemeColors`] terms. `intron-ui` converts those to promptui's
//! `Theme` at the boundary.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

use crate::error::{Error, Result};

/// The default orange: the composer, headings and command activity.
pub const DEFAULT_ORANGE: Rgb = Rgb::new(0xfa, 0xb2, 0x83);
/// The default green: successful runs and completed status.
pub const DEFAULT_GREEN: Rgb = Rgb::new(0x7f, 0xd8, 0x8f);
/// The default blue: secondary text, code borders and tool activity.
pub const DEFAULT_BLUE: Rgb = Rgb::new(0x5c, 0x9c, 0xf5);
/// The default purple: accents, edits and the shell composer.
pub const DEFAULT_PURPLE: Rgb = Rgb::new(0x9d, 0x7c, 0xd8);
/// Red is semantic for failures, not a base colour. It does not follow the
/// palette: a broken tool must not look reassuring because the user chose a
/// warm scheme.
pub const ERROR_RED: Rgb = Rgb::new(0xe0, 0x6c, 0x75);

const TEXT: Rgb = Rgb::new(0xee, 0xee, 0xee);
const TEXT_MUTED: Rgb = Rgb::new(0x80, 0x80, 0x80);
const BG: Rgb = Rgb::new(0x0a, 0x0a, 0x0a);
const PANEL_BG: Rgb = Rgb::new(0x14, 0x14, 0x14);
const ELEMENT_BG: Rgb = Rgb::new(0x1e, 0x1e, 0x1e);
const BORDER: Rgb = Rgb::new(0x30, 0x30, 0x30);
/// The fenced-code surface. Slightly cooler and darker than the user prompt's
/// `element_bg`, so a code block reads as its own panel without a border.
const CODE_BG: Rgb = Rgb::new(0x13, 0x16, 0x1d);

/// An opaque 24-bit colour, stored as bytes so no colour-parsing crate is
/// needed in the contract hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const WHITE: Rgb = Rgb::new(0xff, 0xff, 0xff);

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Parse `#rrggbb` or the shorthand `#rgb`, case-insensitively.
    pub fn parse(text: &str) -> Result<Self> {
        let hex = text.strip_prefix('#').ok_or_else(|| {
            Error::message(format!("invalid colour {text:?}: expected #rrggbb or #rgb"))
        })?;
        let digits: Vec<u8> = hex
            .bytes()
            .map(|byte| {
                (byte as char)
                    .to_digit(16)
                    .map(|digit| digit as u8)
                    .ok_or_else(|| {
                        Error::message(format!("invalid colour {text:?}: expected #rrggbb or #rgb"))
                    })
            })
            .collect::<Result<_>>()?;
        let nibbles = match digits.len() {
            6 => digits,
            3 => digits
                .into_iter()
                .flat_map(|nibble| [nibble, nibble])
                .collect(),
            _ => {
                return Err(Error::message(format!(
                    "invalid colour {text:?}: expected #rrggbb or #rgb"
                )));
            }
        };
        Ok(Self::new(
            nibbles[0] * 16 + nibbles[1],
            nibbles[2] * 16 + nibbles[3],
            nibbles[4] * 16 + nibbles[5],
        ))
    }

    /// Lower-case `#rrggbb`, the form settings.json and the Scheme bridge use.
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// Scale towards black; a factor of 1.0 leaves the colour unchanged.
    fn scale(self, factor: f32) -> Self {
        let channel = |value: u8| (f32::from(value) * factor).round().clamp(0.0, 255.0) as u8;
        Self::new(channel(self.r), channel(self.g), channel(self.b))
    }

    /// Mix towards white; a factor of 0.0 leaves the colour unchanged.
    fn lighten(self, factor: f32) -> Self {
        let channel = |value: u8| {
            (f32::from(value) + (255.0 - f32::from(value)) * factor)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Self::new(channel(self.r), channel(self.g), channel(self.b))
    }
}

impl std::fmt::Display for Rgb {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.to_hex())
    }
}

impl Serialize for Rgb {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(D::Error::custom)
    }
}

/// The four configurable base colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub orange: Rgb,
    pub green: Rgb,
    pub blue: Rgb,
    pub purple: Rgb,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            orange: DEFAULT_ORANGE,
            green: DEFAULT_GREEN,
            blue: DEFAULT_BLUE,
            purple: DEFAULT_PURPLE,
        }
    }
}

/// Semantic colours derived from [`Palette`], with the names promptui uses.
///
/// `bg` and `panel_bg` are the palette's neutral background values for callers
/// that want a surface; the TUI itself keeps the terminal background
/// transparent and only paints real panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColors {
    pub primary: Rgb,
    pub secondary: Rgb,
    pub accent: Rgb,
    pub success: Rgb,
    pub info: Rgb,
    pub warning: Rgb,
    pub error: Rgb,
    pub text: Rgb,
    pub text_muted: Rgb,
    pub bg: Rgb,
    pub panel_bg: Rgb,
    pub element_bg: Rgb,
    pub border: Rgb,
    /// The fenced-code panel surface.
    pub code_bg: Rgb,
}

impl Palette {
    /// The base colours and every semantic colour derived from them.
    ///
    /// - orange → `primary`; warning shares the orange family
    /// - green → `success`
    /// - blue → `secondary`; `info` is a light blue tint used for thoughts
    /// - purple → `accent`
    /// - red stays an error-only exception
    pub fn colors(self) -> ThemeColors {
        ThemeColors {
            primary: self.orange,
            secondary: self.blue,
            success: self.green,
            accent: self.purple,
            // A lighter tint of the same blue keeps Scheme/Scheme-like text
            // distinct from command blue without adding a fifth base colour.
            info: self.blue.lighten(0.28),
            warning: self.orange,
            error: ERROR_RED,
            text: TEXT,
            text_muted: TEXT_MUTED,
            bg: BG,
            panel_bg: PANEL_BG,
            element_bg: ELEMENT_BG,
            border: BORDER,
            code_bg: CODE_BG,
        }
    }

    /// The eight-step orange ramp the seeded spinner fades through, brightest
    /// first. It is derived from the configured orange so the animation follows
    /// a palette change instead of staying hard-coded.
    pub fn orange_shades(self) -> [Rgb; 8] {
        const FACTORS: [f32; 8] = [1.0, 0.925, 0.84, 0.74, 0.625, 0.5, 0.38, 0.25];
        FACTORS.map(|factor| self.orange.scale(factor))
    }

    /// The dim colour of the spinner's empty cells, a dark orange.
    pub fn orange_inactive(self) -> Rgb {
        self.orange.scale(0.17)
    }

    /// The representation `(host/palette)` exposes to Scheme.
    pub fn as_json(self) -> Value {
        let colors = self.colors();
        json!({
            "orange": self.orange.to_hex(),
            "green": self.green.to_hex(),
            "blue": self.blue.to_hex(),
            "purple": self.purple.to_hex(),
            "primary": colors.primary.to_hex(),
            "secondary": colors.secondary.to_hex(),
            "accent": colors.accent.to_hex(),
            "success": colors.success.to_hex(),
            "info": colors.info.to_hex(),
            "warning": colors.warning.to_hex(),
            "error": colors.error.to_hex(),
            "text": colors.text.to_hex(),
            "muted": colors.text_muted.to_hex(),
            "bg": colors.bg.to_hex(),
            "panelBg": colors.panel_bg.to_hex(),
            "elementBg": colors.element_bg.to_hex(),
            "border": colors.border.to_hex(),
            "codeBg": colors.code_bg.to_hex(),
            "orangeShades": self
                .orange_shades()
                .iter()
                .map(|color| color.to_hex())
                .collect::<Vec<_>>(),
            "orangeInactive": self.orange_inactive().to_hex(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_established_four_accents() {
        let palette = Palette::default();
        assert_eq!(palette.orange.to_hex(), "#fab283");
        assert_eq!(palette.green.to_hex(), "#7fd88f");
        assert_eq!(palette.blue.to_hex(), "#5c9cf5");
        assert_eq!(palette.purple.to_hex(), "#9d7cd8");
    }

    #[test]
    fn short_long_and_uppercase_hex_parse_to_the_same_colour() {
        let long = Rgb::parse("#FAB283").expect("long hex");
        assert_eq!(long, DEFAULT_ORANGE);
        assert_eq!(Rgb::parse("#fab283").expect("long lower"), long);
        assert_eq!(
            Rgb::parse("#fb3").expect("short hex"),
            Rgb::new(0xff, 0xbb, 0x33)
        );
    }

    #[test]
    fn invalid_colours_are_rejected_with_a_useful_message() {
        for text in ["fab283", "#fa", "#gggggg", "#fab28", "#x"] {
            let error = Rgb::parse(text).expect_err(text);
            assert!(error.to_string().contains("invalid colour"), "{error}");
            assert!(error.to_string().contains(text), "{error}");
        }
    }

    #[test]
    fn theme_colours_follow_the_four_bases() {
        let palette = Palette {
            orange: Rgb::new(0xff, 0x88, 0x00),
            green: Rgb::new(0x00, 0xaa, 0x00),
            blue: Rgb::new(0x00, 0x00, 0xaa),
            purple: Rgb::new(0xaa, 0x00, 0xaa),
        };
        let colors = palette.colors();
        assert_eq!(colors.primary, palette.orange);
        assert_eq!(colors.success, palette.green);
        assert_eq!(colors.secondary, palette.blue);
        assert_eq!(colors.accent, palette.purple);
        assert_eq!(colors.warning, palette.orange);
        assert_eq!(colors.error, ERROR_RED, "error stays red");
        // Info is blue-family, not the neutral it used to be wrapped in.
        assert!(colors.info.b > colors.info.r, "{:?}", colors.info);
        assert_ne!(colors.info, colors.secondary, "still distinguishable");
    }

    #[test]
    fn the_spinner_ramp_starts_at_the_configured_orange_and_darkens() {
        let palette = Palette {
            orange: Rgb::new(0xff, 0x88, 0x00),
            ..Palette::default()
        };
        let shades = palette.orange_shades();
        assert_eq!(shades[0], palette.orange);
        assert!(shades[7].r < shades[0].r);
        assert!(palette.orange_inactive().r < shades[7].r);
    }

    #[test]
    fn the_scheme_representation_exposes_bases_and_shades() {
        let value = Palette::default().as_json();
        assert_eq!(value["orange"], "#fab283");
        assert_eq!(value["accent"], "#9d7cd8");
        assert_eq!(value["error"], "#e06c75");
        assert_eq!(value["orangeShades"].as_array().expect("shades").len(), 8);
        assert_eq!(value["orangeShades"][0], "#fab283");
    }
}
