//! Generic declarative JSONL and SQLite session drivers plus shared adapter utilities
//! (`PHASE1_SPEC.md` §7.1).
//!
//! Designed for direct reuse by Tier 1 Group A (#1–#5), Tier 1 Group B (#6–#10),
//! and Tier 2 declarative adapters (23+ additional harnesses).

pub mod handoff;
pub mod jsonl_driver;
pub mod message_parser;
pub mod sqlite_driver;
pub mod triage;
pub mod utils;
