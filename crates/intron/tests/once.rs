use std::process::Command;

#[test]
fn mock_provider_one_shot_writes_a_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    for name in ["config", "data", "state", "runtime"] {
        std::fs::create_dir_all(dir.path().join(name)).expect("dir");
    }
    let output = Command::new(env!("CARGO_BIN_EXE_intron"))
        .args(["--provider", "mock", "-p", "hello"])
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env("XDG_DATA_HOME", dir.path().join("data"))
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .env("XDG_RUNTIME_DIR", dir.path().join("runtime"))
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
