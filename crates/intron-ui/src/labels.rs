//! Readable labels for model and provider ids in the composer statusline.
//!
//! The ids stay the source of truth for the provider; these functions only make
//! the statusline legible. When a slug has a shape the mapping cannot describe
//! confidently, the raw slug is returned unchanged rather than a guess, so no
//! information is dropped silently.

/// A provider id such as `opencode-go`, as the statusline shows it.
pub fn provider_label(provider: &str) -> String {
    let provider = provider.trim();
    if provider.is_empty() {
        return String::new();
    }
    if !is_plain_slug(provider, '-') {
        return provider.to_string();
    }
    provider
        .split('-')
        .map(provider_label_word)
        .collect::<Vec<_>>()
        .join(" ")
}

/// A full `<provider>/<model>` id or a bare model id, as the statusline shows
/// it. The provider prefix is deliberately dropped: the composer line has a
/// separate provider segment, and a reader does not need `opencode-go` twice.
pub fn model_label(model: &str) -> String {
    let bare = model.rsplit('/').next().unwrap_or(model).trim();
    if bare.is_empty() {
        return model.trim().to_string();
    }
    // A slug with punctuation we do not model, or a non-ASCII name, is shown
    // verbatim. Guessing would be worse than the id itself.
    if !is_plain_slug(bare, '-') {
        return bare.to_string();
    }

    let mut words: Vec<String> = Vec::new();
    let mut pending_number: Option<String> = None;
    for token in bare.split('-') {
        if token.is_empty() {
            return bare.to_string();
        }
        if is_number(token) {
            // `claude-haiku-5-5` reads as version 5.5, not "5 5".
            match pending_number.as_mut() {
                Some(number) => {
                    number.push('.');
                    number.push_str(token);
                }
                None => pending_number = Some(token.to_string()),
            }
            continue;
        }
        if let Some(number) = pending_number.take() {
            words.push(number);
        }
        let Some(word) = model_word(token) else {
            // A mixed token such as `4o` is ambiguous; keep the raw id.
            return bare.to_string();
        };
        words.push(word);
    }
    if let Some(number) = pending_number.take() {
        words.push(number);
    }
    words.join(" ")
}

fn provider_word(word: &str) -> &str {
    match word {
        "opencode" => "OpenCode",
        "openai" => "OpenAI",
        "openrouter" => "OpenRouter",
        "anthropic" => "Anthropic",
        "ollama" => "Ollama",
        _ => "",
    }
}

fn provider_label_word(word: &str) -> String {
    let known = provider_word(word);
    if known.is_empty() {
        capitalize(word)
    } else {
        known.to_string()
    }
}

/// A model word, or `None` when the token mixes letters and digits in a way
/// that has no obvious display form.
fn model_word(token: &str) -> Option<String> {
    if let Some(rest) = token.strip_prefix('v')
        && !rest.is_empty()
        && rest.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
    {
        return Some(format!("V{rest}"));
    }
    if !token.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return None;
    }
    let known = match token {
        "gpt" => "GPT",
        "glm" => "GLM",
        "llm" => "LLM",
        "api" => "API",
        "deepseek" => "DeepSeek",
        "chatgpt" => "ChatGPT",
        _ => "",
    };
    if known.is_empty() {
        Some(capitalize(token))
    } else {
        Some(known.to_string())
    }
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

fn is_number(token: &str) -> bool {
    !token.is_empty()
        && token.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
        && token.chars().any(|ch| ch.is_ascii_digit())
        && token.matches('.').count() <= 1
        && !token.starts_with('.')
        && !token.ends_with('.')
}

/// Lower-case ASCII words joined by `separator`, with no empty parts.
fn is_plain_slug(text: &str, separator: char) -> bool {
    text.split(separator).all(|part| {
        !part.is_empty()
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '_')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_ids_become_readable_labels() {
        assert_eq!(
            model_label("opencode-go/claude-haiku-5-5"),
            "Claude Haiku 5.5"
        );
        assert_eq!(model_label("claude-haiku-4-5"), "Claude Haiku 4.5");
        assert_eq!(model_label("opencode-go/glm-5.3"), "GLM 5.3");
        assert_eq!(model_label("opencode-go/gpt-5.2-codex"), "GPT 5.2 Codex");
        assert_eq!(
            model_label("opencode-go/deepseek-v4.1-flash"),
            "DeepSeek V4.1 Flash"
        );
    }

    #[test]
    fn a_slug_without_a_provider_prefix_is_not_dropped() {
        assert_eq!(model_label("scripted"), "Scripted");
        assert_eq!(model_label("mock/scripted"), "Scripted");
    }

    #[test]
    fn ambiguous_slugs_keep_their_raw_spelling() {
        assert_eq!(model_label("opencode-go/gpt-4o"), "gpt-4o");
        assert_eq!(model_label("opencode-go/some_model"), "some_model");
        assert_eq!(model_label("weird model"), "weird model");
        assert_eq!(model_label(""), "");
    }

    #[test]
    fn provider_ids_become_readable_labels() {
        assert_eq!(provider_label("opencode-go"), "OpenCode Go");
        assert_eq!(provider_label("openai"), "OpenAI");
        assert_eq!(provider_label("local"), "Local");
        assert_eq!(provider_label(""), "");
    }
}
