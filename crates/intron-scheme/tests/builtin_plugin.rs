//! The first-boot plugin seed must load and produce the default animation.

use std::time::Duration;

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
    assert_eq!(listing.len(), 1);
    assert_eq!(listing[0].id, "spinner-blips");
    assert!(listing[0].loaded, "{:?}", listing[0].error);

    let seeded = config.join("intron/plugins/spinner-blips.scm");
    assert!(seeded.is_file(), "the default plugin should be seeded");

    let spinner = kernel.host.spinner.read().expect("spinner").clone();
    assert_eq!(spinner.interval_ms, 40);
    assert_eq!(spinner.color.as_deref(), Some("#ff4d3d"));
    assert_eq!(spinner.frames.len(), 100);
    assert_eq!(spinner.frame_colors.len(), 100);
    assert_eq!(spinner.frame_at(Duration::ZERO), "⬝⬝⬝⬝⬝⬝⬝■");
    assert_eq!(spinner.frame_at(Duration::from_millis(40)), "⬝⬝⬝⬝⬝⬝■■");
    let colors = spinner
        .frame_colors_at(Duration::ZERO)
        .expect("first frame has colours");
    assert_eq!(colors[7], "#ff4d3d", "the head is the brightest red");
    assert_eq!(colors[0], "#3b0f0c", "the empty cells are dark red");
    for (frame, colors) in spinner.frames.iter().zip(&spinner.frame_colors) {
        assert_eq!(frame.chars().count(), colors.len(), "{frame}");
        for (cell, (glyph, color)) in frame.chars().zip(colors.iter()).enumerate() {
            if glyph == '■' {
                assert_ne!(*color, "#3b0f0c", "cell {cell} of {frame} has no head");
            } else {
                assert_eq!(*color, "#3b0f0c", "cell {cell} of {frame} is not dark");
            }
        }
    }
}
