use crate::types::{AdapterEnv, HarnessAdapter, HarnessDetection};
use huma_core::ids::HarnessId;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Thread-safe registry of pure-Rust [`HarnessAdapter`] implementations keyed by [`HarnessId`].
#[derive(Default, Clone)]
pub struct AdapterRegistry {
    adapters: BTreeMap<HarnessId, Arc<dyn HarnessAdapter>>,
}

impl AdapterRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a registry pre-populated with all 10 Tier 1 flagship native adapters
    /// (`antigravity`, `agy-cli`, `claude-code`, `codex`, `gemini-cli`,
    /// `opencode`, `cursor`, `pi`, `pi-desktop`, `kimi`).
    pub fn with_tier1(env: AdapterEnv) -> Self {
        let mut registry = Self::new();
        crate::tier1::register_tier1(&mut registry, env);
        registry
    }

    /// Creates a registry pre-populated with ALL 33 session-backed pure-Rust adapters
    /// (10 Tier 1 + 23 Tier 2 — every variant in `HarnessId::ALL` except `HarnessId::Manual`).
    pub fn with_all_defaults(env: AdapterEnv) -> Self {
        let mut registry = Self::new();
        crate::tier1::register_tier1(&mut registry, env.clone());
        crate::tier2::register_tier2(&mut registry, env);
        registry
    }

    /// Registers or replaces an adapter by its canonical [`HarnessId`].
    pub fn register(&mut self, adapter: Arc<dyn HarnessAdapter>) -> Option<Arc<dyn HarnessAdapter>> {
        self.adapters.insert(adapter.id(), adapter)
    }

    pub fn get(&self, id: HarnessId) -> Option<Arc<dyn HarnessAdapter>> {
        self.adapters.get(&id).cloned()
    }

    pub fn contains(&self, id: HarnessId) -> bool {
        self.adapters.contains_key(&id)
    }

    pub fn ids(&self) -> Vec<HarnessId> {
        self.adapters.keys().copied().collect()
    }

    pub fn list(&self) -> Vec<Arc<dyn HarnessAdapter>> {
        self.adapters.values().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.adapters.len()
    }

    pub fn is_empty(&self) -> bool {
        self.adapters.is_empty()
    }

    /// Runs [`HarnessAdapter::detect`] across all registered adapters. Any adapter returning an
    /// error is surfaced gracefully as `detected: false` with the diagnostic error in `details`.
    pub async fn detect_all(&self, env: &AdapterEnv) -> Vec<HarnessDetection> {
        let mut results = Vec::with_capacity(self.adapters.len());
        for adapter in self.adapters.values() {
            match adapter.detect(env).await {
                Ok(det) => results.push(det),
                Err(err) => results.push(HarnessDetection {
                    harness: adapter.id(),
                    display_name: adapter.display_name().to_string(),
                    detected: false,
                    data_dir: None,
                    details: Some(err.to_string()),
                }),
            }
        }
        results
    }
}

impl std::fmt::Debug for AdapterRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdapterRegistry")
            .field("registered", &self.ids())
            .finish()
    }
}
