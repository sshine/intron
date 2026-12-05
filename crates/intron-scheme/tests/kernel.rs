use intron_core::settings::Settings;
use intron_core::tool::ToolRegistry;
use intron_scheme::kernel::SchemeKernel;
use intron_scheme::value::values_to_json;

#[tokio::test]
async fn eval_and_register_a_tool_in_the_live_image() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let data = dir.path().join("data");
    let state = dir.path().join("state");
    let runtime = dir.path().join("runtime");
    for path in [&config, &data, &state, &runtime] {
        std::fs::create_dir_all(path).expect("dir");
    }
    // This test owns the process for the duration of the test binary.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &config);
        std::env::set_var("XDG_DATA_HOME", &data);
        std::env::set_var("XDG_STATE_HOME", &state);
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    let guile_init = config.join("intron/init.scm");
    std::fs::create_dir_all(guile_init.parent().expect("parent")).expect("init dir");
    std::fs::write(&guile_init, "(define-module (intron user))\n").expect("guile init");
    let tools = ToolRegistry::new();
    let kernel = SchemeKernel::boot(
        "test",
        dir.path().to_path_buf(),
        "s1",
        "scratchpad",
        Settings::default(),
        tools.clone(),
    )
    .expect("kernel");
    kernel.initialize().await.expect("init");
    let backups = std::fs::read_dir(guile_init.parent().expect("parent"))
        .expect("config dir")
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().contains("guile"))
        .count();
    assert_eq!(backups, 1, "the Guile init should be moved aside");
    let value = kernel.eval("(+ 1 2)").await.expect("eval");
    assert_eq!(values_to_json(&value).as_f64(), Some(3.0));

    kernel
        .eval(
            r#"(register-tool! "now"
                 (list (cons (quote description) "the current time")
                       (cons (quote group) "clock")
                       (cons (quote execute) (lambda (args call-id) (host/now)))))"#,
        )
        .await
        .expect("register tool");
    assert!(tools.names().iter().any(|name| name == "now"));

    kernel
        .eval(r#"(define-tool "later" (description "later") (execute (lambda (args id) "ok")))"#)
        .await
        .expect("define-tool");
    assert!(tools.names().iter().any(|name| name == "later"));
    let tool = tools.get("later").expect("later tool");
    let ctx = intron_core::tool::ToolContext::new(dir.path(), "s1");
    let result = tool.execute(&ctx, "call-1", serde_json::json!({})).await;
    assert_eq!(result.content, "ok");
    let help = kernel.run_comma(",help").await;
    assert!(help.ok);
    assert!(help.repr.contains(",tools"));
}
