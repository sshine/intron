//! Pure statusline text and spacing.
//!
//! The composer's interior line and the row below it are assembled here so the
//! segment order, the single-space separator and the spinner reservation can be
//! tested without a terminal. The renderer in `lib.rs` only colours them.

use intron_core::plugin::SpinnerSpec;
use unicode_width::UnicodeWidthStr;

/// The one separator between status segments. A single space on each side
/// keeps a dense row readable without looking like a column break.
pub const STATUS_SEPARATOR: &str = " · ";

/// The agent/activity/model/provider/effort line inside the composer panel.
///
/// Empty segments are omitted entirely, including a model with no advertised
/// effort and a plugin that has nothing to say. The caller truncates the text
/// to the composer width.
pub fn composer_statusline(
    agent: &str,
    activity: &str,
    model: &str,
    provider: &str,
    effort: Option<&str>,
) -> String {
    let effort = effort.filter(|effort| !effort.trim().is_empty());
    join_nonempty([
        Some(agent),
        Some(activity),
        Some(model),
        Some(provider),
        effort,
    ])
}

/// The composer line fitted to `width` cells.
///
/// A long model label is shortened first so the provider and effort remain
/// readable; only when the model alone cannot absorb the overflow does the
/// whole line truncate at its end.
pub fn fit_composer_statusline(
    agent: &str,
    activity: &str,
    model: &str,
    provider: &str,
    effort: Option<&str>,
    width: usize,
) -> String {
    let full = composer_statusline(agent, activity, model, provider, effort);
    let full_width = full.width();
    if full_width <= width {
        return full;
    }
    let overflow = full_width - width;
    let model_width = model.width();
    let model = truncate_display(model, model_width.saturating_sub(overflow));
    composer_statusline(agent, activity, &model, provider, effort)
}

fn truncate_display(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut width = 0;
    for ch in text.chars() {
        let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + ch_width + 1 > max {
            break;
        }
        out.push(ch);
        width += ch_width;
    }
    out.push('…');
    out
}

/// The left side of the row below the composer: path, session id and the two
/// plugin slots that used to sit on the left of the old status rows.
pub fn below_left(path: &str, session_id: &str, scheme_left1: &str, scheme_left2: &str) -> String {
    let mut text = format!(" {path}{STATUS_SEPARATOR}{session_id}");
    if !scheme_left1.is_empty() {
        text.push_str(STATUS_SEPARATOR);
        text.push_str(scheme_left1);
    }
    if !scheme_left2.is_empty() {
        text.push_str(STATUS_SEPARATOR);
        text.push_str(scheme_left2);
    }
    text
}

/// The right side of the row below the composer: plugin segments (branch
/// information, the turn timer) around the context total.
pub fn below_right(scheme_right1: &str, context: Option<&str>, scheme_right2: &str) -> String {
    let text = join_nonempty([
        (!scheme_right1.is_empty()).then_some(scheme_right1),
        context.filter(|context| !context.is_empty()),
        (!scheme_right2.is_empty()).then_some(scheme_right2),
    ]);
    if text.is_empty() {
        String::new()
    } else {
        format!("{text} ")
    }
}

/// Reserve the spinner's widest frame even while it is idle, so the text next
/// to it never shifts as the animation advances.
pub fn spinner_width(spec: &SpinnerSpec) -> u16 {
    spec.frames
        .iter()
        .map(|frame| frame.width())
        .max()
        .unwrap_or(1)
        .max(1)
        .min(u16::MAX as usize) as u16
}

fn join_nonempty<'a>(parts: impl IntoIterator<Item = Option<&'a str>>) -> String {
    parts
        .into_iter()
        .flatten()
        .filter_map(|part| {
            let part = part.trim();
            (!part.is_empty()).then_some(part)
        })
        .collect::<Vec<_>>()
        .join(STATUS_SEPARATOR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_composer_line_has_agent_activity_model_provider_effort() {
        assert_eq!(
            composer_statusline(
                "Build",
                "thinking",
                "Claude Haiku 5.5",
                "OpenCode Go",
                Some("high")
            ),
            "Build · thinking · Claude Haiku 5.5 · OpenCode Go · high"
        );
    }

    #[test]
    fn empty_segments_leave_no_separator_behind() {
        assert_eq!(
            composer_statusline("Build", "", "GLM 5.3", "OpenCode Go", None),
            "Build · GLM 5.3 · OpenCode Go"
        );
        assert_eq!(
            composer_statusline("", "", "Scripted", "Mock", Some("")),
            "Scripted · Mock"
        );
    }

    #[test]
    fn the_below_row_keeps_path_session_context_and_plugin_segments() {
        assert_eq!(
            below_left("~/p", "ses_1", "branch main", ""),
            " ~/p · ses_1 · branch main"
        );
        assert_eq!(
            below_left("~/p", "ses_1", "", "turn 3"),
            " ~/p · ses_1 · turn 3"
        );
        assert_eq!(
            below_right("branch main", Some("426K (43%)"), "3m 35s"),
            "branch main · 426K (43%) · 3m 35s "
        );
        assert_eq!(below_right("", Some("950"), ""), "950 ");
        assert_eq!(below_right("", None, ""), "");
    }

    #[test]
    fn a_long_model_label_truncates_before_the_provider_and_effort() {
        let line = fit_composer_statusline(
            "Build",
            "",
            "This Is An Extremely Long Model Name With Many Words 5.5",
            "Mock",
            Some("high"),
            40,
        );
        assert!(line.contains('…'), "{line}");
        assert!(line.contains("Mock"), "{line}");
        assert!(line.ends_with("high"), "{line}");
        assert!(line.width() <= 40, "{line:?} is too wide");
    }

    #[test]
    fn the_spinner_reserves_its_widest_frame_even_when_idle() {
        let spec = SpinnerSpec::default();
        assert_eq!(spinner_width(&spec), 16);
        assert_eq!(
            spinner_width(&SpinnerSpec {
                frames: vec![],
                ..spec
            }),
            1
        );
    }
}
