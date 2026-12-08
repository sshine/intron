//! The example plugins must load in one image and exercise the whole surface.

use intron_core::event::{AgentEvent, MessageUpdate};
use intron_core::plugin::ComposerAction;
use intron_core::settings::Settings;
use intron_core::tool::ToolRegistry;
use intron_scheme::kernel::SchemeKernel;

const EXAMPLES: &[(&str, &str)] = &[
    (
        "cut-paste.scm",
        include_str!("../../../examples/plugins/cut-paste.scm"),
    ),
    (
        "turn-timer.scm",
        include_str!("../../../examples/plugins/turn-timer.scm"),
    ),
    (
        "session-activity.scm",
        include_str!("../../../examples/plugins/session-activity.scm"),
    ),
    (
        "session-location.scm",
        include_str!("../../../examples/plugins/session-location.scm"),
    ),
    (
        "turn-brief.scm",
        include_str!("../../../examples/plugins/turn-brief.scm"),
    ),
    (
        "history-notes.scm",
        include_str!("../../../examples/plugins/history-notes.scm"),
    ),
    (
        "terminal-title.scm",
        include_str!("../../../examples/plugins/terminal-title.scm"),
    ),
    (
        "sessions-overview.scm",
        include_str!("../../../examples/plugins/sessions-overview.scm"),
    ),
    (
        "spinner-blips.scm",
        include_str!("../../../examples/plugins/spinner-blips.scm"),
    ),
];

#[tokio::test]
async fn every_example_plugin_loads_and_contributes() {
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
    let plugins = config.join("intron/plugins");
    std::fs::create_dir_all(&plugins).expect("plugins dir");
    for (name, body) in EXAMPLES {
        std::fs::write(plugins.join(name), body).expect("write example");
    }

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
    assert_eq!(listing.len(), EXAMPLES.len(), "{listing:?}");
    for info in &listing {
        assert!(info.loaded, "{}: {:?}", info.id, info.error);
    }
    for (name, _) in EXAMPLES {
        let id = name.trim_end_matches(".scm");
        assert!(listing.iter().any(|info| info.id == id), "missing {id}");
    }

    // The timer and activity slots show the running turn.
    kernel
        .dispatch_event(&AgentEvent::AgentStart {
            session_id: "s1".to_string(),
        })
        .await;
    let composer = kernel.slot_lines("composer").await;
    let lines = composer
        .iter()
        .flat_map(|(_, lines)| lines.clone())
        .collect::<Vec<_>>();
    assert!(!lines.iter().any(|line| line.starts_with("⏱")), "{lines:?}");
    assert!(lines.iter().any(|line| line == "Thinking…"), "{lines:?}");
    assert!(
        kernel.status_segments().await.iter().any(|segment| {
            segment.row == 2 && segment.side == "right" && segment.text.starts_with('⏱')
        }),
        "the timer is a right-hand status segment"
    );

    kernel
        .dispatch_event(&AgentEvent::ToolExecutionStart {
            tool_call_id: "call-1".to_string(),
            name: "bash".to_string(),
            arguments: serde_json::json!({"command": "true"}),
        })
        .await;
    let composer = kernel.slot_lines("composer").await;
    let lines = composer
        .iter()
        .flat_map(|(_, lines)| lines.clone())
        .collect::<Vec<_>>();
    assert!(
        lines.iter().any(|line| line == "Calling the shell…"),
        "{lines:?}"
    );

    kernel
        .dispatch_event(&AgentEvent::MessageUpdate {
            message_id: "m1".to_string(),
            update: MessageUpdate::Delta {
                text: "hello".to_string(),
            },
        })
        .await;
    let composer = kernel.slot_lines("composer").await;
    let lines = composer
        .iter()
        .flat_map(|(_, lines)| lines.clone())
        .collect::<Vec<_>>();
    assert!(lines.iter().any(|line| line == "Composing…"), "{lines:?}");

    kernel
        .dispatch_event(&AgentEvent::RunEnd {
            reason: "done".to_string(),
            turns: 1,
            message: "done".to_string(),
        })
        .await;
    let composer = kernel.slot_lines("composer").await;
    let lines = composer
        .iter()
        .flat_map(|(_, lines)| lines.clone())
        .collect::<Vec<_>>();
    assert!(!lines.iter().any(|line| line == "Composing…"), "{lines:?}");
    assert!(
        kernel.status_segments().await.iter().any(|segment| {
            segment.row == 2 && segment.side == "right" && segment.text.starts_with('⏱')
        }),
        "the final duration stays in the status row"
    );

    // The brief port moved from a footer slot to a persisted history note.
    let footer = kernel.slot_lines("footer").await;
    assert!(
        !footer.iter().any(|(name, _)| name == "turn-brief"),
        "{footer:?}"
    );
    let pending = kernel.host.take_pending_history();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].history.title, "Run");
    assert_eq!(pending[0].history.source.as_deref(), Some("history-notes"));

    // The cut-paste keys queue controller actions.
    kernel
        .host
        .set_composer(intron_core::plugin::ComposerSnapshot {
            text: "one two".to_string(),
            cursor_row: 0,
            cursor_col: 7,
            selection: None,
        });
    kernel
        .run_key("C-u")
        .await
        .expect("C-u is bound")
        .expect("C-u runs");
    assert_eq!(
        kernel.host.take_composer_actions(),
        vec![ComposerAction::KillToLineStart]
    );

    let spinner = kernel.host.spinner.read().expect("spinner").clone();
    assert_eq!(spinner.frames.len(), 59);
    assert_eq!(spinner.frame_colors.len(), 59);
    assert_eq!(spinner.color.as_deref(), Some("#fab283"));

    // A failed generation is reported, not raised: the plugin can clear its
    // pending state. No generator is installed in this test.
    let value = kernel
        .eval(r#"(host/try-generate-text "hello" "")"#)
        .await
        .expect("try-generate returns");
    let json = intron_scheme::value::values_to_json(&value);
    assert_eq!(json["ok"], false);
}
