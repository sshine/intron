use std::path::{Path, PathBuf};

/// The version string used by the user agent and the protocol.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// OpenCode Zen asks clients to identify themselves.
pub fn user_agent() -> String {
    format!("intron/{VERSION}")
}

fn env_or(name: &str, fallback: impl Into<PathBuf>) -> PathBuf {
    match std::env::var_os(name) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => fallback.into(),
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// `$XDG_DATA_HOME/intron`, where credentials and session files live.
pub fn data_dir() -> PathBuf {
    env_or("XDG_DATA_HOME", home().join(".local/share")).join("intron")
}

/// `$XDG_CONFIG_HOME/intron`, where init.scm and the project registry live.
pub fn config_dir() -> PathBuf {
    env_or("XDG_CONFIG_HOME", home().join(".config")).join("intron")
}

/// `$XDG_STATE_HOME/intron`, for logs, sources and images.
pub fn state_dir() -> PathBuf {
    env_or("XDG_STATE_HOME", home().join(".local/state")).join("intron")
}

/// `$XDG_RUNTIME_DIR/intron`, for sockets.
pub fn runtime_dir() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    runtime.join("intron")
}

pub fn sessions_dir() -> PathBuf {
    data_dir().join("sessions")
}

pub fn auth_file() -> PathBuf {
    data_dir().join("auth.json")
}

pub fn init_file() -> PathBuf {
    config_dir().join("init.scm")
}

/// `$XDG_CONFIG_HOME/intron/plugins`, the user's Scheme plugin directory.
///
/// A plugin is a `.scm` file or a directory with a `plugin.scm`. They are
/// loaded after `init.scm` so a plugin can use the user's helpers.
pub fn plugins_dir() -> PathBuf {
    config_dir().join("plugins")
}

/// Per-plugin options, as `{ "plugin-id": { "key": value, ... } }`.
pub fn plugin_options_file() -> PathBuf {
    config_dir().join("plugins.json")
}

/// Per-plugin persisted state. One JSON object per file, named by plugin id.
pub fn plugin_state_dir() -> PathBuf {
    state_dir().join("plugins")
}

pub fn projects_file() -> PathBuf {
    config_dir().join("projects.json")
}

pub fn settings_file() -> PathBuf {
    config_dir().join("settings.json")
}

pub fn session_index_file() -> PathBuf {
    data_dir().join("sessions.json")
}

pub fn sources_dir() -> PathBuf {
    state_dir().join("sources")
}

pub fn sources_file() -> PathBuf {
    config_dir().join("sources.json")
}

pub fn images_dir() -> PathBuf {
    state_dir().join("images")
}

pub fn rollout_dir() -> PathBuf {
    state_dir().join("rollout")
}

pub fn log_file() -> PathBuf {
    state_dir().join("intron.log")
}

pub fn crash_dir() -> PathBuf {
    state_dir().join("crash")
}

pub fn scratchpad_dir() -> PathBuf {
    data_dir().join("scratchpad")
}

/// A Unix socket path budget. `sun_path` is about 107 bytes; a long runtime
/// directory otherwise fails at bind time with an EINVAL that looks like a bug.
const SUN_PATH_BUDGET: usize = 100;

pub fn socket_path_for(session_id: &str) -> PathBuf {
    let full = runtime_dir().join(format!("{session_id}.sock"));
    if full.as_os_str().len() <= SUN_PATH_BUDGET {
        return full;
    }

    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(session_id.as_bytes());
    let short: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    runtime_dir().join(format!("{short}.sock"))
}

pub fn ensure_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

/// Read a JSON file, or `None` when it is absent or unreadable.
pub fn read_json(path: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Write JSON atomically: a temporary sibling, then a rename.
pub fn write_json(path: &Path, value: &serde_json::Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    let temp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    std::fs::write(&temp, format!("{text}\n"))?;
    std::fs::rename(temp, path)
}

/// The project registry is JSON in this rewrite. The Guile harness is retired,
/// and every other file at these paths is still shared.
pub fn ensure_layout() -> std::io::Result<()> {
    ensure_dir(&data_dir())?;
    ensure_dir(&config_dir())?;
    ensure_dir(&state_dir())?;
    ensure_dir(&sessions_dir())?;
    ensure_dir(&images_dir())?;
    ensure_dir(&rollout_dir())?;
    ensure_dir(&crash_dir())?;
    ensure_dir(&scratchpad_dir())?;
    Ok(())
}
