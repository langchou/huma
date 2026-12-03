//! Verifiable SHA-256 hash-chained immutable enterprise audit log.
//!
//! Every security-sensitive action (`sync.push`, `objects.presign`, `rbac.grant`, `kms.rotate`,
//! `kms.revoke`, `kms.unwrap`, `kms.unwrap_denied`, `export.trajectories`, etc.) appends an
//! immutable entry whose `entry_hash` cryptographically commits to `prev_hash` and all fields.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Domain separation prefix for audit chain SHA-256 commitments.
pub const AUDIT_HASH_DOMAIN: &[u8] = b"huma:server-audit:v2\0";

/// Genesis `prev_hash` for audit sequence `#1` (64 lowercase zero hex characters).
pub const AUDIT_GENESIS_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// Input payload for appending a new audit entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewAuditEntry {
    pub org_id: String,
    pub actor_id: String,
    pub action: String,
    pub resource_type: String,
    pub resource_id: String,
    pub outcome: String,
    pub details_json: String,
    pub created_at: String,
}

/// Persisted immutable hash-chained audit record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogEntry {
    pub seq: u64,
    pub org_id: String,
    pub actor_id: String,
    pub action: String,
    pub resource_type: String,
    pub resource_id: String,
    pub outcome: String,
    pub details_json: String,
    pub created_at: String,
    pub prev_hash: String,
    pub entry_hash: String,
}

/// Summary returned by [`verify_audit_chain`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditChainVerification {
    pub valid: bool,
    pub checked_entries: usize,
    pub first_seq: Option<u64>,
    pub last_seq: Option<u64>,
    pub tip_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Computes the deterministic domain-separated SHA-256 hash for an audit entry.
#[allow(clippy::too_many_arguments)]
pub fn compute_audit_entry_hash(
    seq: u64,
    prev_hash: &str,
    org_id: &str,
    actor_id: &str,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    outcome: &str,
    details_json: &str,
    created_at: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(AUDIT_HASH_DOMAIN);
    hasher.update(seq.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(prev_hash.as_bytes());
    hasher.update(b"\0");
    hasher.update(org_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(actor_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(action.as_bytes());
    hasher.update(b"\0");
    hasher.update(resource_type.as_bytes());
    hasher.update(b"\0");
    hasher.update(resource_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(outcome.as_bytes());
    hasher.update(b"\0");
    hasher.update(details_json.as_bytes());
    hasher.update(b"\0");
    hasher.update(created_at.as_bytes());
    hex::encode(hasher.finalize())
}

/// Verifies that an ordered slice of [`AuditLogEntry`] forms an unbroken, untampered
/// SHA-256 hash chain (`prev_hash -> entry_hash`) with strictly monotonic sequences.
///
/// When `entries` starts at `seq == 1`, `prev_hash` must equal [`AUDIT_GENESIS_HASH`].
/// When verifying a suffix slice (e.g., paginated from `afterSeq`), every entry's own
/// `entry_hash` and every consecutive link `entries[i].prev_hash == entries[i-1].entry_hash`
/// are cryptographically verified.
pub fn verify_audit_chain(entries: &[AuditLogEntry]) -> AuditChainVerification {
    if entries.is_empty() {
        return AuditChainVerification {
            valid: true,
            checked_entries: 0,
            first_seq: None,
            last_seq: None,
            tip_hash: None,
            error: None,
        };
    }

    let mut prev_seq: Option<u64> = None;
    let mut expected_prev_hash: Option<&str> = None;

    for entry in entries {
        if let Some(p_seq) = prev_seq {
            if entry.seq <= p_seq {
                return AuditChainVerification {
                    valid: false,
                    checked_entries: entries.len(),
                    first_seq: Some(entries[0].seq),
                    last_seq: Some(entries[entries.len() - 1].seq),
                    tip_hash: None,
                    error: Some(format!(
                        "audit sequence not strictly increasing at seq {} (previous {})",
                        entry.seq, p_seq
                    )),
                };
            }
        } else if entry.seq == 1 && entry.prev_hash != AUDIT_GENESIS_HASH {
            return AuditChainVerification {
                valid: false,
                checked_entries: entries.len(),
                first_seq: Some(entries[0].seq),
                last_seq: Some(entries[entries.len() - 1].seq),
                tip_hash: None,
                error: Some(format!(
                    "genesis audit entry seq=1 has invalid prev_hash '{}'",
                    entry.prev_hash
                )),
            };
        }

        if let Some(exp_prev) = expected_prev_hash {
            if entry.prev_hash != exp_prev {
                return AuditChainVerification {
                    valid: false,
                    checked_entries: entries.len(),
                    first_seq: Some(entries[0].seq),
                    last_seq: Some(entries[entries.len() - 1].seq),
                    tip_hash: None,
                    error: Some(format!(
                        "broken hash chain at seq {}: expected prev_hash '{}', found '{}'",
                        entry.seq, exp_prev, entry.prev_hash
                    )),
                };
            }
        }

        let recomputed = compute_audit_entry_hash(
            entry.seq,
            &entry.prev_hash,
            &entry.org_id,
            &entry.actor_id,
            &entry.action,
            &entry.resource_type,
            &entry.resource_id,
            &entry.outcome,
            &entry.details_json,
            &entry.created_at,
        );
        if entry.entry_hash != recomputed {
            return AuditChainVerification {
                valid: false,
                checked_entries: entries.len(),
                first_seq: Some(entries[0].seq),
                last_seq: Some(entries[entries.len() - 1].seq),
                tip_hash: None,
                error: Some(format!(
                    "tampered audit entry hash at seq {}: expected '{}', found '{}'",
                    entry.seq, recomputed, entry.entry_hash
                )),
            };
        }

        prev_seq = Some(entry.seq);
        expected_prev_hash = Some(&entry.entry_hash);
    }

    AuditChainVerification {
        valid: true,
        checked_entries: entries.len(),
        first_seq: Some(entries[0].seq),
        last_seq: Some(entries[entries.len() - 1].seq),
        tip_hash: Some(entries[entries.len() - 1].entry_hash.clone()),
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_entry(seq: u64, prev: &str, action: &str) -> AuditLogEntry {
        let entry_hash = compute_audit_entry_hash(
            seq,
            prev,
            "acme",
            "alice",
            action,
            "project",
            "git-1111222233334444",
            "allow",
            "{}",
            "2026-12-03T12:00:00Z",
        );
        AuditLogEntry {
            seq,
            org_id: "acme".to_string(),
            actor_id: "alice".to_string(),
            action: action.to_string(),
            resource_type: "project".to_string(),
            resource_id: "git-1111222233334444".to_string(),
            outcome: "allow".to_string(),
            details_json: "{}".to_string(),
            created_at: "2026-12-03T12:00:00Z".to_string(),
            prev_hash: prev.to_string(),
            entry_hash,
        }
    }

    #[test]
    fn verifies_valid_chain_and_detects_tampering() {
        let e1 = make_entry(1, AUDIT_GENESIS_HASH, "sync.push");
        let e2 = make_entry(2, &e1.entry_hash, "kms.rotate");
        let e3 = make_entry(3, &e2.entry_hash, "kms.revoke");

        let ok = verify_audit_chain(&[e1.clone(), e2.clone(), e3.clone()]);
        assert!(ok.valid, "expected valid chain: {ok:?}");
        assert_eq!(ok.checked_entries, 3);
        assert_eq!(ok.tip_hash.as_deref(), Some(e3.entry_hash.as_str()));

        // Tamper with a middle entry's action -> must fail verification.
        let mut tampered = e2.clone();
        tampered.action = "tampered".to_string();
        let bad = verify_audit_chain(&[e1.clone(), tampered, e3.clone()]);
        assert!(!bad.valid);
        assert!(bad.error.unwrap().contains("tampered audit entry hash"));

        // Break link between e1 and e3 -> must fail verification.
        let broken = verify_audit_chain(&[e1, e3]);
        assert!(!broken.valid);
        assert!(broken.error.unwrap().contains("broken hash chain"));
    }
}
