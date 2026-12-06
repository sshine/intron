use intron_core::settings::Settings;
use intron_core::table::TableBorderStyle;

#[test]
fn settings_round_trip_preserves_model_and_provider() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("settings.json");
    let settings = Settings {
        provider: "mock".to_string(),
        model: "mock/other".to_string(),
        max_turns: 7,
        ..Settings::default()
    };
    settings.save_to(&path).expect("save settings");

    let loaded = Settings::load_from(&path).expect("load settings");
    assert_eq!(loaded.provider, "mock");
    assert_eq!(loaded.model, "mock/other");
    assert_eq!(loaded.max_turns, 7);
}

#[test]
fn malformed_settings_are_a_load_error_but_not_a_default_mutation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("settings.json");
    std::fs::write(&path, "{not json").expect("write");
    assert!(Settings::load_from(&path).is_err());
}

#[test]
fn table_style_defaults_to_rounded() {
    let settings = Settings::default();
    assert_eq!(settings.table_style, TableBorderStyle::Rounded);
    assert_eq!(
        settings.get("tableStyle"),
        Some(serde_json::json!("rounded"))
    );
}

#[test]
fn every_table_style_keyword_round_trips_through_set_get_and_json() {
    let mut settings = Settings::default();
    for keyword in [
        "light", "rounded", "heavy", "double", "mixed", "minimal", "ascii",
    ] {
        for key in ["tableStyle", "table-style"] {
            settings
                .set(key, serde_json::json!(keyword))
                .unwrap_or_else(|error| panic!("set {key}={keyword}: {error}"));
            assert_eq!(settings.table_style.as_str(), keyword);
            assert_eq!(settings.get(key), Some(serde_json::json!(keyword)));
        }
        let json = settings.as_json();
        assert_eq!(json["tableStyle"], serde_json::json!(keyword));
        let reloaded: Settings =
            serde_json::from_value(json).expect("settings JSON with a table style");
        assert_eq!(reloaded.table_style.as_str(), keyword);
    }
}

#[test]
fn an_unknown_table_style_is_rejected_with_the_keywords() {
    let mut settings = Settings::default();
    let error = settings
        .set("tableStyle", serde_json::json!("sparkles"))
        .expect_err("unknown table style");
    let message = error.to_string();
    assert!(message.contains("unknown table style"), "{message}");
    for keyword in [
        "light", "rounded", "heavy", "double", "mixed", "minimal", "ascii",
    ] {
        assert!(message.contains(keyword), "{message}");
    }
    assert_eq!(settings.table_style, TableBorderStyle::Rounded);
}

#[test]
fn a_table_style_persists_and_reloads_from_settings_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("settings.json");
    let mut settings = Settings::default();
    settings
        .set("tableStyle", serde_json::json!("ascii"))
        .expect("set tableStyle");
    settings.save_to(&path).expect("save settings");
    let loaded = Settings::load_from(&path).expect("load settings");
    assert_eq!(loaded.table_style, TableBorderStyle::Ascii);
}
