//! Syntax highlighting for fenced code.
//!
//! `syntect` is used for its broad Sublime grammar coverage. Only the grammars
//! are loaded (`default-syntaxes`), with the pure-Rust `regex-fancy` engine so
//! the Nix build does not need oniguruma. The token colours are deliberately
//! *not* taken from a syntect theme: a scope is mapped onto the four palette
//! accents so code follows `,set colorOrange` and friends like the rest of the
//! UI.
//!
//! Highlighting is done a block at a time, not a line at a time. That keeps
//! multi-line comments, strings and other parser state correct while a reply
//! streams, and it is what makes an unclosed fence render sensibly: the lines
//! seen so far are simply parsed again.

use std::sync::OnceLock;

use promptui_core::theme::Theme;
use ratatui::style::Style;
use ratatui::text::Span;
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxDefinition, SyntaxSet};

/// The loaded grammar set. Building it is the expensive part; parsing a short
/// code block afterwards is cheap enough to repeat whenever the stream grows.
///
/// syntect's default set covers Rust and most mainstream languages but not
/// Scheme, so a compact Scheme grammar is added on top. It is deliberately
/// small: keywords, builtins, strings, comments, characters and numbers are
/// enough for a transcript panel, and it keeps the dependency graph pure Rust.
fn syntax_set() -> &'static SyntaxSet {
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    SYNTAXES.get_or_init(|| {
        let mut builder = SyntaxSet::load_defaults_newlines().into_builder();
        // A broken built-in grammar must degrade to plain text, never take the
        // UI down.
        if let Ok(syntax) = SyntaxDefinition::load_from_str(SCHEME_GRAMMAR, true, Some("Scheme")) {
            builder.add(syntax);
        }
        builder.build()
    })
}

/// A compact Scheme grammar for the default set. The scopes match the
/// language-agnostic categories in [`color_for`].
const SCHEME_GRAMMAR: &str = r#"%YAML 1.2
---
name: Scheme
file_extensions: [scm, ss, sls, sld, rkt]
scope: source.scheme
contexts:
  main:
    - match: ';.*$'
      scope: comment.line.semicolon.scheme
    - match: '#\|'
      scope: punctuation.definition.comment.begin.scheme
      push: block_comment
    - match: '"'
      scope: punctuation.definition.string.begin.scheme
      push: double_string
    - match: '#\\(?:space|newline|tab|return|backspace|alarm|nul|delete|escape|[\x00-\x7f])'
      scope: constant.character.scheme
    - match: '(?<![\w-])(?:#x[0-9a-fA-F]+|#b[01]+|#o[0-7]+|#d[0-9]+|[-+]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][-+]?[0-9]+)?)(?![\w-])'
      scope: constant.numeric.scheme
    - match: '(?<![\w-])(?:#t|#f|#true|#false)(?![\w-])'
      scope: constant.language.scheme
    - match: '(?<![\w-])(?:define|define-syntax|lambda|let|let\*|letrec|letrec\*|let-values|let\*-values|if|cond|else|case|when|unless|begin|do|set!|quote|quasiquote|unquote|unquote-splicing|and|or|not|syntax-rules|library|import|export|include|delay|force|guard|parameterize|call-with-current-continuation|call/cc)(?![\w-])'
      scope: keyword.control.scheme
    - match: '(?<![\w-])(?:cons|car|cdr|caar|cadr|cdar|cddr|list|append|length|reverse|map|for-each|filter|fold|foldl|foldr|apply|values|call-with-values|dynamic-wind|call-with-input-file|with-input-from-file|open-input-string|read|write|display|newline|error|assert|string-append|string-length|substring|string->symbol|symbol->string|vector|make-vector|vector-ref|vector-set!|vector-length|hash-table|hash-ref|hash-set!|hash-has-key\?|make-hash-table|define-record-type)(?![\w-])'
      scope: support.function.scheme
  block_comment:
    - meta_scope: comment.block.scheme
    - match: '#\|'
      push: block_comment
    - match: '\|#'
      pop: true
  double_string:
    - meta_scope: string.quoted.double.scheme
    - match: '\\.'
      scope: constant.character.escape.scheme
    - match: '"'
      scope: punctuation.definition.string.end.scheme
      pop: true
"#;

/// Highlight `lines` as one block in `language` (a fence token such as `rust`
/// or `scheme`). The result has one span vector per input line and preserves
/// every byte of the input. An unknown or absent language falls back to plain
/// text rather than failing.
pub fn highlight(
    language: Option<&str>,
    lines: &[String],
    theme: Theme,
) -> Vec<Vec<Span<'static>>> {
    let set = syntax_set();
    let syntax = resolve(language, set);
    let mut state = ParseState::new(syntax);
    let mut scopes = ScopeStack::new();
    lines
        .iter()
        .map(|line| highlight_line(line, &mut state, &mut scopes, set, theme))
        .collect()
}

/// Pick a grammar from a fence token. `find_syntax_by_token` already handles
/// extensions and exact names; the alias table only covers common spellings
/// whose extension is not the token people write.
fn resolve<'a>(
    language: Option<&str>,
    set: &'a SyntaxSet,
) -> &'a syntect::parsing::SyntaxReference {
    let Some(language) = language else {
        return set.find_syntax_plain_text();
    };
    let token = normalize(language);
    let alias = match token.as_str() {
        "rs" => "rust",
        "sh" | "shell" | "zsh" | "console" | "shell-session" => "bash",
        "js" | "jsx" => "javascript",
        "ts" | "tsx" => "typescript",
        "py" => "python",
        "yml" => "yaml",
        "md" => "markdown",
        "scm" | "ss" | "rkt" | "racket" => "scheme",
        "cargo" => "toml",
        _ => token.as_str(),
    };
    set.find_syntax_by_token(alias)
        .unwrap_or_else(|| set.find_syntax_plain_text())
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

fn highlight_line(
    line: &str,
    state: &mut ParseState,
    scopes: &mut ScopeStack,
    set: &SyntaxSet,
    theme: Theme,
) -> Vec<Span<'static>> {
    let mut runs: Vec<(Style, String)> = Vec::new();
    if line.is_empty() {
        // Still parse the empty line: it may close or open a multi-line
        // construct for the next one, and the scope stack must stay in step
        // with the parser even when there is no text to paint.
        if let Ok(ops) = state.parse_line("\n", set) {
            for (_, op) in &ops {
                let _ = scopes.apply(op);
            }
        }
        return Vec::new();
    }
    // The newline-aware grammar set expects a terminator. It is parsed but
    // never displayed.
    let source = format!("{line}\n");
    let display_end = line.len();
    let Ok(ops) = state.parse_line(&source, set) else {
        return vec![Span::styled(
            line.to_string(),
            Style::default().fg(theme.text),
        )];
    };

    let mut cursor = 0usize;
    for (offset, op) in &ops {
        let offset = (*offset).min(source.len());
        if offset > cursor {
            let end = offset.min(display_end);
            if end > cursor {
                push_run(
                    &mut runs,
                    style_for(scopes.as_slice(), theme),
                    &source[cursor..end],
                );
            }
            cursor = end;
        }
        // A `Restore` without a matching `Clear` is malformed grammar state,
        // not a reason to lose the rest of the block.
        let _ = scopes.apply(op);
    }
    if cursor < display_end {
        push_run(
            &mut runs,
            style_for(scopes.as_slice(), theme),
            &source[cursor..display_end],
        );
    }

    runs.into_iter()
        .map(|(style, text)| Span::styled(text, style))
        .collect()
}

fn push_run(runs: &mut Vec<(Style, String)>, style: Style, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some((last_style, last_text)) = runs.last_mut()
        && *last_style == style
    {
        last_text.push_str(text);
        return;
    }
    runs.push((style, text.to_string()));
}

/// Map the innermost matching scope onto a palette colour. The inner scope
/// wins: a string inside a function body stays green even though the stack also
/// carries `source.rust`.
fn style_for(scopes: &[Scope], theme: Theme) -> Style {
    for scope in scopes.iter().rev() {
        let name = scope.to_string();
        if let Some(color) = color_for(&name, theme) {
            return Style::default().fg(color);
        }
    }
    Style::default().fg(theme.text)
}

fn color_for(name: &str, theme: Theme) -> Option<ratatui::style::Color> {
    if name == "comment" || name.starts_with("comment.") {
        return Some(theme.text_muted);
    }
    if name == "string" || name.starts_with("string.") || name.starts_with("constant.character") {
        return Some(theme.success);
    }
    if name.starts_with("constant.numeric") || name.starts_with("constant.language") {
        return Some(theme.primary);
    }
    if name == "keyword"
        || name.starts_with("keyword.")
        || name == "storage"
        || name.starts_with("storage.")
    {
        return Some(theme.accent);
    }
    if name.starts_with("entity.name.function")
        || name.starts_with("entity.name.type")
        || name.starts_with("entity.name.class")
        || name.starts_with("entity.name.tag")
        || name.starts_with("support.function")
        || name.starts_with("support.type")
        || name.starts_with("support.class")
        || name.starts_with("variable.function")
    {
        return Some(theme.secondary);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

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

    #[test]
    fn rust_keywords_strings_numbers_comments_and_functions_use_the_palette() {
        let theme = crate::theme::theme_from_palette(intron_core::palette::Palette::default());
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
    fn a_multi_line_comment_keeps_its_colour_on_later_lines() {
        let theme = crate::theme::theme_from_palette(intron_core::palette::Palette::default());
        let spans = highlight(
            Some("rust"),
            &lines(&["/* start", "still a comment", "end */ let x = 1;"]),
            theme,
        );
        let second: String = spans[1].iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(second, "still a comment");
        assert_eq!(spans[1][0].style.fg, Some(theme.text_muted));
    }

    #[test]
    fn an_unknown_language_falls_back_to_plain_text_without_panicking() {
        let theme = crate::theme::theme_from_palette(intron_core::palette::Palette::default());
        let spans = flat("not-a-language", "hello world", theme);
        assert_eq!(
            spans,
            vec![("hello world".to_string(), theme.text)],
            "unknown fences are plain text"
        );
        assert!(highlight(None, &lines(&["plain"]), theme)[0].len() == 1);
    }

    #[test]
    fn every_input_byte_survives_highlighting_and_wide_glyphs_are_whole() {
        let theme = crate::theme::theme_from_palette(intron_core::palette::Palette::default());
        let source = "fn 世界() { let s = \"🌍\"; }";
        let spans = highlight(Some("rust"), &lines(&[source]), theme);
        let text: String = spans[0].iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text, source);
        assert!(spans[0].iter().all(|span| !span.content.is_empty()));
    }

    #[test]
    fn common_fence_aliases_resolve_to_the_same_grammar() {
        let set = syntax_set();
        for alias in ["rust", "rs", "RS"] {
            assert_eq!(resolve(Some(alias), set).name, "Rust", "{alias}");
        }
        for alias in ["scheme", "scm", "ss", "racket"] {
            assert_eq!(resolve(Some(alias), set).name, "Scheme", "{alias}");
        }
        assert_eq!(resolve(Some("no-such-fence"), set).name, "Plain Text");
    }
}
