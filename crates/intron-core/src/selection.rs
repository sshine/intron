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
    /// The resolved reasoning effort, when a model advertises levels.
    pub effort: Option<String>,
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
            effort: None,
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
/// transcript list. `efforts` is the provider's advertised reasoning-effort
/// list, in catalog order, and `default_effort` is its advertised default.
/// `effort` is the effective level for this model: the stored setting when it
/// is advertised, otherwise the advertised or middle level. A model with no
/// advertised efforts never offers effort selection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    /// The full `<provider>/<model>` id.
    pub id: String,
    pub current: bool,
    #[serde(default)]
    pub efforts: Vec<String>,
    #[serde(
        rename = "defaultEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub default_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl ModelChoice {
    /// A choice with no effort metadata, in catalog order.
    pub fn new(id: impl Into<String>, current: bool) -> Self {
        Self {
            id: id.into(),
            current,
            ..Self::default()
        }
    }
}

/// The provider id of a full `<provider>/<model>` id.
pub fn model_provider(id: &str) -> &str {
    canonical_provider(id)
}

/// The fuzzy ranking of one model id against `query`.
///
/// Lower is better. Exact, prefix, substring and subsequence matches occupy
/// separate bands, so a weaker match kind never outranks a stronger one. A
/// match on the bare model id is as good as the same match on the full id.
/// The current provider wins over another provider: the penalty is larger than
/// any match score, so provider preference comes before match quality.
pub fn model_match_score(query: &str, id: &str, preferred_provider: &str) -> Option<u32> {
    let score = best_id_score(query.trim(), id)?;
    let penalty = if model_provider(id) == preferred_provider {
        0
    } else {
        OTHER_PROVIDER_PENALTY
    };
    Some(score.saturating_add(penalty))
}

/// The best fuzzy match, preferring `preferred_provider`, then score, then
/// catalog order. Ties keep the earlier item, which is how a provider that
/// lists newest models first resolves `haiku` to 5.5 rather than 4.5.
pub fn best_model_match<'a>(
    models: &'a [ModelChoice],
    query: &str,
    preferred_provider: &str,
) -> Option<&'a ModelChoice> {
    let mut best: Option<(u32, &ModelChoice)> = None;
    for choice in models {
        let Some(score) = model_match_score(query, &choice.id, preferred_provider) else {
            continue;
        };
        if best.is_none_or(|(best_score, _)| score < best_score) {
            best = Some((score, choice));
        }
    }
    best.map(|(_, choice)| choice)
}

/// The matching model ids in display order.
pub fn ranked_models<'a>(
    models: &'a [ModelChoice],
    query: &str,
    preferred_provider: &str,
) -> Vec<&'a ModelChoice> {
    let mut ranked: Vec<(u32, usize, &ModelChoice)> = models
        .iter()
        .enumerate()
        .filter_map(|(index, choice)| {
            model_match_score(query, &choice.id, preferred_provider)
                .map(|score| (score, index, choice))
        })
        .collect();
    ranked.sort_by_key(|(score, index, _)| (*score, *index));
    ranked.into_iter().map(|(_, _, choice)| choice).collect()
}

/// A fallback level list when a provider cannot describe a model.
pub const FALLBACK_EFFORTS: &[&str] = &["low", "medium", "high"];

/// The fallback level when a model advertises no usable default.
pub const FALLBACK_EFFORT: &str = "high";

/// The default level for a model: its advertised default when that is in the
/// advertised list, otherwise the middle advertised level, otherwise `None`
/// when the model offers no effort selection at all.
///
/// A two-level list such as `["low", "high"]` therefore falls back to `high`.
pub fn default_effort(efforts: &[String], advertised: Option<&str>) -> Option<String> {
    if efforts.is_empty() {
        return None;
    }
    if let Some(advertised) = advertised
        && efforts.iter().any(|effort| effort == advertised)
    {
        return Some(advertised.to_string());
    }
    efforts.get(efforts.len() / 2).cloned()
}

/// The effective level for a model: a stored level wins only when the model
/// advertises it; everything else falls back to [`default_effort`].
pub fn effective_effort(
    stored: Option<&str>,
    efforts: &[String],
    advertised: Option<&str>,
) -> Option<String> {
    if let Some(stored) = stored
        && efforts.iter().any(|effort| effort == stored)
    {
        return Some(stored.to_string());
    }
    default_effort(efforts, advertised)
}

/// The effective level for a choice, given the stored setting for its id.
pub fn choice_effort(stored: Option<&str>, choice: &ModelChoice) -> Option<String> {
    effective_effort(stored, &choice.efforts, choice.default_effort.as_deref())
}

pub fn effort_is_advertised(level: &str, efforts: &[String]) -> bool {
    efforts.iter().any(|effort| effort == level)
}

/// The score gap between the current provider and every other provider.
const OTHER_PROVIDER_PENALTY: u32 = 100_000;

fn best_id_score(query: &str, id: &str) -> Option<u32> {
    let bare = id.split_once('/').map(|(_, model)| model).unwrap_or(id);
    [id, bare]
        .into_iter()
        .filter_map(|candidate| fuzzy_score(query, candidate))
        .min()
}

fn fuzzy_score(query: &str, candidate: &str) -> Option<u32> {
    if query.is_empty() {
        return Some(0);
    }
    let query = query.to_lowercase();
    let candidate = candidate.to_lowercase();
    if candidate == query {
        return Some(0);
    }
    if candidate.starts_with(&query) {
        return Some(10 + (candidate.len() - query.len()).min(9) as u32);
    }
    if let Some(position) = candidate.find(&query) {
        return Some(100 + position as u32);
    }
    subsequence_score(&query, &candidate).map(|gap| 1_000 + gap)
}

/// Greedy subsequence matching with a gap penalty: skipped characters before
/// the first match and between matches make a match worse.
fn subsequence_score(query: &str, candidate: &str) -> Option<u32> {
    let mut positions = Vec::new();
    let mut characters = candidate.char_indices();
    for wanted in query.chars() {
        let (position, _) = characters.find(|(_, character)| *character == wanted)?;
        positions.push(position);
    }
    let first = *positions.first()?;
    let last = *positions.last()?;
    let matched = query.chars().count().saturating_sub(1);
    let gap = last.saturating_sub(first).saturating_sub(matched);
    Some((first as u32).saturating_add(gap as u32))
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

    fn choice(id: &str) -> ModelChoice {
        ModelChoice::new(id, false)
    }

    #[test]
    fn haiku_prefers_the_newest_catalog_entry() {
        let models = vec![
            choice("opencode-go/claude-haiku-5-5"),
            choice("opencode-go/claude-haiku-4-5"),
        ];
        let best = best_model_match(&models, "haiku", "opencode-go").expect("haiku matches");
        assert_eq!(best.id, "opencode-go/claude-haiku-5-5");
    }

    #[test]
    fn fuzzy_ties_prefer_the_current_provider_before_the_score() {
        let models = vec![
            choice("other-provider/haiku"),
            choice("opencode-go/claude-haiku-5-5"),
        ];
        let best = best_model_match(&models, "haiku", "opencode-go").expect("haiku matches");
        assert_eq!(best.id, "opencode-go/claude-haiku-5-5");
        assert!(
            model_match_score("haiku", "other-provider/haiku", "opencode-go").expect("exact match")
                > model_match_score("haiku", "opencode-go/claude-haiku-5-5", "opencode-go")
                    .expect("substring match")
        );
    }

    #[test]
    fn fuzzy_ranking_is_exact_then_prefix_then_substring_then_subsequence() {
        let models = vec![
            choice("mock/claude-prefix"),
            choice("mock/my-claude-model"),
            choice("mock/c-l-a-u-d-e"),
            choice("mock/claude"),
        ];
        let ranked: Vec<&str> = ranked_models(&models, "claude", "mock")
            .into_iter()
            .map(|model| model.id.as_str())
            .collect();
        assert_eq!(
            ranked,
            vec![
                "mock/claude",
                "mock/claude-prefix",
                "mock/my-claude-model",
                "mock/c-l-a-u-d-e",
            ]
        );
    }

    #[test]
    fn fuzzy_matches_a_subsequence_with_a_gap_penalty() {
        let models = vec![choice("opencode-go/claude-haiku-5-5")];
        assert_eq!(
            best_model_match(&models, "ch55", "opencode-go").map(|model| model.id.as_str()),
            Some("opencode-go/claude-haiku-5-5")
        );
        assert_eq!(
            best_model_match(&models, "clh55", "opencode-go").map(|model| model.id.as_str()),
            Some("opencode-go/claude-haiku-5-5")
        );
    }

    #[test]
    fn fuzzy_returns_none_when_nothing_matches() {
        let models = vec![choice("opencode-go/claude-haiku-5-5")];
        assert_eq!(best_model_match(&models, "zzz", "opencode-go"), None);
        assert!(ranked_models(&models, "zzz", "opencode-go").is_empty());
    }

    #[test]
    fn the_middle_advertised_level_is_the_fallback_default() {
        let five = ["low", "medium", "high", "xhigh", "max"]
            .map(str::to_string)
            .to_vec();
        assert_eq!(default_effort(&five, None).as_deref(), Some("high"));
        let three = ["low", "medium", "high"].map(str::to_string).to_vec();
        assert_eq!(default_effort(&three, None).as_deref(), Some("medium"));
    }

    #[test]
    fn an_advertised_default_beats_the_middle_level() {
        let efforts = ["low", "medium", "high"].map(str::to_string).to_vec();
        assert_eq!(
            default_effort(&efforts, Some("low")).as_deref(),
            Some("low")
        );
        // A default that is not advertised is ignored.
        assert_eq!(
            default_effort(&efforts, Some("max")).as_deref(),
            Some("medium")
        );
    }

    #[test]
    fn two_levels_fall_back_to_high_and_no_levels_offer_nothing() {
        let high = ["low", "high"].map(str::to_string).to_vec();
        assert_eq!(default_effort(&high, None).as_deref(), Some("high"));
        assert_eq!(default_effort(&[], None), None);
        assert_eq!(effective_effort(Some("high"), &[], None), None);
    }

    #[test]
    fn a_stored_level_wins_only_when_the_model_advertises_it() {
        let efforts = ["low", "medium", "high"].map(str::to_string).to_vec();
        assert_eq!(
            effective_effort(Some("high"), &efforts, Some("medium")).as_deref(),
            Some("high")
        );
        assert_eq!(
            effective_effort(Some("max"), &efforts, Some("medium")).as_deref(),
            Some("medium")
        );
    }
}
