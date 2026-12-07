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

    /// Creates a registry pre-populated with ALL 34 session-backed pure-Rust adapters
    /// (10 Tier 1 + 24 Tier 2 — every variant in `HarnessId::ALL` except `HarnessId::Manual`).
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

    /// Runs [`HarnessAdapter::detect`] concurrently across all registered adapters via
    /// [`tokio::task::JoinSet`], returning results in deterministic `BTreeMap` registration order.
    /// Any adapter returning an error is surfaced gracefully as `detected: false` with the
    /// diagnostic error in `details`.
    pub async fn detect_all(&self, env: &AdapterEnv) -> Vec<HarnessDetection> {
        let total = self.adapters.len();
        if total == 0 {
            return Vec::new();
        }

        let mut join_set = tokio::task::JoinSet::new();
        let mut fallbacks: Vec<(HarnessId, &'static str)> = Vec::with_capacity(total);

        for (idx, adapter) in self.adapters.values().enumerate() {
            let adapter = Arc::clone(adapter);
            let env_owned = env.clone();
            fallbacks.push((adapter.id(), adapter.display_name()));

            join_set.spawn(async move {
                let det = match adapter.detect(&env_owned).await {
                    Ok(det) => det,
                    Err(err) => HarnessDetection {
                        harness: adapter.id(),
                        display_name: adapter.display_name().to_string(),
                        detected: false,
                        data_dir: None,
                        details: Some(err.to_string()),
                    },
                };
                (idx, det)
            });
        }

        let mut ordered: Vec<Option<HarnessDetection>> = vec![None; total];
        while let Some(joined) = join_set.join_next().await {
            if let Ok((idx, det)) = joined {
                if let Some(slot) = ordered.get_mut(idx) {
                    *slot = Some(det);
                }
            }
        }

        ordered
            .into_iter()
            .zip(fallbacks)
            .map(|(det_opt, (harness, display_name))| {
                det_opt.unwrap_or_else(|| HarnessDetection {
                    harness,
                    display_name: display_name.to_string(),
                    detected: false,
                    data_dir: None,
                    details: Some("adapter detection task failed".to_string()),
                })
            })
            .collect()
    }
}

impl std::fmt::Debug for AdapterRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdapterRegistry")
            .field("registered", &self.ids())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{AdapterError, AdapterResult};
    use crate::types::{
        ExportOptions, ExportedSession, HydratedHeadSnapshot, ListFilter, LiveSessionSummary,
        RestoreOptions, RestoreResult,
    };
    use std::time::{Duration, Instant};

    struct MockDetectAdapter {
        id: HarnessId,
        display_name: &'static str,
        delay: Duration,
        should_fail: bool,
    }

    #[async_trait::async_trait]
    impl HarnessAdapter for MockDetectAdapter {
        fn id(&self) -> HarnessId {
            self.id
        }

        fn display_name(&self) -> &'static str {
            self.display_name
        }

        async fn detect(&self, _env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
            tokio::time::sleep(self.delay).await;
            if self.should_fail {
                return Err(AdapterError::Other("mock detect boom".to_string()));
            }
            Ok(HarnessDetection {
                harness: self.id,
                display_name: self.display_name.to_string(),
                detected: true,
                data_dir: None,
                details: Some(format!("slept {}ms", self.delay.as_millis())),
            })
        }

        async fn list_sessions(&self, _filter: &ListFilter) -> AdapterResult<Vec<LiveSessionSummary>> {
            Ok(Vec::new())
        }

        async fn export_session(
            &self,
            _conversation_id: &str,
            _opts: &ExportOptions,
        ) -> AdapterResult<ExportedSession> {
            Err(AdapterError::Unsupported {
                harness: self.id,
                message: "unused in detect test".to_string(),
            })
        }

        async fn restore_head(
            &self,
            _snapshot: &HydratedHeadSnapshot,
            _opts: &RestoreOptions,
        ) -> AdapterResult<RestoreResult> {
            Err(AdapterError::Unsupported {
                harness: self.id,
                message: "unused in detect test".to_string(),
            })
        }
    }

    #[tokio::test]
    async fn detect_all_empty_registry_returns_empty() {
        let reg = AdapterRegistry::new();
        let env = AdapterEnv::with_home("/tmp/huma-empty-detect-test");
        assert!(reg.detect_all(&env).await.is_empty());
    }

    #[tokio::test]
    async fn detect_all_runs_concurrently_and_preserves_deterministic_btreemap_order() {
        let mut reg = AdapterRegistry::new();
        // Register in reverse/scrambled order with staggered delays so later-ordered adapters
        // complete BEFORE earlier-ordered ones, proving deterministic re-ordering AND parallelism.
        let specs = [
            (HarnessId::Cursor, "Cursor", 10, false),
            (HarnessId::Antigravity, "Antigravity", 90, false),
            (HarnessId::Codex, "Codex", 50, true),
            (HarnessId::ClaudeCode, "Claude Code", 80, false),
            (HarnessId::GeminiCli, "Gemini CLI", 30, false),
            (HarnessId::Opencode, "OpenCode", 20, false),
        ];
        // Sequential sum = 280ms; parallel max = 90ms.
        for (id, name, ms, fail) in specs {
            reg.register(Arc::new(MockDetectAdapter {
                id,
                display_name: name,
                delay: Duration::from_millis(ms),
                should_fail: fail,
            }));
        }

        let env = AdapterEnv::with_home("/tmp/huma-parallel-detect-test");
        let start = Instant::now();
        let results = reg.detect_all(&env).await;
        let elapsed = start.elapsed();

        // Must preserve exact BTreeMap registration key order
        let expected_ids = reg.ids();
        let actual_ids: Vec<HarnessId> = results.iter().map(|d| d.harness).collect();
        assert_eq!(actual_ids, expected_ids);

        // Failing adapter is surfaced gracefully with detected=false and diagnostic details
        let codex = results
            .iter()
            .find(|d| d.harness == HarnessId::Codex)
            .expect("codex entry present");
        assert!(!codex.detected);
        assert!(codex
            .details
            .as_deref()
            .is_some_and(|s| s.contains("mock detect boom")));

        // Healthy adapters are detected
        for det in results.iter().filter(|d| d.harness != HarnessId::Codex) {
            assert!(det.detected, "expected {} detected", det.display_name);
        }

        // Parallel execution finishes well under sequential 280ms sum
        assert!(
            elapsed < Duration::from_millis(240),
            "detect_all appears sequential: elapsed {elapsed:?}"
        );
    }
}
