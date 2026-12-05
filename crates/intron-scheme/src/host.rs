use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use scheme_rs::proc::Procedure;

use intron_core::provider::ProviderSpec;
use intron_core::settings::Settings;
use intron_core::tool::ToolRegistry;

use crate::registry::{CommandEntry, KeyEntry, PaneEntry, PromptEntry, StatusEntry};
use crate::runtime::SchemeRuntime;

/// Process-global extension state. scheme-rs bridge functions are free
/// functions, so the host they act on is a single process-wide value. One
/// process has one interpreter by design.
pub struct HostState {
    pub runtime: Arc<SchemeRuntime>,
    pub mode: String,
    pub cwd: RwLock<PathBuf>,
    pub session_id: RwLock<String>,
    pub project_id: RwLock<String>,
    pub model: RwLock<String>,
    pub settings: RwLock<Settings>,
    pub tools: ToolRegistry,
    pub hooks: RwLock<HashMap<String, Procedure>>,
    pub commands: RwLock<Vec<CommandEntry>>,
    pub keys: RwLock<Vec<KeyEntry>>,
    pub status: RwLock<Vec<StatusEntry>>,
    pub panes: RwLock<Vec<PaneEntry>>,
    pub prompt_sections: RwLock<Vec<PromptEntry>>,
    pub providers: RwLock<Vec<ProviderSpec>>,
    generation: AtomicU64,
}

impl HostState {
    pub fn new(
        runtime: Arc<SchemeRuntime>,
        mode: impl Into<String>,
        cwd: PathBuf,
        session_id: impl Into<String>,
        project_id: impl Into<String>,
        settings: Settings,
        tools: ToolRegistry,
    ) -> Self {
        let model = settings.model.clone();
        Self {
            runtime,
            mode: mode.into(),
            cwd: RwLock::new(cwd),
            session_id: RwLock::new(session_id.into()),
            project_id: RwLock::new(project_id.into()),
            model: RwLock::new(model),
            settings: RwLock::new(settings),
            tools,
            hooks: RwLock::new(HashMap::new()),
            commands: RwLock::new(Vec::new()),
            keys: RwLock::new(Vec::new()),
            status: RwLock::new(Vec::new()),
            panes: RwLock::new(Vec::new()),
            prompt_sections: RwLock::new(Vec::new()),
            providers: RwLock::new(Vec::new()),
            generation: AtomicU64::new(0),
        }
    }

    pub fn bump(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    pub fn cwd(&self) -> PathBuf {
        self.cwd.read().map(|cwd| cwd.clone()).unwrap_or_default()
    }

    pub fn session_id(&self) -> String {
        self.session_id
            .read()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    pub fn project_id(&self) -> String {
        self.project_id
            .read()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    pub fn model(&self) -> String {
        self.model
            .read()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    pub fn hook_names(&self) -> Vec<String> {
        self.hooks
            .read()
            .map(|hooks| hooks.keys().cloned().collect())
            .unwrap_or_default()
    }
}

static HOST: OnceLock<Arc<HostState>> = OnceLock::new();

pub fn install(host: Arc<HostState>) -> Result<(), Arc<HostState>> {
    HOST.set(host)
}

pub fn host() -> Option<Arc<HostState>> {
    HOST.get().cloned()
}

pub fn require_host() -> Result<Arc<HostState>, scheme_rs::exceptions::Exception> {
    host().ok_or_else(|| {
        scheme_rs::exceptions::Exception::error(
            "the intron host is not installed; this library is only usable inside intron",
        )
    })
}
