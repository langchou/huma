//! Tier 1 flagship pure-Rust harness adapters (`PHASE1_SPEC.md` §7.2):
//! - Group A (Wave 2): `antigravity`, `agy_cli`, `claude_code`, `codex`, `gemini_cli`
//! - Group B (Wave 3): `opencode`, `cursor`, `pi`, `pi_desktop`, `kimi`

pub mod agy_cli;
pub mod antigravity;
pub mod claude_code;
pub mod codex;
pub mod cursor;
pub mod gemini_cli;
pub mod kimi;
pub mod opencode;
pub mod pi;
pub mod pi_desktop;

pub use agy_cli::AgyCliAdapter;
pub use antigravity::AntigravityAdapter;
pub use claude_code::ClaudeCodeAdapter;
pub use codex::CodexAdapter;
pub use cursor::CursorAdapter;
pub use gemini_cli::GeminiCliAdapter;
pub use kimi::KimiAdapter;
pub use opencode::OpenCodeAdapter;
pub use pi::PiAdapter;
pub use pi_desktop::PiDesktopAdapter;

use crate::registry::AdapterRegistry;
use crate::types::{AdapterEnv, HarnessAdapter};
use std::sync::Arc;

/// Returns all Tier 1 Group A native adapters (#1–#5).
pub fn tier1_group_a_adapters() -> Vec<Arc<dyn HarnessAdapter>> {
    vec![
        Arc::new(AntigravityAdapter::new()),
        Arc::new(AgyCliAdapter::new()),
        Arc::new(ClaudeCodeAdapter::new()),
        Arc::new(CodexAdapter::new()),
        Arc::new(GeminiCliAdapter::new()),
    ]
}

/// Registers all Tier 1 Group A native adapters (#1–#5) into `registry`.
pub fn register_tier1_group_a(registry: &mut AdapterRegistry) {
    for adapter in tier1_group_a_adapters() {
        registry.register(adapter);
    }
}

/// Returns all Tier 1 Group B native adapters (#6–#10).
pub fn tier1_group_b_adapters() -> Vec<Arc<dyn HarnessAdapter>> {
    vec![
        Arc::new(OpenCodeAdapter::new()),
        Arc::new(CursorAdapter::new()),
        Arc::new(PiAdapter::new()),
        Arc::new(PiDesktopAdapter::new()),
        Arc::new(KimiAdapter::new()),
    ]
}

/// Registers all Tier 1 Group B native adapters (#6–#10) into `registry`.
pub fn register_tier1_group_b(registry: &mut AdapterRegistry) {
    for adapter in tier1_group_b_adapters() {
        registry.register(adapter);
    }
}

/// Returns all 10 Tier 1 flagship native adapters (`PHASE1_SPEC.md` §7.2):
/// `antigravity`, `agy-cli`, `claude-code`, `codex`, `gemini-cli`,
/// `opencode`, `cursor`, `pi`, `pi-desktop`, `kimi`.
pub fn tier1_adapters(_env: AdapterEnv) -> Vec<Arc<dyn HarnessAdapter>> {
    let mut adapters = tier1_group_a_adapters();
    adapters.extend(tier1_group_b_adapters());
    adapters
}

/// Registers all 10 Tier 1 flagship native adapters into `registry`.
pub fn register_tier1(registry: &mut AdapterRegistry, env: AdapterEnv) {
    for adapter in tier1_adapters(env) {
        registry.register(adapter);
    }
}
