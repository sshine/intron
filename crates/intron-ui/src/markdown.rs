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

use std::path::{Path, PathBuf};

use intron_core::palette::Palette;
use intron_core::table::TableBorderStyle;
use promptui_core::theme::Theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::code_panel;
use crate::image_preview::{
    ImageGallery, ImageOutcome, MAX_IMAGE_ROWS, parse_standalone_image, resolve_image_target,
};
use crate::theme::{CodeSurface, code_surface, theme_from_palette};
use crate::transcript::SelectionMask;

/// One inline image preview inside rendered Markdown. `line` is the first
/// placeholder row in `MarkdownOutput::text`; the transcript uses it to map a
/// mouse click on the drawn box back to the file for the enlarged viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownImagePlacement {
    pub line: usize,
    pub cols: u16,
    pub rows: u16,
    pub alt: String,
    pub path: PathBuf,
}

/// Rendered Markdown plus the selection mask for its table rules, separators
/// and code-panel chrome. Mask rows line up one-for-one with `text.lines`.
#[derive(Debug, Clone)]
pub struct MarkdownOutput {
    pub text: Text<'static>,
    pub mask: SelectionMask,
    pub images: Vec<MarkdownImagePlacement>,
}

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
    palette: Palette,
    width: u16,
    table_style: TableStyle,
) -> MarkdownOutput {
    render_markdown(text, palette, width, table_style, None, Path::new("."))
}

/// Render assistant prose with inline image previews for standalone
/// `![alt](path)` lines. Local images render through `images` when the
/// terminal supports the Kitty graphics protocol; remote URLs and terminals
/// without the protocol keep the original Markdown text. A missing or
/// undecodable local file becomes a visible error line instead of vanishing.
pub fn markdown_text_with_images(
    text: &str,
    palette: Palette,
    width: u16,
    table_style: TableStyle,
    images: &mut ImageGallery,
    base_dir: &Path,
) -> MarkdownOutput {
    render_markdown(text, palette, width, table_style, Some(images), base_dir)
}

fn render_markdown(
    text: &str,
    palette: Palette,
    width: u16,
    table_style: TableStyle,
    mut images: Option<&mut ImageGallery>,
    base_dir: &Path,
) -> MarkdownOutput {
    let theme = theme_from_palette(palette);
    let surface = code_surface(palette);
    let mut lines = Vec::new();
    let mut mask = SelectionMask::default();
    let mut placements = Vec::new();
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
                flush_code(
                    &mut lines,
                    &mut mask,
                    &code_lines,
                    width,
                    theme,
                    surface,
                    code_language.take(),
                );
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
            let (table_lines, table_mask) = layout_table(&table, width, table_style, theme);
            lines.extend(table_lines);
            mask.append(&table_mask);
            index = next;
            continue;
        }
        if let Some(gallery) = images.as_mut()
            && let Some(image) = parse_standalone_image(line)
        {
            let outcome = gallery.render_target(image.target, base_dir, width, MAX_IMAGE_ROWS);
            match outcome {
                ImageOutcome::Rendered(render) => {
                    let line = lines.len();
                    for placeholder in render.placeholder_lines() {
                        lines.push(placeholder);
                        let row = mask.push_row();
                        mask.exclude_row(row);
                    }
                    if !image.alt.trim().is_empty() {
                        lines.push(Line::from(Span::styled(
                            image.alt.trim().to_string(),
                            Style::default().fg(theme.text_muted),
                        )));
                        mask.push_row();
                    }
                    placements.push(MarkdownImagePlacement {
                        line,
                        cols: render.cols,
                        rows: render.rows,
                        alt: image.alt.trim().to_string(),
                        path: resolve_image_target(image.target, base_dir)
                            .unwrap_or_else(|| PathBuf::from(image.target)),
                    });
                    index += 1;
                    continue;
                }
                ImageOutcome::Failed(reason) => {
                    let label = if image.alt.trim().is_empty() {
                        "image"
                    } else {
                        image.alt.trim()
                    };
                    lines.push(Line::from(Span::styled(
                        format!("[image unavailable: {label} — {reason}]"),
                        Style::default().fg(theme.error),
                    )));
                    mask.push_row();
                    index += 1;
                    continue;
                }
                ImageOutcome::Unsupported | ImageOutcome::Ignored => {}
            }
        }
        if let Some(heading) = trimmed.strip_prefix("### ") {
            lines.push(heading_line(heading, theme));
            mask.push_row();
            index += 1;
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("## ") {
            lines.push(heading_line(heading, theme));
            mask.push_row();
            index += 1;
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("# ") {
            lines.push(heading_line(heading, theme));
            mask.push_row();
            index += 1;
            continue;
        }
        lines.push(Line::from(inline_spans(
            line,
            Style::default().fg(theme.text),
            Style::default().fg(theme.success),
        )));
        mask.push_row();
        index += 1;
    }
    if in_code {
        flush_code(
            &mut lines,
            &mut mask,
            &code_lines,
            width,
            theme,
            surface,
            code_language.take(),
        );
    }
    MarkdownOutput {
        text: Text::from(lines),
        mask,
        images: placements,
    }
}

/// Draw a fenced code block as the rail-and-surface panel. An unclosed fence
/// renders the lines seen so far, so the panel grows while the reply streams.
/// The mask records the rail, the padding and the whole language label as
/// chrome; the code characters stay selectable.
fn flush_code(
    lines: &mut Vec<Line<'static>>,
    mask: &mut SelectionMask,
    code: &[String],
    width: u16,
    theme: Theme,
    surface: CodeSurface,
    language: Option<String>,
) {
    let start = lines.len();
    code_panel::render(lines, code, width, theme, surface, language.as_deref());
    for line in &lines[start..] {
        let row = mask.push_row();
        match code_panel::classify(line) {
            Some(code_panel::LineKind::Label) => mask.exclude_row(row),
            Some(code_panel::LineKind::Code) => {
                mask.exclude_range(row, 0, code_panel::TEXT_INSET);
            }
            None => {}
        }
    }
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
) -> (Vec<Line<'static>>, SelectionMask) {
    let columns = table.headers.len();
    if columns == 0 {
        return (Vec::new(), SelectionMask::default());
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
    let mut mask = SelectionMask::default();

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
        push_rule(&mut lines, &mut mask, Line::from(spans));
    }

    table_row(
        &headers,
        &widths,
        &table.alignments,
        padding,
        gap,
        header_style,
        &glyphs,
        glyphs.header.vertical,
        theme,
        &mut lines,
        &mut mask,
    );

    if glyphs.solid_header_rule {
        push_rule(
            &mut lines,
            &mut mask,
            Line::from(border_run(theme, glyphs.header.horizontal, total_width)),
        );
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
        push_rule(&mut lines, &mut mask, Line::from(spans));
    }

    for row in &rows {
        table_row(
            row,
            &widths,
            &table.alignments,
            padding,
            gap,
            text_style,
            &glyphs,
            glyphs.body.vertical,
            theme,
            &mut lines,
            &mut mask,
        );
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
        push_rule(&mut lines, &mut mask, Line::from(spans));
    }

    if total_width > available {
        lines = lines
            .into_iter()
            .map(|line| clamp_line(line, available))
            .collect();
    }
    (lines, mask)
}

/// Push a rule line that is entirely chrome: the mask excludes every column so
/// a selection across the table cannot copy `─`, `┌` or `┼`.
fn push_rule(lines: &mut Vec<Line<'static>>, mask: &mut SelectionMask, line: Line<'static>) {
    let row = mask.push_row();
    mask.exclude_row(row);
    lines.push(line);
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
    lines: &mut Vec<Line<'static>>,
    mask: &mut SelectionMask,
) {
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

    for line_index in 0..height {
        // Every span is tagged with whether it is cell content. Borders,
        // padding, alignment space and the gap between columns are chrome; the
        // mask records exactly those spans, never a guess from a glyph.
        let mut segments: Vec<(Span<'static>, bool)> = Vec::new();
        if glyphs.separators {
            segments.push((border_span(theme, vertical), false));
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
                segments.push((Span::styled(" ".repeat(padding), base), false));
            }
            if left > 0 {
                segments.push((Span::styled(" ".repeat(left), base), false));
            }
            segments.extend(content.iter().cloned().map(|span| (span, true)));
            if right > 0 {
                segments.push((Span::styled(" ".repeat(right), base), false));
            }
            if padding > 0 {
                segments.push((Span::styled(" ".repeat(padding), base), false));
            }
            if index + 1 < columns {
                if glyphs.separators {
                    segments.push((border_span(theme, vertical), false));
                } else if gap > 0 {
                    segments.push((Span::styled(" ".repeat(gap), base), false));
                }
            }
        }
        if glyphs.separators {
            segments.push((border_span(theme, vertical), false));
        }

        let row = mask.push_row();
        let mut spans = Vec::with_capacity(segments.len());
        let mut column = 0usize;
        for (span, selectable) in segments {
            let width = span.content.as_ref().width();
            if !selectable && width > 0 {
                let from = u16::try_from(column).unwrap_or(u16::MAX);
                let to = u16::try_from(column.saturating_add(width)).unwrap_or(u16::MAX);
                mask.exclude_range(row, from, to);
            }
            column = column.saturating_add(width);
            spans.push(span);
        }
        lines.push(Line::from(spans));
    }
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

    fn palette() -> Palette {
        Palette::default()
    }

    fn render(text: &str, width: u16, border: TableBorderStyle) -> Vec<String> {
        let style = TableStyle { border, padding: 1 };
        plain_lines(&markdown_text(text, palette(), width, style))
    }

    fn plain_lines(output: &MarkdownOutput) -> Vec<String> {
        output
            .text
            .lines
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
    fn a_short_table_shrinks_to_its_content_width() {
        // The table must not stretch to the pane: an OpenCode-style empty gap
        // between short columns is exactly what this pins against.
        let lines = render(
            "| A | B |\n| --- | --- |\n| 1 | 2 |",
            80,
            TableBorderStyle::Light,
        );
        for line in &lines {
            assert_eq!(line.width(), 9, "{lines:?}");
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
        let header = plain_lines(&markdown_text("| Language | Files |", palette(), 80, style));
        assert_eq!(header, ["| Language | Files |"]);

        // Header + delimiter opens the frame with no body rows.
        let open = plain_lines(&markdown_text(
            "| Language | Files |\n| --- | --- |",
            palette(),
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
            palette(),
            80,
            style,
        ));
        assert_eq!(partial[3], "│ Rust     │       │");

        // A longer cell in a later row widens the first column.
        let full = plain_lines(&markdown_text(
            "| Language | Files |\n| --- | --- |\n| Rust | 12 |\n| Scheme | 3 |",
            palette(),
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
            palette(),
            80,
            TableStyle::default(),
        ));
        assert!(fenced[0].starts_with('▌'), "{fenced:?}");
        assert!(fenced[0].contains("| A | B |"), "{fenced:?}");
        assert!(fenced.iter().all(|line| !line.contains('┬')));
        assert!(fenced.iter().all(|line| !line.contains('╭')));
        assert!(fenced.iter().all(|line| !line.contains('╰')));

        let inline = plain_lines(&markdown_text(
            "`| A | B |`\n`| --- | --- |`",
            palette(),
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
            palette(),
            80,
            TableStyle::default(),
        ));
        assert_eq!(lines, ["| A | B |", "| nope | --- |", "| 1 | 2 |"]);
        assert!(lines.iter().all(|line| !line.contains('┌')));

        let mismatched = plain_lines(&markdown_text(
            "| A | B |\n| --- |\n| 1 | 2 |",
            palette(),
            80,
            TableStyle::default(),
        ));
        assert_eq!(mismatched[0], "| A | B |");
    }

    #[test]
    fn one_line_without_a_pipe_ends_the_table() {
        let lines = plain_lines(&markdown_text(
            "| A | B |\n| --- | --- |\n| 1 | 2 |\ndone",
            palette(),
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
            palette(),
            80,
            TableStyle::default(),
        ));
        assert_eq!(lines[0], "intro");
        assert!(lines[2].starts_with('╭'), "{lines:?}");
        assert_eq!(lines.last().map(String::as_str), Some("tail"));
    }

    #[test]
    fn a_code_fence_has_a_rail_label_and_a_right_gap_but_no_box() {
        let lines = plain_lines(&markdown_text(
            "```rust\nfn main() {}\n```",
            palette(),
            20,
            TableStyle::default(),
        ));
        assert_eq!(lines.len(), 2, "one label row and one code row: {lines:?}");
        assert!(lines[0].contains("rust"), "{lines:?}");
        assert!(lines[0].starts_with('▌'), "{lines:?}");
        assert!(lines[1].starts_with('▌'), "{lines:?}");
        assert!(lines[1].contains("fn main"), "{lines:?}");
        for line in &lines {
            assert_eq!(line.width(), 18, "panel is 20 - 2 cells wide: {line:?}");
            assert!(!line.contains('╭'), "{line:?}");
            assert!(!line.contains('╰'), "{line:?}");
            assert!(!line.contains('│'), "{line:?}");
        }
    }

    #[test]
    fn an_unclosed_code_fence_still_renders_and_grows() {
        let one = plain_lines(&markdown_text(
            "```\nalpha",
            palette(),
            30,
            TableStyle::default(),
        ));
        let two = plain_lines(&markdown_text(
            "```\nalpha\nbeta",
            palette(),
            30,
            TableStyle::default(),
        ));
        assert_eq!(one.len(), 1, "{one:?}");
        assert_eq!(two.len(), 2, "{two:?}");
        assert!(one[0].contains("alpha"), "{one:?}");
        assert_eq!(one.last().map(|line| line.width()), Some(28));
    }

    #[test]
    fn long_code_lines_are_truncated_inside_the_panel() {
        let lines = plain_lines(&markdown_text(
            "```\nxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n```",
            palette(),
            20,
            TableStyle::default(),
        ));
        assert!(lines[0].contains('…'), "{lines:?}");
        for line in &lines {
            assert!(line.width() <= 18, "{line:?}");
        }
    }

    #[test]
    fn a_table_mask_excludes_rules_and_separators_but_not_cells() {
        let output = markdown_text(table_text(), palette(), 80, TableStyle::default());
        let mask = output.mask;
        // Rounded table: top rule, header, header rule, body row, bottom rule.
        for rule in [0, 2, 4] {
            assert!(
                !mask.is_selectable(rule, 0),
                "rule row {rule} must be excluded"
            );
        }
        // Header row: border, padding, separator and padding are chrome; A and
        // B are content.
        for column in [0, 1, 3, 4, 5, 7, 8] {
            assert!(!mask.is_selectable(1, column), "column {column} is chrome");
        }
        for column in [2, 6] {
            assert!(
                mask.is_selectable(1, column),
                "column {column} is cell text"
            );
        }
        assert!(mask.is_selectable(3, 2), "body cell 1 is selectable");
        assert!(mask.is_selectable(3, 6), "body cell 2 is selectable");
    }

    #[test]
    fn a_code_panel_mask_excludes_the_rail_padding_and_label() {
        let output = markdown_text(
            "```rust\nfn main() {}\n```",
            palette(),
            40,
            TableStyle::default(),
        );
        let mask = output.mask;
        // The label row is entirely chrome.
        assert!(!mask.is_selectable(0, 2), "the language label is chrome");
        // Code rows keep the rail and one padding cell out; the code text
        // starts at TEXT_INSET.
        assert!(!mask.is_selectable(1, 0), "the rail is chrome");
        assert!(!mask.is_selectable(1, 1), "the padding is chrome");
        assert!(mask.is_selectable(1, 2), "the code text is selectable");
    }

    #[test]
    fn a_language_label_is_not_part_of_the_code_text() {
        let text = markdown_text(
            "```scheme\n(define (f x) x)\n```",
            palette(),
            40,
            TableStyle::default(),
        );
        let first = &text.text.lines[0];
        assert_eq!(
            crate::code_panel::classify(first),
            Some(crate::code_panel::LineKind::Label)
        );
        assert_eq!(
            crate::code_panel::classify(&text.text.lines[1]),
            Some(crate::code_panel::LineKind::Code)
        );
        assert!(
            text.text.lines[0]
                .spans
                .iter()
                .any(|span| span.content.contains("scheme"))
        );
    }

    fn write_test_png(dir: &Path, name: &str, width: u32, height: u32) -> PathBuf {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba([250, 178, 131, 255]));
        let path = dir.join(name);
        image
            .save_with_format(&path, image::ImageFormat::Png)
            .expect("write test PNG");
        path
    }

    #[test]
    fn a_standalone_image_renders_placeholder_cells_and_an_alt_caption() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_test_png(dir.path(), "toy.png", 20, 20);
        let mut gallery =
            ImageGallery::with_protocol(crate::image_preview::ImageProtocol::Kitty, (10, 20));
        let output = markdown_text_with_images(
            "before\n\n![toy](toy.png)\n\nafter",
            palette(),
            40,
            TableStyle::default(),
            &mut gallery,
            dir.path(),
        );
        assert_eq!(output.images.len(), 1);
        let placement = &output.images[0];
        assert_eq!(placement.line, 2);
        assert_eq!((placement.cols, placement.rows), (2, 1));
        assert_eq!(placement.alt, "toy");
        assert_eq!(placement.path, path);
        let placeholder = &output.text.lines[2];
        assert_eq!(placeholder.spans.len(), 2);
        assert!(
            placeholder.spans[0]
                .content
                .starts_with(crate::image_preview::PLACEHOLDER)
        );
        assert_eq!(
            placeholder.spans[0].style.fg,
            Some(ratatui::style::Color::Rgb(0, 0, 1))
        );
        assert!(
            output
                .mask
                .exclusions(2)
                .iter()
                .any(|range| range.start == 0 && range.end == u16::MAX)
        );
        assert!(
            plain_lines(&output).iter().any(|line| line == "toy"),
            "alt text becomes a caption"
        );
        assert!(
            !plain_lines(&output)
                .iter()
                .any(|line| line.contains("![toy]")),
            "the Markdown source line is replaced by the preview"
        );
        let pending = gallery.take_pending();
        assert_eq!(pending.len(), 1);
        let sequence = String::from_utf8(pending[0].clone()).expect("ascii APC");
        assert!(sequence.contains("a=T,f=100,t=d,q=2,U=1,i=1,c=2,r=1"));
    }

    #[test]
    fn a_terminal_without_kitty_graphics_keeps_the_markdown_source() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_test_png(dir.path(), "toy.png", 20, 20);
        let mut gallery =
            ImageGallery::with_protocol(crate::image_preview::ImageProtocol::None, (10, 20));
        let output = markdown_text_with_images(
            "![toy](toy.png)",
            palette(),
            40,
            TableStyle::default(),
            &mut gallery,
            dir.path(),
        );
        assert!(output.images.is_empty());
        assert!(
            plain_lines(&output)
                .iter()
                .any(|line| line.contains("![toy](toy.png)")),
            "{:?}",
            plain_lines(&output)
        );
        assert!(gallery.take_pending().is_empty());
    }

    #[test]
    fn a_missing_image_renders_a_visible_error_line_and_queues_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut gallery =
            ImageGallery::with_protocol(crate::image_preview::ImageProtocol::Kitty, (10, 20));
        let output = markdown_text_with_images(
            "![ghost](missing.png)",
            palette(),
            40,
            TableStyle::default(),
            &mut gallery,
            dir.path(),
        );
        assert!(output.images.is_empty());
        let lines = plain_lines(&output);
        assert!(
            lines.iter().any(|line| {
                line.contains("image unavailable: ghost") && line.contains("no such file")
            }),
            "{lines:?}"
        );
        assert!(gallery.take_pending().is_empty());
    }

    #[test]
    fn a_remote_image_is_left_as_ordinary_markdown_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut gallery =
            ImageGallery::with_protocol(crate::image_preview::ImageProtocol::Kitty, (10, 20));
        let output = markdown_text_with_images(
            "![remote](https://example.com/cat.png)",
            palette(),
            40,
            TableStyle::default(),
            &mut gallery,
            dir.path(),
        );
        assert!(output.images.is_empty());
        assert!(
            plain_lines(&output)
                .iter()
                .any(|line| line.contains("https://example.com/cat.png"))
        );
        assert!(gallery.take_pending().is_empty());
    }
}
