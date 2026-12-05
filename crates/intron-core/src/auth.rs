use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config;
use crate::error::{Error, Result};
use crate::message::now_iso8601;
use crate::selection::canonical_provider;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthEntry {
    #[serde(rename = "type", default = "api_kind")]
    pub kind: String,
    pub key: String,
    #[serde(rename = "validatedAt", default)]
    pub validated_at: String,
}

fn api_kind() -> String {
    "api".to_string()
}

/// Credentials live in `auth.json` at 0600, in the same shape OpenCode uses.
#[derive(Debug, Clone, Default)]
pub struct AuthStore {
    path: PathBuf,
}

impl AuthStore {
    pub fn new() -> Self {
        Self {
            path: config::auth_file(),
        }
    }

    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read(&self) -> BTreeMap<String, AuthEntry> {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return BTreeMap::new();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn write(&self, entries: &BTreeMap<String, AuthEntry>) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            config::ensure_dir(parent)?;
        }
        let temp = self.path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(entries)?;
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&temp)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(text.as_bytes())?;
            file.write_all(b"\n")?;
        }
        std::fs::rename(&temp, &self.path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    pub fn store_key(&self, provider: &str, key: &str) -> Result<()> {
        let provider = canonical_provider(provider);
        let mut entries = self.read();
        entries.insert(
            provider.to_string(),
            AuthEntry {
                kind: api_kind(),
                key: key.to_string(),
                validated_at: now_iso8601(),
            },
        );
        self.write(&entries)
    }

    pub fn forget(&self, provider: &str) -> Result<()> {
        let provider = canonical_provider(provider);
        let mut entries = self.read();
        entries.remove(provider);
        self.write(&entries)
    }

    /// Look up a key for a provider or a `provider/model` reference. The
    /// explicit key wins, then the provider's environment variables, then the
    /// auth file.
    pub fn resolve_key(&self, provider: &str, explicit: Option<&str>) -> Option<String> {
        if let Some(key) = explicit.filter(|key| !key.is_empty()) {
            return Some(key.to_string());
        }
        let provider = canonical_provider(provider);
        for name in key_env_names(provider) {
            if let Ok(value) = std::env::var(name)
                && !value.is_empty()
            {
                return Some(value);
            }
        }
        self.read().get(provider).map(|entry| entry.key.clone())
    }

    /// Resolve a key or explain where to put one. The message names the
    /// provider, the auth file and the providers that already have keys.
    pub fn require_key(&self, provider: &str, explicit: Option<&str>) -> Result<String> {
        let provider = canonical_provider(provider);
        self.resolve_key(provider, explicit)
            .ok_or_else(|| Error::message(self.missing_key_message(provider)))
    }

    pub fn missing_key_message(&self, provider: &str) -> String {
        let provider = canonical_provider(provider);
        let stored = self.read();
        let names = if stored.is_empty() {
            "none".to_string()
        } else {
            stored.keys().cloned().collect::<Vec<_>>().join(", ")
        };
        let env = key_env_names(provider);
        let env_hint = if env.is_empty() {
            String::new()
        } else {
            format!(" or set {}", env.join("/"))
        };
        format!(
            "no API key for provider `{provider}`; looked in {}{}; providers with stored keys: {names}",
            self.path.display(),
            env_hint
        )
    }

    /// Import API-key entries from OpenCode's own auth file without touching
    /// its sqlite database.
    pub fn import_from_opencode(&self) -> Result<usize> {
        let home = std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into());
        let path = PathBuf::from(home).join(".local/share/opencode/auth.json");
        let Ok(text) = std::fs::read_to_string(path) else {
            return Ok(0);
        };
        let source: BTreeMap<String, AuthEntry> = serde_json::from_str(&text)?;
        let mut entries = self.read();
        let mut count = 0;
        for (provider, entry) in source {
            if entry.kind == "api" && !entry.key.is_empty() {
                entries.insert(provider, entry);
                count += 1;
            }
        }
        self.write(&entries)?;
        Ok(count)
    }
}

fn key_env_names(provider: &str) -> &'static [&'static str] {
    match provider {
        "opencode-go" => &["OPENCODE_API_KEY", "OPENCODE_GO_API_KEY"],
        _ => &[],
    }
}

pub fn mask_key(key: &str) -> String {
    if key.len() < 8 {
        return "********".to_string();
    }
    format!("{}...{}", &key[..4], &key[key.len() - 4..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_a_model_reference_as_its_bare_provider() {
        let directory = tempfile::tempdir().expect("tempdir");
        let store = AuthStore::at(directory.path().join("auth.json"));
        store
            .store_key("opencode-go", "sk-test")
            .expect("store key");

        assert_eq!(
            store.resolve_key("opencode-go/deepseek-v4.1-flash", None),
            Some("sk-test".to_string())
        );
    }

    #[test]
    fn missing_key_names_the_provider_file_and_stored_providers() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("auth.json");
        let store = AuthStore::at(&path);
        store.store_key("mock", "unused").expect("store key");

        let message = store.missing_key_message("opencode-go/deepseek-v4.1-flash");
        assert!(message.contains("provider `opencode-go`"), "{message}");
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(
            message.contains("providers with stored keys: mock"),
            "{message}"
        );
    }
}
