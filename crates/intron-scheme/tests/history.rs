//! `(history/append! title text)` is an extension capability, not a model
//! capability. This binary owns one kernel because the Scheme host is
//! process-wide.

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
async fn history_appends_are_queued_for_init_and_plugins_only() {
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

    // A plugin's procedure is called in Plugin scope; the source names it.
    kernel
        .eval_in_scope(
            Scope::plugin("notes"),
            r#"(history/append! "Brief" "The parser changed")"#,
        )
        .await
        .expect("a plugin may append");
    let pending = kernel.host.take_pending_history();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].title, "Brief");
    assert_eq!(pending[0].text, "The parser changed");
    assert_eq!(pending[0].source.as_deref(), Some("notes"));

    // init.scm is allowed; it has no plugin source.
    kernel
        .eval_in_scope(Scope::init(), r#"(history/append! "Boot" "init note")"#)
        .await
        .expect("init may append");
    let pending = kernel.host.take_pending_history();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].source.is_none());

    // The model's eval tool runs in a Turn scope.
    let error = kernel
        .eval_in_scope(
            Scope::turn("s1", 1),
            r#"(history/append! "Turn" "not allowed")"#,
        )
        .await
        .expect_err("a turn eval may not append");
    assert!(
        error.to_string().contains("only init.scm and plugins"),
        "{error}"
    );

    // Even `persist: true` uses Init scope through the eval tool; the explicit
    // guard still rejects it.
    let _guard = kernel.host.begin_eval_tool();
    let error = kernel
        .eval_in_scope(Scope::init(), r#"(history/append! "Model" "not allowed")"#)
        .await
        .expect_err("the eval tool may not append");
    assert!(
        error.to_string().contains("eval tool cannot append"),
        "{error}"
    );
    drop(_guard);

    // The bridge validates its two required strings.
    let error = kernel
        .eval_in_scope(Scope::plugin("notes"), r#"(history/append! "Title" "")"#)
        .await
        .expect_err("empty text is rejected");
    assert!(error.to_string().contains("text is empty"), "{error}");
    assert!(kernel.host.take_pending_history().is_empty());
}
