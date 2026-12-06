//! A deliberately small markdown view for assistant prose.
//!
//! Paragraphs keep intron's existing inline treatment: fenced code gets the
//! code panel colour, headings are bold primary, inline code is green and
//! emphasis markers are removed. GFM tables are laid out here rather than shown
//! as literal pipe lines. The transcript rebuilds the assistant block at most
//! once per frame, so a table appears as soon as its header and delimiter rows
//! arrive and then grows row by row as tokens stream in.
//!
//! Column widths are recomputed from the current rows on every render. When
//! the natural widths fit, they are used as-is; otherwise the available content
//! width is shared in proportion to each column's demand, with a floor so a
//! column always has a few cells. Cells wrap onto as many lines as they need,
//! preserving inline spans and per-line alignment, and every visual row grows
//! to its tallest cell so the borders stay aligned. Wide graphemes are never
//! split. There is no background panel behind a table.

use intron_core::table::TableBorderStyle;
use promptui_core::theme::Theme;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Border and spacing options for a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableStyle {
    pub border: TableBorderStyle,
    /// Spaces of padding on each side of a cell.
    pub padding: usize,
}

impl Default for TableStyle {
    fn default() -> Self {
        Self {
            border: TableBorderStyle::default(),
            padding: 1,
        }
    }
}

/// The eleven glyphs of one box-drawing set. Header and body can use different
/// sets, which is how [`TableBorderStyle::Mixed`] draws a heavy header over a
/// light body.
#[derive(Debug, Clone, Copy)]
struct BoxGlyphs {
    top_left: char,
    top_tee: char,
    top_right: char,
    horizontal: char,
    vertical: char,
    left_tee: char,
    cross: char,
    right_tee: char,
    bottom_left: char,
    bottom_tee: char,
    bottom_right: char,
}

const LIGHT: BoxGlyphs = BoxGlyphs {
    top_left: '┌',
    top_tee: '┬',
    top_right: '┐',
    horizontal: '─',
    vertical: '│',
    left_tee: '├',
    cross: '┼',
    right_tee: '┤',
    bottom_left: '└',
    bottom_tee: '┴',
    bottom_right: '┘',
};

const ROUNDED: BoxGlyphs = BoxGlyphs {
    top_left: '╭',
    top_right: '╮',
    bottom_left: '╰',
    bottom_right: '╯',
    ..LIGHT
};

const HEAVY: BoxGlyphs = BoxGlyphs {
    top_left: '┏',
    top_tee: '┳',
    top_right: '┓',
    horizontal: '━',
    vertical: '┃',
    left_tee: '┣',
    cross: '╋',
    right_tee: '┫',
    bottom_left: '┗',
    bottom_tee: '┻',
    bottom_right: '┛',
};

const DOUBLE: BoxGlyphs = BoxGlyphs {
    top_left: '╔',
    top_tee: '╦',
    top_right: '╗',
    horizontal: '═',
    vertical: '║',
    left_tee: '╠',
    cross: '╬',
    right_tee: '╣',
    bottom_left: '╚',
    bottom_tee: '╩',
    bottom_right: '╝',
};

const ASCII: BoxGlyphs = BoxGlyphs {
    top_left: '+',
    top_tee: '+',
    top_right: '+',
    horizontal: '-',
    vertical: '|',
    left_tee: '+',
    cross: '+',
    right_tee: '+',
    bottom_left: '+',
    bottom_tee: '+',
    bottom_right: '+',
};

struct TableBorders {
    header: BoxGlyphs,
    body: BoxGlyphs,
    outer_top: bool,
    outer_bottom: bool,
    /// Draw column separators and outer verticals. Without them, columns are
    /// separated by two spaces.
    separators: bool,
    /// Draw the header rule across the whole table instead of per column.
    solid_header_rule: bool,
}

fn borders(style: TableBorderStyle) -> TableBorders {
    match style {
        TableBorderStyle::Light => TableBorders {
            header: LIGHT,
            body: LIGHT,
            outer_top: true,
            outer_bottom: true,
            separators: true,
            solid_header_rule: false,
        },
        TableBorderStyle::Rounded => TableBorders {
            header: ROUNDED,
            body: ROUNDED,
            outer_top: true,
            outer_bottom: true,
            separators: true,
            solid_header_rule: false,
        },
        TableBorderStyle::Heavy => TableBorders {
            header: HEAVY,
            body: HEAVY,
            outer_top: true,
            outer_bottom: true,
            separators: true,
            solid_header_rule: false,
        },
        TableBorderStyle::Double => TableBorders {
            header: DOUBLE,
            body: DOUBLE,
            outer_top: true,
            outer_bottom: true,
            separators: true,
            solid_header_rule: false,
        },
        TableBorderStyle::Mixed => TableBorders {
            header: HEAVY,
            body: LIGHT,
            outer_top: true,
            outer_bottom: true,
            separators: true,
            solid_header_rule: false,
        },
        TableBorderStyle::Minimal => TableBorders {
            header: LIGHT,
            body: LIGHT,
            outer_top: false,
            outer_bottom: false,
            separators: false,
            solid_header_rule: true,
        },
        TableBorderStyle::Ascii => TableBorders {
            header: ASCII,
            body: ASCII,
            outer_top: true,
            outer_bottom: true,
            separators: true,
            solid_header_rule: false,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellAlign {
    Left,
    Center,
    Right,
}

struct ParsedTable {
    headers: Vec<String>,
    alignments: Vec<CellAlign>,
    rows: Vec<Vec<String>>,
}

/// Render assistant prose. `width` is the content width the transcript will
/// give the block; table layout never emits a wider line.
pub fn markdown_text(
    text: &str,
    theme: Theme,
    width: u16,
    table_style: TableStyle,
) -> Text<'static> {
    let mut lines = Vec::new();
    let raw: Vec<&str> = text.lines().collect();
    let mut in_code = false;
    let mut code_lines: Vec<String> = Vec::new();
    let mut code_language: Option<String> = None;
    let mut index = 0;
    while index < raw.len() {
        let line = raw[index];
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if in_code {
                flush_code(&mut lines, &code_lines, width, theme, code_language.take());
                code_lines.clear();
                in_code = false;
            } else {
                in_code = true;
                code_language = trimmed
                    .strip_prefix("```")
                    .map(str::trim)
                    .filter(|language| !language.is_empty())
                    .map(str::to_string);
            }
            index += 1;
            continue;
        }
        if in_code {
            code_lines.push(line.to_string());
            index += 1;
            continue;
        }
        if let Some((table, next)) = parse_table(&raw, index) {
            lines.extend(layout_table(&table, width, table_style, theme));
            index = next;
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("### ") {
            lines.push(heading_line(heading, theme));
            index += 1;
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("## ") {
            lines.push(heading_line(heading, theme));
            index += 1;
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("# ") {
            lines.push(heading_line(heading, theme));
            index += 1;
            continue;
        }
        lines.push(Line::from(inline_spans(
            line,
            Style::default().fg(theme.text),
            Style::default().fg(theme.success),
        )));
        index += 1;
    }
    if in_code {
        flush_code(&mut lines, &code_lines, width, theme, code_language.take());
    }
    Text::from(lines)
}

/// A code panel is a different nuance from the user's message panel: a dark
/// blue-grey surface with a blue border and green code.
const CODE_BG: Color = Color::Rgb(16, 20, 26);
/// Leave a small gap before the scrollbar.
const CODE_RIGHT_GAP: u16 = 2;

/// Draw a fenced code block as a bordered panel. An unclosed fence renders the
/// lines seen so far, so the panel grows while the reply streams.
fn flush_code(
    lines: &mut Vec<Line<'static>>,
    code: &[String],
    width: u16,
    theme: Theme,
    language: Option<String>,
) {
    let box_width = width.saturating_sub(CODE_RIGHT_GAP).max(4);
    let inner = usize::from(box_width.saturating_sub(4));
    let border = Style::default().fg(theme.secondary).bg(CODE_BG);
    let text_style = Style::default().fg(theme.success).bg(CODE_BG);

    let label = language
        .map(|language| format!(" {language} "))
        .unwrap_or_default();
    let label_width = label.width();
    let mut top = vec![Span::styled("╭", border)];
    if label.is_empty() || label_width + 3 > usize::from(box_width) {
        top.push(Span::styled(
            "─".repeat(usize::from(box_width.saturating_sub(2))),
            border,
        ));
    } else {
        top.push(Span::styled("─", border));
        top.push(Span::styled(
            label,
            Style::default().fg(theme.text_muted).bg(CODE_BG),
        ));
        top.push(Span::styled(
            "─".repeat(usize::from(box_width) - 3 - label_width),
            border,
        ));
    }
    top.push(Span::styled("╮", border));
    lines.push(Line::from(top));

    if code.is_empty() {
        lines.push(code_line("", inner, border, text_style));
    } else {
        for line in code {
            lines.push(code_line(line, inner, border, text_style));
        }
    }

    let mut bottom = vec![Span::styled("╰", border)];
    bottom.push(Span::styled(
        "─".repeat(usize::from(box_width.saturating_sub(2))),
        border,
    ));
    bottom.push(Span::styled("╯", border));
    lines.push(Line::from(bottom));
}

fn code_line(text: &str, inner: usize, border: Style, text_style: Style) -> Line<'static> {
    let clipped = crate::truncate_width(text, inner);
    let padding = inner.saturating_sub(clipped.width());
    Line::from(vec![
        Span::styled("│ ", border),
        Span::styled(clipped, text_style),
        Span::styled(" ".repeat(padding), text_style),
        Span::styled(" │", border),
    ])
}

fn heading_line(text: &str, theme: Theme) -> Line<'static> {
    Line::from(Span::styled(
        text.to_string(),
        Style::default()
            .fg(theme.primary)
            .add_modifier(Modifier::BOLD),
    ))
}

/// Split a line into styled spans, keeping the existing inline-code and
/// emphasis-marker removal rules.
fn inline_spans(text: &str, base: Style, code: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (index, part) in text.split('`').enumerate() {
        if part.is_empty() {
            continue;
        }
        if index % 2 == 1 {
            spans.push(Span::styled(part.to_string(), code));
        } else {
            spans.push(Span::styled(part.replace("**", "").replace("__", ""), base));
        }
    }
    spans
}

/// Parse a GFM table starting at `start`, returning the table and the index of
/// the first line after it.
fn parse_table(lines: &[&str], start: usize) -> Option<(ParsedTable, usize)> {
    let header = split_row(lines.get(start)?)?;
    let delimiter = split_row(lines.get(start + 1)?)?;
    if header.is_empty() || delimiter.len() != header.len() {
        return None;
    }
    let mut alignments = Vec::with_capacity(delimiter.len());
    for cell in &delimiter {
        alignments.push(parse_alignment(cell)?);
    }
    let mut rows = Vec::new();
    let mut index = start + 2;
    while let Some(line) = lines.get(index) {
        if line.trim().is_empty() || line.trim_start().starts_with("```") {
            break;
        }
        // A line without a pipe ends the table. An incomplete last row (the
        // streaming prefix) still has a pipe, so it is included with the cells
        // parsed so far.
        let Some(cells) = split_row(line) else {
            break;
        };
        let mut row = cells;
        row.resize(header.len(), String::new());
        row.truncate(header.len());
        rows.push(row);
        index += 1;
    }
    Some((
        ParsedTable {
            headers: header,
            alignments,
            rows,
        },
        index,
    ))
}

/// Split a table row on pipes outside inline code and escaped pipes. Returns
/// `None` when the line has no plausible pipe structure.
fn split_row(line: &str) -> Option<Vec<String>> {
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut in_code = false;
    let mut saw_pipe = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '`' => {
                in_code = !in_code;
                current.push(ch);
            }
            '\\' if chars.peek() == Some(&'|') => {
                chars.next();
                current.push('|');
            }
            '|' if !in_code => {
                saw_pipe = true;
                cells.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    if !saw_pipe {
        return None;
    }
    cells.push(current);
    if cells.first().is_some_and(|cell| cell.trim().is_empty()) {
        cells.remove(0);
    }
    if cells.last().is_some_and(|cell| cell.trim().is_empty()) {
        cells.pop();
    }
    if cells.is_empty() {
        return None;
    }
    Some(
        cells
            .into_iter()
            .map(|cell| cell.trim().to_string())
            .collect(),
    )
}

fn parse_alignment(cell: &str) -> Option<CellAlign> {
    let trimmed = cell.trim();
    let left = trimmed.starts_with(':');
    let right = trimmed.ends_with(':');
    let inner = trimmed.trim_matches(':');
    if inner.is_empty() || !inner.chars().all(|ch| ch == '-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => CellAlign::Center,
        (false, true) => CellAlign::Right,
        _ => CellAlign::Left,
    })
}

fn layout_table(
    table: &ParsedTable,
    width: u16,
    style: TableStyle,
    theme: Theme,
) -> Vec<Line<'static>> {
    let columns = table.headers.len();
    if columns == 0 {
        return Vec::new();
    }
    let available = (width as usize).max(1);

    let header_style = Style::default().fg(theme.text).add_modifier(Modifier::BOLD);
    let code_style = Style::default().fg(theme.success);
    let header_code_style = Style::default()
        .fg(theme.success)
        .add_modifier(Modifier::BOLD);
    let text_style = Style::default().fg(theme.text);

    let headers: Vec<Vec<Span<'static>>> = table
        .headers
        .iter()
        .map(|cell| inline_spans(cell, header_style, header_code_style))
        .collect();
    let rows: Vec<Vec<Vec<Span<'static>>>> = table
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| inline_spans(cell, text_style, code_style))
                .collect()
        })
        .collect();

    let glyphs = borders(style.border);
    let (padding, gap) = choose_chrome(glyphs.separators, columns, available, style.padding);
    let chrome = chrome_width(columns, padding, gap, glyphs.separators);
    let budget = available.saturating_sub(chrome);
    let (demands, glyph_floors, word_floors) = column_demands(&headers, &rows);
    let widths = allocate_widths(&demands, &glyph_floors, &word_floors, budget);
    let total_width = chrome + widths.iter().sum::<usize>();

    let segment_width = |index: usize| widths.get(index).copied().unwrap_or(0) + padding * 2;
    let mut lines = Vec::new();

    if glyphs.outer_top {
        let mut spans = vec![border_span(theme, glyphs.header.top_left)];
        for index in 0..columns {
            spans.push(border_run(
                theme,
                glyphs.header.horizontal,
                segment_width(index),
            ));
            let join = if index + 1 == columns {
                glyphs.header.top_right
            } else {
                glyphs.header.top_tee
            };
            spans.push(border_span(theme, join));
        }
        lines.push(Line::from(spans));
    }

    lines.extend(table_row(
        &headers,
        &widths,
        &table.alignments,
        padding,
        gap,
        header_style,
        &glyphs,
        glyphs.header.vertical,
        theme,
    ));

    if glyphs.solid_header_rule {
        lines.push(Line::from(border_run(
            theme,
            glyphs.header.horizontal,
            total_width,
        )));
    } else {
        let mut spans = vec![border_span(theme, glyphs.header.left_tee)];
        for index in 0..columns {
            spans.push(border_run(
                theme,
                glyphs.header.horizontal,
                segment_width(index),
            ));
            let join = if index + 1 == columns {
                glyphs.header.right_tee
            } else {
                glyphs.header.cross
            };
            spans.push(border_span(theme, join));
        }
        lines.push(Line::from(spans));
    }

    for row in &rows {
        lines.extend(table_row(
            row,
            &widths,
            &table.alignments,
            padding,
            gap,
            text_style,
            &glyphs,
            glyphs.body.vertical,
            theme,
        ));
    }

    if glyphs.outer_bottom {
        let mut spans = vec![border_span(theme, glyphs.body.bottom_left)];
        for index in 0..columns {
            spans.push(border_run(
                theme,
                glyphs.body.horizontal,
                segment_width(index),
            ));
            let join = if index + 1 == columns {
                glyphs.body.bottom_right
            } else {
                glyphs.body.bottom_tee
            };
            spans.push(border_span(theme, join));
        }
        lines.push(Line::from(spans));
    }

    if total_width > available {
        lines
            .into_iter()
            .map(|line| clamp_line(line, available))
            .collect()
    } else {
        lines
    }
}

fn choose_chrome(
    separators: bool,
    columns: usize,
    available: usize,
    default_padding: usize,
) -> (usize, usize) {
    // Prefer the requested padding and, for the separator-less minimal style,
    // two spaces between columns. Give both up before a table is allowed to
    // exceed the content width or to squeeze a column below one cell.
    let gaps: &[usize] = if separators { &[0] } else { &[2, 1, 0] };
    for padding in (0..=default_padding).rev() {
        for &gap in gaps {
            let chrome = chrome_width(columns, padding, gap, separators);
            if available >= chrome.saturating_add(columns) {
                return (padding, gap);
            }
        }
    }
    (0, 0)
}

fn chrome_width(columns: usize, padding: usize, gap: usize, separators: bool) -> usize {
    let padding = columns.saturating_mul(padding.saturating_mul(2));
    if separators {
        padding.saturating_add(columns.saturating_add(1))
    } else {
        padding.saturating_add(columns.saturating_sub(1).saturating_mul(gap))
    }
}

/// The natural width of each column, the widest single grapheme in it, and its
/// longest word. A column can never be narrower than a grapheme it contains
/// without splitting that grapheme, and it prefers to keep whole words intact.
fn column_demands(
    headers: &[Vec<Span<'static>>],
    rows: &[Vec<Vec<Span<'static>>>],
) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
    let columns = headers.len();
    let mut demands = vec![1usize; columns];
    let mut glyph_floors = vec![1usize; columns];
    let mut word_floors = vec![1usize; columns];
    let mut observe = |cells: &[Vec<Span<'static>>]| {
        for (index, cell) in cells.iter().enumerate().take(columns) {
            demands[index] = demands[index].max(spans_width(cell));
            glyph_floors[index] = glyph_floors[index].max(max_grapheme_width(cell));
            word_floors[index] = word_floors[index].max(longest_word_width(cell));
        }
    };
    observe(headers);
    for row in rows {
        observe(row);
    }
    (demands, glyph_floors, word_floors)
}

fn longest_word_width(spans: &[Span<'static>]) -> usize {
    let text: String = spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    text.split_whitespace()
        .map(|word| word.width())
        .max()
        .unwrap_or(1)
        .max(1)
}

fn max_grapheme_width(spans: &[Span<'static>]) -> usize {
    spans
        .iter()
        .flat_map(|span| {
            span.content
                .graphemes(true)
                .map(|grapheme| grapheme.width())
        })
        .max()
        .unwrap_or(1)
        .max(1)
}

/// Share `budget` cells between columns. Natural widths are kept when they fit;
/// otherwise the width is distributed proportionally to demand above a floor.
/// The floor preference is whole words, then three cells, then one, then a
/// single cell as a last resort.
fn allocate_widths(
    demands: &[usize],
    glyph_floors: &[usize],
    word_floors: &[usize],
    budget: usize,
) -> Vec<usize> {
    if demands.iter().sum::<usize>() <= budget {
        return demands.to_vec();
    }
    let words: Vec<usize> = demands
        .iter()
        .zip(glyph_floors)
        .zip(word_floors)
        .map(|((demand, glyph), word)| (*demand).min((*word).max(*glyph).max(1)))
        .collect();
    if words.iter().sum::<usize>() <= budget {
        return distribute_widths(demands, &words, budget);
    }
    let preferred: Vec<usize> = demands
        .iter()
        .zip(glyph_floors)
        .map(|(demand, glyph)| (*demand).min((*glyph).max(3)))
        .collect();
    let floors = if preferred.iter().sum::<usize>() <= budget {
        preferred
    } else {
        let minimal: Vec<usize> = demands
            .iter()
            .zip(glyph_floors)
            .map(|(demand, glyph)| (*demand).min((*glyph).max(1)))
            .collect();
        if minimal.iter().sum::<usize>() <= budget {
            minimal
        } else {
            vec![1; demands.len()]
        }
    };
    distribute_widths(demands, &floors, budget)
}

fn distribute_widths(demands: &[usize], floors: &[usize], budget: usize) -> Vec<usize> {
    let mut widths = floors.to_vec();
    let used: usize = floors.iter().sum();
    if used >= budget {
        return widths;
    }
    let remaining = budget - used;
    let weights: Vec<usize> = demands
        .iter()
        .zip(floors)
        .map(|(demand, floor)| demand.saturating_sub(*floor))
        .collect();
    let weight_sum: usize = weights.iter().sum();
    if weight_sum == 0 {
        return widths;
    }
    let mut remainders = Vec::with_capacity(widths.len());
    let mut allocated = 0;
    for (index, weight) in weights.iter().enumerate() {
        let numerator = weight.saturating_mul(remaining);
        let share = numerator / weight_sum;
        widths[index] = widths[index].saturating_add(share);
        allocated += share;
        remainders.push((numerator % weight_sum, index));
    }
    remainders.sort_by(|left, right| right.0.cmp(&left.0).then(left.1.cmp(&right.1)));
    for &(_, index) in remainders.iter().take(remaining - allocated) {
        widths[index] = widths[index].saturating_add(1);
    }
    widths
}

#[derive(Debug, Clone)]
struct StyledGrapheme {
    text: String,
    width: usize,
    style: Style,
}

/// Wrap a cell to `width` cells over as many lines as it needs. Spaces are
/// preferred break points; a word wider than the column is broken between
/// graphemes. Styles are carried onto every line.
fn wrap_spans(spans: &[Span<'static>], width: usize) -> Vec<Vec<Span<'static>>> {
    let width = width.max(1);
    let graphemes: Vec<StyledGrapheme> = spans
        .iter()
        .flat_map(|span| {
            span.content
                .graphemes(true)
                .map(|grapheme| StyledGrapheme {
                    text: grapheme.to_string(),
                    width: grapheme.width(),
                    style: span.style,
                })
                .collect::<Vec<_>>()
        })
        .collect();
    if graphemes.is_empty() {
        return vec![Vec::new()];
    }

    // Whitespace runs separate words and are re-inserted as a single space.
    let mut words: Vec<Vec<StyledGrapheme>> = Vec::new();
    let mut word: Vec<StyledGrapheme> = Vec::new();
    for grapheme in graphemes {
        if grapheme.text.chars().all(char::is_whitespace) {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
        } else {
            word.push(grapheme);
        }
    }
    if !word.is_empty() {
        words.push(word);
    }

    let mut lines: Vec<Vec<StyledGrapheme>> = Vec::new();
    let mut line: Vec<StyledGrapheme> = Vec::new();
    let mut line_width = 0usize;
    for word in words {
        let word_width: usize = word.iter().map(|grapheme| grapheme.width).sum();
        if !line.is_empty() {
            if line_width + 1 + word_width <= width {
                let style = word
                    .first()
                    .map(|grapheme| grapheme.style)
                    .unwrap_or_default();
                line.push(StyledGrapheme {
                    text: " ".to_string(),
                    width: 1,
                    style,
                });
                line_width += 1;
            } else {
                lines.push(std::mem::take(&mut line));
                line_width = 0;
            }
        }
        if word_width <= width {
            line.extend(word);
            line_width += word_width;
        } else {
            for grapheme in word {
                let grapheme_width = grapheme.width;
                if line_width + grapheme_width > width && !line.is_empty() {
                    lines.push(std::mem::take(&mut line));
                    line_width = 0;
                }
                line.push(grapheme);
                line_width += grapheme_width;
            }
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines.into_iter().map(coalesce_spans).collect()
}

fn coalesce_spans(graphemes: Vec<StyledGrapheme>) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for grapheme in graphemes {
        if let Some(last) = spans.last_mut()
            && last.style == grapheme.style
        {
            last.content.to_mut().push_str(&grapheme.text);
            continue;
        }
        spans.push(Span::styled(grapheme.text, grapheme.style));
    }
    spans
}

#[allow(clippy::too_many_arguments)]
fn table_row(
    cells: &[Vec<Span<'static>>],
    widths: &[usize],
    alignments: &[CellAlign],
    padding: usize,
    gap: usize,
    base: Style,
    glyphs: &TableBorders,
    vertical: char,
    theme: Theme,
) -> Vec<Line<'static>> {
    let columns = widths.len();
    let wrapped: Vec<Vec<Vec<Span<'static>>>> = widths
        .iter()
        .enumerate()
        .map(|(index, &width)| {
            let content = cells.get(index).map(Vec::as_slice).unwrap_or(&[]);
            wrap_spans(content, width)
        })
        .collect();
    let height = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);

    (0..height)
        .map(|line_index| {
            let mut spans = Vec::new();
            if glyphs.separators {
                spans.push(border_span(theme, vertical));
            }
            for (index, &width) in widths.iter().enumerate() {
                let content = wrapped
                    .get(index)
                    .and_then(|lines| lines.get(line_index))
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let content_width = spans_width(content);
                let remaining = width.saturating_sub(content_width);
                let alignment = alignments.get(index).copied().unwrap_or(CellAlign::Left);
                let (left, right) = alignment_padding(remaining, alignment);
                if padding > 0 {
                    spans.push(Span::styled(" ".repeat(padding), base));
                }
                if left > 0 {
                    spans.push(Span::styled(" ".repeat(left), base));
                }
                spans.extend(content.iter().cloned());
                if right > 0 {
                    spans.push(Span::styled(" ".repeat(right), base));
                }
                if padding > 0 {
                    spans.push(Span::styled(" ".repeat(padding), base));
                }
                if index + 1 < columns {
                    if glyphs.separators {
                        spans.push(border_span(theme, vertical));
                    } else if gap > 0 {
                        spans.push(Span::styled(" ".repeat(gap), base));
                    }
                }
            }
            if glyphs.separators {
                spans.push(border_span(theme, vertical));
            }
            Line::from(spans)
        })
        .collect()
}

fn alignment_padding(remaining: usize, alignment: CellAlign) -> (usize, usize) {
    match alignment {
        CellAlign::Right => (remaining, 0),
        CellAlign::Center => (remaining / 2, remaining - remaining / 2),
        CellAlign::Left => (0, remaining),
    }
}

fn border_span(theme: Theme, glyph: char) -> Span<'static> {
    // Table rules use the palette's blue (`secondary`), like the code panel.
    // The darker neutral border disappears against the transparent transcript.
    Span::styled(glyph.to_string(), Style::default().fg(theme.secondary))
}

fn border_run(theme: Theme, glyph: char, count: usize) -> Span<'static> {
    Span::styled(
        glyph.to_string().repeat(count),
        Style::default().fg(theme.secondary),
    )
}

fn spans_width(spans: &[Span<'static>]) -> usize {
    spans.iter().map(|span| span.content.as_ref().width()).sum()
}

/// Hard-cut a rendered line to the content width. This only matters when the
/// table has more columns than the terminal has cells; normal tables fit
/// because their columns were allocated above.
fn clamp_line(line: Line<'static>, max: usize) -> Line<'static> {
    let mut out = Vec::new();
    let mut used = 0;
    for span in line.spans {
        let mut text = String::new();
        for grapheme in span.content.graphemes(true) {
            let width = grapheme.width();
            if used + width > max {
                return Line::from(out);
            }
            text.push_str(grapheme);
            used += width;
        }
        out.push(Span::styled(text, span.style));
    }
    Line::from(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme() -> Theme {
        Theme::default()
    }

    fn render(text: &str, width: u16, border: TableBorderStyle) -> Vec<String> {
        let style = TableStyle { border, padding: 1 };
        plain_lines(&markdown_text(text, theme(), width, style))
    }

    fn plain_lines(text: &Text<'static>) -> Vec<String> {
        text.lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    fn table_text() -> &'static str {
        "| A | B |\n| --- | --- |\n| 1 | 2 |"
    }

    #[test]
    fn default_border_is_rounded() {
        assert_eq!(TableStyle::default().border, TableBorderStyle::Rounded);
    }

    #[test]
    fn every_border_style_renders_exact_lines() {
        assert_eq!(
            render(table_text(), 80, TableBorderStyle::Light),
            [
                "┌───┬───┐",
                "│ A │ B │",
                "├───┼───┤",
                "│ 1 │ 2 │",
                "└───┴───┘",
            ]
        );
        assert_eq!(
            render(table_text(), 80, TableBorderStyle::Rounded),
            [
                "╭───┬───╮",
                "│ A │ B │",
                "├───┼───┤",
                "│ 1 │ 2 │",
                "╰───┴───╯",
            ]
        );
        assert_eq!(
            render(table_text(), 80, TableBorderStyle::Heavy),
            [
                "┏━━━┳━━━┓",
                "┃ A ┃ B ┃",
                "┣━━━╋━━━┫",
                "┃ 1 ┃ 2 ┃",
                "┗━━━┻━━━┛",
            ]
        );
        assert_eq!(
            render(table_text(), 80, TableBorderStyle::Double),
            [
                "╔═══╦═══╗",
                "║ A ║ B ║",
                "╠═══╬═══╣",
                "║ 1 ║ 2 ║",
                "╚═══╩═══╝",
            ]
        );
        assert_eq!(
            render(table_text(), 80, TableBorderStyle::Mixed),
            [
                "┏━━━┳━━━┓",
                "┃ A ┃ B ┃",
                "┣━━━╋━━━┫",
                "│ 1 │ 2 │",
                "└───┴───┘",
            ]
        );
        assert_eq!(
            render(table_text(), 80, TableBorderStyle::Minimal),
            [" A    B ", "────────", " 1    2 "]
        );
        assert_eq!(
            render(table_text(), 80, TableBorderStyle::Ascii),
            [
                "+---+---+",
                "| A | B |",
                "+---+---+",
                "| 1 | 2 |",
                "+---+---+",
            ]
        );
    }

    #[test]
    fn alignment_is_honoured_per_column() {
        let text = "| Left | Center | Right |\n| :--- | :---: | ---: |\n| a | b | c |";
        let lines = render(text, 80, TableBorderStyle::Light);
        assert_eq!(lines[3], "│ a    │   b    │     c │");
    }

    #[test]
    fn wide_combining_and_emoji_cells_keep_the_borders_aligned() {
        let text = "| Wide | Emoji | Combine |\n| --- | --- | --- |\n| 世界 | 👍 | e\u{301} |";
        let lines = render(text, 80, TableBorderStyle::Light);
        let width = lines[0].width();
        for line in &lines {
            assert_eq!(line.width(), width, "misaligned line: {line:?}");
        }
        assert_eq!(lines[3], "│ 世界 │ 👍    │ e\u{301}       │");
    }

    #[test]
    fn a_long_cell_wraps_across_several_lines_without_truncation() {
        let text = "| ID | Role |\n| --- | --- |\n| ab | supervisor of the configuration subsystem and messages |";
        let lines = render(text, 40, TableBorderStyle::Light);
        assert!(
            lines.iter().all(|line| !line.contains('…')),
            "wrapping must not ellipsise: {lines:?}"
        );
        let body = &lines[3..lines.len() - 1];
        assert!(body.len() >= 2, "expected a wrapped role: {lines:?}");
        let joined = body.join(" ");
        for word in ["supervisor", "configuration", "subsystem", "messages"] {
            assert!(joined.contains(word), "missing {word:?} in {lines:?}");
        }
        for line in &lines {
            assert!(
                line.width() <= 40,
                "line is {} cells wide, limit 40: {line:?}",
                line.width()
            );
        }
    }

    #[test]
    fn every_table_line_fits_the_available_width_at_80_40_and_20() {
        let text = "| crate | role | size | notes |\n| --- | --- | --- | --- |\n| intron-ui | renders tables that share the pane width | 3401 | wraps without ellipsis |";
        let styles = [
            TableBorderStyle::Light,
            TableBorderStyle::Rounded,
            TableBorderStyle::Heavy,
            TableBorderStyle::Double,
            TableBorderStyle::Mixed,
            TableBorderStyle::Minimal,
            TableBorderStyle::Ascii,
        ];
        for width in [80u16, 40, 20] {
            for border in styles {
                let lines = render(text, width, border);
                assert!(!lines.is_empty(), "no table at {width} {border:?}");
                for line in &lines {
                    assert!(
                        line.width() <= usize::from(width),
                        "{border:?} at {width}: line is {} cells wide: {line:?}",
                        line.width()
                    );
                }
                assert!(
                    lines
                        .iter()
                        .any(|line| line.contains('━') || line.contains('─') || line.contains('-')),
                    "{border:?} at {width} lost its header rule: {lines:?}"
                );
            }
        }
    }

    #[test]
    fn a_tall_cell_pads_the_short_cells_and_keeps_the_borders_aligned() {
        let text = "| A | B | C |\n| --- | --- | --- |\n| alpha beta gamma delta | x | y |";
        let lines = render(text, 26, TableBorderStyle::Light);
        let body = &lines[3..lines.len() - 1];
        assert_eq!(body.len(), 2, "expected a two-line row: {lines:?}");
        let width = lines[0].width();
        for line in &lines {
            assert_eq!(line.width(), width, "misaligned line: {line:?}");
        }
        assert!(body[0].contains("alpha beta"), "{body:?}");
        assert!(body[1].contains("gamma delta"), "{body:?}");
        assert!(body[0].contains('x'), "{body:?}");
        assert!(body[0].contains('y'), "{body:?}");
        assert!(!body[1].contains('x'), "{body:?}");
        assert!(!body[1].contains('y'), "{body:?}");
    }

    #[test]
    fn alignment_holds_on_every_wrapped_line() {
        let text = "| L | C | R |\n| :--- | :---: | ---: |\n| aa bb | aa bb | aa bb |";
        let lines = render(text, 21, TableBorderStyle::Light);
        assert_eq!(
            lines,
            [
                "┌──────┬──────┬─────┐",
                "│ L    │  C   │   R │",
                "├──────┼──────┼─────┤",
                "│ aa   │  aa  │  aa │",
                "│ bb   │  bb  │  bb │",
                "└──────┴──────┴─────┘",
            ]
        );
    }

    #[test]
    fn wide_glyphs_wrap_without_being_split_or_overflowing() {
        let text = "| Glyph | Note |\n| --- | --- |\n| 世界世界世界 | ok |";
        let lines = render(text, 20, TableBorderStyle::Light);
        assert!(
            lines.iter().all(|line| !line.contains('…')),
            "wide glyphs must not be ellipsised: {lines:?}"
        );
        for line in &lines {
            assert!(
                line.width() <= 20,
                "line is {} cells wide, limit 20: {line:?}",
                line.width()
            );
        }
        let joined = lines.join("");
        assert_eq!(joined.matches('世').count(), 3, "{lines:?}");
        assert_eq!(joined.matches('界').count(), 3, "{lines:?}");
    }

    #[test]
    fn a_wide_glyph_is_never_split_by_truncation() {
        let text = "| Glyph |\n| --- |\n| 世界世界 |";
        let lines = render(text, 12, TableBorderStyle::Light);
        for line in &lines {
            assert!(line.width() <= 12, "too wide: {line:?}");
        }
        let body = &lines[3];
        assert!(body.contains('世'), "{body:?}");
        assert!(!body.contains('\u{200b}'));
    }

    #[test]
    fn a_table_grows_from_header_to_full_and_widens_when_a_longer_cell_arrives() {
        let style = TableStyle {
            border: TableBorderStyle::Light,
            padding: 1,
        };

        // Header alone is still prose.
        let header = plain_lines(&markdown_text("| Language | Files |", theme(), 80, style));
        assert_eq!(header, ["| Language | Files |"]);

        // Header + delimiter opens the frame with no body rows.
        let open = plain_lines(&markdown_text(
            "| Language | Files |\n| --- | --- |",
            theme(),
            80,
            style,
        ));
        assert_eq!(
            open,
            [
                "┌──────────┬───────┐",
                "│ Language │ Files │",
                "├──────────┼───────┤",
                "└──────────┴───────┘",
            ]
        );

        // A partial body row is included with the cells parsed so far.
        let partial = plain_lines(&markdown_text(
            "| Language | Files |\n| --- | --- |\n| Rust |",
            theme(),
            80,
            style,
        ));
        assert_eq!(partial[3], "│ Rust     │       │");

        // A longer cell in a later row widens the first column.
        let full = plain_lines(&markdown_text(
            "| Language | Files |\n| --- | --- |\n| Rust | 12 |\n| Scheme | 3 |",
            theme(),
            80,
            style,
        ));
        assert_eq!(
            full,
            [
                "┌──────────┬───────┐",
                "│ Language │ Files │",
                "├──────────┼───────┤",
                "│ Rust     │ 12    │",
                "│ Scheme   │ 3     │",
                "└──────────┴───────┘",
            ]
        );
    }

    #[test]
    fn code_fences_and_inline_code_are_not_tables() {
        let fenced = plain_lines(&markdown_text(
            "```\n| A | B |\n| --- | --- |\n| 1 | 2 |\n```",
            theme(),
            80,
            TableStyle::default(),
        ));
        assert!(fenced[0].starts_with('╭'), "{fenced:?}");
        assert!(fenced[1].contains("| A | B |"), "{fenced:?}");
        assert!(fenced.last().is_some_and(|line| line.starts_with('╰')));
        assert!(fenced.iter().all(|line| !line.contains('┬')));

        let inline = plain_lines(&markdown_text(
            "`| A | B |`\n`| --- | --- |`",
            theme(),
            80,
            TableStyle::default(),
        ));
        assert_eq!(inline, ["| A | B |", "| --- | --- |"]);
        assert!(inline.iter().all(|line| !line.contains('┌')));
    }

    #[test]
    fn a_malformed_delimiter_falls_back_to_literal_text() {
        let lines = plain_lines(&markdown_text(
            "| A | B |\n| nope | --- |\n| 1 | 2 |",
            theme(),
            80,
            TableStyle::default(),
        ));
        assert_eq!(lines, ["| A | B |", "| nope | --- |", "| 1 | 2 |"]);
        assert!(lines.iter().all(|line| !line.contains('┌')));

        let mismatched = plain_lines(&markdown_text(
            "| A | B |\n| --- |\n| 1 | 2 |",
            theme(),
            80,
            TableStyle::default(),
        ));
        assert_eq!(mismatched[0], "| A | B |");
    }

    #[test]
    fn one_line_without_a_pipe_ends_the_table() {
        let lines = plain_lines(&markdown_text(
            "| A | B |\n| --- | --- |\n| 1 | 2 |\ndone",
            theme(),
            80,
            TableStyle::default(),
        ));
        assert_eq!(lines[3], "│ 1 │ 2 │");
        assert_eq!(lines[5], "done");
    }

    #[test]
    fn a_second_table_after_prose_is_rendered_too() {
        let lines = plain_lines(&markdown_text(
            "intro\n\n| A |\n| --- |\n| 1 |\n\ntail",
            theme(),
            80,
            TableStyle::default(),
        ));
        assert_eq!(lines[0], "intro");
        assert!(lines[2].starts_with('╭'), "{lines:?}");
        assert_eq!(lines.last().map(String::as_str), Some("tail"));
    }

    #[test]
    fn a_code_fence_is_boxed_with_its_language_and_a_right_gap() {
        let lines = plain_lines(&markdown_text(
            "```rust\nfn main() {}\n```",
            theme(),
            20,
            TableStyle::default(),
        ));
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].contains("rust"), "{lines:?}");
        assert!(lines[1].starts_with("│ "), "{lines:?}");
        assert!(lines[1].contains("fn main"), "{lines:?}");
        assert!(lines[2].starts_with('╰'), "{lines:?}");
        for line in &lines {
            assert_eq!(line.width(), 18, "box is 20 - 2 cells wide: {line:?}");
        }
    }

    #[test]
    fn an_unclosed_code_fence_still_renders_and_grows() {
        let one = plain_lines(&markdown_text(
            "```\nalpha",
            theme(),
            30,
            TableStyle::default(),
        ));
        let two = plain_lines(&markdown_text(
            "```\nalpha\nbeta",
            theme(),
            30,
            TableStyle::default(),
        ));
        assert_eq!(one.len(), 3, "{one:?}");
        assert_eq!(two.len(), 4, "{two:?}");
        assert!(one.last().is_some_and(|line| line.starts_with('╰')));
        assert_eq!(one.last().map(|line| line.width()), Some(28));
    }

    #[test]
    fn long_code_lines_are_truncated_inside_the_box() {
        let lines = plain_lines(&markdown_text(
            "```\nxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n```",
            theme(),
            20,
            TableStyle::default(),
        ));
        assert!(lines[1].contains('…'), "{lines:?}");
        for line in &lines {
            assert!(line.width() <= 18, "{line:?}");
        }
    }
}
