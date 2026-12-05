use intron_core::auth::AuthStore;

#[test]
fn temp_xdg_auth_resolves_a_provider_model_reference() {
    let directory = tempfile::tempdir().expect("tempdir");
    // This integration test is the only test in this binary, so a process-wide
    // XDG override is isolated here.
    unsafe {
        std::env::set_var("XDG_DATA_HOME", directory.path());
    }

    let store = AuthStore::new();
    assert_eq!(
        store.path(),
        directory.path().join("intron").join("auth.json")
    );
    store
        .store_key("opencode-go", "sk-temp-xdg-test")
        .expect("store key");

    let text = std::fs::read_to_string(store.path()).expect("read auth file");
    let value: serde_json::Value = serde_json::from_str(&text).expect("auth json");
    assert_eq!(value["opencode-go"]["type"], "api");
    assert_eq!(value["opencode-go"]["key"], "sk-temp-xdg-test");

    let reloaded = AuthStore::new();
    assert_eq!(
        reloaded.resolve_key("opencode-go/deepseek-v4.1-flash", None),
        Some("sk-temp-xdg-test".to_string())
    );
}
