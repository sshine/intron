//! End-to-end coverage for the Scheme plugin layer.

use intron_core::event::AgentEvent;
use intron_core::plugin::ComposerAction;
use intron_core::settings::Settings;
use intron_core::tool::ToolRegistry;
use intron_scheme::kernel::SchemeKernel;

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
async fn a_plugin_file_registers_events_slots_status_spinner_and_keys() {
    let dir = isolate();
    let plugins = dir.path().join("config/intron/plugins");
    std::fs::create_dir_all(&plugins).expect("plugins dir");
    // Opt out of the default plugin seed for this focused fixture.
    std::fs::write(plugins.join(".seeded"), "1\n").expect("marker");
    std::fs::write(
        plugins.join("timer.scm"),
        r#"
(define-plugin "timer"
  "A tiny turn timer"
  (register-event! "run-start"
    (lambda (event)
      (plugin/storage-set! "started" (cdr (assoc "sessionId" event)))))
  (register-event! "run-end"
    (lambda (event)
      (plugin/storage-set! "outcome" (cdr (assoc "outcome" event)))))
  (register-status! "timer" 1 "right" (lambda () "timer!"))
  (register-slot! "footer" "brief" (lambda () '("Brief: hello")))
  (register-spinner! '("A" "B") 40)
  (register-key! "C-g"
    (lambda ()
      (composer/insert! "from-scheme")
      "ran C-g"))
  #f)
"#,
    )
    .expect("write plugin");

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
    let errors = kernel.load_plugins().await;
    assert!(errors.is_empty(), "{errors:?}");
    kernel.run_plugins().await;

    let listing = kernel.plugin_listing();
    assert_eq!(listing.len(), 1);
    assert_eq!(listing[0].id, "timer");
    assert!(listing[0].loaded, "{:?}", listing[0].error);

    let status = kernel.status_segments().await;
    assert!(
        status.iter().any(|segment| {
            segment.row == 1 && segment.side == "right" && segment.text == "timer!"
        }),
        "{status:?}"
    );

    let footer = kernel.slot_lines("footer").await;
    assert_eq!(
        footer,
        vec![("brief".to_string(), vec!["Brief: hello".to_string()])]
    );

    let spinner = kernel.host.spinner.read().expect("spinner").clone();
    assert_eq!(spinner.frames, vec!["A".to_string(), "B".to_string()]);
    assert_eq!(spinner.interval_ms, 40);

    kernel
        .dispatch_event(&AgentEvent::AgentStart {
            session_id: "s1".to_string(),
        })
        .await;
    kernel
        .dispatch_event(&AgentEvent::RunEnd {
            reason: "done".to_string(),
            turns: 2,
            message: "done".to_string(),
        })
        .await;
    let state_path = dir.path().join("state/intron/plugins/timer.json");
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).expect("state file"))
            .expect("state json");
    assert_eq!(state["started"], "s1");
    assert_eq!(state["outcome"], "succeeded");

    kernel
        .host
        .set_composer(intron_core::plugin::ComposerSnapshot {
            text: "hello".to_string(),
            cursor_row: 0,
            cursor_col: 5,
            selection: None,
        });
    let result = kernel.run_key("C-g").await.expect("bound key");
    assert_eq!(result.expect("key result"), "ran C-g");
    let actions = kernel.host.take_composer_actions();
    assert_eq!(
        actions,
        vec![ComposerAction::Insert("from-scheme".to_string())]
    );
}
