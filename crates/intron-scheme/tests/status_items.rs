//! Status items are addressable by id and region. A plugin override is owned
//! by that plugin, and reload or unregister restores the built-in default.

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
async fn status_items_are_addressable_scoped_and_restore_built_ins() {
    let dir = isolate();
    let plugins = dir.path().join("config/intron/plugins");
    std::fs::create_dir_all(&plugins).expect("plugins dir");
    // No default seed: this fixture registers exactly what it asserts.
    std::fs::write(plugins.join(".seeded"), "1\n").expect("marker");

    std::fs::write(
        plugins.join("10-green.scm"),
        r#"
(define-plugin "green"
  "Registers the legacy rows and a composer item"
  (register-status! "left-old" 1 "left" (lambda () "left-old"))
  (register-status! "right-old" 2 "right" (lambda () "right-old"))
  (register-status-item! "composer" "clock" "left" 35 (lambda () "12:00"))
  (register-status-item! "below" "path" "right" 10 (lambda () "green-path"))
  (register-status! "shared" 1 "right" (lambda () "green"))
  (register-command! "drop-shared" "drop the current plugin's shared item"
    (lambda (args) (unregister-status! "shared")))
  (lambda () #f))
"#,
    )
    .expect("green plugin");

    std::fs::write(
        plugins.join("20-blue.scm"),
        r#"
(define-plugin "blue"
  "Overrides a different plugin's item, then removes only its own"
  (register-status-item! "below" "path" "right" 10 (lambda () "blue-path"))
  (register-status! "shared" 1 "right" (lambda () "blue"))
  (register-status-item! "below" "turn-timer" "right" 200 (lambda () "blue-timer"))
  (register-command! "restore" "remove blue's own overrides"
    (lambda (args)
      (unregister-status! "path")
      (unregister-status! "shared")))
  (lambda () #f))
"#,
    )
    .expect("blue plugin");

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

    let segments = kernel.status_segments().await;
    let find = |name: &str| {
        segments
            .iter()
            .find(|segment| segment.name == name)
            .unwrap_or_else(|| panic!("missing {name}: {segments:?}"))
    };

    // The old register-status! bridge maps rows 1 and 2 to the below region,
    // keeps the row for compatibility and defaults its order after built-ins.
    let left = find("left-old");
    assert_eq!(left.region, "below");
    assert_eq!(left.row, 1);
    assert_eq!(left.side, "left");
    assert!(left.order >= 1000, "legacy order after built-ins: {left:?}");

    let right = find("right-old");
    assert_eq!(right.region, "below");
    assert_eq!(right.row, 2);
    assert_eq!(right.side, "right");
    assert!(
        right.order > left.order,
        "registration order is preserved: {left:?} {right:?}"
    );

    // An explicit region, side and order are kept.
    let clock = find("clock");
    assert_eq!(clock.region, "composer");
    assert_eq!(clock.side, "left");
    assert_eq!(clock.order, 35);
    assert_eq!(clock.text, "12:00");

    // The later plugin overrides the earlier plugin's item by name+region.
    assert_eq!(find("path").text, "blue-path");
    assert_eq!(find("shared").text, "blue");

    // The earlier plugin cannot remove the later plugin's entry.
    kernel
        .run_command("drop-shared", "")
        .await
        .expect("drop-shared is registered")
        .expect("drop-shared runs");
    let segments = kernel.status_segments().await;
    assert!(
        segments
            .iter()
            .any(|segment| segment.name == "shared" && segment.text == "blue"),
        "unregister-status! must not remove another plugin's item: {segments:?}"
    );

    // The owner can remove its own overrides. The built-in path then has no
    // plugin entry left to override it, so the next frame renders the default.
    kernel
        .run_command("restore", "")
        .await
        .expect("restore is registered")
        .expect("restore runs");
    let segments = kernel.status_segments().await;
    assert!(
        !segments.iter().any(|segment| segment.name == "path"),
        "removing the override restores the built-in path: {segments:?}"
    );
    assert!(
        !segments.iter().any(|segment| segment.name == "shared"),
        "{segments:?}"
    );
    assert!(
        segments.iter().any(|segment| segment.name == "clock"),
        "another plugin's item survives: {segments:?}"
    );

    // A reload with the plugin files gone clears every plugin item, restoring
    // all built-ins. (A reload with the same files re-runs their setups.)
    std::fs::remove_file(plugins.join("10-green.scm")).expect("remove green");
    std::fs::remove_file(plugins.join("20-blue.scm")).expect("remove blue");
    kernel.reload_plugins().await;
    let segments = kernel.status_segments().await;
    assert!(
        segments
            .iter()
            .all(|segment| segment.name == "mode" && segment.text == "[test]"),
        "reload clears plugin overrides and custom items, leaving init's mode: {segments:?}"
    );

    // The new bridge validates its region and side. Anonymous registrations
    // are allowed here because this test already owns the process-wide host.
    let bad_region = kernel
        .eval(r#"(register-status-item! "sideways" "x" "left" 1 (lambda () "x"))"#)
        .await;
    assert!(bad_region.is_err(), "unknown region must raise");
    let message = format!("{}", bad_region.expect_err("error"));
    assert!(message.contains("below"), "{message}");
    assert!(message.contains("composer"), "{message}");

    let bad_side = kernel
        .eval(r#"(register-status-item! "below" "x" "middle" 1 (lambda () "x"))"#)
        .await;
    assert!(bad_side.is_err(), "unknown side must raise");
    assert!(
        format!("{}", bad_side.expect_err("error")).contains("middle"),
        "the error names the bad side"
    );

    // An empty side is composer-friendly shorthand.
    kernel
        .eval(r#"(register-status-item! "composer" "clock" "" 35 (lambda () "12:00"))"#)
        .await
        .expect("empty side defaults to left");
    let segments = kernel.status_segments().await;
    let clock = segments
        .iter()
        .find(|segment| segment.name == "clock")
        .expect("clock item");
    assert_eq!(clock.region, "composer");
    assert_eq!(clock.side, "left");
    assert_eq!(clock.text, "12:00");
}
