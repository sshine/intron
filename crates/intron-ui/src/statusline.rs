//! Pure statusline text and spacing.
//!
//! The composer's interior line and the row below it are assembled here so the
//! item order, the single-space separator and the spinner reservation can be
//! tested without a terminal. The renderer in `lib.rs` only colours them.
//!
//! Built-in items and plugin items share one [`StatusItem`] model. The built-ins
//! carry a stable id, region, side and order; a plugin overrides a built-in by
//! registering the same id in the same region. An override with empty text
//! hides the item, which is the disable mechanism. The spinner is deliberately
//! not an item: it is a plugin-provided animation pinned to the left edge of
//! the below row.

use intron_core::plugin::SpinnerSpec;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// The one separator between status segments. A single space on each side
/// keeps a dense row readable without looking like a column break.
pub const STATUS_SEPARATOR: &str = " · ";

/// Built-in below-row orders. Plugin items default to an order after these.
pub const PATH_ORDER: i32 = 10;
pub const SESSION_ORDER: i32 = 20;
pub const CONTEXT_ORDER: i32 = 30;
pub const FOLLOW_ORDER: i32 = 40;

/// Built-in composer orders.
pub const AGENT_ORDER: i32 = 10;
pub const ACTIVITY_ORDER: i32 = 20;
pub const MODEL_ORDER: i32 = 30;
pub const PROVIDER_ORDER: i32 = 40;
pub const EFFORT_ORDER: i32 = 50;

/// Which of the two status surfaces an item belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusRegion {
    /// The row below the composer panel, next to the spinner.
    Below,
    /// The agent/activity/model/provider/effort line inside the panel.
    Composer,
}

impl StatusRegion {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "below" => Some(Self::Below),
            "composer" => Some(Self::Composer),
            _ => None,
        }
    }
}

/// Which end of the below row an item sits on. Composer items are ordered
/// text, so a composer item's side is ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusSide {
    Left,
    Right,
}

impl StatusSide {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }
}

/// One addressable status component. `id` is stable across plugin overrides, so
/// registering `path` or `model` replaces the built-in rather than adding a
/// second segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusItem {
    pub id: String,
    pub region: StatusRegion,
    pub side: StatusSide,
    pub order: i32,
    pub text: String,
}

impl StatusItem {
    pub fn new(
        id: impl Into<String>,
        region: StatusRegion,
        side: StatusSide,
        order: i32,
        text: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            region,
            side,
            order,
            text: text.into(),
        }
    }

    fn visible(&self) -> bool {
        !self.text.trim().is_empty()
    }
}

/// The built-in row below the composer. All of these are right-aligned: the
/// spinner is the only thing on the left by default.
pub fn builtin_below_items(
    path: &str,
    session_id: &str,
    context: Option<&str>,
    following: bool,
) -> Vec<StatusItem> {
    vec![
        StatusItem::new(
            "path",
            StatusRegion::Below,
            StatusSide::Right,
            PATH_ORDER,
            path,
        ),
        StatusItem::new(
            "session",
            StatusRegion::Below,
            StatusSide::Right,
            SESSION_ORDER,
            session_id,
        ),
        StatusItem::new(
            "context",
            StatusRegion::Below,
            StatusSide::Right,
            CONTEXT_ORDER,
            context.unwrap_or_default(),
        ),
        StatusItem::new(
            "follow",
            StatusRegion::Below,
            StatusSide::Right,
            FOLLOW_ORDER,
            if following { "" } else { "PgDn to follow" },
        ),
    ]
}

/// The built-in line inside the composer panel.
pub fn builtin_composer_items(
    agent: &str,
    activity: &str,
    model: &str,
    provider: &str,
    effort: Option<&str>,
) -> Vec<StatusItem> {
    vec![
        StatusItem::new(
            "agent",
            StatusRegion::Composer,
            StatusSide::Left,
            AGENT_ORDER,
            agent,
        ),
        StatusItem::new(
            "activity",
            StatusRegion::Composer,
            StatusSide::Left,
            ACTIVITY_ORDER,
            activity,
        ),
        StatusItem::new(
            "model",
            StatusRegion::Composer,
            StatusSide::Left,
            MODEL_ORDER,
            model,
        ),
        StatusItem::new(
            "provider",
            StatusRegion::Composer,
            StatusSide::Left,
            PROVIDER_ORDER,
            provider,
        ),
        StatusItem::new(
            "effort",
            StatusRegion::Composer,
            StatusSide::Left,
            EFFORT_ORDER,
            effort.unwrap_or_default(),
        ),
    ]
}

/// Merge plugin items into the built-ins.
///
/// A plugin item replaces the built-in with the same id and region: its text,
/// side and order all win. An override with empty text therefore hides the
/// built-in. Plugin items with a new id are added and sorted by order; equal
/// orders keep their insertion order, which puts built-ins before plugins.
pub fn merge_status_items(
    builtins: impl IntoIterator<Item = StatusItem>,
    overrides: impl IntoIterator<Item = StatusItem>,
) -> Vec<StatusItem> {
    let mut merged: Vec<StatusItem> = builtins.into_iter().collect();
    for item in overrides {
        match merged
            .iter_mut()
            .find(|existing| existing.id == item.id && existing.region == item.region)
        {
            Some(existing) => *existing = item,
            None => merged.push(item),
        }
    }
    merged.sort_by_key(|item| item.order);
    merged
}

/// The composer line, joined in item order. Empty segments are omitted.
pub fn composer_statusline(items: &[StatusItem]) -> String {
    join_items(
        items
            .iter()
            .filter(|item| item.region == StatusRegion::Composer),
    )
}

/// The composer line fitted to `width` cells.
///
/// A long model label is shortened first so the provider and effort remain
/// readable. When the model is hidden or cannot absorb the overflow, the whole
/// line truncates at its end. The result is a list of items so the renderer can
/// keep per-item colours.
pub fn fit_composer_statusline(items: &[StatusItem], width: usize) -> Vec<StatusItem> {
    let mut visible: Vec<StatusItem> = items
        .iter()
        .filter(|item| item.region == StatusRegion::Composer && item.visible())
        .map(|item| {
            let mut item = item.clone();
            item.text = item.text.trim().to_string();
            item
        })
        .collect();
    let full_width = composer_statusline(&visible).width();
    if full_width <= width {
        return visible;
    }
    let overflow = full_width - width;
    if let Some(model) = visible.iter_mut().find(|item| item.id == "model") {
        let model_width = model.text.width();
        model.text = truncate_display(model.text.trim(), model_width.saturating_sub(overflow));
    }
    let fitted = composer_statusline(&visible);
    if fitted.width() <= width {
        visible.retain(StatusItem::visible);
        return visible;
    }
    let truncated = truncate_display(&fitted, width);
    if truncated.is_empty() {
        Vec::new()
    } else {
        vec![StatusItem::new(
            "",
            StatusRegion::Composer,
            StatusSide::Left,
            0,
            truncated,
        )]
    }
}

/// The two sides of the row below the composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BelowStatus {
    /// Explicitly left-aligned plugin items. Empty by default.
    pub left: String,
    /// The right-aligned items that survived the width budget, leftmost first.
    pub right: Vec<StatusItem>,
}

impl BelowStatus {
    /// The right block's text, including the trailing space that keeps it off
    /// the terminal edge. Tests use this; the renderer builds per-item spans.
    #[cfg(test)]
    fn right_text(&self) -> String {
        right_text(&self.right)
    }
}

/// Lay out the below row in `width` cells after reserving `spinner` cells on
/// the left.
///
/// The right block keeps its rightmost items: context and plugin timers are
/// more valuable than the path, so path drops first and the session next. When
/// a single item alone is too wide it truncates at its end.
pub fn below_status(items: &[StatusItem], width: usize, spinner: usize) -> BelowStatus {
    let available = width.saturating_sub(spinner);
    let right = fit_right_items(items, available);
    let right_width = display_width(&right_text(&right));
    let left_text = join_items(
        items
            .iter()
            .filter(|item| item.region == StatusRegion::Below && item.side == StatusSide::Left),
    );
    let max_left = if right.is_empty() {
        available
    } else {
        available.saturating_sub(right_width.saturating_add(1))
    };
    BelowStatus {
        left: truncate_display(&left_text, max_left),
        right,
    }
}

/// Keep the rightmost below items that fit in `max` cells.
pub fn fit_right_items(items: &[StatusItem], max: usize) -> Vec<StatusItem> {
    let mut visible: Vec<StatusItem> = items
        .iter()
        .filter(|item| item.region == StatusRegion::Below && item.side == StatusSide::Right)
        .filter(|item| item.visible())
        .cloned()
        .collect();
    while !visible.is_empty() {
        if display_width(&right_text(&visible)) <= max {
            return visible;
        }
        if visible.len() == 1 {
            // Leave the trailing space and shorten the last item itself.
            let text = truncate_display(visible[0].text.trim(), max.saturating_sub(1));
            visible[0].text = text;
            if !visible[0].visible() {
                visible.clear();
            }
            return visible;
        }
        visible.remove(0);
    }
    visible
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

/// The starting column of `text_width` cells centred inside `width`.
pub fn centered_x(width: usize, text_width: usize) -> usize {
    width.saturating_sub(text_width) / 2
}

fn right_text(items: &[StatusItem]) -> String {
    let text = join_items(items);
    if text.is_empty() {
        String::new()
    } else {
        format!("{text} ")
    }
}

fn join_items<'a>(items: impl IntoIterator<Item = &'a StatusItem>) -> String {
    items
        .into_iter()
        .filter(|item| item.visible())
        .map(|item| item.text.trim())
        .collect::<Vec<_>>()
        .join(STATUS_SEPARATOR)
}

fn display_width(text: &str) -> usize {
    text.width()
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
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + ch_width + 1 > max {
            break;
        }
        out.push(ch);
        width += ch_width;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn below_defaults() -> Vec<StatusItem> {
        builtin_below_items("~/p", "ses_1", Some("426K (43%)"), true)
    }

    fn composer_defaults() -> Vec<StatusItem> {
        builtin_composer_items(
            "Build",
            "thinking",
            "Claude Haiku 5.5",
            "OpenCode Go",
            Some("high"),
        )
    }

    fn timer(text: &str) -> StatusItem {
        StatusItem::new(
            "turn-timer",
            StatusRegion::Below,
            StatusSide::Right,
            1000,
            text,
        )
    }

    #[test]
    fn the_default_below_row_is_path_session_context_and_plugins_on_the_right() {
        let mut items = below_defaults();
        items.push(timer("⏱ 6m 55s"));
        let items = merge_status_items(items, []);
        for width in [120, 80] {
            let below = below_status(&items, width, 16);
            assert_eq!(below.left, "", "nothing is left-aligned but the spinner");
            assert_eq!(
                below.right_text(),
                "~/p · ses_1 · 426K (43%) · ⏱ 6m 55s ",
                "width {width}"
            );
            assert_eq!(
                below
                    .right
                    .iter()
                    .map(|item| item.id.as_str())
                    .collect::<Vec<_>>(),
                ["path", "session", "context", "turn-timer"]
            );
        }
    }

    #[test]
    fn a_paused_follow_hint_is_a_right_item() {
        let items = builtin_below_items("~/p", "ses_1", None, false);
        let below = below_status(&items, 120, 16);
        assert_eq!(below.right_text(), "~/p · ses_1 · PgDn to follow ");
    }

    #[test]
    fn an_override_changes_text_side_and_order_without_a_second_item() {
        let overrides = [StatusItem::new(
            "path",
            StatusRegion::Below,
            StatusSide::Right,
            5,
            "workspace",
        )];
        let items = merge_status_items(below_defaults(), overrides);
        assert_eq!(
            items.iter().filter(|item| item.id == "path").count(),
            1,
            "an override replaces the built-in"
        );
        let below = below_status(&items, 120, 16);
        assert_eq!(
            below.right_text(),
            "workspace · ses_1 · 426K (43%) ",
            "the override keeps the path on the right"
        );
    }

    #[test]
    fn an_override_can_move_a_built_in_by_changing_its_order() {
        let overrides = [StatusItem::new(
            "path",
            StatusRegion::Below,
            StatusSide::Right,
            35,
            "workspace",
        )];
        let items = merge_status_items(below_defaults(), overrides);
        let below = below_status(&items, 120, 16);
        assert_eq!(below.right_text(), "ses_1 · 426K (43%) · workspace ");
    }

    #[test]
    fn empty_overrides_hide_built_ins_and_removing_them_restores_the_default() {
        let overrides = [
            StatusItem::new(
                "path",
                StatusRegion::Below,
                StatusSide::Right,
                PATH_ORDER,
                "",
            ),
            StatusItem::new(
                "session",
                StatusRegion::Below,
                StatusSide::Right,
                SESSION_ORDER,
                "",
            ),
            StatusItem::new(
                "context",
                StatusRegion::Below,
                StatusSide::Right,
                CONTEXT_ORDER,
                "",
            ),
        ];
        let hidden = merge_status_items(below_defaults(), overrides);
        let below = below_status(&hidden, 120, 16);
        assert_eq!(below.right_text(), "");
        assert_eq!(below.left, "");

        // `unregister-status!` removes the plugin entry, so merging only the
        // built-ins again is the same path as a reload restoring a default.
        let restored = merge_status_items(below_defaults(), []);
        assert_eq!(
            below_status(&restored, 120, 16).right_text(),
            "~/p · ses_1 · 426K (43%) "
        );
    }

    #[test]
    fn custom_items_are_ordered_on_each_side() {
        let overrides = [
            StatusItem::new(
                "left-note",
                StatusRegion::Below,
                StatusSide::Left,
                2,
                "left note",
            ),
            StatusItem::new(
                "early-right",
                StatusRegion::Below,
                StatusSide::Right,
                5,
                "early",
            ),
        ];
        let items = merge_status_items(below_defaults(), overrides);
        let below = below_status(&items, 120, 16);
        assert_eq!(below.left, "left note");
        assert_eq!(below.right_text(), "early · ~/p · ses_1 · 426K (43%) ");
    }

    #[test]
    fn narrow_widths_keep_context_and_plugins_and_drop_the_path_first() {
        let path = "~/Projects/nursery/intron/intron-rs/very/deep/path";
        let mut items = builtin_below_items(path, "ses_1234567890", Some("123.4K (24%)"), true);
        items.push(timer("⏱ 6m 55s"));
        let items = merge_status_items(items, []);
        let below = below_status(&items, 54, 16);
        assert_eq!(below.right_text(), "123.4K (24%) · ⏱ 6m 55s ");
        assert!(
            !below.right.iter().any(|item| item.id == "path"),
            "path is the first item to drop"
        );

        let spinner = 16;
        assert!(
            below.right_text().width() + spinner <= 54,
            "the spinner width is still reserved"
        );
    }

    #[test]
    fn a_single_too_wide_right_item_truncates_at_its_end() {
        let items = [StatusItem::new(
            "context",
            StatusRegion::Below,
            StatusSide::Right,
            CONTEXT_ORDER,
            "a very long context label",
        )];
        let below = below_status(&items, 20, 16);
        assert_eq!(below.right_text(), "a … ");
    }

    #[test]
    fn the_default_composer_line_is_unchanged() {
        let items = composer_defaults();
        assert_eq!(
            composer_statusline(&items),
            "Build · thinking · Claude Haiku 5.5 · OpenCode Go · high"
        );
        assert_eq!(
            fit_composer_statusline(&items, 80),
            items,
            "a line that fits is returned unchanged"
        );
    }

    #[test]
    fn empty_composer_segments_leave_no_separator_behind() {
        let items = builtin_composer_items("Build", "", "GLM 5.3", "OpenCode Go", None);
        assert_eq!(composer_statusline(&items), "Build · GLM 5.3 · OpenCode Go");
        let items = builtin_composer_items("", "", "Scripted", "Mock", Some(""));
        assert_eq!(composer_statusline(&items), "Scripted · Mock");
    }

    #[test]
    fn a_long_model_label_truncates_before_the_provider_and_effort() {
        let items = builtin_composer_items(
            "Build",
            "",
            "This Is An Extremely Long Model Name With Many Words 5.5",
            "Mock",
            Some("high"),
        );
        let fitted = fit_composer_statusline(&items, 40);
        let line = composer_statusline(&fitted);
        assert!(line.contains('…'), "{line}");
        assert!(line.contains("Mock"), "{line}");
        assert!(line.ends_with("high"), "{line}");
        assert!(line.width() <= 40, "{line:?} is too wide");
    }

    #[test]
    fn a_hidden_model_truncates_the_end_of_the_composer_line() {
        let items = builtin_composer_items("Build", "thinking", "", "OpenCode Go", Some("high"));
        let fitted = fit_composer_statusline(&items, 24);
        let line = composer_statusline(&fitted);
        assert!(!line.contains("OpenCode Go"), "{line}");
        assert!(line.ends_with('…'), "{line}");
        assert!(line.width() <= 24, "{line:?} is too wide");
    }

    #[test]
    fn composer_overrides_and_custom_items_follow_order() {
        let overrides = [
            StatusItem::new(
                "model",
                StatusRegion::Composer,
                StatusSide::Left,
                MODEL_ORDER,
                "Tiny Model",
            ),
            StatusItem::new(
                "clock",
                StatusRegion::Composer,
                StatusSide::Left,
                35,
                "12:00",
            ),
            StatusItem::new(
                "effort",
                StatusRegion::Composer,
                StatusSide::Left,
                EFFORT_ORDER,
                "",
            ),
        ];
        let items = merge_status_items(composer_defaults(), overrides);
        assert_eq!(
            composer_statusline(&items),
            "Build · thinking · Tiny Model · 12:00 · OpenCode Go"
        );
    }

    #[test]
    fn the_flash_toast_is_centred() {
        assert_eq!(centered_x(80, 16), 32);
        assert_eq!(centered_x(10, 16), 0);
        assert_eq!(centered_x(81, 16), 32);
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
