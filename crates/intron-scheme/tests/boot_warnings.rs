use std::io::Write;
use std::sync::{Arc, Mutex};

use intron_core::settings::Settings;
use intron_core::tool::ToolRegistry;
use intron_scheme::kernel::SchemeKernel;

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    fn contents(&self) -> String {
        String::from_utf8(self.0.lock().expect("log buffer poisoned").clone()).expect("utf-8 logs")
    }
}

impl Write for Logs {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("log buffer poisoned")
            .extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Logs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Boot with the two definitions from the bug report and prove that the
/// schema-aware bridge removes the per-boot normalization warnings.
#[tokio::test(flavor = "current_thread")]
async fn the_reported_shorthand_definitions_boot_without_warnings() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let data = dir.path().join("data");
    let state = dir.path().join("state");
    let runtime = dir.path().join("runtime");
    for path in [&config, &data, &state, &runtime] {
        std::fs::create_dir_all(path).expect("dir");
    }
    // This test binary owns the process for the duration of the test.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &config);
        std::env::set_var("XDG_DATA_HOME", &data);
        std::env::set_var("XDG_STATE_HOME", &state);
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    let init = config.join("intron/init.scm");
    std::fs::create_dir_all(init.parent().expect("init parent")).expect("init dir");
    std::fs::write(
        &init,
        r#"
(import (rnrs) (intron host))
(define-tool "repo-status"
  (description "Show the short git status")
  (parameters '((type . "object") (properties)))
  (execute (lambda (args call-id) "status")))
(define-tool "shout"
  (description "Shout text")
  (parameters '((type . "object")
                (properties (("text" . (("type" . "string")))))
                (required ("text"))))
  (execute (lambda (args call-id) "shout")))
"#,
    )
    .expect("init.scm");

    let logs = Logs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(logs.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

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

    // Prove the subscriber is live before asserting that no real warning fired.
    tracing::warn!("boot warning capture sentinel");
    let captured = logs.contents();
    assert!(
        captured.contains("boot warning capture sentinel"),
        "the test must capture warnings:\n{captured}"
    );
    assert!(
        !captured.contains("repo-status") && !captured.contains("shout"),
        "the reported definitions must not log warnings:\n{captured}"
    );
    assert!(
        !captured.contains("tool parameter schema was normalized"),
        "no normalization warning should fire at boot:\n{captured}"
    );

    let repo_status = tools.get("repo-status").expect("repo-status tool");
    assert_eq!(
        repo_status.spec().parameters,
        serde_json::json!({"type": "object", "properties": {}, "required": []})
    );
    let shout = tools.get("shout").expect("shout tool");
    assert_eq!(
        shout.spec().parameters,
        serde_json::json!({
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "required": ["text"]
        })
    );
    assert!(
        tools.schema_warnings().is_empty(),
        "{:?}",
        tools.schema_warnings()
    );
    assert!(
        kernel
            .host
            .take_notes()
            .iter()
            .all(|note| !note.contains("repo-status") && !note.contains("shout")),
        "the user should not see a normalization note"
    );
}
