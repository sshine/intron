//! Registration ownership: a plugin reload clears plugins, a turn ends
//! cleanly, and the REPL's experiments belong to the session.

use intron_core::settings::Settings;
use intron_core::tool::ToolRegistry;
use intron_scheme::kernel::SchemeKernel;
use intron_scheme::scope::Scope;

#[tokio::test]
async fn registrations_are_cleared_by_scope() {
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
    // Opt out of the default plugin seed: this fixture registers its own.
    let plugins = config.join("intron/plugins");
    std::fs::create_dir_all(&plugins).expect("plugins dir");
    std::fs::write(plugins.join(".seeded"), "1\n").expect("marker");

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

    let status = |name: &str| {
        kernel
            .host
            .status
            .read()
            .expect("status")
            .iter()
            .any(|entry| entry.name == name)
    };

    // A plugin-owned registration.
    kernel
        .eval_in_scope(
            Scope::plugin("demo"),
            r#"(register-status! "plugin-status" 1 "right" (lambda () "p"))"#,
        )
        .await
        .expect("plugin status");
    // A REPL registration belongs to the session, not init.
    assert!(
        kernel
            .run_comma(r#",(register-status! "session-status" 1 "right" (lambda () "s"))"#)
            .await
            .ok
    );
    // An agent eval belongs to the active turn.
    let turn = kernel.begin_turn();
    kernel
        .eval_in_scope(
            Scope::turn("s1", turn),
            r#"(register-status! "turn-status" 1 "right" (lambda () "t"))"#,
        )
        .await
        .expect("turn status");
    assert!(status("plugin-status"));
    assert!(status("session-status"));
    assert!(status("turn-status"));

    // A reload drops plugin registrations and keeps the session and turn.
    kernel.reload_plugins().await;
    assert!(!status("plugin-status"), "reload clears plugin ownership");
    assert!(status("session-status"), "reload keeps session tweaks");
    assert!(status("turn-status"), "reload keeps the running turn");

    // Ending the turn removes exactly what the run registered.
    kernel.end_turn().await;
    assert!(!status("turn-status"), "end_turn clears the turn");
    assert!(status("session-status"), "end_turn keeps the session");

    // The REPL can clear its own scope explicitly.
    let listed = kernel.run_comma(",scope").await;
    assert!(listed.repr.contains("session:s1"), "{}", listed.repr);
    let cleared = kernel.run_comma(",scope clear session").await;
    assert!(cleared.ok, "{:?}", cleared.error);
    assert!(cleared.repr.contains("cleared 1"), "{}", cleared.repr);
    assert!(!status("session-status"));

    // The same through the Scheme bridge, with a symbol argument.
    assert!(
        kernel
            .run_comma(r#",(register-status! "again" 1 "right" (lambda () "a"))"#)
            .await
            .ok
    );
    assert!(status("again"));
    let removed = kernel.run_comma(",(host/clear-scope! 'session)").await;
    assert!(removed.ok, "{:?}", removed.error);
    assert!(!status("again"));
}
