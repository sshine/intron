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
        // This integration test is the only test in this binary.
        unsafe {
            std::env::set_var(name, path);
        }
    }
    unsafe {
        std::env::remove_var("OPENCODE_API_KEY");
        std::env::remove_var("OPENCODE_GO_API_KEY");
    }
}

async fn mock_worker(root: &std::path::Path) -> Worker {
    Worker::new(WorkerOptions {
        cwd: Some(root.to_path_buf()),
        provider: Some("mock".to_string()),
        no_init: true,
        no_skills: true,
        ..WorkerOptions::default()
    })
    .await
    .expect("mock worker")
}

#[tokio::test]
async fn mock_model_listing_and_provider_switching_stay_coherent() {
    let directory = tempfile::tempdir().expect("tempdir");
    isolate_xdg(directory.path());
    let worker = mock_worker(directory.path()).await;

    assert_eq!(worker.provider_name(), "mock");
    assert_eq!(worker.model(), "mock/scripted");
    let choices = worker.list_models().await.expect("list models");
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].id, "mock/scripted");
    assert!(choices[0].current);

    let selection = worker.select_model("mock/other").expect("select model");
    let persisted = intron_core::settings::Settings::load();
    assert_eq!(persisted.model, "mock/other");
    assert_eq!(persisted.provider, "mock");
    assert_eq!(selection.provider, "mock");
    assert_eq!(selection.model, "mock/other");
    let choices = worker.list_models().await.expect("list models");
    assert_eq!(
        choices,
        vec![intron_core::selection::ModelChoice {
            id: "mock/scripted".to_string(),
            current: false,
        }]
    );

    let error = worker
        .select_provider("opencode-go")
        .expect_err("no key in the isolated XDG root");
    assert!(
        error.to_string().contains("provider `opencode-go`"),
        "{error}"
    );
    assert_eq!(worker.provider_name(), "mock");
    assert_eq!(worker.model(), "mock/other");

    // `,set` reaches the same host settings the TUI samples, and state_json
    // reports the value the UI will use.
    assert_eq!(worker.state_json()["tableStyle"], "rounded");
    let result = worker.eval(",set tableStyle heavy").await;
    assert!(result.ok, "{result:?}");
    assert_eq!(worker.state_json()["tableStyle"], "heavy");
    assert_eq!(
        intron_core::settings::Settings::load().table_style,
        intron_core::table::TableBorderStyle::Heavy
    );
}
