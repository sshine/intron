use std::process::Command;

fn isolated_command(dir: &tempfile::TempDir) -> Command {
    for name in ["config", "data", "state", "runtime"] {
        std::fs::create_dir_all(dir.path().join(name)).expect("dir");
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_intron"));
    command
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env("XDG_DATA_HOME", dir.path().join("data"))
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .env("XDG_RUNTIME_DIR", dir.path().join("runtime"))
        .env_remove("OPENCODE_API_KEY")
        .env_remove("OPENCODE_GO_API_KEY");
    command
}

#[test]
fn mock_provider_one_shot_writes_a_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = isolated_command(&dir)
        .args(["--provider", "mock", "-p", "hello"])
        .output()
        .expect("run intron");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("mock provider"), "stdout: {stdout}");
    let sessions = dir.path().join("data/intron/sessions");
    let count = std::fs::read_dir(sessions).expect("sessions dir").count();
    assert_eq!(count, 1);
}

#[test]
fn provider_model_shorthand_exits_nonzero_without_a_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = isolated_command(&dir)
        .args([
            "--provider",
            "opencode-go/deepseek-v4.1-flash",
            "-p",
            "ping",
        ])
        .output()
        .expect("run intron");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("no API key for provider `opencode-go`"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("auth.json"), "stderr: {stderr}");
    assert!(
        stderr.contains("providers with stored keys: none"),
        "stderr: {stderr}"
    );
}

#[test]
fn inconsistent_provider_and_model_exit_nonzero() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = isolated_command(&dir)
        .args([
            "--provider",
            "mock",
            "--model",
            "opencode-go/glm-5.3",
            "-p",
            "ping",
        ])
        .output()
        .expect("run intron");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("disagree on the provider"),
        "stderr: {stderr}"
    );
}

#[test]
fn provider_error_exits_nonzero_and_prints_to_stderr() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("error.json");
    std::fs::write(
        &script,
        r#"{"turns":[{"error":"scripted provider failure"}]}"#,
    )
    .expect("script");
    let output = isolated_command(&dir)
        .args([
            "--provider",
            "mock",
            "--script",
            script.to_str().expect("utf-8 path"),
            "-p",
            "hello",
        ])
        .output()
        .expect("run intron");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("scripted provider failure"),
        "stderr: {stderr}"
    );
}
