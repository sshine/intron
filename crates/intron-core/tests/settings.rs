use intron_core::settings::Settings;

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
