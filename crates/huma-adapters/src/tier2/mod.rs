//! Tier 2 pure-Rust harness adapters (`PHASE1_SPEC.md` §7.3 & `ARCHITECTURE_V2.md` ADR-11):
//! All 24 remaining session-backed AI coding harnesses completing full 34-agent coverage:
//!
//! 1. `zcode` (`ZcodeAdapter`)
//! 2. `workbuddy` (`WorkBuddyAdapter`)
//! 3. `workbuddy-ai`, `codebuddy` (`WorkBuddyFamilyAdapter`)
//! 4. `claude-desktop`, `qoder`, `qoder-cn` (`ClaudeFamilyAdapter`)
//! 5. `omp`, `stepcode`, `raft`, `cindy` (`PiFamilyAdapter`)
//! 6. `cline` (`ClineAdapter`)
//! 7. `droid` (`DroidAdapter`)
//! 8. `grok` (`GrokAdapter`)
//! 9. `dsh` (`DshAdapter`)
//! 10. `hermes` (`HermesAdapter`)
//! 11. `devin` (`DevinAdapter`)
//! 12. `minimax-code` (`MiniMaxCodeAdapter`)
//! 13. `dim`, `liveagent`, `alma`, `openmausbot`, `catpaw` (`SecondarySqliteAdapter`, `LiveAgentAdapter`)
//! 14. `t3code` (`T3CodeAdapter`)

pub mod claude_family;
pub mod cline;
pub mod devin;
pub mod droid;
pub mod dsh;
pub mod grok;
pub mod hermes;
pub mod minimax_code;
pub mod pi_family;
pub mod secondary_apps;
pub mod t3code;
pub mod workbuddy;
pub mod workbuddy_family;
pub mod zcode;

pub use claude_family::{ClaudeFamilyAdapter, ClaudeFamilyKind};
pub use cline::ClineAdapter;
pub use devin::DevinAdapter;
pub use droid::DroidAdapter;
pub use dsh::DshAdapter;
pub use grok::GrokAdapter;
pub use hermes::HermesAdapter;
pub use minimax_code::MiniMaxCodeAdapter;
pub use pi_family::{PiFamilyAdapter, PiFamilyKind};
pub use secondary_apps::{LiveAgentAdapter, SecondarySqliteAdapter, SecondarySqliteKind};
pub use t3code::{T3CodeAdapter, T3codeAdapter};
pub use workbuddy::{
    encode_workbuddy_project_path, parse_workbuddy_session_file, read_workbuddy_sessions_db,
    WorkBuddyAdapter, WorkBuddySessionDbRow,
};
pub use workbuddy_family::{WorkBuddyFamilyAdapter, WorkBuddyFamilyKind};
pub use zcode::{encode_zcode_project_id, normalize_zcode_session_id, ZcodeAdapter};

use crate::registry::AdapterRegistry;
use crate::types::{AdapterEnv, HarnessAdapter};
use std::sync::Arc;

/// Returns all 24 Tier 2 pure-Rust harness adapters (`PHASE1_SPEC.md` §7.3).
pub fn tier2_adapters(env: AdapterEnv) -> Vec<Arc<dyn HarnessAdapter>> {
    vec![
        Arc::new(ZcodeAdapter::with_env(env.clone())),
        Arc::new(WorkBuddyAdapter::with_env(env.clone())),
        Arc::new(WorkBuddyFamilyAdapter::workbuddy_ai().with_env(env.clone())),
        Arc::new(WorkBuddyFamilyAdapter::codebuddy().with_env(env.clone())),
        Arc::new(ClaudeFamilyAdapter::claude_desktop().with_env(env.clone())),
        Arc::new(ClaudeFamilyAdapter::qoder().with_env(env.clone())),
        Arc::new(ClaudeFamilyAdapter::qoder_cn().with_env(env.clone())),
        Arc::new(PiFamilyAdapter::omp().with_env(env.clone())),
        Arc::new(PiFamilyAdapter::stepcode().with_env(env.clone())),
        Arc::new(PiFamilyAdapter::raft().with_env(env.clone())),
        Arc::new(PiFamilyAdapter::cindy().with_env(env.clone())),
        Arc::new(ClineAdapter::with_env(env.clone())),
        Arc::new(DroidAdapter::with_env(env.clone())),
        Arc::new(GrokAdapter::with_env(env.clone())),
        Arc::new(DshAdapter::with_env(env.clone())),
        Arc::new(HermesAdapter::with_env(env.clone())),
        Arc::new(DevinAdapter::with_env(env.clone())),
        Arc::new(MiniMaxCodeAdapter::with_env(env.clone())),
        Arc::new(SecondarySqliteAdapter::dim().with_env(env.clone())),
        Arc::new(LiveAgentAdapter::with_env(env.clone())),
        Arc::new(SecondarySqliteAdapter::alma().with_env(env.clone())),
        Arc::new(SecondarySqliteAdapter::openmausbot().with_env(env.clone())),
        Arc::new(SecondarySqliteAdapter::catpaw().with_env(env.clone())),
        Arc::new(T3CodeAdapter::with_env(env)),
    ]
}

/// Registers all 24 Tier 2 harness adapters into `registry`.
pub fn register_tier2(registry: &mut AdapterRegistry, env: AdapterEnv) {
    for adapter in tier2_adapters(env) {
        registry.register(adapter);
    }
}
