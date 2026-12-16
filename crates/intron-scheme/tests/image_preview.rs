//! `(image/preview! path)` queues an inline preview for the TUI without
//! persisting anything to the session.

use intron_core::settings::Settings;
use intron_core::tool::ToolRegistry;
use intron_scheme::kernel::SchemeKernel;
use intron_scheme::scope::Scope;

fn isolate() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let data = dir.path().join("data");
    let state = dir.path().join("state");
    let runtime = dir.path().join("runtime");
    for path in [&config, &data, &state, &runtime] {
        std::fs::create_dir_all(path).expect("dir");
    }
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &config);
        std::env::set_var("XDG_DATA_HOME", &data);
        std::env::set_var("XDG_STATE_HOME", &state);
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    dir
}

#[tokio::test]
async fn image_preview_queues_local_paths_from_init_plugin_and_repl_scopes() {
    let dir = isolate();
    let kernel = SchemeKernel::boot(
        "test",
        dir.path().to_path_buf(),
        "s1",
        "scratchpad",
        Settings::default(),
        ToolRegistry::new(),
    )
    .expect("kernel");
    kernel.initialize().await.expect("init");

    kernel
        .eval_in_scope(
            Scope::plugin("pictures"),
            r#"(image/preview! "docs/screenshot-chat.png")"#,
        )
        .await
        .expect("plugin preview");
    assert_eq!(
        kernel.host.take_image_previews(),
        vec!["docs/screenshot-chat.png".to_string()]
    );

    kernel
        .eval_in_scope(Scope::agent("s1"), r#"(image/preview! "docs/table.png")"#)
        .await
        .expect("repl preview");
    assert_eq!(
        kernel.host.take_image_previews(),
        vec!["docs/table.png".to_string()]
    );

    let error = kernel
        .eval_in_scope(Scope::agent("s1"), r#"(image/preview! "  ")"#)
        .await
        .expect_err("empty path is rejected");
    assert!(error.to_string().contains("path is empty"), "{error}");
    assert!(kernel.host.take_image_previews().is_empty());
}
