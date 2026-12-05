//! Provider and model selection.
//!
//! A model is always stored as `<provider>/<model>`, while a provider is always
//! a bare provider id. The CLI, the TUI commands and the protocol all resolve
//! their input through this module so a model can never imply a different
//! provider than the one the worker uses.

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// A canonical provider and model pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSelection {
    pub provider: String,
    /// The full `<provider>/<model>` id.
    pub model: String,
}

impl ModelSelection {
    /// Resolve CLI-style `--provider` and `--model` values against the current
    /// selection. `None` means the flag was not given.
    pub fn resolve(
        provider_flag: Option<&str>,
        model_flag: Option<&str>,
        current_provider: &str,
        current_model: &str,
    ) -> Result<Self> {
        let current_provider = canonical_provider(current_provider);
        if current_provider.is_empty() {
            return Err(Error::message("the current provider is empty"));
        }

        let (provider_from_flag, model_from_provider_flag) = match provider_flag {
            Some(value) => {
                let (provider, model) = split_reference("--provider", value)?;
                (Some(provider.to_string()), model.map(str::to_string))
            }
            None => (None, None),
        };
        let (provider_from_model, model_from_model) = match model_flag {
            Some(value) => {
                let (head, tail) = split_reference("--model", value)?;
                match tail {
                    Some(model) => (Some(head.to_string()), Some(model.to_string())),
                    None => (None, Some(head.to_string())),
                }
            }
            None => (None, None),
        };

        if let (Some(from_provider), Some(from_model)) = (&provider_from_flag, &provider_from_model)
            && from_provider != from_model
        {
            return Err(Error::message(format!(
                "--provider `{from_provider}` and --model `{from_model}/...` disagree on the provider"
            )));
        }

        let provider = provider_from_flag
            .or(provider_from_model)
            .unwrap_or_else(|| current_provider.to_string());

        let model = match (model_from_provider_flag, model_from_model) {
            (Some(from_provider), Some(from_model)) if from_provider != from_model => {
                return Err(Error::message(format!(
                    "--provider `{provider}/{from_provider}` and --model `{provider}/{from_model}` disagree on the model"
                )));
            }
            (Some(model), _) | (_, Some(model)) => model,
            (None, None) => current_model_for(&provider, current_provider, current_model),
        };

        Ok(Self {
            provider: provider.clone(),
            model: format!("{provider}/{model}"),
        })
    }

    /// Normalize a stored settings pair.
    pub fn from_current(provider: &str, model: &str) -> Result<Self> {
        Self::resolve(None, None, provider, model)
    }
}

/// One model offered by a provider, with the current selection marked.
///
/// The TUI model picker consumes this; `/model` with no arguments is not a
/// transcript list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    /// The full `<provider>/<model>` id.
    pub id: String,
    pub current: bool,
}

/// The bare provider id from a `provider` or `provider/model` reference.
pub fn canonical_provider(provider: &str) -> &str {
    provider
        .split_once('/')
        .map(|(provider, _)| provider)
        .unwrap_or(provider)
        .trim()
}

/// The default full model id for a provider.
pub fn default_model(provider: &str) -> String {
    format!("{provider}/{}", default_bare_model(provider))
}

fn default_bare_model(provider: &str) -> &str {
    match provider {
        "opencode-go" => "glm-5.3",
        "mock" => "scripted",
        _ => "default",
    }
}

fn current_model_for(provider: &str, current_provider: &str, current_model: &str) -> String {
    let (prefix, model) = match current_model.split_once('/') {
        Some((prefix, model)) => (Some(prefix.trim()), model.trim()),
        None => (None, current_model.trim()),
    };
    let same_owner = match prefix {
        Some(prefix) => prefix == provider,
        None => current_provider == provider,
    };
    if same_owner && !model.is_empty() {
        return model.to_string();
    }
    default_bare_model(provider).to_string()
}

fn split_reference<'a>(flag: &str, value: &'a str) -> Result<(&'a str, Option<&'a str>)> {
    let value = value.trim();
    if value.is_empty() {
        return Err(Error::message(format!("{flag} needs a provider or model")));
    }
    match value.split_once('/') {
        Some((head, tail)) => {
            let head = head.trim();
            let tail = tail.trim();
            if head.is_empty() {
                return Err(Error::message(format!(
                    "{flag} `{value}` has an empty provider before `/`"
                )));
            }
            if tail.is_empty() {
                return Err(Error::message(format!(
                    "{flag} `{value}` has an empty model after `/`"
                )));
            }
            Ok((head, Some(tail)))
        }
        None => Ok((value, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(
        provider: Option<&str>,
        model: Option<&str>,
        current_provider: &str,
        current_model: &str,
    ) -> ModelSelection {
        ModelSelection::resolve(provider, model, current_provider, current_model)
            .expect("selection should resolve")
    }

    #[test]
    fn provider_flag_carries_a_model() {
        let selection = resolve(
            Some("opencode-go/deepseek-v4.1-flash"),
            None,
            "opencode-go",
            "opencode-go/glm-5.3",
        );
        assert_eq!(selection.provider, "opencode-go");
        assert_eq!(selection.model, "opencode-go/deepseek-v4.1-flash");
    }

    #[test]
    fn model_flag_infers_the_provider() {
        let selection = resolve(
            None,
            Some("opencode-go/deepseek-v4.1-flash"),
            "mock",
            "mock/scripted",
        );
        assert_eq!(selection.provider, "opencode-go");
        assert_eq!(selection.model, "opencode-go/deepseek-v4.1-flash");
    }

    #[test]
    fn bare_model_uses_the_current_provider() {
        let selection = resolve(
            None,
            Some("deepseek-v4.1-flash"),
            "opencode-go",
            "opencode-go/glm-5.3",
        );
        assert_eq!(selection.provider, "opencode-go");
        assert_eq!(selection.model, "opencode-go/deepseek-v4.1-flash");
    }

    #[test]
    fn matching_provider_and_model_are_accepted() {
        let selection = resolve(
            Some("opencode-go/deepseek-v4.1-flash"),
            Some("opencode-go/deepseek-v4.1-flash"),
            "mock",
            "mock/scripted",
        );
        assert_eq!(selection.provider, "opencode-go");
        assert_eq!(selection.model, "opencode-go/deepseek-v4.1-flash");
    }

    #[test]
    fn provider_conflicts_are_reported() {
        let error = ModelSelection::resolve(
            Some("mock/scripted"),
            Some("opencode-go/glm-5.3"),
            "mock",
            "mock/scripted",
        )
        .expect_err("providers differ");
        assert!(
            error.to_string().contains("disagree on the provider"),
            "{error}"
        );
    }

    #[test]
    fn model_conflicts_are_reported() {
        let error = ModelSelection::resolve(
            Some("opencode-go/glm-5.3"),
            Some("opencode-go/deepseek-v4.1-flash"),
            "opencode-go",
            "opencode-go/glm-5.3",
        )
        .expect_err("models differ");
        assert!(
            error.to_string().contains("disagree on the model"),
            "{error}"
        );
    }

    #[test]
    fn switching_provider_without_a_model_uses_its_default() {
        let selection = resolve(Some("mock"), None, "opencode-go", "opencode-go/glm-5.3");
        assert_eq!(selection.provider, "mock");
        assert_eq!(selection.model, "mock/scripted");
    }

    #[test]
    fn stored_pair_is_normalized() {
        let selection = ModelSelection::from_current("opencode-go", "deepseek-v4.1-flash")
            .expect("bare model normalizes");
        assert_eq!(selection.provider, "opencode-go");
        assert_eq!(selection.model, "opencode-go/deepseek-v4.1-flash");
    }
}
