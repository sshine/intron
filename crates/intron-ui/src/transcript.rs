//! A transcript renderer with the OpenCode look: transparent background,
//! generous outer margins, prose with no per-message rail, and a panel only
//! where a surface is useful (the user's message and the composer).
//!
//! `MessageList` remains the block store and the mutation surface; this module
//! owns only how those blocks are measured and painted. Keeping it here means a
//! promptui update cannot silently reintroduce a full-window background.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use intron_core::session::History;
use promptui_core::widgets::message_list::{ContentBlock, MessageList, Role};
use promptui_core::widgets::scroll_box::Scrollable;
use promptui_core::widgets::turn_activity::TurnActivity;
use promptui_core::widgets::word_wrap::count_wrapped_lines;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Widget, Wrap};
use unicode_width::UnicodeWidthStr;

use promptui_core::theme::Theme;

use crate::code_panel::{self, TEXT_INSET};
use crate::markdown::MarkdownImagePlacement;

/// One blank row between blocks, matching the airy OpenCode transcript.
const BLOCK_GAP: u16 = 1;
/// Horizontal inset of the text inside a user panel.
const PANEL_INSET: u16 = 2;
/// Vertical padding above and below the text inside a user panel.
const PANEL_PAD_Y: u16 = 1;

/// A cell in the transcript viewport, in absolute screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CellPos {
    pub row: u16,
    pub col: u16,
}

impl CellPos {
    pub fn new(row: u16, col: u16) -> Self {
        Self { row, col }
    }
}

/// An inclusive selection between two transcript cells. `anchor` is where the
/// drag began and `cursor` is where it ended, in either order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: CellPos,
    pub cursor: CellPos,
}

impl Selection {
    pub fn new(anchor: CellPos, cursor: CellPos) -> Self {
        Self { anchor, cursor }
    }

    /// The selection in reading order, so a drag upwards copies the same text
    /// as the equivalent drag downwards.
    fn normalized(self) -> (CellPos, CellPos) {
        if self.anchor <= self.cursor {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        }
    }
}

/// Which cells of a captured frame are selectable.
///
/// Rows and columns are relative to the owner: a snapshot's viewport for
/// [`TranscriptSnapshot`], or the rendered line numbers for a Markdown block.
/// A row with no recorded range is fully selectable; renderers add explicit
/// exclusions for chrome (rails, box borders, table rules and separators).
/// Ranges keep the mask compact: only chrome is stored, never one bool per
/// display cell, so a long assistant reply does not allocate a grid.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SelectionMask {
    excluded: Vec<Vec<std::ops::Range<u16>>>,
}

impl SelectionMask {
    /// Append a selectable row and return its index. Markdown uses this while
    /// building its output so line numbers and mask rows stay aligned.
    pub fn push_row(&mut self) -> usize {
        self.excluded.push(Vec::new());
        self.excluded.len() - 1
    }

    /// Append another mask's rows at the end of this one.
    pub fn append(&mut self, other: &Self) {
        self.excluded.extend(other.excluded.iter().cloned());
    }

    /// Exclude a whole row, including every column a subsequent frame might
    /// paint. Used for table rules, shell rules and activity box borders.
    pub fn exclude_row(&mut self, row: usize) {
        self.exclude_range(row, 0, u16::MAX);
    }

    /// Exclude `from..to` (display columns, `to` exclusive) on one row.
    pub fn exclude_range(&mut self, row: usize, from: u16, to: u16) {
        if from >= to {
            return;
        }
        if self.excluded.len() <= row {
            self.excluded.resize(row + 1, Vec::new());
        }
        let ranges = &mut self.excluded[row];
        ranges.push(from..to);
        ranges.sort_by_key(|range| range.start);
        let mut merged: Vec<std::ops::Range<u16>> = Vec::with_capacity(ranges.len());
        for range in ranges.drain(..) {
            if let Some(last) = merged.last_mut()
                && range.start <= last.end
            {
                last.end = last.end.max(range.end);
            } else {
                merged.push(range);
            }
        }
        *ranges = merged;
    }

    /// Whether a display cell may take part in a selection.
    pub fn is_selectable(&self, row: usize, col: u16) -> bool {
        !self
            .excluded
            .get(row)
            .is_some_and(|ranges| ranges.iter().any(|range| range.contains(&col)))
    }

    /// The excluded ranges on a row, for tests and for translating a Markdown
    /// block into the transcript viewport.
    pub fn exclusions(&self, row: usize) -> &[std::ops::Range<u16>] {
        self.excluded.get(row).map(Vec::as_slice).unwrap_or(&[])
    }

    /// A row that is entirely chrome. Selection skips it when looking for the
    /// first and last real line of a block.
    fn row_is_excluded(&self, row: usize) -> bool {
        self.excluded.get(row).is_some_and(|ranges| {
            ranges
                .iter()
                .any(|range| range.start == 0 && range.end == u16::MAX)
        })
    }
}

/// The visible transcript, captured from the frame buffer during draw.
///
/// A row is one entry per display cell. [`CellText::Continuation`] marks the
/// second (or later) column of a wide glyph, so a column in the middle of `中`
/// still maps back to the whole glyph. Copying therefore returns exactly what
/// was painted: soft wraps, panel padding and all, with Markdown never
/// reconstructed.
#[derive(Debug, Default, Clone)]
pub struct TranscriptSnapshot {
    area: Rect,
    rows: Vec<Vec<CellText>>,
    /// Which cells are content and which are chrome. Rows default to fully
    /// selectable; renderers exclude rails, borders, table rules, separators
    /// and padding where they know the geometry.
    mask: SelectionMask,
    /// Visible row ranges (relative, inclusive) of the blocks drawn last. A
    /// triple click uses this to select a whole wrapped message or activity.
    blocks: Vec<(usize, usize)>,
    /// Rows that belong to a fenced-code panel. Selection uses this to skip the
    /// rail, the language label and the panel padding, which are chrome.
    code_rows: HashMap<usize, CodeRow>,
    /// Visible preview boxes, in screen cells. A click opens the enlarged
    /// viewer for the local image underneath.
    images: Vec<ImageArea>,
}

/// A clickable inline image preview currently on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageArea {
    pub rect: Rect,
    pub path: PathBuf,
    pub alt: String,
}

/// A row inside a fenced-code panel. `panel` groups the label row with the code
/// rows that follow it; `label` marks the language header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CodeRow {
    panel: usize,
    label: bool,
}

/// One captured display cell. Spaces are a separate variant so sampling a
/// full transcript frame does not allocate a `String` for every blank cell.
#[derive(Debug, Clone)]
enum CellText {
    Glyph(String),
    Space,
    Continuation,
}

impl CellText {
    fn symbol(&self) -> Option<&str> {
        match self {
            Self::Glyph(symbol) => Some(symbol),
            Self::Space => Some(" "),
            Self::Continuation => None,
        }
    }
}

impl TranscriptSnapshot {
    /// Sample the cells of `area` after the transcript has been rendered.
    pub fn capture(area: Rect, buf: &Buffer) -> Self {
        let mut rows = Vec::with_capacity(usize::from(area.height));
        for y in area.y..area.bottom() {
            let mut row = Vec::with_capacity(usize::from(area.width));
            let mut x = area.x;
            while x < area.right() {
                let symbol = buf.cell((x, y)).map_or(" ", |cell| cell.symbol());
                let width = UnicodeWidthStr::width(symbol).max(1);
                row.push(if symbol == " " {
                    CellText::Space
                } else {
                    CellText::Glyph(symbol.to_string())
                });
                for _ in 1..width {
                    if x + 1 >= area.right() {
                        break;
                    }
                    row.push(CellText::Continuation);
                    x += 1;
                }
                x += 1;
            }
            rows.push(row);
        }
        Self {
            area,
            rows,
            mask: SelectionMask::default(),
            blocks: Vec::new(),
            code_rows: HashMap::new(),
            images: Vec::new(),
        }
    }

    /// The image preview under a screen cell, if any.
    pub fn image_at(&self, column: u16, row: u16) -> Option<&ImageArea> {
        self.images.iter().find(|image| {
            column >= image.rect.x
                && column < image.rect.right()
                && row >= image.rect.y
                && row < image.rect.bottom()
        })
    }

    pub fn is_empty(&self) -> bool {
        self.area.is_empty() || self.rows.is_empty()
    }

    /// A cell only if the mouse is inside the rendered transcript. The
    /// scrollbar is outside `area` because `ScrollBox` reserves it first.
    pub fn position(&self, column: u16, row: u16) -> Option<CellPos> {
        if column < self.area.x
            || column >= self.area.right()
            || row < self.area.y
            || row >= self.area.bottom()
        {
            return None;
        }
        Some(CellPos::new(row, column))
    }

    /// A cell clamped to the transcript, so a drag beyond an edge keeps
    /// extending along that edge instead of stopping at the last event inside.
    pub fn clamp(&self, column: u16, row: u16) -> Option<CellPos> {
        if self.is_empty() {
            return None;
        }
        Some(CellPos::new(
            row.clamp(self.area.y, self.area.bottom() - 1),
            column.clamp(self.area.x, self.area.right() - 1),
        ))
    }

    /// The plain text under a selection: partial first and last lines, full
    /// lines in between, joined with `\n`. Trailing spaces are dropped and the
    /// leading indentation is kept. Excluded chrome is skipped without
    /// fragmenting the words around it: an excluded run inside a line becomes
    /// one space, and a border-only line becomes an empty line.
    pub fn selection_text(&self, selection: Selection) -> String {
        let (start, end) = selection.normalized();
        let (Some(first), Some(last)) = (self.row_index(start.row), self.row_index(end.row)) else {
            return String::new();
        };
        let mut lines = Vec::with_capacity(last - first + 1);
        for index in first..=last {
            let row = &self.rows[index];
            let Some((from, to)) = self.columns(row, index, first, last, start, end) else {
                continue;
            };
            let mut text = String::new();
            let mut gap = false;
            for (col, width, symbol) in char_spans(row) {
                if col >= to || col.saturating_add(width) <= from {
                    continue;
                }
                if !self.mask.is_selectable(index, col as u16) {
                    if !text.is_empty() {
                        gap = true;
                    }
                    continue;
                }
                if gap {
                    if !text.ends_with(char::is_whitespace) {
                        text.push(' ');
                    }
                    gap = false;
                }
                text.push_str(symbol);
            }
            lines.push(text.trim_end().to_string());
        }
        lines.join("\n")
    }

    /// The word under a double click. Runs of letters and digits (including
    /// `_`) are one word; whitespace and punctuation form their own runs. A
    /// click on chrome selects nothing because chrome is not selectable.
    pub fn word_selection(&self, pos: CellPos) -> Option<Selection> {
        let index = self.row_index(pos.row)?;
        let row = self.rows.get(index)?;
        let col = self.column_offset(pos.col);
        if !self.mask.is_selectable(index, col as u16) {
            return None;
        }
        let spans = char_spans(row);
        let position = spans.iter().position(|(start, width, _)| {
            *start <= col && col < start + width && self.mask.is_selectable(index, *start as u16)
        })?;
        let class = classify(spans[position].2);
        let mut first = position;
        while first > 0
            && self.mask.is_selectable(index, spans[first - 1].0 as u16)
            && classify(spans[first - 1].2) == class
        {
            first -= 1;
        }
        let mut last = position;
        while last + 1 < spans.len()
            && self.mask.is_selectable(index, spans[last + 1].0 as u16)
            && classify(spans[last + 1].2) == class
        {
            last += 1;
        }
        let start = spans[first].0;
        let end = spans[last].0 + spans[last].1 - 1;
        Some(Selection::new(
            CellPos::new(pos.row, self.area.x + start as u16),
            CellPos::new(pos.row, self.area.x + end as u16),
        ))
    }

    /// The whole rendered block (a wrapped message or activity) under a triple
    /// click, or the visible line when the block range is unknown. The first
    /// and last rows with selectable content bound the selection; excluded
    /// padding and borders never become the anchor or cursor.
    pub fn block_selection(&self, pos: CellPos) -> Option<Selection> {
        let index = self.row_index(pos.row)?;
        if let Some(code) = self.code_rows.get(&index).copied()
            && let Some(selection) = self.code_block_selection(code.panel)
        {
            return Some(selection);
        }
        let Some((first, last)) = self
            .blocks
            .iter()
            .find(|(first, last)| index >= *first && index <= *last)
            .copied()
        else {
            return self.line_selection(pos);
        };
        let Some(first) = (first..=last).find(|row| !self.row_is_blank(*row)) else {
            return self.line_selection(pos);
        };
        let Some(last) = (first..=last).rev().find(|row| !self.row_is_blank(*row)) else {
            return self.line_selection(pos);
        };
        let start = self.first_selectable_col(first)?;
        let end = self.last_selectable_col(last)?;
        Some(Selection::new(
            CellPos::new(self.area.y + first as u16, self.area.x + start as u16),
            CellPos::new(self.area.y + last as u16, self.area.x + end as u16),
        ))
    }

    /// A triple click inside a code panel selects all visible code lines of that
    /// panel. The language label, the rail and the right padding are omitted.
    fn code_block_selection(&self, panel: usize) -> Option<Selection> {
        let code_rows: Vec<usize> = self
            .code_rows
            .iter()
            .filter(|(_, row)| row.panel == panel && !row.label)
            .map(|(index, _)| *index)
            .collect();
        let first = code_rows.iter().copied().min()?;
        // End on the last row that actually paints a code character, so a
        // trailing empty code line does not add blank lines to the copy.
        let last = code_rows
            .iter()
            .copied()
            .filter(|index| self.row_code_end(*index).is_some())
            .max()?;
        let start = self.first_selectable_col(first)?;
        let end = self.last_selectable_col(last)?;
        Some(Selection::new(
            CellPos::new(self.area.y + first as u16, self.area.x + start as u16),
            CellPos::new(self.area.y + last as u16, self.area.x + end as u16),
        ))
    }

    /// The last code-text column on a row, ignoring the rail, the padding and
    /// the panel fill. `None` means the row has no code text at all.
    fn row_code_end(&self, index: usize) -> Option<usize> {
        let row = self.rows.get(index)?;
        char_spans(row)
            .into_iter()
            .filter(|(col, _, symbol)| {
                self.mask.is_selectable(index, *col as u16)
                    && symbol.chars().any(|ch| !ch.is_whitespace())
            })
            .map(|(col, width, _)| col + width - 1)
            .max()
    }

    /// The whole visible line under a triple click, ignoring block ranges.
    pub fn line_selection(&self, pos: CellPos) -> Option<Selection> {
        let index = self.row_index(pos.row)?;
        let start = self.first_selectable_col(index)?;
        let end = self.last_selectable_col(index)?;
        Some(Selection::new(
            CellPos::new(pos.row, self.area.x + start as u16),
            CellPos::new(pos.row, self.area.x + end as u16),
        ))
    }

    /// The leftmost display column with a selectable cell, including a space
    /// that is real content such as indentation.
    fn first_selectable_col(&self, index: usize) -> Option<usize> {
        let row = self.rows.get(index)?;
        char_spans(row).into_iter().find_map(|(col, width, _)| {
            (0..width)
                .any(|offset| self.mask.is_selectable(index, (col + offset) as u16))
                .then_some(col)
        })
    }

    /// The rightmost display column with a selectable cell.
    fn last_selectable_col(&self, index: usize) -> Option<usize> {
        let row = self.rows.get(index)?;
        char_spans(row)
            .into_iter()
            .rev()
            .find_map(|(col, width, _)| {
                (0..width)
                    .any(|offset| self.mask.is_selectable(index, (col + offset) as u16))
                    .then_some(col + width - 1)
            })
    }

    fn row_is_blank(&self, index: usize) -> bool {
        let Some(row) = self.rows.get(index) else {
            return true;
        };
        if self.mask.row_is_excluded(index) {
            return true;
        }
        char_spans(row).iter().all(|(col, _, symbol)| {
            !self.mask.is_selectable(index, *col as u16) || symbol.chars().all(char::is_whitespace)
        })
    }

    /// Paint the selection background over the selectable cells under
    /// `selection`. A wide glyph is painted by its span, so both of its columns
    /// are highlighted, but chrome never receives the highlight.
    pub fn paint_selection(&self, selection: Selection, buf: &mut Buffer, style: Style) {
        let (start, end) = selection.normalized();
        let (Some(first), Some(last)) = (self.row_index(start.row), self.row_index(end.row)) else {
            return;
        };
        for index in first..=last {
            let row = &self.rows[index];
            let Some((from, to)) = self.columns(row, index, first, last, start, end) else {
                continue;
            };
            let y = self.area.y + index as u16;
            for (col, width, _) in char_spans(row) {
                if col < to && col.saturating_add(width) > from {
                    for offset in 0..width {
                        if !self.mask.is_selectable(index, (col + offset) as u16) {
                            continue;
                        }
                        let x = self.area.x + (col + offset) as u16;
                        if x >= self.area.right() {
                            break;
                        }
                        if let Some(cell) = buf.cell_mut((x, y)) {
                            cell.set_style(style);
                        }
                    }
                }
            }
        }
    }

    fn row_index(&self, row: u16) -> Option<usize> {
        let index = usize::from(row.checked_sub(self.area.y)?);
        (index < self.rows.len()).then_some(index)
    }

    fn column_offset(&self, col: u16) -> usize {
        usize::from(col.saturating_sub(self.area.x))
    }

    fn columns(
        &self,
        row: &[CellText],
        index: usize,
        first: usize,
        last: usize,
        start: CellPos,
        end: CellPos,
    ) -> Option<(usize, usize)> {
        let from = if index == first {
            self.column_offset(start.col)
        } else {
            0
        };
        let to = if index == last {
            self.column_offset(end.col).saturating_add(1)
        } else {
            row.len()
        };
        Some((from, to.min(row.len())))
    }
}

/// One visible glyph and its display columns in a captured row.
fn char_spans(row: &[CellText]) -> Vec<(usize, usize, &str)> {
    let mut spans = Vec::new();
    let mut x = 0;
    while x < row.len() {
        if let Some(symbol) = row[x].symbol() {
            let width = UnicodeWidthStr::width(symbol).max(1);
            spans.push((x, width, symbol));
            x += width;
        } else {
            x += 1;
        }
    }
    spans
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Word,
    Space,
    Other,
}

fn classify(symbol: &str) -> CharClass {
    let Some(ch) = symbol.chars().next() else {
        return CharClass::Other;
    };
    if ch.is_alphanumeric() || ch == '_' {
        CharClass::Word
    } else if ch.is_whitespace() {
        CharClass::Space
    } else {
        CharClass::Other
    }
}

/// A drag from press to release. A press alone is still a click: the activity
/// toggle is only ruled out once the mouse has moved to another cell.
#[derive(Debug, Default)]
pub struct SelectionState {
    origin: Option<CellPos>,
    selection: Option<Selection>,
}

impl SelectionState {
    /// Begin a plain click. Any previous highlight is cleared; whether this
    /// becomes a selection is decided on the first drag event.
    pub fn press(&mut self, pos: CellPos) {
        self.origin = Some(pos);
        self.selection = None;
    }

    /// Begin a press that already has a selection, such as a double click on a
    /// word or a Shift+click extension.
    pub fn press_selected(&mut self, selection: Selection) {
        self.origin = Some(selection.anchor);
        self.selection = Some(selection);
    }

    /// Extend the press into a selection. Returns whether a selection now
    /// exists.
    pub fn drag(&mut self, pos: CellPos) -> bool {
        let Some(origin) = self.origin else {
            return false;
        };
        if pos != origin || self.selection.is_some() {
            self.selection = Some(Selection::new(origin, pos));
        }
        self.selection.is_some()
    }

    /// End the press. A real drag returns its selection exactly once for the
    /// caller to copy; a click returns `None` so the activity toggle can run.
    /// The selection itself is kept so the highlight remains after the copy.
    pub fn release(&mut self) -> Option<Selection> {
        self.origin.take()?;
        self.selection
    }

    pub fn cancel(&mut self) {
        self.origin = None;
        self.selection = None;
    }

    pub fn selection(&self) -> Option<Selection> {
        self.selection
    }
}

/// A scrollable view over [`MessageList`].
pub struct Transcript<'a> {
    messages: &'a MessageList,
    activities: &'a RefCell<HashMap<usize, TurnActivity>>,
    /// Compact `!` output panels, keyed by their placeholder block.
    shell_blocks: &'a RefCell<HashMap<usize, crate::shell_block::ShellBlock>>,
    /// Persisted plugin notes, keyed by their placeholder block.
    history_blocks: &'a RefCell<HashMap<usize, History>>,
    /// Markdown chrome (table rules/separators, code rails and labels), keyed
    /// by the assistant block it was laid out for.
    markdown_masks: &'a RefCell<HashMap<usize, SelectionMask>>,
    /// Inline image preview positions within each Markdown block, keyed by the
    /// assistant block. Used to map clicks to the local file.
    markdown_images: &'a RefCell<HashMap<usize, Vec<MarkdownImagePlacement>>>,
    /// Where each activity block was drawn last; the app uses it for clicks.
    activity_areas: &'a RefCell<HashMap<usize, crate::activity::ActivityArea>>,
    /// The frame buffer is sampled here after painting, for mouse selection.
    snapshot: &'a RefCell<TranscriptSnapshot>,
    theme: Theme,
    /// The accent rail on a user message. Kept separate from `theme.secondary`
    /// so tool borders can be muted without dulling the user panel.
    user_rail: ratatui::style::Color,
    /// Wrapped heights computed during the most recent `content_height` call.
    /// `render_scrolled` runs immediately afterwards and would otherwise do the
    /// same wrapping a second time.
    cache: std::cell::RefCell<HashMap<(usize, u16), u16>>,
}

impl<'a> Transcript<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        messages: &'a MessageList,
        activities: &'a RefCell<HashMap<usize, TurnActivity>>,
        shell_blocks: &'a RefCell<HashMap<usize, crate::shell_block::ShellBlock>>,
        history_blocks: &'a RefCell<HashMap<usize, History>>,
        markdown_masks: &'a RefCell<HashMap<usize, SelectionMask>>,
        markdown_images: &'a RefCell<HashMap<usize, Vec<MarkdownImagePlacement>>>,
        activity_areas: &'a RefCell<HashMap<usize, crate::activity::ActivityArea>>,
        snapshot: &'a RefCell<TranscriptSnapshot>,
        theme: Theme,
        user_rail: ratatui::style::Color,
    ) -> Self {
        Self {
            messages,
            activities,
            shell_blocks,
            history_blocks,
            markdown_masks,
            markdown_images,
            activity_areas,
            snapshot,
            theme,
            user_rail,
            cache: std::cell::RefCell::new(HashMap::new()),
        }
    }

    fn block_height(&self, index: usize, block: &ContentBlock, width: u16) -> u16 {
        if let Some(history) = self.history_blocks.borrow().get(&index) {
            return crate::history_block::height(history, width);
        }
        if let Some(shell) = self.shell_blocks.borrow().get(&index) {
            return crate::shell_block::height(shell, width);
        }
        if let Some(activity) = self.activities.borrow().get(&index) {
            return crate::activity::height(activity, width);
        }
        let text_width = width.max(1);
        match block {
            ContentBlock::Message { role, content } => {
                if *role != Role::User && text_is_empty(content) {
                    return 0;
                }
                let width = if *role == Role::User {
                    width.saturating_sub(PANEL_INSET)
                } else {
                    width
                };
                let lines = text_height(content, width);
                if *role == Role::User {
                    lines.saturating_add(2 * PANEL_PAD_Y)
                } else {
                    lines
                }
            }
            ContentBlock::ToolCall { content, .. } => {
                1u16.saturating_add(content.required_height(text_width))
            }
            ContentBlock::QuestionnaireSummary { .. } | ContentBlock::TodoList { .. } => 1,
        }
    }

    fn total_height(&self, width: u16) -> u16 {
        let mut total = 0u16;
        let mut cache = self.cache.borrow_mut();
        cache.clear();
        for (index, block) in self.messages.blocks().iter().enumerate() {
            let height = self.block_height(index, block, width);
            cache.insert((index, width), height);
            if height == 0 {
                continue;
            }
            total = total.saturating_add(height);
            total = total.saturating_add(BLOCK_GAP);
        }
        total
    }

    fn cached_height(&self, index: usize, block: &ContentBlock, width: u16) -> u16 {
        if let Some(height) = self.cache.borrow().get(&(index, width)) {
            return *height;
        }
        let height = self.block_height(index, block, width);
        self.cache.borrow_mut().insert((index, width), height);
        height
    }
}

fn text_is_empty(content: &Text) -> bool {
    content
        .lines
        .iter()
        .all(|line| line.spans.iter().all(|span| span.content.is_empty()))
}

fn text_height(content: &Text, width: u16) -> u16 {
    let width = width.max(1);
    let mut total = 0u16;
    for line in content.lines.iter() {
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        total = total.saturating_add(count_wrapped_lines(&text, width));
    }
    total.max(1)
}

impl Scrollable for Transcript<'_> {
    fn content_height(&self, width: u16) -> u16 {
        self.total_height(width)
    }

    fn render_scrolled(&self, area: Rect, buf: &mut Buffer, scroll_offset: u16) {
        if area.width == 0 || area.height == 0 {
            *self.snapshot.borrow_mut() = TranscriptSnapshot::default();
            return;
        }
        let total = self.total_height(area.width);
        self.activity_areas.borrow_mut().clear();
        let top = total
            .saturating_sub(area.height)
            .saturating_sub(scroll_offset);
        let bottom = top.saturating_add(area.height);

        let mut y = 0u16;
        let mut blocks = Vec::new();
        let mut code_rows: HashMap<usize, CodeRow> = HashMap::new();
        let mut image_areas = Vec::new();
        let mut mask = SelectionMask::default();
        let mut panel_seq = 0usize;
        for (index, block) in self.messages.blocks().iter().enumerate() {
            let height = self.cached_height(index, block, area.width);
            if height == 0 {
                continue;
            }
            let block_top = y;
            let block_bottom = y.saturating_add(height);
            y = block_bottom.saturating_add(BLOCK_GAP);
            if block_bottom <= top || block_top >= bottom {
                continue;
            }
            let visible_top = block_top.max(top);
            let visible_bottom = block_bottom.min(bottom);
            let screen_top = area.y + visible_top.saturating_sub(top);
            let screen_height = visible_bottom.saturating_sub(visible_top);
            if screen_height == 0 {
                continue;
            }
            let screen_offset = usize::from(screen_top.saturating_sub(area.y));
            blocks.push((
                screen_offset,
                screen_offset + usize::from(screen_height) - 1,
            ));
            let skip = visible_top.saturating_sub(block_top);
            let rect = Rect {
                x: area.x,
                y: screen_top,
                width: area.width,
                height: screen_height,
            };
            if let Some(history) = self.history_blocks.borrow().get(&index) {
                crate::history_block::render(history, rect, buf, skip, self.theme);
                continue;
            }
            if let Some(shell) = self.shell_blocks.borrow().get(&index) {
                crate::shell_block::render(
                    shell,
                    rect,
                    buf,
                    skip,
                    self.theme,
                    &mut mask,
                    screen_offset,
                );
                continue;
            }
            if let Some(activity) = self.activities.borrow().get(&index) {
                let area = crate::activity::render(
                    activity,
                    rect,
                    buf,
                    skip,
                    self.theme,
                    &mut mask,
                    screen_offset,
                );
                self.activity_areas.borrow_mut().insert(index, area);
                continue;
            }
            match block {
                ContentBlock::Message { role, content } => {
                    let markdown_masks = self.markdown_masks.borrow();
                    let rows = render_message(
                        buf,
                        rect,
                        *role,
                        content,
                        skip,
                        self.theme,
                        self.user_rail,
                        area.width,
                        &mut panel_seq,
                        &mut mask,
                        screen_offset,
                        markdown_masks.get(&index),
                    );
                    for (row, kind) in rows {
                        if row >= area.y && row < area.bottom() {
                            code_rows.insert(usize::from(row - area.y), kind);
                        }
                    }
                    if *role == Role::Assistant {
                        let markdown_images = self.markdown_images.borrow();
                        if let Some(placements) = markdown_images.get(&index) {
                            image_areas.extend(image_areas_for_message(
                                content, placements, area.width, block_top, top, bottom, area,
                            ));
                        }
                    }
                }
                ContentBlock::ToolCall { name, content } => {
                    render_tool(buf, rect, name, content, skip, self.theme)
                }
                ContentBlock::QuestionnaireSummary {
                    summary_text,
                    progress,
                } => {
                    let text = format!("Survey: {summary_text} · {}/{}", progress.0, progress.1);
                    render_muted_line(buf, rect, &text, self.theme);
                }
                ContentBlock::TodoList { title, items } => {
                    let done = items.iter().filter(|(_, done)| *done).count();
                    let text = format!("{title} ({done}/{})", items.len());
                    render_muted_line(buf, rect, &text, self.theme);
                }
            }
        }
        // Snapshot what was actually painted, before the selection overlay is
        // applied. Copying then returns the visible text, wraps included.
        let mut snapshot = TranscriptSnapshot::capture(area, buf);
        snapshot.mask = mask;
        snapshot.blocks = blocks;
        snapshot.code_rows = code_rows;
        snapshot.images = image_areas;
        *self.snapshot.borrow_mut() = snapshot;
    }
}

/// Map each inline image's Markdown line onto its visible screen rectangle.
/// Every other line contributes its wrapped height, so the hit box lands on the
/// placeholder cells even when prose above wraps.
fn image_areas_for_message(
    content: &Text,
    placements: &[MarkdownImagePlacement],
    width: u16,
    block_top: u16,
    top: u16,
    bottom: u16,
    area: Rect,
) -> Vec<ImageArea> {
    if placements.is_empty() {
        return Vec::new();
    }
    let width = width.max(1);
    let mut wrapped = 0u16;
    let mut next = 0usize;
    let mut areas = Vec::new();
    for (line_index, line) in content.lines.iter().enumerate() {
        while next < placements.len() && placements[next].line == line_index {
            let placement = &placements[next];
            let image_top = block_top.saturating_add(wrapped);
            let image_bottom = image_top.saturating_add(placement.rows);
            let visible_top = image_top.max(top);
            let visible_bottom = image_bottom.min(bottom);
            if visible_bottom > visible_top {
                let y = area.y.saturating_add(visible_top.saturating_sub(top));
                let height = visible_bottom.saturating_sub(visible_top);
                let x = area.x;
                let width = placement.cols.min(area.width);
                areas.push(ImageArea {
                    rect: Rect {
                        x,
                        y,
                        width,
                        height,
                    },
                    path: placement.path.clone(),
                    alt: placement.alt.clone(),
                });
            }
            next += 1;
        }
        if next >= placements.len() {
            break;
        }
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        wrapped = wrapped.saturating_add(count_wrapped_lines(&text, width));
    }
    areas
}

#[allow(clippy::too_many_arguments)]
fn render_message(
    buf: &mut Buffer,
    rect: Rect,
    role: Role,
    content: &Text,
    skip: u16,
    theme: Theme,
    user_rail: ratatui::style::Color,
    width: u16,
    panel_seq: &mut usize,
    mask: &mut SelectionMask,
    mask_row: usize,
    markdown: Option<&SelectionMask>,
) -> Vec<(u16, CodeRow)> {
    let text_width = if role == Role::User {
        width.saturating_sub(PANEL_INSET)
    } else {
        width
    };
    let lines = text_height(content, text_width);
    // Where the text starts inside the block, and the visible intersection.
    let (text_start, text_style) = match role {
        Role::User => (
            PANEL_PAD_Y,
            Style::default().fg(theme.text).bg(theme.element_bg),
        ),
        Role::Assistant => (0, Style::default().fg(theme.text).bg(theme.bg)),
        Role::System => (0, Style::default().fg(theme.text_muted).bg(theme.bg)),
    };
    let text_end = text_start.saturating_add(lines);
    let visible_start = skip.max(text_start);
    let visible_end = skip.saturating_add(rect.height).min(text_end);
    let code_rows = decorate_message_rows(
        content, role, text_width, rect, skip, text_start, panel_seq, mask, mask_row, markdown,
    );
    let text_x = if role == Role::User {
        rect.x.saturating_add(PANEL_INSET)
    } else {
        rect.x
    };

    if role == Role::User {
        // A panel only for the user's own message, like OpenCode. The accent
        // rail sits on the panel edge, not on every block. The rail and the
        // cell after it are chrome; the prose starts at `PANEL_INSET`.
        let style = Style::default().bg(theme.element_bg);
        for offset in 0..rect.height {
            mask.exclude_range(mask_row.saturating_add(usize::from(offset)), 0, PANEL_INSET);
        }
        for y in rect.y..rect.y.saturating_add(rect.height) {
            for x in rect.x..rect.x.saturating_add(rect.width) {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_char(' ');
                    cell.set_style(style);
                }
            }
            if let Some(cell) = buf.cell_mut((rect.x, y)) {
                cell.set_symbol("┃");
                cell.set_style(Style::default().fg(user_rail).bg(theme.element_bg));
            }
        }
    }

    if visible_end > visible_start {
        let text_rect = Rect {
            x: text_x,
            y: rect.y + visible_start.saturating_sub(skip),
            width: rect.width.saturating_sub(text_x.saturating_sub(rect.x)),
            height: visible_end.saturating_sub(visible_start),
        };
        let paragraph = Paragraph::new(content.clone())
            .style(text_style)
            .wrap(Wrap { trim: false })
            .scroll((visible_start.saturating_sub(text_start), 0));
        paragraph.render(text_rect, buf);
    }
    code_rows
}

/// Map the rendered lines of an assistant message onto the selection mask and
/// onto code-panel metadata. Prose wraps, but a code line is clipped to one
/// row; the cumulative wrapped height still gives the correct row for either.
/// Markdown exclusions (tables and code panels) are written where the lines
/// actually land, without re-parsing or re-rendering the Markdown.
#[allow(clippy::too_many_arguments)]
fn decorate_message_rows(
    content: &Text,
    role: Role,
    text_width: u16,
    rect: Rect,
    skip: u16,
    text_start: u16,
    panel_seq: &mut usize,
    mask: &mut SelectionMask,
    mask_row: usize,
    markdown: Option<&SelectionMask>,
) -> Vec<(u16, CodeRow)> {
    if role != Role::Assistant || rect.height == 0 {
        return Vec::new();
    }
    let width = text_width.max(1);
    let mut wrapped = text_start;
    let mut current_panel: Option<usize> = None;
    let mut rows = Vec::new();
    for (line_index, line) in content.lines.iter().enumerate() {
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        let height = count_wrapped_lines(&text, width);
        let kind = code_panel::classify(line);
        match kind {
            Some(code_panel::LineKind::Label) => {
                *panel_seq += 1;
                current_panel = Some(*panel_seq);
            }
            Some(code_panel::LineKind::Code) => {
                if current_panel.is_none() {
                    *panel_seq += 1;
                    current_panel = Some(*panel_seq);
                }
            }
            None => current_panel = None,
        }
        let label = matches!(kind, Some(code_panel::LineKind::Label));
        for offset in 0..height {
            let content_row = wrapped.saturating_add(offset);
            if content_row < skip || content_row >= skip.saturating_add(rect.height) {
                continue;
            }
            let screen_row = rect.y + content_row.saturating_sub(skip);
            let index = mask_row.saturating_add(usize::from(content_row.saturating_sub(skip)));
            if let Some(code) = current_panel {
                if label {
                    mask.exclude_row(index);
                } else {
                    mask.exclude_range(index, 0, TEXT_INSET);
                }
                rows.push((screen_row, CodeRow { panel: code, label }));
            }
            if let Some(markdown) = markdown {
                for range in markdown.exclusions(line_index) {
                    mask.exclude_range(index, range.start, range.end);
                }
            }
        }
        wrapped = wrapped.saturating_add(height);
    }
    rows
}

fn render_tool(
    buf: &mut Buffer,
    rect: Rect,
    name: &str,
    content: &promptui_core::widgets::truncated_block::TruncatedBlock,
    skip: u16,
    theme: Theme,
) {
    if skip == 0 {
        let label = Line::from(Span::styled(
            format!("Tool: {name}"),
            Style::default()
                .fg(theme.text_muted)
                .bg(theme.bg)
                .add_modifier(Modifier::BOLD),
        ));
        Paragraph::new(label)
            .style(Style::default().bg(theme.bg))
            .render(
                Rect {
                    y: rect.y,
                    height: 1,
                    ..rect
                },
                buf,
            );
    }
    let content_top = if skip == 0 {
        rect.y.saturating_add(1)
    } else {
        rect.y
    };
    if content_top >= rect.y.saturating_add(rect.height) {
        return;
    }
    let content_rect = Rect {
        x: rect.x,
        y: content_top,
        width: rect.width,
        height: rect
            .y
            .saturating_add(rect.height)
            .saturating_sub(content_top),
    };
    content.render(content_rect, buf);
}

fn render_muted_line(buf: &mut Buffer, rect: Rect, text: &str, theme: Theme) {
    Paragraph::new(Line::from(Span::styled(
        text,
        Style::default().fg(theme.text_muted).bg(theme.bg),
    )))
    .style(Style::default().bg(theme.bg))
    .render(Rect { height: 1, ..rect }, buf);
}

#[cfg(test)]
mod tests {
    use super::*;
    use intron_core::palette::Palette;
    use promptui_core::widgets::message_list::Message;
    use promptui_core::widgets::turn_activity::{ActivityItem, ActivityKind};
    use ratatui::style::Color;

    /// Build a snapshot the same way the draw path does: paint rows into a
    /// buffer and sample it. This exercises the wide-glyph continuation
    /// handling rather than constructing cells by hand.
    fn snapshot(rows: &[&str], width: u16) -> TranscriptSnapshot {
        let area = Rect::new(0, 0, width, rows.len() as u16);
        let mut buf = Buffer::empty(area);
        for (index, row) in rows.iter().enumerate() {
            buf.set_string(0, index as u16, *row, Style::default());
        }
        TranscriptSnapshot::capture(area, &buf)
    }

    /// Render assistant Markdown through the real transcript path, so the
    /// code-row metadata is produced exactly as it is during a live frame.
    fn rendered(markdown: &str, width: u16, height: u16) -> TranscriptSnapshot {
        let palette = Palette::default();
        let theme = crate::theme::theme_from_palette(palette);
        let content = crate::markdown::markdown_text(
            markdown,
            palette,
            width,
            crate::markdown::TableStyle::default(),
        );
        let mut messages = MessageList::new(theme);
        messages.push(Message::styled(Role::Assistant, content.text));
        let activities = RefCell::new(HashMap::new());
        let shell_blocks = RefCell::new(HashMap::new());
        let history_blocks = RefCell::new(HashMap::new());
        let markdown_masks = RefCell::new(HashMap::from([(0, content.mask)]));
        let markdown_images = RefCell::new(HashMap::from([(0, content.images)]));
        let activity_areas = RefCell::new(HashMap::new());
        let snapshot = RefCell::new(TranscriptSnapshot::default());
        let transcript = Transcript::new(
            &messages,
            &activities,
            &shell_blocks,
            &history_blocks,
            &markdown_masks,
            &markdown_images,
            &activity_areas,
            &snapshot,
            theme,
            theme.secondary,
        );
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        transcript.render_scrolled(area, &mut buf, 0);
        snapshot.into_inner()
    }

    /// Render an arbitrary set of blocks and their side tables through the
    /// same path the app uses.
    fn render_custom(
        messages: &MessageList,
        activities: &RefCell<HashMap<usize, TurnActivity>>,
        shell_blocks: &RefCell<HashMap<usize, crate::shell_block::ShellBlock>>,
        history_blocks: &RefCell<HashMap<usize, History>>,
        markdown_masks: &RefCell<HashMap<usize, SelectionMask>>,
        width: u16,
        height: u16,
    ) -> TranscriptSnapshot {
        let theme = crate::theme::theme_from_palette(Palette::default());
        let markdown_images = RefCell::new(HashMap::new());
        let activity_areas = RefCell::new(HashMap::new());
        let snapshot = RefCell::new(TranscriptSnapshot::default());
        let transcript = Transcript::new(
            messages,
            activities,
            shell_blocks,
            history_blocks,
            markdown_masks,
            &markdown_images,
            &activity_areas,
            &snapshot,
            theme,
            theme.secondary,
        );
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        transcript.render_scrolled(area, &mut buf, 0);
        snapshot.into_inner()
    }

    fn row_text(snapshot: &TranscriptSnapshot, index: usize) -> String {
        snapshot
            .rows
            .get(index)
            .into_iter()
            .flatten()
            .filter_map(CellText::symbol)
            .collect()
    }

    fn find_row(snapshot: &TranscriptSnapshot, needle: &str) -> usize {
        (0..snapshot.rows.len())
            .find(|index| row_text(snapshot, *index).contains(needle))
            .unwrap_or_else(|| panic!("no row contains {needle:?}"))
    }

    /// A display column, not a byte offset: box-drawing glyphs are multi-byte.
    fn column_of(text: &str, needle: &str) -> usize {
        let byte = text
            .find(needle)
            .unwrap_or_else(|| panic!("no row contains {needle:?}"));
        text[..byte].chars().count()
    }

    const CODE_MARKDOWN: &str = "Here is code:\n\n```rust\nfn main() {\n    let x = 1;\n}\n```\n";

    #[test]
    fn a_drag_from_prose_into_code_copies_no_rail_label_or_padding() {
        let snapshot = rendered(CODE_MARKDOWN, 40, 14);
        let prose = find_row(&snapshot, "Here is code:");
        let code = find_row(&snapshot, "let x");
        let text = snapshot.selection_text(Selection::new(
            CellPos::new(prose as u16, 0),
            CellPos::new(code as u16, 20),
        ));
        assert!(text.contains("Here is code:"), "{text:?}");
        assert!(text.contains("let x = 1;"), "{text:?}");
        assert!(!text.contains("rust"), "language label leaked: {text:?}");
        for forbidden in ['▌', '┃', '│', '╭'] {
            assert!(
                !text.contains(forbidden),
                "chrome {forbidden:?} leaked: {text:?}"
            );
        }
    }

    #[test]
    fn a_triple_click_on_a_code_line_copies_the_whole_code_block_only() {
        let snapshot = rendered(CODE_MARKDOWN, 40, 14);
        let code = find_row(&snapshot, "let x");
        let selection = snapshot
            .block_selection(CellPos::new(code as u16, 5))
            .expect("the code row is selectable");
        let text = snapshot.selection_text(selection);
        assert_eq!(text, "fn main() {\n    let x = 1;\n}");
    }

    #[test]
    fn a_triple_click_on_the_language_label_selects_the_code_below_it() {
        let snapshot = rendered(CODE_MARKDOWN, 40, 14);
        let label = find_row(&snapshot, "rust");
        let selection = snapshot
            .block_selection(CellPos::new(label as u16, 3))
            .expect("the label belongs to the panel");
        let text = snapshot.selection_text(selection);
        assert_eq!(text, "fn main() {\n    let x = 1;\n}");
        assert!(!text.contains("rust"), "{text:?}");
    }

    #[test]
    fn a_double_click_on_a_code_word_does_not_include_the_rail() {
        let snapshot = rendered(CODE_MARKDOWN, 40, 14);
        let code = find_row(&snapshot, "main");
        let column = row_text(&snapshot, code)
            .find("main")
            .expect("main is on the row");
        let selection = snapshot
            .word_selection(CellPos::new(code as u16, column as u16))
            .expect("a word is under the cursor");
        assert_eq!(snapshot.selection_text(selection), "main");

        // The rail and padding are not words.
        assert_eq!(snapshot.word_selection(CellPos::new(code as u16, 0)), None);
        let label = find_row(&snapshot, "rust");
        assert_eq!(
            snapshot.word_selection(CellPos::new(label as u16, 3)),
            None,
            "the language label is chrome"
        );
    }

    #[test]
    fn a_triple_click_line_selection_of_empty_code_is_empty() {
        let snapshot = rendered("```\n\n```\n", 30, 8);
        let code = (0..snapshot.rows.len())
            .find(|index| snapshot.code_rows.contains_key(index))
            .expect("the empty code line is still a code row");
        let selection = snapshot
            .block_selection(CellPos::new(code as u16, 0))
            .expect("the empty code line is selectable");
        assert_eq!(snapshot.selection_text(selection), "");
    }

    const TABLE_MARKDOWN: &str = "| A | B |\n| --- | --- |\n| 1 | 2 |";

    #[test]
    fn a_table_selection_copies_cells_without_rules_or_separators() {
        let snapshot = rendered(TABLE_MARKDOWN, 40, 10);
        let header = find_row(&snapshot, " A ");
        let body = find_row(&snapshot, " 1 ");
        let text = snapshot.selection_text(Selection::new(
            CellPos::new(header as u16, 0),
            CellPos::new(body as u16, 20),
        ));
        assert_eq!(text, "A B\n\n1 2");
        for forbidden in ["│", "─", "┌", "┬", "┐", "├", "┼", "┤", "└", "┴", "┘"]
        {
            assert!(!text.contains(forbidden), "{forbidden:?} leaked: {text:?}");
        }
    }

    #[test]
    fn a_drag_from_prose_into_a_table_copies_prose_and_cells_only() {
        let snapshot = rendered("intro\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n", 40, 12);
        let prose = find_row(&snapshot, "intro");
        let body = find_row(&snapshot, " 1 ");
        let text = snapshot.selection_text(Selection::new(
            CellPos::new(prose as u16, 0),
            CellPos::new(body as u16, 20),
        ));
        assert!(text.starts_with("intro\n"), "{text:?}");
        assert!(text.contains("A B"), "{text:?}");
        assert!(text.contains("1 2"), "{text:?}");
        for forbidden in ["│", "─", "┌", "┬", "┐", "├", "┼", "┤", "└", "┴", "┘"]
        {
            assert!(!text.contains(forbidden), "{forbidden:?} leaked: {text:?}");
        }
    }

    #[test]
    fn a_pipe_inside_a_table_cell_is_content_not_a_separator() {
        let snapshot = rendered("| Key | Note |\n| --- | --- |\n| 1 | a \\| b |", 40, 10);
        let row = find_row(&snapshot, "a | b");
        let text = snapshot.selection_text(Selection::new(
            CellPos::new(row as u16, 0),
            CellPos::new(row as u16, 39),
        ));
        assert!(text.contains("a | b"), "the escaped pipe leaked: {text:?}");
        assert!(!text.contains('│'), "a separator leaked: {text:?}");
    }

    #[test]
    fn word_selection_works_in_a_table_cell_and_shell_output() {
        let table = rendered(TABLE_MARKDOWN, 40, 10);
        let header = find_row(&table, " A ");
        let column = column_of(&row_text(&table, header), "A");
        let selection = table
            .word_selection(CellPos::new(header as u16, column as u16))
            .expect("A is selectable");
        assert_eq!(table.selection_text(selection), "A");

        let theme = crate::theme::theme_from_palette(Palette::default());
        let mut messages = MessageList::new(theme);
        messages.push(Message::plain(Role::System, String::new()));
        let mut block = crate::shell_block::ShellBlock::new("echo");
        block.finish("hello world", false);
        let shell_blocks = RefCell::new(HashMap::from([(0, block)]));
        let activities = RefCell::new(HashMap::new());
        let history_blocks = RefCell::new(HashMap::new());
        let markdown_masks = RefCell::new(HashMap::new());
        let snapshot = render_custom(
            &messages,
            &activities,
            &shell_blocks,
            &history_blocks,
            &markdown_masks,
            40,
            10,
        );
        let output = find_row(&snapshot, "hello world");
        let column = column_of(&row_text(&snapshot, output), "world");
        let selection = snapshot
            .word_selection(CellPos::new(output as u16, column as u16))
            .expect("the shell output word is selectable");
        assert_eq!(snapshot.selection_text(selection), "world");
    }

    #[test]
    fn a_shell_panel_copies_only_its_output_body() {
        let theme = crate::theme::theme_from_palette(Palette::default());
        let mut messages = MessageList::new(theme);
        messages.push(Message::plain(Role::System, String::new()));
        let mut block = crate::shell_block::ShellBlock::new("pwd");
        block.finish("/tmp/project", false);
        let shell_blocks = RefCell::new(HashMap::from([(0, block)]));
        let activities = RefCell::new(HashMap::new());
        let history_blocks = RefCell::new(HashMap::new());
        let markdown_masks = RefCell::new(HashMap::new());
        let snapshot = render_custom(
            &messages,
            &activities,
            &shell_blocks,
            &history_blocks,
            &markdown_masks,
            40,
            10,
        );

        let top = find_row(&snapshot, "$ pwd");
        let bottom = find_row(&snapshot, "╰");
        let output = find_row(&snapshot, "/tmp/project");
        let text = snapshot.selection_text(Selection::new(
            CellPos::new(top as u16, 0),
            CellPos::new(bottom as u16, 39),
        ));
        assert_eq!(text.trim(), "/tmp/project");
        for forbidden in ['$', '╭', '╮', '╰', '╯', '│', '─'] {
            assert!(!text.contains(forbidden), "{forbidden:?} leaked: {text:?}");
        }

        let selection = snapshot
            .block_selection(CellPos::new(output as u16, 5))
            .expect("the output row is selectable");
        assert_eq!(snapshot.selection_text(selection), "/tmp/project");
    }

    #[test]
    fn an_expanded_activity_box_copies_details_without_its_border() {
        let theme = crate::theme::theme_from_palette(Palette::default());
        let mut activity = TurnActivity::new(theme);
        activity.push(
            ActivityItem::new(ActivityKind::Thought, "checking")
                .with_details("first detail\nsecond detail"),
        );
        activity.toggle_summary();
        activity.toggle_item(0);
        let mut messages = MessageList::new(theme);
        messages.push(Message::plain(Role::System, String::new()));
        let activities = RefCell::new(HashMap::from([(0, activity)]));
        let shell_blocks = RefCell::new(HashMap::new());
        let history_blocks = RefCell::new(HashMap::new());
        let markdown_masks = RefCell::new(HashMap::new());
        let snapshot = render_custom(
            &messages,
            &activities,
            &shell_blocks,
            &history_blocks,
            &markdown_masks,
            60,
            14,
        );

        let top = find_row(&snapshot, "╭");
        let bottom = find_row(&snapshot, "╰");
        let text = snapshot.selection_text(Selection::new(
            CellPos::new(top as u16, 0),
            CellPos::new(bottom as u16, 59),
        ));
        assert!(text.contains("first detail"), "{text:?}");
        assert!(text.contains("second detail"), "{text:?}");
        for forbidden in ['╭', '╮', '╰', '╯', '│', '─'] {
            assert!(!text.contains(forbidden), "{forbidden:?} leaked: {text:?}");
        }
    }

    #[test]
    fn a_history_block_copies_its_title_and_body() {
        let theme = crate::theme::theme_from_palette(Palette::default());
        let mut messages = MessageList::new(theme);
        messages.push(Message::plain(Role::System, String::new()));
        let activities = RefCell::new(HashMap::new());
        let shell_blocks = RefCell::new(HashMap::new());
        let history_blocks = RefCell::new(HashMap::from([(
            0,
            History::new("Note", "Deploy finished"),
        )]));
        let markdown_masks = RefCell::new(HashMap::new());
        let snapshot = render_custom(
            &messages,
            &activities,
            &shell_blocks,
            &history_blocks,
            &markdown_masks,
            40,
            8,
        );

        let title = find_row(&snapshot, "Note");
        let body = find_row(&snapshot, "Deploy finished");
        assert_eq!(title + 1, body, "the title sits above the body");
        let text = snapshot.selection_text(Selection::new(
            CellPos::new(title as u16, 0),
            CellPos::new(body as u16, 39),
        ));
        assert_eq!(text, "Note\nDeploy finished");
        for forbidden in ['┃', '│', '╭', '╰'] {
            assert!(!text.contains(forbidden), "chrome {forbidden:?} leaked");
        }

        let selection = snapshot
            .block_selection(CellPos::new(body as u16, 5))
            .expect("the note body is selectable");
        assert_eq!(snapshot.selection_text(selection), "Note\nDeploy finished");
    }

    #[test]
    fn a_user_panel_selection_excludes_the_rail() {
        let theme = crate::theme::theme_from_palette(Palette::default());
        let mut messages = MessageList::new(theme);
        messages.push(Message::plain(Role::User, "hello there"));
        let activities = RefCell::new(HashMap::new());
        let shell_blocks = RefCell::new(HashMap::new());
        let history_blocks = RefCell::new(HashMap::new());
        let markdown_masks = RefCell::new(HashMap::new());
        let snapshot = render_custom(
            &messages,
            &activities,
            &shell_blocks,
            &history_blocks,
            &markdown_masks,
            40,
            8,
        );

        let row = find_row(&snapshot, "hello there");
        let text = snapshot.selection_text(Selection::new(
            CellPos::new(0, 0),
            CellPos::new(row as u16, 39),
        ));
        assert_eq!(text.trim(), "hello there");
        assert!(!text.contains('┃'), "the rail leaked: {text:?}");

        let selection = snapshot
            .block_selection(CellPos::new(row as u16, 5))
            .expect("the user text is selectable");
        assert_eq!(snapshot.selection_text(selection), "hello there");
    }

    #[test]
    fn paint_selection_never_highlights_table_chrome() {
        let snapshot = rendered(TABLE_MARKDOWN, 40, 10);
        let header = find_row(&snapshot, " A ");
        let body = find_row(&snapshot, " 1 ");
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        let highlight = Style::default().fg(Color::Red);
        snapshot.paint_selection(
            Selection::new(
                CellPos::new(header as u16, 0),
                CellPos::new(body as u16, 20),
            ),
            &mut buf,
            highlight,
        );

        let text = row_text(&snapshot, header);
        let a = column_of(&text, "A") as u16;
        let border = column_of(&text, "│") as u16;
        assert_eq!(
            buf.cell((a, header as u16)).map(|cell| cell.fg),
            Some(Color::Red),
            "cell text takes the highlight"
        );
        assert_ne!(
            buf.cell((border, header as u16)).map(|cell| cell.fg),
            Some(Color::Red),
            "the separator must not be highlighted"
        );
        let rule = header.saturating_sub(1) as u16;
        assert_ne!(
            buf.cell((0, rule)).map(|cell| cell.fg),
            Some(Color::Red),
            "the rule row must not be highlighted"
        );
    }

    #[test]
    fn a_border_only_selection_line_copies_nothing() {
        let snapshot = rendered(TABLE_MARKDOWN, 40, 10);
        let top = find_row(&snapshot, "╭");
        let selection = Selection::new(CellPos::new(top as u16, 0), CellPos::new(top as u16, 20));
        assert_eq!(snapshot.selection_text(selection), "");
    }

    #[test]
    fn selection_text_keeps_partial_first_and_last_lines() {
        let snapshot = snapshot(&["hello world", "second line", "third"], 20);
        let text = snapshot.selection_text(Selection::new(CellPos::new(0, 3), CellPos::new(1, 5)));
        assert_eq!(text, "lo world\nsecond");
    }

    #[test]
    fn selection_text_is_order_independent() {
        let snapshot = snapshot(&["hello world", "second line"], 20);
        let forwards =
            snapshot.selection_text(Selection::new(CellPos::new(0, 3), CellPos::new(1, 5)));
        let backwards =
            snapshot.selection_text(Selection::new(CellPos::new(1, 5), CellPos::new(0, 3)));
        assert_eq!(forwards, backwards);
        assert_eq!(forwards, "lo world\nsecond");
    }

    #[test]
    fn selection_text_does_not_split_a_wide_glyph() {
        let snapshot = snapshot(&["a中b"], 10);
        // 中 occupies columns 1 and 2. Touching either half copies the glyph.
        assert_eq!(
            snapshot.selection_text(Selection::new(CellPos::new(0, 1), CellPos::new(0, 1))),
            "中"
        );
        assert_eq!(
            snapshot.selection_text(Selection::new(CellPos::new(0, 2), CellPos::new(0, 2))),
            "中"
        );
        assert_eq!(
            snapshot.selection_text(Selection::new(CellPos::new(0, 1), CellPos::new(0, 3))),
            "中b"
        );
    }

    #[test]
    fn selection_text_trims_trailing_spaces_and_keeps_indentation() {
        let snapshot = snapshot(&["hi    ", "  there  "], 12);
        let text = snapshot.selection_text(Selection::new(CellPos::new(0, 0), CellPos::new(1, 9)));
        assert_eq!(text, "hi\n  there");
    }

    #[test]
    fn a_selection_of_only_spaces_or_outside_the_view_is_empty() {
        let snapshot = snapshot(&["hi    "], 8);
        assert_eq!(
            snapshot.selection_text(Selection::new(CellPos::new(0, 3), CellPos::new(0, 6))),
            ""
        );
        assert_eq!(
            snapshot.selection_text(Selection::new(CellPos::new(9, 0), CellPos::new(9, 9))),
            ""
        );
    }

    #[test]
    fn a_triple_click_line_selection_skips_the_user_panel_rail() {
        let mut snapshot = snapshot(&["┃ hello there"], 20);
        snapshot.mask.exclude_range(0, 0, PANEL_INSET);
        let selection = snapshot
            .line_selection(CellPos::new(0, 5))
            .expect("the row exists");
        assert_eq!(snapshot.selection_text(selection), "hello there");
    }

    #[test]
    fn a_triple_click_selects_the_whole_wrapped_block() {
        let mut snapshot = snapshot(
            &[
                "┃        ",
                "┃ first line",
                "┃ second line",
                "┃        ",
                "",
                "next block",
            ],
            20,
        );
        // The user panel's rail and padding are chrome. Its blank padding rows
        // must not become empty lines in the copy.
        for row in 0..4 {
            snapshot.mask.exclude_range(row, 0, PANEL_INSET);
        }
        // Two rendered blocks.
        snapshot.blocks = vec![(0, 3), (5, 5)];
        let selection = snapshot
            .block_selection(CellPos::new(1, 5))
            .expect("the row is inside a block");
        assert_eq!(
            snapshot.selection_text(selection),
            "first line\nsecond line"
        );
    }

    #[test]
    fn a_click_without_movement_produces_no_copy() {
        let mut state = SelectionState::default();
        state.press(CellPos::new(2, 3));
        assert_eq!(state.release(), None);
    }

    #[test]
    fn press_drag_release_produces_exactly_one_copy() {
        let mut state = SelectionState::default();
        let anchor = CellPos::new(2, 3);
        let cursor = CellPos::new(2, 8);
        state.press(anchor);
        assert!(state.drag(cursor));
        assert_eq!(
            state.release(),
            Some(Selection::new(anchor, cursor)),
            "release hands the selection to the copy path once"
        );
        assert_eq!(state.release(), None, "a second release copies nothing");
    }

    #[test]
    fn a_drag_that_returns_to_its_origin_still_selects_the_origin_cell() {
        let mut state = SelectionState::default();
        let origin = CellPos::new(1, 1);
        state.press(origin);
        assert!(state.drag(CellPos::new(1, 5)));
        assert!(state.drag(origin));
        assert_eq!(state.release(), Some(Selection::new(origin, origin)));
    }

    #[test]
    fn an_inline_image_box_is_clickable_at_its_drawn_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("toy.png");
        image::RgbaImage::from_pixel(30, 20, image::Rgba([1, 2, 3, 255]))
            .save_with_format(&path, image::ImageFormat::Png)
            .expect("write test PNG");
        let palette = Palette::default();
        let theme = crate::theme::theme_from_palette(palette);
        let mut gallery = crate::image_preview::ImageGallery::with_protocol(
            crate::image_preview::ImageProtocol::Kitty,
            (10, 20),
        );
        let content = crate::markdown::markdown_text_with_images(
            "line one\n![toy](toy.png)\nline three",
            palette,
            40,
            crate::markdown::TableStyle::default(),
            &mut gallery,
            dir.path(),
        );
        assert_eq!(content.images.len(), 1);
        let mut messages = MessageList::new(theme);
        messages.push(Message::styled(Role::Assistant, content.text));
        let activities = RefCell::new(HashMap::new());
        let shell_blocks = RefCell::new(HashMap::new());
        let history_blocks = RefCell::new(HashMap::new());
        let markdown_masks = RefCell::new(HashMap::from([(0, content.mask)]));
        let markdown_images = RefCell::new(HashMap::from([(0, content.images)]));
        let activity_areas = RefCell::new(HashMap::new());
        let snapshot = RefCell::new(TranscriptSnapshot::default());
        let transcript = Transcript::new(
            &messages,
            &activities,
            &shell_blocks,
            &history_blocks,
            &markdown_masks,
            &markdown_images,
            &activity_areas,
            &snapshot,
            theme,
            theme.secondary,
        );
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        transcript.render_scrolled(area, &mut buf, 0);
        let snapshot = snapshot.into_inner();
        let image = snapshot
            .image_at(0, 1)
            .expect("the placeholder row is clickable");
        assert_eq!(image.path, path);
        assert_eq!(image.alt, "toy");
        assert_eq!(image.rect, Rect::new(0, 1, 3, 1));
        assert!(snapshot.image_at(0, 0).is_none(), "prose is not an image");
        assert!(
            snapshot.image_at(0, 2).is_none(),
            "the caption is not an image hit box"
        );
        assert!(
            snapshot.word_selection(CellPos::new(1, 0)).is_none(),
            "placeholder cells are excluded from text selection"
        );
    }
}
