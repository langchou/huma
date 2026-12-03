//! Pre-ingestion layered DLP scanner & deterministic redactor (`PHASE1_SPEC.md` §5.1, ADR-9).
//!
//! Executes before `turnHash` computation and encryption framing:
//! - Canonical turns and text artifacts undergo deterministic redaction into
//!   `[REDACTED:<RULE_ID>:<sha8>]` (or hard blocking when `block_on_text_match = true`).
//! - Opaque native binary mirrors (`.db` / `.pb`) undergo strictly read-only inspection
//!   so binary databases are never mutated or corrupted.

pub mod rules;
pub mod scanner;

pub use rules::{
    builtin_rules, compile_custom_rule, BuiltinRule, CompiledBuiltinRules, BUILTIN_RULE_IDS,
    CUSTOM_RULE_PRIORITY, RULE_ANTHROPIC_API_KEY, RULE_AWS_ACCESS_KEY_ID,
    RULE_AWS_SECRET_ACCESS_KEY, RULE_BEARER_TOKEN, RULE_DB_CONNECTION_URI, RULE_GITHUB_TOKEN,
    RULE_GOOGLE_API_KEY, RULE_JWT_TOKEN, RULE_OPENAI_API_KEY, RULE_PEM_PRIVATE_KEY,
    RULE_SLACK_TOKEN, RULE_STRIPE_LIVE_KEY,
};
pub use scanner::{format_redaction_placeholder, secret_sha8, DefaultDlpScanner};

pub use crate::traits::{
    DlpBinaryAction, DlpBinaryVerdict, DlpCustomRule, DlpFinding, DlpPolicy, DlpScanner,
    DlpTextResult,
};
