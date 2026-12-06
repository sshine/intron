//! A transcript renderer with the OpenCode look: transparent background,
//! generous outer margins, prose with no per-message rail, and a panel only
//! where a surface is useful (the user's message and the composer).
//!
//! `MessageList` remains the block store and the mutation surface; this module
//! owns only how those blocks are measured and painted. Keeping it here means a
//! promptui update cannot silently reintroduce a full-window background.

use std::cell::RefCell;
use std::collections::HashMap;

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
    /// Visible row ranges (relative, inclusive) of the blocks drawn last. A
    /// triple click uses this to select a whole wrapped message or activity.
    blocks: Vec<(usize, usize)>,
    /// Rows that belong to a fenced-code panel. Selection uses this to skip the
    /// rail, the language label and the panel padding, which are chrome.
    code_rows: HashMap<usize, CodeRow>,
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
            blocks: Vec::new(),
            code_rows: HashMap::new(),
        }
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
    /// leading indentation is kept. Code-panel chrome (the rail, the language
    /// label and the panel padding) is never part of the result.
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
            for (col, width, symbol) in char_spans(row) {
                if col < to && col.saturating_add(width) > from {
                    text.push_str(symbol);
                }
            }
            lines.push(text.trim_end().to_string());
        }
        lines.join("\n")
    }

    /// The word under a double click. Runs of letters and digits (including
    /// `_`) are one word; whitespace and punctuation form their own runs. A
    /// click on code chrome selects nothing.
    pub fn word_selection(&self, pos: CellPos) -> Option<Selection> {
        let index = self.row_index(pos.row)?;
        let row = self.rows.get(index)?;
        let code = self.code_rows.get(&index).copied();
        if code.is_some_and(|code| code.label) {
            return None;
        }
        let col = self.column_offset(pos.col);
        let min_col = if code.is_some() {
            usize::from(TEXT_INSET)
        } else {
            0
        };
        if col < min_col {
            return None;
        }
        let spans = char_spans(row);
        let index = spans.iter().position(|(start, width, _)| {
            *start >= min_col && *start <= col && col < start + width
        })?;
        let class = classify(spans[index].2);
        let mut first = index;
        while first > 0 && spans[first - 1].0 >= min_col && classify(spans[first - 1].2) == class {
            first -= 1;
        }
        let mut last = index;
        while last + 1 < spans.len() && classify(spans[last + 1].2) == class {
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
    /// click, or the visible line when the block range is unknown. Panel
    /// padding is blank and therefore excluded; the accent rail is chrome, not
    /// text, so the selection starts at the prose. A code block selects only
    /// its code rows: the rail, padding and language label stay out.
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
        let first_row = self.rows.get(first)?;
        let last_row = self.rows.get(last)?;
        let start = if first_row.first().and_then(CellText::symbol) == Some("┃") {
            usize::from(PANEL_INSET)
        } else {
            0
        };
        let start = start.min(first_row.len().saturating_sub(1));
        Some(Selection::new(
            CellPos::new(self.area.y + first as u16, self.area.x + start as u16),
            CellPos::new(
                self.area.y + last as u16,
                self.area.x + last_row.len().saturating_sub(1) as u16,
            ),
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
        let last_col = self.row_code_end(last)?;
        let first_row = self.rows.get(first)?;
        let start = first_row
            .first()
            .and_then(CellText::symbol)
            .filter(|symbol| *symbol == code_panel::RAIL)
            .map_or(0, |_| usize::from(TEXT_INSET));
        Some(Selection::new(
            CellPos::new(self.area.y + first as u16, self.area.x + start as u16),
            CellPos::new(self.area.y + last as u16, self.area.x + last_col as u16),
        ))
    }

    /// The last code-text column on a row, ignoring the rail, the padding and
    /// the panel fill. `None` means the row has no code text at all.
    fn row_code_end(&self, index: usize) -> Option<usize> {
        let row = self.rows.get(index)?;
        char_spans(row)
            .into_iter()
            .filter(|(col, _, symbol)| {
                *col >= usize::from(TEXT_INSET) && symbol.chars().any(|ch| !ch.is_whitespace())
            })
            .map(|(col, width, _)| col + width - 1)
            .max()
    }

    /// The whole visible line under a triple click, ignoring block ranges.
    pub fn line_selection(&self, pos: CellPos) -> Option<Selection> {
        let index = self.row_index(pos.row)?;
        let row = self.rows.get(index)?;
        let code = self.code_rows.get(&index).copied();
        if code.is_some_and(|code| code.label) {
            return None;
        }
        let start = if code.is_some() {
            usize::from(TEXT_INSET)
        } else if row.first().and_then(CellText::symbol) == Some("┃") {
            usize::from(PANEL_INSET)
        } else {
            0
        };
        let start = start.min(row.len().saturating_sub(1));
        Some(Selection::new(
            CellPos::new(pos.row, self.area.x + start as u16),
            CellPos::new(pos.row, self.area.x + row.len().saturating_sub(1) as u16),
        ))
    }

    fn row_is_blank(&self, index: usize) -> bool {
        let Some(row) = self.rows.get(index) else {
            return true;
        };
        let chrome = if row.first().and_then(CellText::symbol) == Some("┃") {
            usize::from(PANEL_INSET)
        } else {
            0
        };
        char_spans(row)
            .iter()
            .all(|(col, _, symbol)| *col < chrome || symbol.chars().all(char::is_whitespace))
    }

    /// Paint the selection background over the cells under `selection`. A wide
    /// glyph is painted by its span, so both of its columns are highlighted.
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
        if self.code_rows.get(&index).is_some_and(|code| code.label) {
            return None;
        }
        let mut from = if index == first {
            self.column_offset(start.col)
        } else {
            0
        };
        let to = if index == last {
            self.column_offset(end.col).saturating_add(1)
        } else {
            row.len()
        };
        if self.code_rows.contains_key(&index) {
            // A code row starts with a rail and one padding cell. Keep them out
            // even when the selection begins at the panel edge or spans into
            // the row from prose above.
            from = from.max(usize::from(TEXT_INSET));
        } else if from == 0 && row.first().and_then(CellText::symbol) == Some("┃") {
            // A row drawn with the user-panel rail starts with chrome, not text.
            // Skipping it on every row keeps a multi-row selection from copying
            // a column of `┃` when the selection touches the panel edge.
            from = usize::from(PANEL_INSET).min(to);
        }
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
    pub fn new(
        messages: &'a MessageList,
        activities: &'a RefCell<HashMap<usize, TurnActivity>>,
        shell_blocks: &'a RefCell<HashMap<usize, crate::shell_block::ShellBlock>>,
        activity_areas: &'a RefCell<HashMap<usize, crate::activity::ActivityArea>>,
        snapshot: &'a RefCell<TranscriptSnapshot>,
        theme: Theme,
        user_rail: ratatui::style::Color,
    ) -> Self {
        Self {
            messages,
            activities,
            shell_blocks,
            activity_areas,
            snapshot,
            theme,
            user_rail,
            cache: std::cell::RefCell::new(HashMap::new()),
        }
    }

    fn block_height(&self, index: usize, block: &ContentBlock, width: u16) -> u16 {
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
            if let Some(shell) = self.shell_blocks.borrow().get(&index) {
                crate::shell_block::render(shell, rect, buf, skip, self.theme);
                continue;
            }
            if let Some(activity) = self.activities.borrow().get(&index) {
                let area = crate::activity::render(activity, rect, buf, skip, self.theme);
                self.activity_areas.borrow_mut().insert(index, area);
                continue;
            }
            match block {
                ContentBlock::Message { role, content } => {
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
                    );
                    for (row, kind) in rows {
                        if row >= area.y && row < area.bottom() {
                            code_rows.insert(usize::from(row - area.y), kind);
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
        snapshot.blocks = blocks;
        snapshot.code_rows = code_rows;
        *self.snapshot.borrow_mut() = snapshot;
    }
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
    let code_rows =
        code_rows_for_message(content, role, text_width, rect, skip, text_start, panel_seq);
    let text_x = if role == Role::User {
        rect.x.saturating_add(PANEL_INSET)
    } else {
        rect.x
    };

    if role == Role::User {
        // A panel only for the user's own message, like OpenCode. The accent
        // rail sits on the panel edge, not on every block.
        let style = Style::default().bg(theme.element_bg);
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

/// Map the rendered code-panel lines of an assistant message onto screen rows,
/// so the selection snapshot can tell code text from its chrome. Prose wraps,
/// but a code line is clipped to one row; the cumulative wrapped height still
/// gives the correct row for either.
fn code_rows_for_message(
    content: &Text,
    role: Role,
    text_width: u16,
    rect: Rect,
    skip: u16,
    text_start: u16,
    panel_seq: &mut usize,
) -> Vec<(u16, CodeRow)> {
    if role != Role::Assistant || rect.height == 0 {
        return Vec::new();
    }
    let width = text_width.max(1);
    let mut wrapped = text_start;
    let mut current_panel: Option<usize> = None;
    let mut rows = Vec::new();
    for line in &content.lines {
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
        if let Some(panel) = current_panel {
            let label = matches!(kind, Some(code_panel::LineKind::Label));
            for offset in 0..height {
                let content_row = wrapped.saturating_add(offset);
                if content_row >= skip && content_row < skip.saturating_add(rect.height) {
                    rows.push((
                        rect.y + content_row.saturating_sub(skip),
                        CodeRow { panel, label },
                    ));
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
        messages.push(Message::styled(Role::Assistant, content));
        let activities = RefCell::new(HashMap::new());
        let shell_blocks = RefCell::new(HashMap::new());
        let activity_areas = RefCell::new(HashMap::new());
        let snapshot = RefCell::new(TranscriptSnapshot::default());
        let transcript = Transcript::new(
            &messages,
            &activities,
            &shell_blocks,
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
        let snapshot = snapshot(&["┃ hello there"], 20);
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
        // Two rendered blocks. The first includes the user panel's blank
        // padding rows, which must not become empty lines in the copy.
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
}
