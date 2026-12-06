use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::palette::{Palette, Rgb};
use crate::table::TableBorderStyle;

/// The agents every catalog has, in display order. The two names mirror
/// OpenCode's defaults; a fuller profile (tools, model, permissions) belongs
/// with the subagent work, not with this display-only setting.
pub const DEFAULT_AGENTS: [&str; 2] = ["Build", "Plan"];

/// The agent a fresh settings file starts on.
pub const DEFAULT_AGENT: &str = "Build";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub model: String,
    pub provider: String,
    #[serde(rename = "maxTokens")]
    pub max_tokens: u32,
    #[serde(rename = "maxTurns")]
    pub max_turns: u32,
    pub temperature: f64,
    #[serde(rename = "toolTimeoutMs")]
    pub tool_timeout_ms: u64,
    #[serde(rename = "evalTimeLimit")]
    pub eval_time_limit: u64,
    #[serde(rename = "autoPersist")]
    pub auto_persist: bool,
    #[serde(rename = "recapAfterRun")]
    pub recap_after_run: bool,
    /// Border style for assistant-prose tables.
    #[serde(rename = "tableStyle", default)]
    pub table_style: TableBorderStyle,
    /// The four base colours every UI accent is derived from.
    #[serde(rename = "colorOrange", default = "default_orange")]
    pub color_orange: Rgb,
    #[serde(rename = "colorGreen", default = "default_green")]
    pub color_green: Rgb,
    #[serde(rename = "colorBlue", default = "default_blue")]
    pub color_blue: Rgb,
    #[serde(rename = "colorPurple", default = "default_purple")]
    pub color_purple: Rgb,
    /// Reasoning effort remembered per full `<provider>/<model>` id. A model
    /// absent here starts at its advertised default.
    #[serde(rename = "modelEffort", default)]
    pub model_effort: BTreeMap<String, String>,
    /// The agent catalog. [`DEFAULT_AGENTS`] always come first; a hand-written
    /// file may add names after them. The names are labels for now: selecting
    /// one does not yet swap tools, model or permissions.
    #[serde(default = "default_agents")]
    pub agents: Vec<String>,
    /// The active agent label. It must be one of `agents`; [`Settings::normalize`]
    /// repairs an unknown or missing value back to [`DEFAULT_AGENT`].
    #[serde(default = "default_agent")]
    pub agent: String,
    /// How many generations of subagents may nest. The root is depth 0 and may
    /// spawn when `max_depth >= 1`; a child at `max_depth` gets no `subagent`
    /// tool. Defaults to one level.
    #[serde(
        rename = "subagentDepth",
        alias = "maxDepth",
        default = "default_subagent_depth"
    )]
    pub subagent_depth: u32,
    /// How many child agents may run at once. Extra spawns queue; the tool
    /// still returns immediately. Defaults to four.
    #[serde(
        rename = "subagentConcurrency",
        default = "default_subagent_concurrency"
    )]
    pub subagent_concurrency: usize,
}

fn default_agents() -> Vec<String> {
    DEFAULT_AGENTS
        .iter()
        .map(|name| (*name).to_string())
        .collect()
}

fn default_agent() -> String {
    DEFAULT_AGENT.to_string()
}

fn default_subagent_depth() -> u32 {
    1
}

fn default_subagent_concurrency() -> usize {
    4
}

fn default_orange() -> Rgb {
    Palette::default().orange
}

fn default_green() -> Rgb {
    Palette::default().green
}

fn default_blue() -> Rgb {
    Palette::default().blue
}

fn default_purple() -> Rgb {
    Palette::default().purple
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            model: "opencode-go/glm-5.3".to_string(),
            provider: "opencode-go".to_string(),
            max_tokens: 8192,
            max_turns: 150,
            temperature: 1.0,
            tool_timeout_ms: 120_000,
            eval_time_limit: 10,
            auto_persist: true,
            recap_after_run: true,
            table_style: TableBorderStyle::Rounded,
            color_orange: default_orange(),
            color_green: default_green(),
            color_blue: default_blue(),
            color_purple: default_purple(),
            model_effort: BTreeMap::new(),
            agents: default_agents(),
            agent: default_agent(),
            subagent_depth: default_subagent_depth(),
            subagent_concurrency: default_subagent_concurrency(),
        }
    }
}

impl Settings {
    /// Load the persisted settings file, falling back to the defaults when it
    /// is missing or malformed. A malformed file is reported and ignored rather
    /// than preventing the harness from starting.
    pub fn load() -> Self {
        let path = crate::config::settings_file();
        if !path.exists() {
            return Self::default();
        }
        match Self::load_from(&path) {
            Ok(settings) => settings,
            Err(error) => {
                tracing::warn!(%error, "could not load settings; using defaults");
                Self::default()
            }
        }
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut settings: Self = serde_json::from_str(&text)?;
        settings.normalize()?;
        Ok(settings)
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&crate::config::settings_file())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            crate::config::ensure_dir(parent)?;
        }
        let temp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(&temp, format!("{text}\n"))?;
        std::fs::rename(&temp, path)?;
        Ok(())
    }

    /// The four base colours as one value for the UI and Scheme host.
    pub fn palette(&self) -> Palette {
        Palette {
            orange: self.color_orange,
            green: self.color_green,
            blue: self.color_blue,
            purple: self.color_purple,
        }
    }

    /// Resolve and normalize the stored provider and model pair.
    pub fn selection(&self) -> Result<crate::selection::ModelSelection> {
        crate::selection::ModelSelection::from_current(&self.provider, &self.model)
    }

    /// The stored effort for a model. The full id is preferred; a bare id is
    /// accepted so a hand-written settings file can use either spelling.
    pub fn effort_for(&self, model: &str) -> Option<&str> {
        let bare = model
            .split_once('/')
            .map(|(_, model)| model)
            .unwrap_or(model);
        self.model_effort
            .get(model)
            .or_else(|| self.model_effort.get(bare))
            .map(String::as_str)
    }

    /// Remember an effort for the full model id.
    pub fn set_effort(&mut self, model: &str, level: &str) {
        self.model_effort
            .insert(model.to_string(), level.to_string());
    }

    /// The agent catalog with the defaults first and any configured extras
    /// kept in order, without duplicates.
    pub fn agent_catalog(&self) -> Vec<String> {
        let mut names: Vec<String> = DEFAULT_AGENTS
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        for name in &self.agents {
            let name = name.trim();
            if !name.is_empty() && !names.iter().any(|known| known.eq_ignore_ascii_case(name)) {
                names.push(name.to_string());
            }
        }
        names
    }

    /// Select an agent by name, case-insensitively, returning its canonical
    /// spelling from the catalog. An unknown name is rejected rather than
    /// silently replaced, so `/agent buidl` can say what is available.
    pub fn set_agent(&mut self, name: &str) -> Result<String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::message("agent needs a name, e.g. /agent Plan"));
        }
        self.agents = self.agent_catalog();
        match self
            .agents
            .iter()
            .find(|known| known.eq_ignore_ascii_case(name))
        {
            Some(canonical) => {
                self.agent = canonical.clone();
                Ok(canonical.clone())
            }
            None => Err(Error::message(format!(
                "unknown agent `{name}`; choose one of: {}",
                self.agents.join(", ")
            ))),
        }
    }

    /// Add an agent name to the configurable catalog. Defaults are never
    /// duplicated; an existing name is returned as-is.
    pub fn add_agent(&mut self, name: &str) -> Result<String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::message("agent needs a name"));
        }
        self.agents = self.agent_catalog();
        if let Some(canonical) = self
            .agents
            .iter()
            .find(|known| known.eq_ignore_ascii_case(name))
        {
            return Ok(canonical.clone());
        }
        let name = name.to_string();
        self.agents.push(name.clone());
        Ok(name)
    }

    /// Make the catalog contain the defaults and the selected agent one of the
    /// catalog, keeping an explicit extra name intact.
    fn normalize_agents(&mut self) {
        self.agents = self.agent_catalog();
        match self
            .agents
            .iter()
            .find(|known| known.eq_ignore_ascii_case(self.agent.trim()))
        {
            Some(canonical) => self.agent = canonical.clone(),
            None => self.agent = DEFAULT_AGENT.to_string(),
        }
    }

    /// Make `provider` a bare provider id and `model` a full provider/model id.
    pub fn normalize(&mut self) -> Result<()> {
        let selection = self.selection()?;
        self.provider = selection.provider;
        self.model = selection.model;
        self.normalize_agents();
        Ok(())
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        match key {
            "model" => Some(Value::String(self.model.clone())),
            "provider" => Some(Value::String(self.provider.clone())),
            "max-tokens" | "maxTokens" => Some(Value::from(self.max_tokens)),
            "max-turns" | "maxTurns" => Some(Value::from(self.max_turns)),
            "temperature" => Some(Value::from(self.temperature)),
            "tool-timeout-ms" | "toolTimeoutMs" => Some(Value::from(self.tool_timeout_ms)),
            "eval-time-limit" | "evalTimeLimit" => Some(Value::from(self.eval_time_limit)),
            "auto-persist" | "autoPersist" => Some(Value::Bool(self.auto_persist)),
            "recap-after-run" | "recapAfterRun" => Some(Value::Bool(self.recap_after_run)),
            "table-style" | "tableStyle" => {
                Some(Value::String(self.table_style.as_str().to_string()))
            }
            "color-orange" | "colorOrange" => Some(Value::String(self.color_orange.to_hex())),
            "color-green" | "colorGreen" => Some(Value::String(self.color_green.to_hex())),
            "color-blue" | "colorBlue" => Some(Value::String(self.color_blue.to_hex())),
            "color-purple" | "colorPurple" => Some(Value::String(self.color_purple.to_hex())),
            "model-effort" | "modelEffort" => Some(
                serde_json::to_value(&self.model_effort)
                    .unwrap_or(Value::Object(Default::default())),
            ),
            "agent" => Some(Value::String(self.agent.clone())),
            "agents" => {
                Some(serde_json::to_value(&self.agents).unwrap_or(Value::Array(Default::default())))
            }
            "subagent-depth" | "subagentDepth" | "max-depth" | "maxDepth" => {
                Some(Value::from(self.subagent_depth))
            }
            "subagent-concurrency" | "subagentConcurrency" => {
                Some(Value::from(self.subagent_concurrency))
            }
            _ => None,
        }
    }

    pub fn set(&mut self, key: &str, value: Value) -> Result<()> {
        let value_error = || Error::message(format!("bad value for setting {key}: {value}"));
        // A Scheme exact integer reaches JSON as `1.0`, so a count setting must
        // accept an integral float as well as a u64.
        let as_count = |value: &Value| -> Option<u64> {
            value.as_u64().or_else(|| {
                value
                    .as_f64()
                    .filter(|number| number.is_finite() && *number >= 0.0 && number.fract() == 0.0)
                    .map(|number| number as u64)
            })
        };
        match key {
            "model" => self.model = value.as_str().ok_or_else(value_error)?.to_string(),
            "provider" => self.provider = value.as_str().ok_or_else(value_error)?.to_string(),
            "max-tokens" | "maxTokens" => {
                self.max_tokens = u32::try_from(as_count(&value).ok_or_else(value_error)?)
                    .map_err(|_| value_error())?
            }
            "max-turns" | "maxTurns" => {
                self.max_turns = u32::try_from(as_count(&value).ok_or_else(value_error)?)
                    .map_err(|_| value_error())?
            }
            "temperature" => self.temperature = value.as_f64().ok_or_else(value_error)?,
            "tool-timeout-ms" | "toolTimeoutMs" => {
                self.tool_timeout_ms = as_count(&value).ok_or_else(value_error)?
            }
            "eval-time-limit" | "evalTimeLimit" => {
                self.eval_time_limit = as_count(&value).ok_or_else(value_error)?
            }
            "auto-persist" | "autoPersist" => {
                self.auto_persist = value.as_bool().ok_or_else(value_error)?
            }
            "recap-after-run" | "recapAfterRun" => {
                self.recap_after_run = value.as_bool().ok_or_else(value_error)?
            }
            "table-style" | "tableStyle" => {
                let style = value.as_str().ok_or_else(|| {
                    Error::message(format!(
                        "bad value for setting {key}: {value}; expected one of: {}",
                        TableBorderStyle::keywords()
                    ))
                })?;
                self.table_style = style.parse()?;
            }
            "color-orange" | "colorOrange" => {
                self.color_orange = color_setting(key, &value)?;
            }
            "color-green" | "colorGreen" => {
                self.color_green = color_setting(key, &value)?;
            }
            "color-blue" | "colorBlue" => {
                self.color_blue = color_setting(key, &value)?;
            }
            "color-purple" | "colorPurple" => {
                self.color_purple = color_setting(key, &value)?;
            }
            "model-effort" | "modelEffort" => {
                let object = value.as_object().ok_or_else(|| {
                    Error::message(format!(
                        "bad value for setting {key}: {value}; expected an object of model ids to effort levels"
                    ))
                })?;
                let mut efforts = BTreeMap::new();
                for (model, level) in object {
                    let level = level.as_str().ok_or_else(|| {
                        Error::message(format!(
                            "bad value for setting {key}: the level for {model} must be a string"
                        ))
                    })?;
                    efforts.insert(model.clone(), level.to_string());
                }
                self.model_effort = efforts;
            }
            "agent" => {
                let name = value.as_str().ok_or_else(value_error)?;
                self.set_agent(name)?;
            }
            "agents" => {
                let list = value.as_array().ok_or_else(|| {
                    Error::message(format!(
                        "bad value for setting {key}: {value}; expected a list of agent names"
                    ))
                })?;
                let mut names: Vec<String> = DEFAULT_AGENTS
                    .iter()
                    .map(|name| (*name).to_string())
                    .collect();
                for name in list {
                    let name = name.as_str().ok_or_else(|| {
                        Error::message(format!(
                            "bad value for setting {key}: every agent name must be a string"
                        ))
                    })?;
                    let name = name.trim();
                    if !name.is_empty()
                        && !names.iter().any(|known| known.eq_ignore_ascii_case(name))
                    {
                        names.push(name.to_string());
                    }
                }
                self.agents = names;
                if !self
                    .agents
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(self.agent.trim()))
                {
                    self.agent = DEFAULT_AGENT.to_string();
                }
            }
            "subagent-depth" | "subagentDepth" | "max-depth" | "maxDepth" => {
                self.subagent_depth = u32::try_from(as_count(&value).ok_or_else(value_error)?)
                    .map_err(|_| value_error())?
            }
            "subagent-concurrency" | "subagentConcurrency" => {
                self.subagent_concurrency =
                    usize::try_from(as_count(&value).ok_or_else(value_error)?)
                        .map_err(|_| value_error())?
                        .max(1)
            }
            _ => return Err(Error::message(format!("unknown setting: {key}"))),
        }
        Ok(())
    }

    pub fn as_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

fn color_setting(key: &str, value: &Value) -> Result<Rgb> {
    let text = value.as_str().ok_or_else(|| {
        Error::message(format!(
            "bad value for setting {key}: {value}; expected #rrggbb or #rgb"
        ))
    })?;
    Rgb::parse(text)
        .map_err(|error| Error::message(format!("bad value for setting {key}: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_defaults_match_the_established_theme() {
        let settings = Settings::default();
        let palette = settings.palette();
        assert_eq!(palette.orange.to_hex(), "#fab283");
        assert_eq!(palette.green.to_hex(), "#7fd88f");
        assert_eq!(palette.blue.to_hex(), "#5c9cf5");
        assert_eq!(palette.purple.to_hex(), "#9d7cd8");
        for key in ["colorOrange", "color-green", "colorBlue", "color-purple"] {
            assert!(settings.get(key).is_some(), "{key}");
        }
    }

    #[test]
    fn palette_settings_round_trip_through_json_and_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        settings
            .set("colorOrange", Value::String("#ff8800".to_string()))
            .expect("orange");
        settings
            .set("colorGreen", Value::String("#0f8".to_string()))
            .expect("green");
        assert_eq!(
            settings.get("colorOrange"),
            Some(Value::String("#ff8800".to_string()))
        );
        assert_eq!(
            settings.get("color-green"),
            Some(Value::String("#00ff88".to_string()))
        );
        let json = settings.as_json();
        assert_eq!(json["colorOrange"], "#ff8800");
        assert_eq!(json["colorGreen"], "#00ff88");

        settings.save_to(&path).expect("save");
        let loaded = Settings::load_from(&path).expect("load");
        assert_eq!(loaded.palette().orange.to_hex(), "#ff8800");
        assert_eq!(loaded.palette().green.to_hex(), "#00ff88");
        assert_eq!(loaded.palette().blue, Palette::default().blue);
    }

    #[test]
    fn an_invalid_palette_colour_is_rejected() {
        let mut settings = Settings::default();
        for value in ["ff8800", "#ff88", "#gggggg", "#12345"] {
            let error = settings
                .set("colorOrange", Value::String(value.to_string()))
                .expect_err(value);
            assert!(error.to_string().contains("colorOrange"), "{error}");
            assert_eq!(settings.palette(), Palette::default());
        }
        // A non-string is rejected too.
        let error = settings
            .set("colorBlue", Value::from(12))
            .expect_err("number");
        assert!(error.to_string().contains("colorBlue"), "{error}");
    }

    #[test]
    fn old_settings_files_get_the_default_palette() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{
                "model": "opencode-go/glm-5.3",
                "provider": "opencode-go",
                "maxTokens": 8192,
                "maxTurns": 150,
                "temperature": 1.0,
                "toolTimeoutMs": 120000,
                "evalTimeLimit": 10,
                "autoPersist": true,
                "recapAfterRun": true,
                "tableStyle": "rounded"
            }"#,
        )
        .expect("write");
        let settings = Settings::load_from(&path).expect("load");
        assert_eq!(settings.palette(), Palette::default());
        assert!(settings.model_effort.is_empty());
        assert_eq!(settings.subagent_depth, 1);
        assert_eq!(settings.subagent_concurrency, 4);
    }

    #[test]
    fn subagent_depth_and_concurrency_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        settings
            .set("subagentDepth", Value::from(2))
            .expect("depth");
        settings
            .set("subagent-concurrency", Value::from(1))
            .expect("concurrency");
        assert_eq!(settings.get("subagentDepth"), Some(Value::from(2)));
        assert_eq!(settings.get("subagentConcurrency"), Some(Value::from(1)));
        settings.save_to(&path).expect("save");
        let loaded = Settings::load_from(&path).expect("load");
        assert_eq!(loaded.subagent_depth, 2);
        assert_eq!(loaded.subagent_concurrency, 1);

        // A Scheme exact integer reaches JSON as `2.0`; a count setting accepts
        // an integral float.
        let mut settings = Settings::default();
        settings
            .set("subagentConcurrency", Value::from(2.0))
            .expect("an integral float is a count");
        assert_eq!(settings.subagent_concurrency, 2);
        let error = settings
            .set("subagentConcurrency", Value::from(1.5))
            .expect_err("a fraction is not a count");
        assert!(error.to_string().contains("subagentConcurrency"), "{error}");

        // `maxDepth` is an accepted alias for a hand-written file.
        std::fs::write(
            &path,
            r#"{
                "model": "mock/scripted",
                "provider": "mock",
                "maxTokens": 8192,
                "maxTurns": 150,
                "temperature": 1.0,
                "toolTimeoutMs": 120000,
                "evalTimeLimit": 10,
                "autoPersist": true,
                "recapAfterRun": true,
                "subagentConcurrency": 0,
                "maxDepth": 3
            }"#,
        )
        .expect("write");
        let loaded = Settings::load_from(&path).expect("load alias");
        assert_eq!(loaded.subagent_depth, 3);
        assert_eq!(loaded.subagent_concurrency, 0);
    }

    #[test]
    fn model_effort_round_trips_through_json_and_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        settings.set_effort("opencode-go/claude-haiku-5-5", "high");
        settings.set_effort("mock/scripted", "medium");

        assert_eq!(
            settings.effort_for("opencode-go/claude-haiku-5-5"),
            Some("high")
        );
        // A hand-written bare key is found from a full id.
        settings.set_effort("bare-model", "low");
        assert_eq!(settings.effort_for("mock/bare-model"), Some("low"));
        assert_eq!(settings.effort_for("scripted"), None);

        let json = settings.as_json();
        assert_eq!(json["modelEffort"]["opencode-go/claude-haiku-5-5"], "high");
        assert_eq!(
            settings.get("modelEffort").and_then(|value| {
                value
                    .get("mock/scripted")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }),
            Some("medium".to_string())
        );

        settings.save_to(&path).expect("save");
        let loaded = Settings::load_from(&path).expect("load");
        assert_eq!(
            loaded.effort_for("opencode-go/claude-haiku-5-5"),
            Some("high")
        );
        assert_eq!(loaded.effort_for("mock/scripted"), Some("medium"));
    }

    #[test]
    fn model_effort_accepts_an_object_and_rejects_other_values() {
        let mut settings = Settings::default();
        settings
            .set(
                "modelEffort",
                serde_json::json!({"mock/a": "low", "mock/b": "high"}),
            )
            .expect("an object of strings");
        assert_eq!(settings.effort_for("mock/a"), Some("low"));
        assert_eq!(settings.model_effort.len(), 2);

        let error = settings
            .set("modelEffort", serde_json::json!({"mock/a": 3}))
            .expect_err("a number is not a level");
        assert!(error.to_string().contains("must be a string"), "{error}");
        assert_eq!(settings.effort_for("mock/a"), Some("low"));
    }

    #[test]
    fn the_agent_catalog_starts_with_build_and_plan() {
        let settings = Settings::default();
        assert_eq!(settings.agent_catalog(), ["Build", "Plan"]);
        assert_eq!(settings.agent, DEFAULT_AGENT);
        assert_eq!(
            settings.get("agent"),
            Some(Value::String("Build".to_string()))
        );
    }

    #[test]
    fn a_configured_agent_list_keeps_the_defaults_and_adds_extras() {
        let mut settings = Settings::default();
        settings
            .set(
                "agents",
                serde_json::json!(["Plan", "Review", "review", ""]),
            )
            .expect("a list of names");
        assert_eq!(settings.agent_catalog(), ["Build", "Plan", "Review"]);
        settings
            .set("agent", Value::String("review".to_string()))
            .expect("a known agent, case-insensitively");
        assert_eq!(settings.agent, "Review");

        let error = settings
            .set("agent", Value::String("Missing".to_string()))
            .expect_err("an unknown agent is rejected");
        assert!(error.to_string().contains("unknown agent"), "{error}");
        assert_eq!(settings.agent, "Review");
    }

    #[test]
    fn an_old_or_unknown_agent_repairs_to_build_on_load() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        let settings = Settings {
            agent: "Missing".to_string(),
            agents: vec!["Plan".to_string()],
            ..Settings::default()
        };
        settings.save_to(&path).expect("save");
        let loaded = Settings::load_from(&path).expect("load");
        assert_eq!(loaded.agent, "Build");
        assert_eq!(loaded.agent_catalog(), ["Build", "Plan"]);
    }
}
