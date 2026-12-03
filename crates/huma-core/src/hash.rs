use crate::error::{CoreError, CoreResult};
use crate::ids::{ContentHash, HarnessId, HeadId, SessionId};
use crate::model::{
    ArtifactEntry, SnapshotKind, SnapshotObject, ToolCall, TurnObject, TurnRole, TurnType,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Domain separation prefixes (`PHASE1_SPEC.md` §2.3).
pub const DOMAIN_TURN: &[u8] = b"huma:turn:v2\0";
pub const DOMAIN_SNAPSHOT: &[u8] = b"huma:snapshot:v2\0";
pub const DOMAIN_CHUNK: &[u8] = b"huma:chunk:v2\0";
pub const DOMAIN_PACK: &[u8] = b"huma:pack:v2\0";

/// Computes raw 32-byte SHA-256 digest of `bytes`.
pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Computes lowercase 64-char hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(sha256_bytes(bytes))
}

/// Computes a domain-separated SHA-256 [`ContentHash`] (`SHA256(domain || payload)`).
pub fn domain_sha256(domain_prefix: &[u8], payload: &[u8]) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(domain_prefix);
    hasher.update(payload);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    ContentHash::from_bytes(out)
}

/// RFC 8785 (JCS)-style deterministic canonical JSON serializer.
///
/// Guarantees:
/// - No insignificant whitespace.
/// - Object keys recursively sorted by UTF-16 code unit order (RFC 8785 §3.2.3).
/// - Strings escaped canonically (`\"`, `\\`, `\b`, `\f`, `\n`, `\r`, `\t`, control chars `\u00xx`).
/// - `-0.0` normalized to `0`; integral finite floats within safe integer range formatted cleanly.
/// - Non-finite floats (`NaN`, `±Infinity`) rejected with [`CoreError::Serialization`].
pub fn to_canonical_json_bytes<T: Serialize>(value: &T) -> CoreResult<Vec<u8>> {
    let json_val = serde_json::to_value(value)?;
    let mut out = Vec::with_capacity(256);
    write_canonical_value(&json_val, &mut out)?;
    Ok(out)
}

/// Convenience wrapper returning a canonical UTF-8 JSON [`String`].
pub fn to_canonical_json_string<T: Serialize>(value: &T) -> CoreResult<String> {
    let bytes = to_canonical_json_bytes(value)?;
    String::from_utf8(bytes).map_err(|e| CoreError::Serialization(e.to_string()))
}

fn write_canonical_value(val: &Value, out: &mut Vec<u8>) -> CoreResult<()> {
    match val {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                out.extend_from_slice(i.to_string().as_bytes());
            } else if let Some(u) = num.as_u64() {
                out.extend_from_slice(u.to_string().as_bytes());
            } else if let Some(f) = num.as_f64() {
                if !f.is_finite() {
                    return Err(CoreError::Serialization(
                        "non-finite float cannot be serialized to canonical JSON".to_string(),
                    ));
                }
                if f == 0.0 {
                    out.push(b'0');
                } else if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 {
                    out.extend_from_slice((f as i64).to_string().as_bytes());
                } else {
                    // serde_json uses ryu for shortest round-trippable decimal representation
                    serde_json::to_writer(&mut *out, &f)?;
                }
            } else {
                return Err(CoreError::Serialization(format!(
                    "unsupported JSON number: {num}"
                )));
            }
        }
        Value::String(s) => write_canonical_string(s, out),
        Value::Array(items) => {
            out.push(b'[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                write_canonical_value(item, out)?;
            }
            out.push(b']');
        }
        Value::Object(map) => {
            // RFC 8785 §3.2.3: sort object keys by UTF-16 code unit sequence
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));

            out.push(b'{');
            for (idx, (k, v)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                write_canonical_string(k, out);
                out.push(b':');
                write_canonical_value(v, out)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

fn write_canonical_string(s: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for ch in s.chars() {
        match ch {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\u{0008}' => out.extend_from_slice(b"\\b"),
            '\u{000C}' => out.extend_from_slice(b"\\f"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            c if (c as u32) < 0x20 => {
                let escaped = format!("\\u{:04x}", c as u32);
                out.extend_from_slice(escaped.as_bytes());
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

// ---------------------------------------------------------------------------
// Domain-Separated Hash Inputs & Helpers (PHASE1_SPEC.md §2.3)
// ---------------------------------------------------------------------------

/// Deterministic semantic + causal body hashed to compute `TurnHash` (`PHASE1_SPEC.md` §2.3).
///
/// **CRITICAL INVARIANT**: Strictly excludes local ingestion metadata (`hlc`, `source_device`,
/// `pack_hash`, `seq_hint`, `dlp_redactions`) so two PCs offline-importing the same shared prefix
/// turns compute identical `TurnHash` values and converge onto a single shared causal DAG ancestor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnHashInput {
    pub session_id: SessionId,
    pub parent_turn_ids: Vec<ContentHash>,
    pub step_index: Option<u64>,
    pub role: TurnRole,
    pub turn_type: TurnType,
    pub source_harness: HarnessId,
    pub content: String,
    pub thinking: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub created_at: String,
}

impl TurnObject {
    /// Extracts the deterministic [`TurnHashInput`] excluding `hlc` and `source_device`.
    pub fn hash_input(&self) -> TurnHashInput {
        TurnHashInput {
            session_id: self.session_id,
            parent_turn_ids: self.parent_turn_ids.clone(),
            step_index: self.step_index,
            role: self.role,
            turn_type: self.turn_type,
            source_harness: self.source_harness,
            content: self.content.clone(),
            thinking: self.thinking.clone(),
            tool_calls: self.tool_calls.clone(),
            created_at: self.created_at.clone(),
        }
    }
}

/// Computes `SHA256(b"huma:turn:v2\0" || canonical_json_bytes(turn_body))`.
pub fn hash_turn(input: &TurnHashInput) -> CoreResult<ContentHash> {
    let canonical = to_canonical_json_bytes(input)?;
    Ok(domain_sha256(DOMAIN_TURN, &canonical))
}

/// Deterministic body hashed to compute `SnapshotHash` (`PHASE1_SPEC.md` §2.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotHashInput {
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub parent_snapshot_hash: Option<ContentHash>,
    pub tip_turn_hash: Option<ContentHash>,
    pub snapshot_kind: SnapshotKind,
    pub checkpoint_name: Option<String>,
    pub context_blob_sha256: Option<ContentHash>,
    pub artifacts: Vec<ArtifactEntry>,
    pub created_at: String,
}

impl SnapshotObject {
    pub fn hash_input(&self) -> SnapshotHashInput {
        SnapshotHashInput {
            session_id: self.session_id,
            head_id: self.head_id.clone(),
            parent_snapshot_hash: self.parent_snapshot_hash.clone(),
            tip_turn_hash: self.tip_turn_hash.clone(),
            snapshot_kind: self.snapshot_kind,
            checkpoint_name: self.checkpoint_name.clone(),
            context_blob_sha256: self.context_blob_sha256.clone(),
            artifacts: self.artifacts.clone(),
            created_at: self.created_at.clone(),
        }
    }
}

/// Computes `SHA256(b"huma:snapshot:v2\0" || canonical_json_bytes(snapshot_body))`,
/// sorting `artifacts` by `relative_path` so caller iteration order cannot perturb the hash.
pub fn hash_snapshot(input: &SnapshotHashInput) -> CoreResult<ContentHash> {
    let mut normalized = input.clone();
    normalized
        .artifacts
        .sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    let canonical = to_canonical_json_bytes(&normalized)?;
    Ok(domain_sha256(DOMAIN_SNAPSHOT, &canonical))
}

/// Computes `SHA256(b"huma:chunk:v2\0" || raw_chunk_bytes)`.
pub fn hash_chunk(raw: &[u8]) -> ContentHash {
    domain_sha256(DOMAIN_CHUNK, raw)
}

/// Computes `SHA256(b"huma:pack:v2\0" || uncompressed_pack_bytes)`.
pub fn hash_pack(uncompressed: &[u8]) -> ContentHash {
    domain_sha256(DOMAIN_PACK, uncompressed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hlc::Hlc;
    use crate::model::{ArtifactKind, DlpStatus, TurnStatus};
    use serde_json::json;

    #[test]
    fn canonical_json_sorts_nested_keys_and_normalizes_numbers() {
        let a = json!({
            "z": 1,
            "a": { "d": [3, 2, 1], "b": -0.0, "c": 42.0 },
            "m": "line1\nline2\t\"quoted\"\\\u{0007}"
        });
        let b = json!({
            "m": "line1\nline2\t\"quoted\"\\\u{0007}",
            "a": { "c": 42, "b": 0, "d": [3, 2, 1] },
            "z": 1
        });

        let ca = to_canonical_json_string(&a).unwrap();
        let cb = to_canonical_json_string(&b).unwrap();
        assert_eq!(ca, cb);
        assert_eq!(
            ca,
            r#"{"a":{"b":0,"c":42,"d":[3,2,1]},"m":"line1\nline2\t\"quoted\"\\\u0007","z":1}"#
        );
    }

    #[test]
    fn hash_turn_is_invariant_to_hlc_and_source_device_across_pcs() {
        let session_id = SessionId::deterministic_v7(
            1_733_162_400_000,
            "git-0123456789abcdef",
            HarnessId::Antigravity,
            "conv-shared",
        );

        let shared_tool_a = ToolCall {
            id: Some("call_1".to_string()),
            name: "read_file".to_string(),
            arguments: Some(json!({"b": 2, "a": 1})),
            output: Some(json!({"ok": true, "lines": 10})),
            error: None,
        };
        let shared_tool_b = ToolCall {
            id: Some("call_1".to_string()),
            name: "read_file".to_string(),
            arguments: Some(json!({"a": 1, "b": 2})),
            output: Some(json!({"lines": 10, "ok": true})),
            error: None,
        };

        let pc1_turn = TurnObject {
            turn_hash: ContentHash::from_bytes([0u8; 32]),
            session_id,
            parent_turn_ids: vec![],
            seq_hint: 1,
            step_index: Some(0),
            role: TurnRole::Assistant,
            turn_type: TurnType::Message,
            source_harness: HarnessId::Antigravity,
            source_device: "pc-1-mac-studio".to_string(),
            model: Some("claude-opus".to_string()),
            status: TurnStatus::Completed,
            code_provenance: None,
            usage: None,
            content: "Implementing Phase 1".to_string(),
            thinking: Some("check spec".to_string()),
            tool_calls: vec![shared_tool_a],
            pack_hash: None,
            dlp_redactions: 0,
            created_at: "2026-12-03T09:00:00Z".to_string(),
            hlc: Hlc::new(1_733_162_400_111, 1, Hlc::node_id_from_device("pc-1")).unwrap(),
            metadata: None,
        };

        let mut pc2_turn = pc1_turn.clone();
        pc2_turn.source_device = "pc-2-linux-box".to_string();
        pc2_turn.hlc = Hlc::new(1_733_162_499_999, 99, Hlc::node_id_from_device("pc-2")).unwrap();
        pc2_turn.seq_hint = 99;
        pc2_turn.tool_calls = vec![shared_tool_b];

        let h1 = hash_turn(&pc1_turn.hash_input()).unwrap();
        let h2 = hash_turn(&pc2_turn.hash_input()).unwrap();
        assert_eq!(h1, h2);

        // Changing semantic content changes the hash
        let mut modified = pc1_turn.hash_input();
        modified.content.push('!');
        let h3 = hash_turn(&modified).unwrap();
        assert_ne!(h1, h3);
    }

    #[test]
    fn domain_separation_prevents_cross_type_hash_collisions() {
        let payload = b"identical raw payload";
        let chunk_h = hash_chunk(payload);
        let pack_h = hash_pack(payload);
        let raw_h = sha256_hex(payload);

        assert_ne!(chunk_h.as_str(), pack_h.as_str());
        assert_ne!(chunk_h.as_str(), raw_h.as_str());
        assert_ne!(pack_h.as_str(), raw_h.as_str());
    }

    #[test]
    fn hash_snapshot_is_order_independent_on_artifacts() {
        let session_id = SessionId::new_random_v7();
        let head_id = HeadId::new("mac-1", HarnessId::Codex, "main");
        let a1 = ArtifactEntry {
            relative_path: "b.md".to_string(),
            artifact_kind: ArtifactKind::User,
            content_sha256: ContentHash::from_bytes(sha256_bytes(b"b")),
            size_bytes: 1,
            mime_type: Some("text/markdown".to_string()),
            chunk_hashes: vec![hash_chunk(b"b")],
            dlp_status: DlpStatus::Clean,
        };
        let a2 = ArtifactEntry {
            relative_path: "a.md".to_string(),
            artifact_kind: ArtifactKind::User,
            content_sha256: ContentHash::from_bytes(sha256_bytes(b"a")),
            size_bytes: 1,
            mime_type: Some("text/markdown".to_string()),
            chunk_hashes: vec![hash_chunk(b"a")],
            dlp_status: DlpStatus::Clean,
        };

        let s1 = SnapshotHashInput {
            session_id,
            head_id: head_id.clone(),
            parent_snapshot_hash: None,
            tip_turn_hash: None,
            snapshot_kind: SnapshotKind::HeadLatest,
            checkpoint_name: None,
            context_blob_sha256: None,
            artifacts: vec![a1.clone(), a2.clone()],
            created_at: "2026-12-03T09:00:00Z".to_string(),
        };
        let s2 = SnapshotHashInput {
            artifacts: vec![a2, a1],
            ..s1.clone()
        };

        assert_eq!(hash_snapshot(&s1).unwrap(), hash_snapshot(&s2).unwrap());
    }
}
