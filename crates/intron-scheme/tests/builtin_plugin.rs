//! The first-boot plugin seed must load and produce the default animation.

use std::time::Duration;

use intron_core::event::AgentEvent;
use intron_core::palette::Palette;
use intron_core::settings::Settings;
use intron_core::tool::ToolRegistry;
use intron_scheme::kernel::SchemeKernel;

#[tokio::test]
async fn first_boot_seeds_and_loads_the_red_blip_spinner() {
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
    assert_eq!(listing.len(), 2, "{listing:?}");
    for info in &listing {
        assert!(info.loaded, "{}: {:?}", info.id, info.error);
    }
    assert!(listing.iter().any(|info| info.id == "spinner-blips"));
    assert!(listing.iter().any(|info| info.id == "turn-timer"));

    for name in ["spinner-blips.scm", "turn-timer.scm"] {
        let seeded = config.join("intron/plugins").join(name);
        assert!(seeded.is_file(), "{name} should be seeded");
    }

    let palette = Palette::default();
    let spinner = kernel.host.spinner.read().expect("spinner").clone();
    assert_eq!(spinner.interval_ms, 80);
    assert_eq!(
        spinner.color.as_deref(),
        Some(palette.orange.to_hex().as_str())
    );
    assert_eq!(spinner.frames.len(), 59);
    assert_eq!(spinner.frame_colors.len(), 59);
    assert_eq!(spinner.frame_at(Duration::ZERO), "···············✶");
    assert_eq!(
        spinner.frame_at(Duration::from_millis(80)),
        "··············✧·"
    );
    let colors = spinner
        .frame_colors_at(Duration::ZERO)
        .expect("first frame has colours");
    assert_eq!(
        colors[15],
        palette.orange.to_hex(),
        "the head is the brightest orange"
    );
    assert_eq!(
        colors[0],
        palette.orange_inactive().to_hex(),
        "the empty cells are dark orange"
    );
    let heads = ["✦", "✧", "✶", "✷"];
    for (frame, colors) in spinner.frames.iter().zip(&spinner.frame_colors) {
        assert_eq!(frame.chars().count(), 16, "{frame}");
        assert_eq!(colors.len(), 16, "{frame}");
        if let Some((cell, _)) = frame
            .chars()
            .enumerate()
            .find(|(_, glyph)| heads.contains(&glyph.to_string().as_str()))
        {
            assert_eq!(
                colors[cell],
                palette.orange.to_hex(),
                "head colour in {frame}"
            );
        }
    }

    // The spinner reads `(host/palette)` in its setup. A palette change followed
    // by a plugin reload must recolour it, not leave it on the built-in orange.
    {
        use serde_json::Value;
        let mut settings = kernel.host.settings.write().expect("settings");
        settings
            .set("colorOrange", Value::String("#ff8800".to_string()))
            .expect("set orange");
    }
    let errors = kernel.reload_plugins().await;
    assert!(errors.is_empty(), "{errors:?}");
    kernel.run_plugins().await;
    let custom = Palette {
        orange: intron_core::palette::Rgb::parse("#ff8800").expect("orange"),
        ..Palette::default()
    };
    let spinner = kernel.host.spinner.read().expect("spinner").clone();
    assert_eq!(
        spinner.color.as_deref(),
        Some(custom.orange.to_hex().as_str())
    );
    let colors = spinner
        .frame_colors_at(Duration::ZERO)
        .expect("first frame has colours");
    assert_eq!(colors[15], "#ff8800", "reloaded head follows the palette");
    assert_eq!(colors[0], custom.orange_inactive().to_hex());

    // The seeded timer contributes a right-hand status segment once a run
    // starts. It has no value before that.
    assert!(
        !kernel
            .status_segments()
            .await
            .iter()
            .any(|(_, _, text)| text.starts_with('⏱'))
    );
    kernel
        .dispatch_event(&AgentEvent::AgentStart {
            session_id: "s1".to_string(),
        })
        .await;
    assert!(
        kernel
            .status_segments()
            .await
            .iter()
            .any(|(row, side, text)| *row == 2 && side == "right" && text.starts_with('⏱')),
        "the seeded timer should render in the status row"
    );
}
