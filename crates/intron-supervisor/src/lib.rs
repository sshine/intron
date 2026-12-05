//! Process supervision for intron.
//!
//! The first version is a restart supervisor: it owns the session id, starts
//! `intron serve` as a child, and brings it back on the same session when it
//! dies. Zero-downtime rollout needs inherited listening sockets and a
//! probation window; that is the next step, not something to pretend here.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use intron_core::error::{Error, Result};
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct SuperviseOptions {
    pub binary: PathBuf,
    pub session: String,
    pub max_restarts: u32,
    pub base_args: Vec<String>,
}

impl SuperviseOptions {
    pub fn new(binary: impl Into<PathBuf>, session: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
            session: session.into(),
            max_restarts: 3,
            base_args: Vec::new(),
        }
    }
}

/// Run `intron serve` and restart it on the same session. Three deaths in a row
/// stop the supervisor; a child that lived for a minute resets the count.
pub async fn supervise(options: SuperviseOptions) -> Result<()> {
    let mut restarts = 0u32;
    loop {
        let started = std::time::Instant::now();
        let mut command = Command::new(&options.binary);
        command
            .arg("serve")
            .arg("--session")
            .arg(&options.session)
            .args(&options.base_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        tracing::info!(session = %options.session, "starting worker");
        let mut child = command
            .spawn()
            .map_err(|error| Error::message(format!("starting worker: {error}")))?;
        let status = child.wait().await?;
        if status.success() {
            return Ok(());
        }
        if started.elapsed() >= Duration::from_secs(60) {
            restarts = 0;
        }
        restarts += 1;
        if restarts > options.max_restarts {
            return Err(Error::message(format!(
                "worker on session {} died {} times in a row",
                options.session, restarts
            )));
        }
        tracing::warn!(?status, restarts, "worker died; restarting");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
