use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::table::TableBorderStyle;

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

    /// Resolve and normalize the stored provider and model pair.
    pub fn selection(&self) -> Result<crate::selection::ModelSelection> {
        crate::selection::ModelSelection::from_current(&self.provider, &self.model)
    }

    /// Make `provider` a bare provider id and `model` a full provider/model id.
    pub fn normalize(&mut self) -> Result<()> {
        let selection = self.selection()?;
        self.provider = selection.provider;
        self.model = selection.model;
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
            _ => None,
        }
    }

    pub fn set(&mut self, key: &str, value: Value) -> Result<()> {
        let value_error = || Error::message(format!("bad value for setting {key}: {value}"));
        match key {
            "model" => self.model = value.as_str().ok_or_else(value_error)?.to_string(),
            "provider" => self.provider = value.as_str().ok_or_else(value_error)?.to_string(),
            "max-tokens" | "maxTokens" => {
                self.max_tokens = u32::try_from(value.as_u64().ok_or_else(value_error)?)
                    .map_err(|_| value_error())?
            }
            "max-turns" | "maxTurns" => {
                self.max_turns = u32::try_from(value.as_u64().ok_or_else(value_error)?)
                    .map_err(|_| value_error())?
            }
            "temperature" => self.temperature = value.as_f64().ok_or_else(value_error)?,
            "tool-timeout-ms" | "toolTimeoutMs" => {
                self.tool_timeout_ms = value.as_u64().ok_or_else(value_error)?
            }
            "eval-time-limit" | "evalTimeLimit" => {
                self.eval_time_limit = value.as_u64().ok_or_else(value_error)?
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
            _ => return Err(Error::message(format!("unknown setting: {key}"))),
        }
        Ok(())
    }

    pub fn as_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}
