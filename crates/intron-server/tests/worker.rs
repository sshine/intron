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
    assert_eq!(choices[0].efforts, vec!["low", "medium", "high"]);
    assert_eq!(choices[0].default_effort.as_deref(), Some("medium"));
    assert_eq!(choices[0].effort.as_deref(), Some("medium"));
    assert_eq!(worker.effort().as_deref(), Some("medium"));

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
            efforts: vec!["low".to_string(), "medium".to_string(), "high".to_string()],
            default_effort: Some("medium".to_string()),
            effort: Some("medium".to_string()),
        }]
    );

    // A stored level survives a round trip; a model's advertised default is
    // used when no level is stored.
    let selection = worker.select_model("mock/scripted").expect("select model");
    assert_eq!(selection.effort.as_deref(), Some("medium"));
    let selection = worker.select_effort("high").expect("advertised level");
    assert_eq!(selection.effort.as_deref(), Some("high"));
    assert_eq!(worker.effort().as_deref(), Some("high"));
    assert_eq!(
        intron_core::settings::Settings::load().effort_for("mock/scripted"),
        Some("high")
    );
    let selection = worker.select_model("mock/other").expect("select model");
    assert_eq!(selection.effort, None);
    let selection = worker.select_model("mock/scripted").expect("select model");
    assert_eq!(selection.effort.as_deref(), Some("high"));
    let error = worker
        .select_effort("max")
        .expect_err("max is not advertised by the mock");
    assert!(error.to_string().contains("advertised"), "{error}");

    // The status row and next request see the stored level.
    assert_eq!(worker.state_json()["effort"], "high");

    let error = worker
        .select_provider("opencode-go")
        .expect_err("no key in the isolated XDG root");
    assert!(
        error.to_string().contains("provider `opencode-go`"),
        "{error}"
    );
    assert_eq!(worker.provider_name(), "mock");
    assert_eq!(worker.model(), "mock/scripted");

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

    // Persisting an agent or an effort must not make one-run CLI provider/model
    // overrides permanent. Put a real configuration on disk, then write through
    // a worker whose runtime selection is `mock`.
    let disk = intron_core::settings::Settings {
        provider: "opencode-go".to_string(),
        model: "opencode-go/claude-haiku-5-5".to_string(),
        ..intron_core::settings::Settings::default()
    };
    disk.save().expect("save disk settings");

    worker.select_agent("Plan").expect("select agent");
    let saved = intron_core::settings::Settings::load();
    assert_eq!(saved.provider, "opencode-go");
    assert_eq!(saved.model, "opencode-go/claude-haiku-5-5");
    assert_eq!(saved.agent, "Plan");

    worker.select_effort("high").expect("select effort");
    let saved = intron_core::settings::Settings::load();
    assert_eq!(saved.provider, "opencode-go");
    assert_eq!(saved.model, "opencode-go/claude-haiku-5-5");
    assert_eq!(saved.effort_for("mock/scripted"), Some("high"));
}
