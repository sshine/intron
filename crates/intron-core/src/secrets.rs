//! Secrets that belong in the system keyring rather than in a file.
//!
//! SecretSpec owns the manifest and the provider selection. The manifest lives
//! beside the rest of intron's config; the user-global
//! `~/.config/secretspec/config.toml` selects the keyring provider. Values are
//! only ever read into memory, never written to a log or an error string.
//!
//! This is deliberately separate from [`crate::auth::AuthStore`], which stores
//! model-provider keys in `auth.json`. A tool key such as `TAVILY_API_KEY`
//! must not be copied there.

use std::fs;
use std::path::PathBuf;

use secretspec::{NamedResolution, SecretSpecError, Secrets};

use crate::config;
use crate::error::{Error, Result};

/// Why a tool is asking. SecretSpec can require a reason when it runs under an
/// agent, and this is the honest one.
const REASON: &str = "intron tool call";

/// The default manifest. It declares optional tool keys so `set-secret` has a
/// destination without making intron fail to boot when a key is absent.
const DEFAULT_MANIFEST: &str = r#"[project]
name = "intron"
revision = "1.0"

[profiles.default]
TAVILY_API_KEY = { description = "Tavily API key from https://app.tavily.com/home", required = false }
"#;

/// `$XDG_CONFIG_HOME/intron/secretspec.toml`.
pub fn secretspec_file() -> PathBuf {
    config::config_dir().join("secretspec.toml")
}

/// Write the default manifest if it is missing and return its path.
///
/// An existing manifest is never overwritten: it may declare more keys, pin a
/// provider or carry comments. A corrupt file is left for SecretSpec to report.
pub fn ensure_manifest() -> Result<PathBuf> {
    let path = secretspec_file();
    if path.exists() {
        return Ok(path);
    }
    if let Some(parent) = path.parent() {
        config::ensure_dir(parent)?;
    }
    fs::write(&path, DEFAULT_MANIFEST)?;
    Ok(path)
}

/// Resolve `name` from the environment first, then from SecretSpec.
///
/// The environment wins so a test or a one-off shell command can override the
/// keyring without editing it. A missing secret is `None`, not an error; a
/// missing manifest is also `None`, so a tool can say how to set the key
/// instead of failing to start. The value is never logged.
pub fn resolve_secret(name: &str) -> Result<Option<String>> {
    if let Ok(value) = std::env::var(name) {
        let value = value.trim();
        if !value.is_empty() {
            return Ok(Some(value.to_string()));
        }
    }

    let path = secretspec_file();
    if !path.exists() {
        return Ok(None);
    }

    let secrets = Secrets::load_from(&path)
        .map_err(|error| secretspec_error("resolve", name, error))?
        .with_reason(REASON);

    match secrets.resolve_named(name) {
        Ok(NamedResolution::Resolved(secret)) => {
            if let Some(value) = secret.value {
                let value = value.trim();
                if !value.is_empty() {
                    return Ok(Some(value.to_string()));
                }
            }
            // A secret declared with `as_path` exposes a temporary file.
            if let Some(path) = secret.path {
                let value = fs::read_to_string(path)?;
                let value = value.trim();
                if !value.is_empty() {
                    return Ok(Some(value.to_string()));
                }
            }
            Ok(None)
        }
        Ok(NamedResolution::Missing { .. } | NamedResolution::Undeclared) => Ok(None),
        Err(error) => Err(secretspec_error("resolve", name, error)),
    }
}

/// Store `value` for `name` through SecretSpec's configured provider.
///
/// The manifest is created first so a fresh checkout has a declaration to
/// write. When no provider is configured the error names the command that
/// fixes it.
pub fn set_secret(name: &str, value: &str) -> Result<()> {
    let path = ensure_manifest()?;
    let secrets = Secrets::load_from(&path)
        .map_err(|error| secretspec_error("store", name, error))?
        .with_reason(REASON);
    secrets
        .set_text(name, value)
        .map_err(|error| secretspec_error("store", name, error))
}

/// Name the failing action and, when SecretSpec did not already, the command
/// that configures a provider. The error never contains the secret value.
fn secretspec_error(action: &str, name: &str, error: SecretSpecError) -> Error {
    let text = error.to_string();
    let hint = if text.contains("secretspec config global init") {
        String::new()
    } else {
        ". If no provider is configured or the keyring is locked, run \
         `secretspec config global init`"
            .to_string()
    };
    Error::message(format!(
        "could not {action} {name} through SecretSpec: {text}{hint}"
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard};

    use super::*;

    /// `XDG_CONFIG_HOME` is process-wide, so tests that move it take turns.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct TempConfig {
        dir: tempfile::TempDir,
        _guard: MutexGuard<'static, ()>,
    }

    impl TempConfig {
        fn new() -> Self {
            let guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
            let dir = tempfile::tempdir().expect("temp config dir");
            // SAFETY: ENV_LOCK serializes every test that reads or writes it.
            unsafe { std::env::set_var("XDG_CONFIG_HOME", dir.path()) };
            Self { dir, _guard: guard }
        }

        /// Point SecretSpec at a dotenv file so unit tests need no keyring.
        fn use_dotenv_provider(&self, env_file: &str) {
            let config_dir = self.dir.path().join("secretspec");
            std::fs::create_dir_all(&config_dir).expect("secretspec config dir");
            let provider = self.dir.path().join(env_file);
            std::fs::write(
                config_dir.join("config.toml"),
                format!(
                    "[defaults]\nprovider = \"dotenv:{}\"\nprofile = \"default\"\n",
                    provider.display()
                ),
            )
            .expect("global secretspec config");
        }
    }

    impl Drop for TempConfig {
        fn drop(&mut self) {
            // SAFETY: ENV_LOCK is still held until after this drop body.
            unsafe { std::env::remove_var("XDG_CONFIG_HOME") };
        }
    }

    #[test]
    fn the_manifest_is_created_once_and_parses() {
        let config = TempConfig::new();
        let path = ensure_manifest().expect("create manifest");

        assert_eq!(path, config.dir.path().join("intron/secretspec.toml"));
        let text = std::fs::read_to_string(&path).expect("read manifest");
        assert!(text.contains("name = \"intron\""), "{text}");
        assert!(text.contains("TAVILY_API_KEY"), "{text}");

        let parsed = Secrets::load_from(&path).expect("the manifest parses");
        assert!(parsed.with_reason(REASON).resolve_named("UNKNOWN").is_ok());

        // A second call must not replace the file.
        std::fs::write(&path, "# user edit\n").expect("overwrite manifest");
        let again = ensure_manifest().expect("keep manifest");
        assert_eq!(again, path);
        assert_eq!(
            std::fs::read_to_string(&path).expect("read again"),
            "# user edit\n"
        );
    }

    #[test]
    fn the_environment_wins_over_a_stored_value() {
        let _config = TempConfig::new();
        let name = format!("INTRON_TEST_SECRET_{}", std::process::id());
        // SAFETY: the name is unique to this test; ENV_LOCK serializes XDG.
        unsafe { std::env::set_var(&name, "  from-environment \n") };

        assert_eq!(
            resolve_secret(&name).expect("resolve"),
            Some("from-environment".to_string())
        );
        // SAFETY: this test set the variable above.
        unsafe { std::env::remove_var(&name) };
    }

    #[test]
    fn a_missing_secret_is_none_and_a_missing_manifest_does_not_panic() {
        let config = TempConfig::new();
        let name = format!("INTRON_TEST_MISSING_{}", std::process::id());

        // SAFETY: the name is unique to this test.
        unsafe { std::env::remove_var(&name) };
        assert_eq!(resolve_secret(&name).expect("no manifest"), None);

        ensure_manifest().expect("manifest");
        config.use_dotenv_provider("missing.env");
        assert_eq!(resolve_secret(&name).expect("declared nowhere"), None);
    }

    #[test]
    fn a_store_failure_never_echoes_the_value() {
        let config = TempConfig::new();
        // The provider points into a directory that does not exist, so the
        // dotenv write fails without a keyring or a network.
        config.use_dotenv_provider("nested/does-not-exist/.env");
        ensure_manifest().expect("manifest");

        let value = "sentinel-value-that-must-not-leak";
        let error = set_secret("TAVILY_API_KEY", value).expect_err("write must fail");
        let text = error.to_string();
        assert!(!text.contains(value), "the error leaked the value: {text}");
    }
}
