//! Syntax highlighting for fenced code, using tree-sitter.
//!
//! The tree-sitter runtime lives with the UI, but the grammars it compiles are
//! not part of a shared "default set": every language the repository actually
//! contains is listed in [`build_registry`], and an unknown fence falls back to
//! plain text. The grammar crates are compiled in now. They are deliberately
//! not feature-gated yet; doing so later is a matter of moving each `add` call
//! behind a Cargo feature.
//!
//! Captures are mapped onto the palette instead of an RGB theme, so code
//! follows `,set colorOrange` and friends like the rest of the UI.
//!
//! Highlighting is done over the whole fenced block, not line by line. A
//! `Highlighter` is reused per thread, the [`HighlightConfiguration`]s are
//! compiled once in a [`OnceLock`], and the resulting byte ranges are split
//! across the block's lines. That keeps multi-line comments, strings and
//! unclosed fences correct while a reply streams, without parsing a block once
//! per line.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use promptui_core::theme::Theme;
use ratatui::style::{Color, Style};
use ratatui::text::Span;
use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};

/// The grammar crates used here. All of them speak an ABI the runtime
/// understands:
///
/// - `tree-sitter` 0.27 accepts language versions 13 through 15.
/// - rust (15), scheme (15), bash (15), markdown (15), json (14), toml (14),
///   yaml (14) and nix (13) are all inside that window.
/// - The grammar crates use `tree-sitter-language`; `Cargo.lock` contains one
///   `tree-sitter` runtime (0.27.2), so no grammar compiles a second copy.
///
/// `justfile` appears in the repository, but `tree-sitter-just` 0.2 ships no
/// default highlight query (its queries are behind a build cfg) and depends on
/// tree-sitter 0.25 as a regular dependency, which would compile a second
/// runtime. It is omitted; a `just` fence renders as plain text. `Cargo.lock`
/// is TOML and needs no separate grammar. VHS `.tape` files have no maintained
/// grammar and are not a fenced language.
fn build_registry() -> HashMap<&'static str, HighlightConfiguration> {
    let mut configs = HashMap::new();
    let mut add = |name: &'static str,
                   language: tree_sitter::Language,
                   highlights: &str,
                   injections: &str,
                   locals: &str| {
        match HighlightConfiguration::new(language, name, highlights, injections, locals) {
            Ok(mut config) => {
                // Configure with the query's own capture names. The resulting
                // `Highlight` index then indexes `config.names()` directly, so
                // `color_for` sees the most specific name the query wrote.
                let names: Vec<String> = config
                    .names()
                    .iter()
                    .map(|name| (*name).to_owned())
                    .collect();
                config.configure(&names);
                configs.insert(name, config);
            }
            Err(error) => {
                // A grammar whose query does not compile must degrade to plain
                // text, never take the UI down.
                tracing::warn!(
                    language = name,
                    %error,
                    "syntax grammar query did not compile; using plain text"
                );
            }
        }
    };

    add(
        "rust",
        tree_sitter_rust::LANGUAGE.into(),
        tree_sitter_rust::HIGHLIGHTS_QUERY,
        tree_sitter_rust::INJECTIONS_QUERY,
        "",
    );
    add(
        "scheme",
        tree_sitter_scheme::LANGUAGE.into(),
        tree_sitter_scheme::HIGHLIGHTS_QUERY,
        "",
        "",
    );
    add(
        "json",
        tree_sitter_json::LANGUAGE.into(),
        tree_sitter_json::HIGHLIGHTS_QUERY,
        "",
        "",
    );
    add(
        "toml",
        tree_sitter_toml_ng::LANGUAGE.into(),
        tree_sitter_toml_ng::HIGHLIGHTS_QUERY,
        "",
        "",
    );
    add(
        "bash",
        tree_sitter_bash::LANGUAGE.into(),
        tree_sitter_bash::HIGHLIGHT_QUERY,
        "",
        "",
    );
    add(
        "markdown",
        tree_sitter_md::LANGUAGE.into(),
        tree_sitter_md::HIGHLIGHT_QUERY_BLOCK,
        tree_sitter_md::INJECTION_QUERY_BLOCK,
        "",
    );
    // The block grammar injects this into inline content; it is not a fence
    // token of its own, but the injection callback needs it registered.
    add(
        "markdown_inline",
        tree_sitter_md::INLINE_LANGUAGE.into(),
        tree_sitter_md::HIGHLIGHT_QUERY_INLINE,
        tree_sitter_md::INJECTION_QUERY_INLINE,
        "",
    );
    add(
        "nix",
        tree_sitter_nix::LANGUAGE.into(),
        tree_sitter_nix::HIGHLIGHTS_QUERY,
        tree_sitter_nix::INJECTIONS_QUERY,
        "",
    );
    add(
        "yaml",
        tree_sitter_yaml::LANGUAGE.into(),
        tree_sitter_yaml::HIGHLIGHTS_QUERY,
        "",
        "",
    );

    configs
}

fn registry() -> &'static HashMap<&'static str, HighlightConfiguration> {
    static REGISTRY: OnceLock<HashMap<&'static str, HighlightConfiguration>> = OnceLock::new();
    REGISTRY.get_or_init(build_registry)
}

thread_local! {
    /// One parser per thread. Rendering happens on the UI thread; a fresh
    /// parser per block would repeat an allocation we do not need. The
    /// `RefCell` is only ever borrowed for one block at a time.
    static HIGHLIGHTER: RefCell<Highlighter> = RefCell::new(Highlighter::new());
}

/// One highlighted byte range of the source block.
type HighlightRange = (usize, usize, Style);

/// Highlight `lines` as one block in `language` (a fence token such as `rust`
/// or `scheme`). The result has one span vector per input line and preserves
/// every byte of the input. An unknown or absent language, an empty block, a
/// grammar that could not be loaded or a highlighter error all fall back to
/// plain text rather than failing.
pub fn highlight(
    language: Option<&str>,
    lines: &[String],
    theme: Theme,
) -> Vec<Vec<Span<'static>>> {
    let Some(config) = resolve(language) else {
        return plain(lines, theme);
    };
    if lines.is_empty() {
        return Vec::new();
    }

    let mut source = String::new();
    let mut starts = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        starts.push(source.len());
        source.push_str(line);
        if index + 1 < lines.len() {
            source.push('\n');
        }
    }
    if source.is_empty() {
        return vec![Vec::new(); lines.len()];
    }
    // A trailing newline is not displayed, but it makes block parsers accept
    // the last line as a complete construct (a Markdown heading with no blank
    // line after it, for example). `split_lines` never looks past a line's
    // own length, so no span includes it.
    source.push('\n');

    let ranges = highlight_ranges(&source, config, theme);
    // Tree-sitter reports node boundaries, which are char boundaries. Be
    // defensive anyway: a bad range must not panic or lose text.
    if ranges.iter().any(|(start, end, _)| {
        start > end || !source.is_char_boundary(*start) || !source.is_char_boundary(*end)
    }) {
        return plain(lines, theme);
    }
    split_lines(&source, lines, &starts, &ranges, theme)
}

/// Pick a compiled grammar from a fence token. Aliases cover the spellings
/// people write in a fence; the grammar crates themselves only know their
/// canonical names.
fn resolve(language: Option<&str>) -> Option<&'static HighlightConfiguration> {
    let token = normalize(language?);
    let canonical = canonical(&token)?;
    registry().get(canonical)
}

/// Reduce a fence label to the first token, so `rust,ignore`, `{.rust}` and
/// `rust title="x"` all resolve to `rust`.
fn normalize(language: &str) -> String {
    language
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .split(|ch: char| ch.is_whitespace() || ch == ',' || ch == ';')
        .next()
        .unwrap_or("")
        .trim_matches(|ch: char| ch == '.' || ch == '{' || ch == '}')
        .to_ascii_lowercase()
}

/// The canonical registry key for a fence token, if one of the compiled
/// grammars covers it.
fn canonical(token: &str) -> Option<&'static str> {
    match token {
        "rust" | "rs" => Some("rust"),
        "scheme" | "scm" | "ss" | "sls" | "sld" | "rkt" | "racket" => Some("scheme"),
        "json" => Some("json"),
        "toml" | "cargo" | "lock" => Some("toml"),
        "bash" | "sh" | "shell" | "zsh" | "console" | "shell-session" => Some("bash"),
        "markdown" | "md" => Some("markdown"),
        "nix" => Some("nix"),
        "yaml" | "yml" => Some("yaml"),
        _ => None,
    }
}

/// Highlight the whole source once and return non-overlapping styled ranges in
/// document order. On a highlighter error the ranges collected so far are
/// kept; [`split_lines`] fills the rest with the default style.
fn highlight_ranges(
    source: &str,
    config: &HighlightConfiguration,
    theme: Theme,
) -> Vec<HighlightRange> {
    HIGHLIGHTER.with(|cell| {
        let Ok(mut highlighter) = cell.try_borrow_mut() else {
            return Vec::new();
        };
        let mut ranges = Vec::new();
        let mut stack: Vec<&str> = Vec::new();
        // Injections let Markdown reach its inline grammar and Nix highlight an
        // embedded Bash script. Do not inject a language into itself: Rust's
        // macro-token-tree query would recurse without adding anything here.
        let current = config.language_name.as_str();
        let injections = |language: &str| {
            if language == current {
                None
            } else {
                registry().get(language)
            }
        };
        let Ok(events) = highlighter.highlight(config, source.as_bytes(), None, None, injections)
        else {
            return ranges;
        };
        for event in events {
            match event {
                Ok(HighlightEvent::HighlightStart(highlight)) => {
                    stack.push(config.names().get(highlight.0).copied().unwrap_or(""));
                }
                Ok(HighlightEvent::HighlightEnd) => {
                    let _ = stack.pop();
                }
                Ok(HighlightEvent::Source { start, end }) => {
                    let style = style_for_stack(&stack, theme);
                    ranges.push((start, end, style));
                }
                Err(_) => break,
            }
        }
        ranges
    })
}

/// Split whole-block ranges across the original lines. Bytes outside every
/// range (including the newlines between lines) are painted with the default
/// text colour, so the concatenated spans always equal the input line.
fn split_lines(
    source: &str,
    lines: &[String],
    starts: &[usize],
    ranges: &[HighlightRange],
    theme: Theme,
) -> Vec<Vec<Span<'static>>> {
    let mut output = Vec::with_capacity(lines.len());
    let mut cursor = 0usize;
    for (index, line) in lines.iter().enumerate() {
        let line_start = starts[index];
        let line_end = line_start + line.len();
        let mut position = line_start;
        let mut spans = Vec::new();

        // Keep a range that started on an earlier line; it may continue into
        // this one.
        while cursor < ranges.len() && ranges[cursor].1 <= line_start {
            cursor += 1;
        }
        let mut index_in_ranges = cursor;
        while index_in_ranges < ranges.len() && ranges[index_in_ranges].0 < line_end {
            let (start, end, style) = ranges[index_in_ranges];
            let start = start.max(line_start);
            let end = end.min(line_end);
            if start < end {
                if start > position {
                    push_run(
                        &mut spans,
                        Style::default().fg(theme.text),
                        &source[position..start],
                    );
                }
                push_run(&mut spans, style, &source[start..end]);
                position = end;
            }
            index_in_ranges += 1;
        }
        if position < line_end {
            push_run(
                &mut spans,
                Style::default().fg(theme.text),
                &source[position..line_end],
            );
        }
        output.push(spans);
    }
    output
}

fn plain(lines: &[String], theme: Theme) -> Vec<Vec<Span<'static>>> {
    lines
        .iter()
        .map(|line| {
            if line.is_empty() {
                Vec::new()
            } else {
                vec![Span::styled(line.clone(), Style::default().fg(theme.text))]
            }
        })
        .collect()
}

/// Append `text` to the last span when the style matches, keeping the number
/// of spans small without changing what is painted.
fn push_run(spans: &mut Vec<Span<'static>>, style: Style, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.style == style
    {
        last.content.to_mut().push_str(text);
        return;
    }
    spans.push(Span::styled(text.to_string(), style));
}

/// Map the active capture stack onto one style. The JSON query captures a key
/// both as `string.special.key` and as the generic `string` node; prefer the key
/// capture so object keys read as properties while string values stay green.
/// Otherwise the innermost capture wins.
fn style_for_stack(stack: &[&str], theme: Theme) -> Style {
    if stack
        .iter()
        .any(|name| name.starts_with("string.special.key"))
    {
        return Style::default().fg(theme.secondary);
    }
    for name in stack.iter().rev() {
        if let Some(color) = color_for(name, theme) {
            return Style::default().fg(color);
        }
    }
    Style::default().fg(theme.text)
}

/// Map a tree-sitter capture name onto a palette colour. Comments are muted,
/// strings green, keywords purple, numbers and constants orange, functions,
/// methods, types and properties blue, operators and punctuation muted, and
/// variables keep the normal text colour.
fn color_for(name: &str, theme: Theme) -> Option<Color> {
    if name.is_empty() || name == "none" {
        return None;
    }
    if name == "comment" || name.starts_with("comment.") {
        return Some(theme.text_muted);
    }
    // JSON and TOML keys are strings syntactically but read as properties.
    if name.starts_with("string.special.key") {
        return Some(theme.secondary);
    }
    if name == "string"
        || name.starts_with("string.")
        || name == "escape"
        || name.starts_with("escape.")
        || name == "text.literal"
    {
        return Some(theme.success);
    }
    if name == "number"
        || name.starts_with("number.")
        || name == "boolean"
        || name.starts_with("boolean.")
        || name == "constant"
        || name.starts_with("constant.")
    {
        return Some(theme.primary);
    }
    if name == "keyword" || name.starts_with("keyword.") {
        return Some(theme.accent);
    }
    if name == "function"
        || name.starts_with("function.")
        || name == "method"
        || name.starts_with("method.")
        || name == "constructor"
        || name.starts_with("constructor.")
        || name == "type"
        || name.starts_with("type.")
        || name == "namespace"
        || name.starts_with("namespace.")
        || name == "attribute"
        || name.starts_with("attribute.")
        || name == "property"
        || name.starts_with("property.")
        || name == "label"
        || name.starts_with("label.")
        || name.starts_with("text.title")
        || name.starts_with("text.uri")
        || name.starts_with("text.reference")
    {
        return Some(theme.secondary);
    }
    if name == "operator"
        || name.starts_with("operator.")
        || name == "punctuation"
        || name.starts_with("punctuation.")
    {
        return Some(theme.text_muted);
    }
    // `variable`, `variable.parameter` and `variable.builtin` all stay text.
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use intron_core::palette::Palette;

    fn theme() -> Theme {
        crate::theme::theme_from_palette(Palette::default())
    }

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|line| (*line).to_string()).collect()
    }

    fn flat(language: &str, text: &str, theme: Theme) -> Vec<(String, Color)> {
        highlight(Some(language), &lines(&[text]), theme)
            .into_iter()
            .flatten()
            .map(|span| {
                (
                    span.content.into_owned(),
                    span.style.fg.unwrap_or(Color::Reset),
                )
            })
            .collect()
    }

    fn colored(language: &str, text: &str, color: Color) -> bool {
        flat(language, text, theme())
            .iter()
            .any(|(span, span_color)| !span.trim().is_empty() && *span_color == color)
    }

    #[test]
    fn rust_keywords_strings_numbers_comments_and_functions_use_the_palette() {
        let theme = theme();
        let spans = flat(
            "rust",
            "fn main() { let x: u32 = 42; let s = \"hi\"; } // note",
            theme,
        );
        let text: String = spans.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(
            text,
            "fn main() { let x: u32 = 42; let s = \"hi\"; } // note"
        );
        let color_of = |needle: &str| {
            spans
                .iter()
                .find(|(text, _)| text == needle)
                .map(|(_, color)| *color)
                .unwrap_or_else(|| panic!("no span for {needle:?} in {spans:?}"))
        };
        assert_eq!(color_of("fn"), theme.accent, "keyword");
        assert_eq!(color_of("main"), theme.secondary, "function");
        assert_eq!(color_of("\"hi\""), theme.success, "string");
        assert_eq!(color_of("42"), theme.primary, "number");
        assert_eq!(color_of("// note"), theme.text_muted, "comment");
    }

    #[test]
    fn every_supported_language_paints_at_least_one_non_default_span() {
        let theme = theme();
        let samples = [
            ("rust", "fn main() { let s = \"hi\"; } // note"),
            ("scheme", "(define (f x) \"hi\") ; note"),
            ("json", "{\"ok\": true, \"n\": 42}"),
            ("toml", "name = \"intron\"\nport = 42\nenabled = true"),
            ("bash", "if true; then echo \"hi\"; fi # note"),
            ("markdown", "# Heading\n\nSome [link](https://example.com)"),
            ("nix", "let x = 42; in x # note"),
            ("yaml", "name: intron\nenabled: true # note"),
        ];
        for (language, sample) in samples {
            let code: Vec<String> = sample.lines().map(str::to_string).collect();
            let spans = highlight(Some(language), &code, theme);
            for (line, line_spans) in code.iter().zip(&spans) {
                let text: String = line_spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect();
                assert_eq!(&text, line, "{language} text must be preserved");
            }
            let painted = spans.iter().flatten().any(|span| {
                span.style.fg.is_some_and(|color| color != theme.text)
                    && span.content.chars().any(|ch| !ch.is_whitespace())
            });
            assert!(painted, "{language} produced no non-default span");
        }
    }

    #[test]
    fn markdown_headings_use_the_blue_title_colour() {
        assert!(colored("markdown", "# Heading", theme().secondary));
    }

    #[test]
    fn numbers_and_constants_are_orange_and_comments_are_muted_across_languages() {
        let theme = theme();
        assert!(colored("rust", "let x = 42; // note", theme.primary));
        assert!(colored("rust", "let x = 42; // note", theme.text_muted));
        assert!(colored("json", "true", theme.primary));
        assert!(colored("toml", "enabled = true", theme.primary));
        assert!(colored("yaml", "enabled: true # note", theme.text_muted));
        assert!(colored("scheme", "42", theme.primary));
    }

    #[test]
    fn a_multi_line_comment_keeps_its_colour_on_later_lines() {
        let theme = theme();
        let spans = highlight(
            Some("rust"),
            &lines(&["/* start", "still a comment", "end */ let x = 1;"]),
            theme,
        );
        let second: String = spans[1].iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(second, "still a comment");
        assert_eq!(spans[1][0].style.fg, Some(theme.text_muted));
        // `let` after the comment closes is a keyword again, not still muted.
        assert!(
            spans[2]
                .iter()
                .any(|span| span.content.as_ref() == "let" && span.style.fg == Some(theme.accent))
        );
    }

    #[test]
    fn an_unclosed_string_or_comment_highlights_what_it_can_without_panicking() {
        let theme = theme();
        let code = lines(&["fn main( { let s = \"unterminated"]);
        let spans = highlight(Some("rust"), &code, theme);
        let text: String = spans[0].iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text, code[0]);

        // Malformed trailing code does not stop the valid line before it from
        // being highlighted, and the broken line is still painted in full.
        let code = lines(&["fn main() { let x = 42; }", "/* still open"]);
        let spans = highlight(Some("rust"), &code, theme);
        let first: String = spans[0].iter().map(|span| span.content.as_ref()).collect();
        let second: String = spans[1].iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(first, code[0]);
        assert_eq!(second, code[1]);
        assert!(
            spans[0]
                .iter()
                .any(|span| span.content.as_ref() == "42" && span.style.fg == Some(theme.primary))
        );
    }

    #[test]
    fn an_unknown_language_falls_back_to_plain_text_without_panicking() {
        let theme = theme();
        let spans = flat("not-a-language", "hello world", theme);
        assert_eq!(
            spans,
            vec![("hello world".to_string(), theme.text)],
            "unknown fences are plain text"
        );
        assert!(highlight(None, &lines(&["plain"]), theme)[0].len() == 1);
    }

    #[test]
    fn empty_blocks_and_empty_lines_stay_empty() {
        let theme = theme();
        assert!(highlight(Some("rust"), &[], theme).is_empty());
        let spans = highlight(Some("rust"), &lines(&["", ""]), theme);
        assert_eq!(spans, vec![Vec::new(), Vec::new()]);
    }

    #[test]
    fn every_input_byte_survives_highlighting_and_wide_glyphs_are_whole() {
        let theme = theme();
        let source = "fn 世界() { let s = \"🌍\"; }";
        let spans = highlight(Some("rust"), &lines(&[source]), theme);
        let text: String = spans[0].iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text, source);
        assert!(spans[0].iter().all(|span| !span.content.is_empty()));
    }

    #[test]
    fn a_whole_block_is_highlighted_once_so_later_lines_keep_their_state() {
        let theme = theme();
        let spans = highlight(
            Some("scheme"),
            &lines(&["(define (f x)", "  \"a string\")", "; trailing comment"]),
            theme,
        );
        let second: String = spans[1].iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(second, "  \"a string\")");
        assert!(
            spans[1]
                .iter()
                .any(|span| span.content.contains("a string")
                    && span.style.fg == Some(theme.success))
        );
    }

    #[test]
    fn common_fence_aliases_resolve_to_the_same_grammar() {
        for alias in [
            "rust", "rs", "RS", "scheme", "scm", "racket", "json", "toml", "cargo", "bash", "sh",
            "shell", "markdown", "md", "nix", "yaml", "yml",
        ] {
            assert!(resolve(Some(alias)).is_some(), "{alias}");
        }
        assert!(resolve(Some("no-such-fence")).is_none());
        assert!(resolve(Some("just")).is_none(), "no just grammar is loaded");
    }
}
