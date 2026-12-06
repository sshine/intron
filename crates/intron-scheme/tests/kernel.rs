use intron_core::settings::Settings;
use intron_core::table::TableBorderStyle;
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

    // A Scheme empty list in `(properties)` becomes JSON null. ToolSpec must
    // normalize it to `{}`, or strict providers reject the whole tool list. The
    // repair is reported with the tool name and path, not hidden.
    kernel
        .eval(
            r#"(define-tool "git"
                 (description "git")
                 (parameters '((type . "object") (properties)))
                 (execute (lambda (args id) "ok")))"#,
        )
        .await
        .expect("define-tool with empty properties");
    let git = tools.get("git").expect("git tool");
    assert_eq!(git.spec().parameters["properties"], serde_json::json!({}));
    assert_eq!(git.spec().parameters["required"], serde_json::json!([]));
    assert!(
        kernel
            .host
            .take_notes()
            .iter()
            .any(|note| note.contains("git") && note.contains("properties")),
        "the normalization must reach the user as a note naming the tool"
    );

    // An invalid schema after normalization must not register. The exception
    // names the tool and the path so init.scm and plugin setup surface it.
    let error = kernel
        .eval(
            r#"(define-tool "bad"
                 (description "bad")
                 (parameters '((type . "object") (properties) (required . ("missing"))))
                 (execute (lambda (args id) "ok")))"#,
        )
        .await
        .expect_err("invalid parameters must not register");
    let message = format!("{error}");
    assert!(message.contains("bad"), "{message}");
    assert!(message.contains("required"), "{message}");
    assert!(!tools.names().iter().any(|name| name == "bad"));

    let help = kernel.run_comma(",help").await;
    assert!(help.ok);
    assert!(help.repr.contains(",tools"));

    // `,set tableStyle rounded` accepts an unquoted keyword and persists it.
    let set = kernel.run_comma(",set tableStyle heavy").await;
    assert!(set.ok, "{set:?}");
    assert_eq!(
        kernel.host.settings.read().expect("settings").table_style,
        TableBorderStyle::Heavy
    );
    let path = config.join("intron/settings.json");
    let saved = Settings::load_from(&path).expect("persisted settings");
    assert_eq!(saved.table_style, TableBorderStyle::Heavy);

    // The Scheme bridge writes the same setting and the same file.
    kernel
        .eval(r#"(host/set-setting! "tableStyle" 'double)"#)
        .await
        .expect("set-setting bridge");
    assert_eq!(
        kernel.host.settings.read().expect("settings").table_style,
        TableBorderStyle::Double
    );
    let saved = Settings::load_from(&path).expect("persisted settings");
    assert_eq!(saved.table_style, TableBorderStyle::Double);

    // An unknown style is rejected by the setting layer, not accepted as text.
    let rejected = kernel.run_comma(",set tableStyle sparkles").await;
    assert!(!rejected.ok);
    let error = rejected.error.unwrap_or_default();
    assert!(error.contains("unknown table style"), "{error}");
    assert!(error.contains("rounded"), "{error}");

    // Scheme output is captured into the eval result instead of reaching the
    // process stdout, where it would corrupt the TUI frame.
    let displayed = kernel.run_comma(",(display \"hello\")").await;
    assert!(displayed.ok, "{displayed:?}");
    assert_eq!(displayed.output, "hello");
    assert_eq!(displayed.repr, "");

    let concatenated = kernel
        .run_comma(",(begin (display \"a\") (write \"b\") (newline))")
        .await;
    assert!(concatenated.ok, "{concatenated:?}");
    assert_eq!(concatenated.output, "a\"b\"\n");

    // Several top-level forms in one eval share the same capture buffer.
    let forms = kernel
        .run_comma(",(display \"a\") (display \"b\") (newline)")
        .await;
    assert!(forms.ok, "{forms:?}");
    assert_eq!(forms.output, "ab\n");

    let characters = kernel
        .run_comma(",(begin (write-char #\\x) (write-char #\\y))")
        .await;
    assert!(characters.ok, "{characters:?}");
    assert_eq!(characters.output, "xy");

    let quiet = kernel.run_comma(",(+ 1 2)").await;
    assert!(quiet.ok, "{quiet:?}");
    assert_eq!(quiet.output, "");
    assert_eq!(quiet.repr, "3.0");

    // Output outside a comma eval has no result to attach to, so it becomes a
    // note for the UI instead of a direct terminal write.
    kernel
        .eval("(display \"outside an eval\")")
        .await
        .expect("eval display");
    assert!(
        kernel
            .host
            .take_notes()
            .iter()
            .any(|note| note == "outside an eval")
    );
}
