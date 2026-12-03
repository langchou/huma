//! Default layered DLP scanner implementing [`DlpScanner`].
//!
//! - Text path (`sanitize_text`): Aho-Corasick pre-filter -> candidate regexes +
//!   enterprise custom rules -> priority-based non-overlapping span selection ->
//!   deterministic `[REDACTED:<RULE_ID>:<sha8>]` replacement.
//! - Binary path (`inspect_binary`): strictly read-only inspection over opaque
//!   `.db` / `.pb` blobs using zero-copy ASCII runs, binary-framing prefix windows,
//!   and lossy UTF-8 windows for custom rules. Never mutates input bytes.

use crate::dlp::rules::{
    builtin_rules, compile_custom_rule, BuiltinRule, CompiledBuiltinRules, CUSTOM_RULE_PRIORITY,
};
use crate::hash::sha256_hex;
use crate::model::DlpStatus;
use crate::traits::{
    DlpBinaryVerdict, DlpCustomRule, DlpFinding, DlpPolicy, DlpScanner, DlpTextResult,
};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, RwLock};
use tracing::warn;

const MAX_CUSTOM_REGEX_CACHE: usize = 256;
const BINARY_LOCAL_WINDOW_MAX: usize = 4_096;
const BINARY_PEM_WINDOW_MAX: usize = 33_000;

/// Computes the deterministic 8-character lowercase hex SHA-256 prefix for a matched secret.
pub fn secret_sha8(secret_bytes: &[u8]) -> String {
    let full = sha256_hex(secret_bytes);
    full[..8].to_string()
}

/// Formats the canonical deterministic redaction placeholder `[REDACTED:<RULE_ID>:<sha8>]`.
pub fn format_redaction_placeholder(rule_id: &str, secret_bytes: &[u8]) -> (String, String) {
    let hash8 = secret_sha8(secret_bytes);
    let placeholder = format!("[REDACTED:{rule_id}:{hash8}]");
    (placeholder, hash8)
}

#[derive(Debug, Clone)]
struct SpanCandidate {
    start: usize,
    end: usize,
    priority: u8,
    rule_order: usize,
    rule_id: String,
    description: Option<String>,
}

struct CompiledCustomRule {
    id: String,
    description: Option<String>,
    regex: Regex,
    order: usize,
}

/// Production layered DLP scanner powered by Aho-Corasick pre-filtering and compiled regex rules.
#[derive(Clone)]
pub struct DefaultDlpScanner {
    builtins: &'static CompiledBuiltinRules,
    custom_cache: Arc<RwLock<HashMap<String, Regex>>>,
}

impl Default for DefaultDlpScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for DefaultDlpScanner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DefaultDlpScanner")
            .field("builtin_rule_count", &self.builtins.rules.len())
            .finish()
    }
}

impl DefaultDlpScanner {
    /// Creates a new `DefaultDlpScanner`, ensuring built-in rules and the
    /// Aho-Corasick pre-filter automaton are initialized.
    pub fn new() -> Self {
        Self {
            builtins: builtin_rules(),
            custom_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn is_allowlisted(policy: &DlpPolicy, rule_id: &str) -> bool {
        policy
            .allowlisted_rule_ids
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(rule_id))
    }

    fn resolve_custom_rules(&self, policy: &DlpPolicy) -> Vec<CompiledCustomRule> {
        if policy.custom_rules.is_empty() {
            return Vec::new();
        }
        let base_order = self.builtins.rules.len();
        let mut out = Vec::with_capacity(policy.custom_rules.len());
        for (idx, rule) in policy.custom_rules.iter().enumerate() {
            if Self::is_allowlisted(policy, &rule.id) {
                continue;
            }
            if let Some(regex) = self.get_or_compile_custom(rule) {
                out.push(CompiledCustomRule {
                    id: rule.id.clone(),
                    description: rule.description.clone(),
                    regex,
                    order: base_order + idx,
                });
            }
        }
        out
    }

    fn get_or_compile_custom(&self, rule: &DlpCustomRule) -> Option<Regex> {
        if let Ok(guard) = self.custom_cache.read() {
            if let Some(cached) = guard.get(&rule.pattern) {
                return Some(cached.clone());
            }
        }
        match compile_custom_rule(rule) {
            Ok(compiled) => {
                if let Ok(mut guard) = self.custom_cache.write() {
                    if guard.len() >= MAX_CUSTOM_REGEX_CACHE {
                        guard.clear();
                    }
                    guard.insert(rule.pattern.clone(), compiled.clone());
                }
                Some(compiled)
            }
            Err(err) => {
                warn!(rule_id = %rule.id, error = %err, "skipping invalid custom DLP rule");
                None
            }
        }
    }

    /// Computes a bitmask of built-in rules whose literal prefilter triggers appear in `haystack`.
    fn prefilter_mask(&self, haystack: &[u8], policy: &DlpPolicy) -> u32 {
        let mut mask = 0u32;
        for mat in self.builtins.prefilter.find_overlapping_iter(haystack) {
            mask |= self.builtins.pattern_rule_masks[mat.pattern().as_usize()];
        }
        if mask == 0 {
            return 0;
        }
        // Clear any allowlisted rules.
        for (idx, rule) in self.builtins.rules.iter().enumerate() {
            let bit = 1u32 << idx;
            if (mask & bit) != 0 && Self::is_allowlisted(policy, rule.id) {
                mask &= !bit;
            }
        }
        mask
    }

    fn collect_builtin_matches(
        &self,
        text: &str,
        candidate_mask: u32,
        out: &mut Vec<SpanCandidate>,
    ) {
        for (idx, rule) in self.builtins.rules.iter().enumerate() {
            if (candidate_mask & (1u32 << idx)) == 0 {
                continue;
            }
            collect_single_builtin_rule(rule, idx, text, out);
        }
    }

    fn collect_custom_matches(
        custom_rules: &[CompiledCustomRule],
        text: &str,
        out: &mut Vec<SpanCandidate>,
    ) {
        for rule in custom_rules {
            for mat in rule.regex.find_iter(text) {
                if mat.start() < mat.end() {
                    out.push(SpanCandidate {
                        start: mat.start(),
                        end: mat.end(),
                        priority: CUSTOM_RULE_PRIORITY,
                        rule_order: rule.order,
                        rule_id: rule.id.clone(),
                        description: rule.description.clone(),
                    });
                }
            }
        }
    }
}

fn collect_single_builtin_rule(
    rule: &BuiltinRule,
    rule_order: usize,
    text: &str,
    out: &mut Vec<SpanCandidate>,
) {
    if rule.capture_group == 0 {
        for mat in rule.regex.find_iter(text) {
            let matched = mat.as_str();
            if mat.start() < mat.end()
                && rule.validator.is_none_or(|validate| validate(matched))
            {
                out.push(SpanCandidate {
                    start: mat.start(),
                    end: mat.end(),
                    priority: rule.priority,
                    rule_order,
                    rule_id: rule.id.to_string(),
                    description: Some(rule.description.to_string()),
                });
            }
        }
    } else {
        for caps in rule.regex.captures_iter(text) {
            if let Some(mat) = caps.get(rule.capture_group) {
                let matched = mat.as_str();
                if mat.start() < mat.end()
                    && rule.validator.is_none_or(|validate| validate(matched))
                {
                    out.push(SpanCandidate {
                        start: mat.start(),
                        end: mat.end(),
                        priority: rule.priority,
                        rule_order,
                        rule_id: rule.id.to_string(),
                        description: Some(rule.description.to_string()),
                    });
                }
            }
        }
    }
}

/// Resolves overlapping candidate matches deterministically:
/// higher priority wins, then longer span, then earlier byte offset, then rule declaration order.
/// Returned spans are guaranteed non-overlapping and sorted by `start` ascending.
fn select_non_overlapping(mut candidates: Vec<SpanCandidate>) -> Vec<SpanCandidate> {
    if candidates.len() <= 1 {
        return candidates;
    }

    candidates.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| (b.end - b.start).cmp(&(a.end - a.start)))
            .then_with(|| a.start.cmp(&b.start))
            .then_with(|| a.rule_order.cmp(&b.rule_order))
    });

    // Keep `accepted` sorted by `start` so overlap checks are O(log k).
    let mut accepted: Vec<SpanCandidate> = Vec::with_capacity(candidates.len());
    for cand in candidates {
        let pos = accepted.partition_point(|existing| existing.start < cand.start);
        let overlaps_prev = pos > 0 && accepted[pos - 1].end > cand.start;
        let overlaps_next = pos < accepted.len() && cand.end > accepted[pos].start;
        if !overlaps_prev && !overlaps_next {
            accepted.insert(pos, cand);
        }
    }

    accepted
}

#[derive(Default)]
struct FindingAccumulator {
    findings: Vec<DlpFinding>,
    index_by_rule: HashMap<String, usize>,
}

impl FindingAccumulator {
    fn record(&mut self, rule_id: &str, hash8: String, description: Option<String>) {
        if let Some(&idx) = self.index_by_rule.get(rule_id) {
            self.findings[idx].match_count = self.findings[idx].match_count.saturating_add(1);
        } else {
            let idx = self.findings.len();
            self.index_by_rule.insert(rule_id.to_string(), idx);
            self.findings.push(DlpFinding {
                rule_id: rule_id.to_string(),
                match_count: 1,
                sample_hash8: hash8,
                description,
            });
        }
    }

    fn into_vec(self) -> Vec<DlpFinding> {
        self.findings
    }
}

#[inline]
fn is_ascii_text_byte(b: u8) -> bool {
    matches!(b, 0x20..=0x7E | b'\t' | b'\n' | b'\r')
}

#[inline]
fn is_utf8_text_byte(b: u8) -> bool {
    is_ascii_text_byte(b) || b >= 0x80
}

impl DlpScanner for DefaultDlpScanner {
    fn sanitize_text(&self, text: &str, policy: &DlpPolicy) -> DlpTextResult {
        if !policy.enabled || text.is_empty() {
            return DlpTextResult {
                sanitized: text.to_string(),
                findings: Vec::new(),
                redaction_count: 0,
                blocked: false,
                status: DlpStatus::Clean,
            };
        }

        let builtin_mask = self.prefilter_mask(text.as_bytes(), policy);
        let custom_rules = self.resolve_custom_rules(policy);

        if builtin_mask == 0 && custom_rules.is_empty() {
            return DlpTextResult {
                sanitized: text.to_string(),
                findings: Vec::new(),
                redaction_count: 0,
                blocked: false,
                status: DlpStatus::Clean,
            };
        }

        let mut candidates = Vec::new();
        if builtin_mask != 0 {
            self.collect_builtin_matches(text, builtin_mask, &mut candidates);
        }
        if !custom_rules.is_empty() {
            Self::collect_custom_matches(&custom_rules, text, &mut candidates);
        }

        if candidates.is_empty() {
            return DlpTextResult {
                sanitized: text.to_string(),
                findings: Vec::new(),
                redaction_count: 0,
                blocked: false,
                status: DlpStatus::Clean,
            };
        }

        let accepted = select_non_overlapping(candidates);
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0usize;
        let mut acc = FindingAccumulator::default();
        let mut redaction_count = 0u32;

        for span in accepted {
            debug_assert!(text.is_char_boundary(span.start));
            debug_assert!(text.is_char_boundary(span.end));
            debug_assert!(cursor <= span.start && span.start < span.end && span.end <= text.len());

            out.push_str(&text[cursor..span.start]);
            let secret_slice = &text[span.start..span.end];
            let (placeholder, hash8) =
                format_redaction_placeholder(&span.rule_id, secret_slice.as_bytes());
            out.push_str(&placeholder);
            acc.record(&span.rule_id, hash8, span.description);
            redaction_count = redaction_count.saturating_add(1);
            cursor = span.end;
        }
        out.push_str(&text[cursor..]);

        DlpTextResult {
            sanitized: out,
            findings: acc.into_vec(),
            redaction_count,
            blocked: policy.block_on_text_match,
            status: DlpStatus::Redacted,
        }
    }

    fn inspect_binary(&self, bytes: &[u8], policy: &DlpPolicy) -> DlpBinaryVerdict {
        if !policy.enabled || bytes.is_empty() {
            return DlpBinaryVerdict::Clean;
        }

        let custom_rules = self.resolve_custom_rules(policy);

        // Single linear Aho-Corasick pass over raw binary bytes.
        // Also notes potential Protobuf/binary 1-byte varint-prefixed trigger positions.
        let mut builtin_mask = 0u32;
        let mut binary_framed_hits: Vec<(usize, u32)> = Vec::new();
        for mat in self.builtins.prefilter.find_overlapping_iter(bytes) {
            let mut pat_mask = self.builtins.pattern_rule_masks[mat.pattern().as_usize()];
            // Strip allowlisted rules from this pattern mask.
            for (idx, rule) in self.builtins.rules.iter().enumerate() {
                let bit = 1u32 << idx;
                if (pat_mask & bit) != 0 && Self::is_allowlisted(policy, rule.id) {
                    pat_mask &= !bit;
                }
            }
            if pat_mask == 0 {
                continue;
            }
            builtin_mask |= pat_mask;

            // If immediately preceded by a single alphanumeric varint length byte after a binary
            // tag/control byte (common in `.pb` protobuf wire framing), record the raw start offset
            // so `\b`-anchored rules still catch the secret.
            let pos = mat.start();
            if pos >= 2 && bytes[pos - 1].is_ascii_alphanumeric() {
                let tag_byte = bytes[pos - 2];
                let is_non_alnum_tag = !tag_byte.is_ascii_alphanumeric();
                let is_proto_control_tag = tag_byte < 0x20 && (tag_byte & 0x07) == 0x02;
                if is_non_alnum_tag {
                    let mut framed_mask = 0u32;
                    for (idx, rule) in self.builtins.rules.iter().enumerate() {
                        let bit = 1u32 << idx;
                        if (pat_mask & bit) != 0
                            && (rule.binary_prefix_anchored || is_proto_control_tag)
                        {
                            framed_mask |= bit;
                        }
                    }
                    if framed_mask != 0 {
                        binary_framed_hits.push((pos, framed_mask));
                    }
                }
            }
        }

        if builtin_mask == 0 && custom_rules.is_empty() {
            return DlpBinaryVerdict::Clean;
        }

        let mut acc = FindingAccumulator::default();
        // Deduplicate exact byte intervals `(abs_start, abs_end)` so a hit found via both
        // an ASCII run and a binary-framed local window is counted exactly once.
        let mut seen_spans: HashSet<(usize, usize)> = HashSet::new();

        // Pass 1: Zero-copy scan over contiguous printable ASCII runs (SQLite pages, Protobuf strings).
        if builtin_mask != 0 {
            let mut i = 0usize;
            while i < bytes.len() {
                while i < bytes.len() && !is_ascii_text_byte(bytes[i]) {
                    i += 1;
                }
                let run_start = i;
                while i < bytes.len() && is_ascii_text_byte(bytes[i]) {
                    i += 1;
                }
                let run_len = i - run_start;
                if run_len < 12 {
                    continue;
                }
                // All bytes in `run_start..i` are ASCII, so UTF-8 validation is guaranteed.
                let Ok(run_str) = std::str::from_utf8(&bytes[run_start..i]) else {
                    continue;
                };
                let run_mask = self.prefilter_mask(run_str.as_bytes(), policy);
                if run_mask == 0 {
                    continue;
                }
                let mut candidates = Vec::new();
                self.collect_builtin_matches(run_str, run_mask, &mut candidates);
                for span in select_non_overlapping(candidates) {
                    let abs_start = run_start + span.start;
                    let abs_end = run_start + span.end;
                    if seen_spans.insert((abs_start, abs_end)) {
                        let hash8 = secret_sha8(&bytes[abs_start..abs_end]);
                        acc.record(&span.rule_id, hash8, span.description);
                    }
                }
            }
        }

        // Pass 2: Inspect binary-framed trigger offsets (e.g., Protobuf 1-byte varint length prefix).
        for (pos, framed_mask) in binary_framed_hits {
            let max_window = if (framed_mask & 1) != 0 {
                BINARY_PEM_WINDOW_MAX
            } else {
                BINARY_LOCAL_WINDOW_MAX
            };
            let limit = (pos + max_window).min(bytes.len());
            let mut end = pos;
            while end < limit && is_ascii_text_byte(bytes[end]) {
                end += 1;
            }
            if end <= pos {
                continue;
            }
            let Ok(window_str) = std::str::from_utf8(&bytes[pos..end]) else {
                continue;
            };
            let mut candidates = Vec::new();
            self.collect_builtin_matches(window_str, framed_mask, &mut candidates);
            for span in select_non_overlapping(candidates) {
                let abs_start = pos + span.start;
                let abs_end = pos + span.end;
                if seen_spans.insert((abs_start, abs_end)) {
                    let hash8 = secret_sha8(&bytes[abs_start..abs_end]);
                    acc.record(&span.rule_id, hash8, span.description);
                }
            }
        }

        // Pass 3: Enterprise custom rules over lossy UTF-8 text runs (supports non-ASCII custom rules).
        if !custom_rules.is_empty() {
            let mut seen_custom: HashSet<(String, usize, String)> = HashSet::new();
            let mut i = 0usize;
            let mut run_idx = 0usize;
            while i < bytes.len() {
                while i < bytes.len() && !is_utf8_text_byte(bytes[i]) {
                    i += 1;
                }
                let run_start = i;
                while i < bytes.len() && is_utf8_text_byte(bytes[i]) {
                    i += 1;
                }
                if i - run_start < 4 {
                    continue;
                }
                let text_cow = String::from_utf8_lossy(&bytes[run_start..i]);
                let mut candidates = Vec::new();
                Self::collect_custom_matches(&custom_rules, &text_cow, &mut candidates);
                for span in select_non_overlapping(candidates) {
                    let matched_bytes = text_cow[span.start..span.end].as_bytes();
                    let hash8 = secret_sha8(matched_bytes);
                    // Avoid double-counting if identical ASCII byte span was already recorded.
                    let already_exact = matches!(text_cow, std::borrow::Cow::Borrowed(_))
                        && !seen_spans.insert((run_start + span.start, run_start + span.end));
                    if !already_exact
                        && seen_custom.insert((span.rule_id.clone(), run_idx, hash8.clone()))
                    {
                        acc.record(&span.rule_id, hash8, span.description);
                    }
                }
                run_idx += 1;
            }
        }

        let findings = acc.into_vec();
        if findings.is_empty() {
            DlpBinaryVerdict::Clean
        } else {
            DlpBinaryVerdict::Matched {
                findings,
                recommended_action: policy.binary_action,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dlp::rules::*;
    use crate::traits::DlpBinaryAction;

    #[test]
    fn clean_code_and_hashes_produce_zero_false_positives() {
        let scanner = DefaultDlpScanner::new();
        let policy = DlpPolicy::enterprise_default();
        let clean_text = r#"
            fn compute_digest(input: &[u8]) -> String {
                // SHA-256 hex digest (64 chars):
                let expected = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
                let commit_sha = "5ef5f32df50314e431ec8d27b599a43b41eae327";
                let uuid = "01938a7c-4f20-7b1e-9a01-3f5c8e2a1104";
                let css_class = "sk-navigation-header-container-layout";
                let placeholder = "Authorization: Bearer your-token-placeholder-here";
                let db_template = "postgres://user:${DB_PASSWORD}@localhost:5432/huma";
                let public_stripe = "pk_live_51AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
                format!("{expected}:{commit_sha}:{uuid}:{css_class}:{placeholder}:{db_template}:{public_stripe}")
            }
        "#;

        let res = scanner.sanitize_text(clean_text, &policy);
        assert_eq!(res.status, DlpStatus::Clean);
        assert_eq!(res.redaction_count, 0);
        assert!(res.findings.is_empty());
        assert!(!res.blocked);
        assert_eq!(res.sanitized, clean_text);
    }

    #[test]
    fn unicode_and_overlapping_rules_never_panic_and_are_deterministic() {
        let scanner = DefaultDlpScanner::new();
        let policy = DlpPolicy::enterprise_default();
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkFsaWNlIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let anth = [
            "sk-",
            "ant-",
            "api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEF",
        ]
        .concat();
        let text = format!(
            "中文前缀🚀 Authorization: Bearer {jwt} 与密钥 {anth} 结尾✨"
        );

        let r1 = scanner.sanitize_text(&text, &policy);
        let r2 = scanner.sanitize_text(&text, &policy);
        assert_eq!(r1, r2);
        assert_eq!(r1.redaction_count, 2);
        assert!(!r1.sanitized.contains(jwt));
        assert!(!r1.sanitized.contains(&anth));
        assert!(r1.sanitized.contains("中文前缀🚀 Authorization: Bearer [REDACTED:JWT_TOKEN:"));
        assert!(r1.sanitized.contains("[REDACTED:ANTHROPIC_API_KEY:"));
        assert!(r1.sanitized.ends_with(" 结尾✨"));
    }

    #[test]
    fn custom_enterprise_rules_and_allowlist_work() {
        let scanner = DefaultDlpScanner::new();
        let mut policy = DlpPolicy::enterprise_default();
        policy.custom_rules.push(DlpCustomRule {
            id: "CORP_INTERNAL_TOKEN".to_string(),
            pattern: r"\bCORP_TOK_[A-Z0-9]{16}\b".to_string(),
            description: Some("Acme internal service token".to_string()),
        });
        policy.allowlisted_rule_ids.push(RULE_SLACK_TOKEN.to_string());

        let corp = "CORP_TOK_9A8B7C6D5E4F3A2B";
        let slack = [
            "xox",
            "b-123456789012-1234567890123-AbCdEfGhIjKlMnOpQrStUvWx",
        ]
        .concat();
        let text = format!("internal={corp} slack={slack}");
        let res = scanner.sanitize_text(&text, &policy);

        assert_eq!(res.redaction_count, 1);
        assert!(!res.sanitized.contains(corp));
        assert!(res.sanitized.contains("[REDACTED:CORP_INTERNAL_TOKEN:"));
        // Allowlisted Slack rule was bypassed.
        assert!(res.sanitized.contains(&slack));
    }

    #[test]
    fn binary_inspection_detects_protobuf_varint_framed_secret_without_mutation() {
        let scanner = DefaultDlpScanner::new();
        let secret = [
            "sk-",
            "ant-",
            "api03-9876543210abcdefghijklmnopqrstuvwxyzABCD",
        ]
        .concat();
        assert_eq!(secret.len(), 53); // 0x35 = '5' (alphanumeric ASCII varint length!)

        let mut blob = Vec::new();
        blob.extend_from_slice(&[0x08, 0x01, 0x12, secret.len() as u8]);
        blob.extend_from_slice(secret.as_bytes());
        blob.extend_from_slice(&[0x18, 0x00, 0xFF, 0xFE]);

        let snapshot = blob.clone();
        let verdict = scanner.inspect_binary(&blob, &DlpPolicy::enterprise_default());
        assert_eq!(blob, snapshot); // strictly read-only

        match verdict {
            DlpBinaryVerdict::Matched {
                findings,
                recommended_action,
            } => {
                assert_eq!(recommended_action, DlpBinaryAction::StripMirror);
                assert_eq!(findings.len(), 1);
                assert_eq!(findings[0].rule_id, RULE_ANTHROPIC_API_KEY);
                assert_eq!(findings[0].match_count, 1);
                assert_eq!(findings[0].sample_hash8, secret_sha8(secret.as_bytes()));
            }
            DlpBinaryVerdict::Clean => panic!("expected protobuf-framed secret to be detected"),
        }
    }
}
