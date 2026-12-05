//! `!` lines are the composer's shell: they run through the same `bash` tool
//! the model gets, in the focused project root. One `Worker` per process is the
//! rule (the Scheme host is process-wide), so this binary holds one test.

use intron_server::{Worker, WorkerOptions};

fn isolate_xdg(root: &std::path::Path) {
    for (name, dir) in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_RUNTIME_DIR", "runtime"),
    ] {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).expect("xdg dir");
        // The only test in this binary, so it owns the process environment.
        unsafe {
            std::env::set_var(name, path);
        }
    }
    unsafe {
        std::env::remove_var("OPENCODE_API_KEY");
        std::env::remove_var("OPENCODE_GO_API_KEY");
    }
}

/// Register `root` as a project so focus resolution has a real root to find.
fn register_project(root: &std::path::Path, project_root: &std::path::Path) {
    let path = root.join("config/intron/projects.json");
    std::fs::create_dir_all(path.parent().expect("config dir")).expect("config dir");
    let registry = serde_json::json!({
        "projects": [{
            "id": "demo",
            "name": "Demo",
            "roots": [project_root.display().to_string()],
        }]
    });
    std::fs::write(path, registry.to_string()).expect("projects.json");
}

#[tokio::test]
async fn shell_lines_run_in_the_focused_project_root() {
    let directory = tempfile::tempdir().expect("tempdir");
    isolate_xdg(directory.path());
    let project_root = directory.path().join("project");
    std::fs::create_dir_all(&project_root).expect("project dir");
    register_project(directory.path(), &project_root);

    let worker = Worker::new(WorkerOptions {
        cwd: Some(project_root.clone()),
        provider: Some("mock".to_string()),
        no_init: true,
        no_skills: true,
        ..WorkerOptions::default()
    })
    .await
    .expect("mock worker");

    let result = worker.run_shell("pwd").await;
    assert!(!result.is_error, "{}", result.content);
    let printed = std::path::PathBuf::from(result.content.trim());
    assert_eq!(
        printed,
        project_root.canonicalize().expect("canonical root"),
        "the command ran in {}",
        result.content
    );

    let failing = worker.run_shell("exit 3").await;
    assert!(failing.is_error);
    assert!(
        failing.content.contains("exit status 3"),
        "{}",
        failing.content
    );

    let empty = worker.run_shell("   ").await;
    assert!(empty.is_error);
    assert!(
        empty.content.contains("needs a command"),
        "{}",
        empty.content
    );
}
