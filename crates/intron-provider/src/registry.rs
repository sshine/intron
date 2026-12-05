use std::collections::BTreeMap;
use std::sync::Arc;

use intron_core::provider::Provider;

/// The live provider registry. Scheme can add a compatible provider by name.
#[derive(Clone, Default)]
pub struct ProviderRegistry {
    providers: Arc<std::sync::RwLock<BTreeMap<String, Arc<dyn Provider>>>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, provider: Arc<dyn Provider>) {
        self.providers
            .write()
            .expect("provider registry poisoned")
            .insert(provider.name().to_string(), provider);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Provider>> {
        self.providers
            .read()
            .expect("provider registry poisoned")
            .get(name)
            .cloned()
    }

    pub fn names(&self) -> Vec<String> {
        self.providers
            .read()
            .expect("provider registry poisoned")
            .keys()
            .cloned()
            .collect()
    }
}
