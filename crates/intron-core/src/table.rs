//! Table border styles shared by settings, the Scheme host and the TUI.
//!
//! The spellings are stable lowercase keywords: they are the strings stored in
//! `settings.json`, the values accepted by `,set tableStyle`, and the Scheme
//! symbols a plugin can pass to `host/set-setting!`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// How assistant-prose tables draw their borders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TableBorderStyle {
    /// Light box drawing: `┌ ┬ ┐` and friends.
    Light,
    /// Light box drawing with rounded outer corners. The default.
    #[default]
    Rounded,
    /// Heavy box drawing.
    Heavy,
    /// Double box drawing.
    Double,
    /// A heavy header over a light body.
    Mixed,
    /// No outer frame: a header rule and two-space column gaps.
    Minimal,
    /// Plain ASCII for terminals without box drawing.
    Ascii,
}

impl TableBorderStyle {
    /// Every style, in the order the help text lists them.
    pub const ALL: [Self; 7] = [
        Self::Light,
        Self::Rounded,
        Self::Heavy,
        Self::Double,
        Self::Mixed,
        Self::Minimal,
        Self::Ascii,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Rounded => "rounded",
            Self::Heavy => "heavy",
            Self::Double => "double",
            Self::Mixed => "mixed",
            Self::Minimal => "minimal",
            Self::Ascii => "ascii",
        }
    }

    /// The comma-separated keyword list used in errors and settings help.
    pub const fn keywords() -> &'static str {
        "light, rounded, heavy, double, mixed, minimal, ascii"
    }
}

impl FromStr for TableBorderStyle {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "light" => Ok(Self::Light),
            "rounded" => Ok(Self::Rounded),
            "heavy" => Ok(Self::Heavy),
            "double" => Ok(Self::Double),
            "mixed" => Ok(Self::Mixed),
            "minimal" => Ok(Self::Minimal),
            "ascii" => Ok(Self::Ascii),
            _ => Err(Error::message(format!(
                "unknown table style: {value}; expected one of: {}",
                Self::keywords()
            ))),
        }
    }
}

impl fmt::Display for TableBorderStyle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_rounded() {
        assert_eq!(TableBorderStyle::default(), TableBorderStyle::Rounded);
    }

    #[test]
    fn keywords_parse_and_render_symmetrically() {
        for style in TableBorderStyle::ALL {
            assert_eq!(style.as_str().parse::<TableBorderStyle>().ok(), Some(style));
            assert_eq!(style.to_string(), style.as_str());
        }
    }

    #[test]
    fn parsing_an_unknown_keyword_names_the_valid_ones() {
        let error = "sparkles"
            .parse::<TableBorderStyle>()
            .expect_err("unknown style");
        let message = error.to_string();
        for keyword in [
            "light", "rounded", "heavy", "double", "mixed", "minimal", "ascii",
        ] {
            assert!(message.contains(keyword), "{message}");
        }
    }

    #[test]
    fn serde_uses_the_lowercase_keywords() {
        let json = serde_json::to_value(TableBorderStyle::Rounded).expect("serialize");
        assert_eq!(json, serde_json::json!("rounded"));
        let parsed: TableBorderStyle = serde_json::from_value(json).expect("deserialize");
        assert_eq!(parsed, TableBorderStyle::Rounded);
    }
}
