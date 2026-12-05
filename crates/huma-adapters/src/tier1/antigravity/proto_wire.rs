//! Zero-dependency Protobuf wire-format reader, writer, and lossless field patcher
//! for Antigravity Desktop & CLI native metadata (`SummariesState`, `CascadeTrajectorySummary`,
//! and `TrajectoryMetadata`).
//!
//! Unknown fields and wire bytes are preserved verbatim so Antigravity version upgrades
//! never lose undocumented fields during cross-machine workspace/`projectId`/multi-head ID remapping.

use crate::error::{AdapterError, AdapterResult};
use crate::generic::utils::parse_timestamp_ms;
use chrono::Utc;
use huma_core::ids::HarnessId;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtoField {
    pub field_number: u32,
    pub wire_type: u8,
    /// Unsigned 64-bit varint value (`wire_type == 0`).
    pub varint: Option<u64>,
    /// Raw bytes payload (`wire_type == 1, 2, or 5`).
    pub bytes: Option<Vec<u8>>,
}

pub fn write_varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    while value >= 0x80 {
        out.push(((value & 0x7f) as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
    out
}

pub fn read_varint(buf: &[u8], offset: usize) -> AdapterResult<(u64, usize)> {
    let mut value: u64 = 0;
    let mut shift: u32 = 0;
    let mut i = offset;
    while i < buf.len() {
        let byte = buf[i];
        i += 1;
        if shift > 63 {
            return Err(AdapterError::Parse {
                harness: HarnessId::Antigravity,
                message: format!("Protobuf varint overflow at offset {offset}"),
            });
        }
        value |= ((byte & 0x7f) as u64) << shift;
        if (byte & 0x80) == 0 {
            return Ok((value, i));
        }
        shift += 7;
    }
    Err(AdapterError::Parse {
        harness: HarnessId::Antigravity,
        message: format!("Truncated protobuf varint at offset {offset}"),
    })
}

pub fn parse_proto_fields(data: &[u8]) -> AdapterResult<Vec<ProtoField>> {
    let mut fields = Vec::new();
    let mut offset = 0;

    while offset < data.len() {
        let (tag, next) = read_varint(data, offset)?;
        offset = next;
        let wire_type = (tag & 7) as u8;
        let field_number_u64 = tag >> 3;
        let field_number = u32::try_from(field_number_u64).map_err(|_| AdapterError::Parse {
            harness: HarnessId::Antigravity,
            message: format!("Invalid protobuf field number {field_number_u64} at offset {offset}"),
        })?;
        if field_number == 0 {
            return Err(AdapterError::Parse {
                harness: HarnessId::Antigravity,
                message: format!("Invalid protobuf field number 0 at offset {offset}"),
            });
        }

        match wire_type {
            0 => {
                let (val, next_off) = read_varint(data, offset)?;
                offset = next_off;
                fields.push(ProtoField {
                    field_number,
                    wire_type: 0,
                    varint: Some(val),
                    bytes: None,
                });
            }
            1 => {
                if offset + 8 > data.len() {
                    return Err(AdapterError::Parse {
                        harness: HarnessId::Antigravity,
                        message: format!("Truncated 64-bit protobuf field #{field_number}"),
                    });
                }
                fields.push(ProtoField {
                    field_number,
                    wire_type: 1,
                    varint: None,
                    bytes: Some(data[offset..offset + 8].to_vec()),
                });
                offset += 8;
            }
            2 => {
                let (len_u64, next_off) = read_varint(data, offset)?;
                offset = next_off;
                let len = usize::try_from(len_u64).map_err(|_| AdapterError::Parse {
                    harness: HarnessId::Antigravity,
                    message: format!("Invalid length-delimited protobuf field #{field_number}"),
                })?;
                if offset.checked_add(len).is_none_or(|end| end > data.len()) {
                    return Err(AdapterError::Parse {
                        harness: HarnessId::Antigravity,
                        message: format!(
                            "Truncated length-delimited protobuf field #{field_number} (len={len})"
                        ),
                    });
                }
                fields.push(ProtoField {
                    field_number,
                    wire_type: 2,
                    varint: None,
                    bytes: Some(data[offset..offset + len].to_vec()),
                });
                offset += len;
            }
            5 => {
                if offset + 4 > data.len() {
                    return Err(AdapterError::Parse {
                        harness: HarnessId::Antigravity,
                        message: format!("Truncated 32-bit protobuf field #{field_number}"),
                    });
                }
                fields.push(ProtoField {
                    field_number,
                    wire_type: 5,
                    varint: None,
                    bytes: Some(data[offset..offset + 4].to_vec()),
                });
                offset += 4;
            }
            other => {
                return Err(AdapterError::Parse {
                    harness: HarnessId::Antigravity,
                    message: format!(
                        "Unsupported protobuf wire type {other} for field #{field_number}"
                    ),
                });
            }
        }
    }

    Ok(fields)
}

pub fn encode_proto_fields(fields: &[ProtoField]) -> AdapterResult<Vec<u8>> {
    let mut out = Vec::new();
    for field in fields {
        let tag = ((field.field_number as u64) << 3) | (field.wire_type as u64);
        out.extend_from_slice(&write_varint(tag));

        match field.wire_type {
            0 => {
                out.extend_from_slice(&write_varint(field.varint.unwrap_or(0)));
            }
            2 => {
                let payload = field.bytes.as_deref().unwrap_or(&[]);
                out.extend_from_slice(&write_varint(payload.len() as u64));
                out.extend_from_slice(payload);
            }
            1 => {
                let payload = field.bytes.as_deref().unwrap_or(&[0u8; 8]);
                if payload.len() != 8 {
                    return Err(AdapterError::Parse {
                        harness: HarnessId::Antigravity,
                        message: format!(
                            "Protobuf fixed64 field #{} must be 8 bytes",
                            field.field_number
                        ),
                    });
                }
                out.extend_from_slice(payload);
            }
            5 => {
                let payload = field.bytes.as_deref().unwrap_or(&[0u8; 4]);
                if payload.len() != 4 {
                    return Err(AdapterError::Parse {
                        harness: HarnessId::Antigravity,
                        message: format!(
                            "Protobuf fixed32 field #{} must be 4 bytes",
                            field.field_number
                        ),
                    });
                }
                out.extend_from_slice(payload);
            }
            other => {
                return Err(AdapterError::Parse {
                    harness: HarnessId::Antigravity,
                    message: format!("Unsupported wire type {other}"),
                });
            }
        }
    }
    Ok(out)
}

pub fn varint_field(field_number: u32, value: u64) -> ProtoField {
    ProtoField {
        field_number,
        wire_type: 0,
        varint: Some(value),
        bytes: None,
    }
}

pub fn string_field(field_number: u32, value: impl AsRef<str>) -> ProtoField {
    ProtoField {
        field_number,
        wire_type: 2,
        varint: None,
        bytes: Some(value.as_ref().as_bytes().to_vec()),
    }
}

pub fn bytes_field(field_number: u32, value: Vec<u8>) -> ProtoField {
    ProtoField {
        field_number,
        wire_type: 2,
        varint: None,
        bytes: Some(value),
    }
}

pub fn read_string_field(fields: &[ProtoField], field_number: u32) -> Option<String> {
    fields.iter().find_map(|f| {
        if f.field_number == field_number && f.wire_type == 2 {
            f.bytes
                .as_deref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
        } else {
            None
        }
    })
}

pub fn read_bytes_field(fields: &[ProtoField], field_number: u32) -> Option<&[u8]> {
    fields.iter().find_map(|f| {
        if f.field_number == field_number && f.wire_type == 2 {
            f.bytes.as_deref()
        } else {
            None
        }
    })
}

pub fn read_varint_field(fields: &[ProtoField], field_number: u32) -> Option<u64> {
    fields.iter().find_map(|f| {
        if f.field_number == field_number && f.wire_type == 0 {
            f.varint
        } else {
            None
        }
    })
}

/// Encodes a `google.protobuf.Timestamp` message (`{ 1: seconds, 2: nanos }`).
pub fn encode_protobuf_timestamp(iso: Option<&str>) -> Vec<u8> {
    let ms = iso
        .and_then(parse_timestamp_ms)
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    let seconds = ms.div_euclid(1000) as u64;
    let rem_ms = ms.rem_euclid(1000) as u64;
    let nanos = rem_ms * 1_000_000;

    let mut fields = vec![varint_field(1, seconds)];
    if nanos > 0 {
        fields.push(varint_field(2, nanos));
    }
    encode_proto_fields(&fields).unwrap_or_default()
}

/// Builds a minimal Antigravity `Workspace` message (`{ 1: workspaceFolderAbsoluteUri, 3: "" }`).
pub fn build_workspace_message(workspace_uri: &str) -> Vec<u8> {
    encode_proto_fields(&[string_field(1, workspace_uri), bytes_field(3, Vec::new())])
        .unwrap_or_default()
}

/// Patches an existing Antigravity `Workspace` message in-place:
/// - field 1 (`workspaceFolderAbsoluteUri`) -> `new_workspace_uri`
/// - field 2 (`gitRootAbsoluteUri`, ONLY if present as a `file://` URI) -> `new_workspace_uri`
///
/// Preserves all other fields (e.g. field 3 git repo metadata, field 4 branch name).
pub fn patch_workspace_message(existing_bytes: &[u8], new_workspace_uri: &str) -> Vec<u8> {
    let Ok(fields) = parse_proto_fields(existing_bytes) else {
        return build_workspace_message(new_workspace_uri);
    };

    let mut out = Vec::with_capacity(fields.len() + 1);
    let mut replaced_field1 = false;

    for field in fields {
        if field.field_number == 1 && field.wire_type == 2 {
            if !replaced_field1 {
                out.push(string_field(1, new_workspace_uri));
                replaced_field1 = true;
            }
            continue;
        }
        if field.field_number == 2 && field.wire_type == 2 {
            if let Some(ref raw) = field.bytes {
                let existing_val = String::from_utf8_lossy(raw);
                if existing_val.starts_with("file://") {
                    out.push(string_field(2, new_workspace_uri));
                    continue;
                }
            }
        }
        out.push(field);
    }

    if !replaced_field1 {
        out.insert(0, string_field(1, new_workspace_uri));
    }

    encode_proto_fields(&out).unwrap_or_else(|_| build_workspace_message(new_workspace_uri))
}

fn remap_workspace_field_entries(
    existing_workspaces: &[&[u8]],
    target_workspace_uris: &[String],
) -> Vec<Vec<u8>> {
    target_workspace_uris
        .iter()
        .enumerate()
        .map(|(idx, uri)| {
            let template = existing_workspaces
                .get(idx)
                .or_else(|| existing_workspaces.first())
                .copied();
            match template {
                Some(t) => patch_workspace_message(t, uri),
                None => build_workspace_message(uri),
            }
        })
        .collect()
}

#[derive(Debug, Default)]
pub struct PatchTrajectoryMetadataOptions<'a> {
    pub workspace_uris: Option<&'a [String]>,
    pub project_id: Option<&'a str>,
    pub cascade_id: Option<&'a str>,
    /// When `true`, forces replacing field `#6` (`cascade_id`) even on existing blobs
    /// (required for v2 multi-head `target_conversation_id` coexistence).
    pub force_cascade_id: bool,
    pub created_at_iso: Option<&'a str>,
}

/// Wire-safely patches an Antigravity `TrajectoryMetadata` protobuf (`trajectory_metadata_blob.data`
/// in `conversations/<id>.db`, or field 17 of `CascadeTrajectorySummary`).
/// Preserves all unknown fields (including opaque field `#15` and flags `#25`) verbatim.
pub fn patch_trajectory_metadata_blob(
    blob_bytes: &[u8],
    options: &PatchTrajectoryMetadataOptions<'_>,
) -> AdapterResult<Vec<u8>> {
    let has_workspaces = options
        .workspace_uris
        .map(|u| !u.is_empty())
        .unwrap_or(false);
    let has_project_id = options.project_id.is_some();

    let fields = if blob_bytes.is_empty() {
        let mut init = Vec::new();
        if let Some(created) = options.created_at_iso {
            init.push(bytes_field(2, encode_protobuf_timestamp(Some(created))));
        }
        if let Some(cid) = options.cascade_id {
            init.push(string_field(6, cid));
        }
        init.push(varint_field(25, 1));
        init
    } else {
        parse_proto_fields(blob_bytes)?
    };

    let existing_workspaces: Vec<&[u8]> = fields
        .iter()
        .filter(|f| f.field_number == 1 && f.wire_type == 2)
        .filter_map(|f| f.bytes.as_deref())
        .collect();

    let patched_workspaces = if let Some(uris) = options.workspace_uris.filter(|u| !u.is_empty()) {
        remap_workspace_field_entries(&existing_workspaces, uris)
    } else {
        Vec::new()
    };

    let mut out = Vec::with_capacity(fields.len() + 4);
    let mut emitted_workspaces = false;
    let mut emitted_workspace_uris = false;
    let mut emitted_project_id = false;
    let mut emitted_cascade_id = false;

    for field in fields {
        if has_workspaces && field.field_number == 1 && field.wire_type == 2 {
            if !emitted_workspaces {
                for ws in &patched_workspaces {
                    out.push(bytes_field(1, ws.clone()));
                }
                emitted_workspaces = true;
            }
            continue;
        }

        if options.force_cascade_id && field.field_number == 6 && field.wire_type == 2 {
            if let Some(cid) = options.cascade_id {
                if !emitted_cascade_id {
                    out.push(string_field(6, cid));
                    emitted_cascade_id = true;
                }
                continue;
            }
        }

        if has_workspaces && field.field_number == 7 && field.wire_type == 2 {
            if !emitted_workspace_uris {
                if let Some(uris) = options.workspace_uris {
                    for uri in uris {
                        out.push(string_field(7, uri));
                    }
                }
                emitted_workspace_uris = true;
            }
            continue;
        }

        if has_project_id && field.field_number == 18 && field.wire_type == 2 {
            if !emitted_project_id {
                if let Some(pid) = options.project_id {
                    out.push(string_field(18, pid));
                }
                emitted_project_id = true;
            }
            continue;
        }

        out.push(field);
    }

    if has_workspaces && !emitted_workspaces {
        for ws in patched_workspaces.into_iter().rev() {
            out.insert(0, bytes_field(1, ws));
        }
    }

    if options.force_cascade_id && !emitted_cascade_id {
        if let Some(cid) = options.cascade_id {
            out.push(string_field(6, cid));
        }
    }

    if has_workspaces && !emitted_workspace_uris {
        if let Some(uris) = options.workspace_uris {
            for uri in uris {
                out.push(string_field(7, uri));
            }
        }
    }

    if has_project_id && !emitted_project_id {
        if let Some(pid) = options.project_id {
            out.push(string_field(18, pid));
        }
    }

    encode_proto_fields(&out)
}

/// Protobuf enum value for `CORTEX_TRAJECTORY_SOURCE_CLI` in `CascadeTrajectorySummary` field `#20`.
pub const CORTEX_TRAJECTORY_SOURCE_CLI_ENUM: u64 = 17;

/// Extracts deduplicated workspace URIs (from repeated `Workspace` field `#1.#1` and repeated
/// string field `#7`) and `project_id` (field `#18`) from a `TrajectoryMetadata` protobuf blob.
pub fn extract_trajectory_metadata_workspaces_and_project(
    blob_bytes: &[u8],
) -> (Vec<String>, Option<String>) {
    if blob_bytes.is_empty() {
        return (Vec::new(), None);
    }
    let Ok(fields) = parse_proto_fields(blob_bytes) else {
        return (Vec::new(), None);
    };
    let mut workspace_uris: Vec<String> = Vec::new();
    let mut push_unique = |raw: String| {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !workspace_uris.iter().any(|existing| existing == trimmed) {
            workspace_uris.push(trimmed.to_string());
        }
    };
    for field in &fields {
        if field.field_number == 1 && field.wire_type == 2 {
            if let Some(ws_bytes) = field.bytes.as_deref() {
                if let Ok(ws_fields) = parse_proto_fields(ws_bytes) {
                    if let Some(uri) = read_string_field(&ws_fields, 1) {
                        push_unique(uri);
                    }
                }
            }
        } else if field.field_number == 7 && field.wire_type == 2 {
            if let Some(raw) = field.bytes.as_deref() {
                push_unique(String::from_utf8_lossy(raw).into_owned());
            }
        }
    }
    let project_id = read_string_field(&fields, 18)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    (workspace_uris, project_id)
}

/// Returns `true` when a `CascadeTrajectorySummary` protobuf blob carries field `#20` set to
/// `CORTEX_TRAJECTORY_SOURCE_CLI` (`17`).
pub fn cascade_summary_has_cli_source(raw_summary_bytes: &[u8]) -> bool {
    if raw_summary_bytes.is_empty() {
        return false;
    }
    let Ok(fields) = parse_proto_fields(raw_summary_bytes) else {
        return false;
    };
    fields.iter().any(|f| {
        f.field_number == 20
            && f.wire_type == 0
            && f.varint == Some(CORTEX_TRAJECTORY_SOURCE_CLI_ENUM)
    })
}

fn patch_summary_annotations_title(
    existing_bytes: &[u8],
    title: &str,
    force_title: bool,
) -> Option<Vec<u8>> {
    let ann_fields = parse_proto_fields(existing_bytes).ok()?;
    let has_existing_title =
        read_string_field(&ann_fields, 1).is_some_and(|s| !s.trim().is_empty());
    if has_existing_title && !force_title {
        return None;
    }
    let mut out = Vec::with_capacity(ann_fields.len() + 1);
    let mut emitted = false;
    for f in ann_fields {
        if f.field_number == 1 && f.wire_type == 2 {
            if !emitted {
                out.push(string_field(1, title));
                emitted = true;
            }
            continue;
        }
        out.push(f);
    }
    if !emitted {
        out.insert(0, string_field(1, title));
    }
    encode_proto_fields(&out).ok()
}

/// Strips heavy opaque field `#15` from a `TrajectoryMetadata` blob before embedding it inside
/// `CascadeTrajectorySummary.#17`, matching Antigravity Desktop's compact summary layout.
pub fn strip_opaque_fields_for_summary_metadata(metadata_bytes: &[u8]) -> Vec<u8> {
    let Ok(fields) = parse_proto_fields(metadata_bytes) else {
        return metadata_bytes.to_vec();
    };
    let filtered: Vec<ProtoField> = fields.into_iter().filter(|f| f.field_number != 15).collect();
    encode_proto_fields(&filtered).unwrap_or_else(|_| metadata_bytes.to_vec())
}

pub fn map_cascade_run_status_to_enum(_status: Option<&str>) -> u64 {
    // Always restore archived/transferred sessions as 1 = CASCADE_RUN_STATUS_IDLE
    // so Antigravity UI doesn't spin forever on a restored conversation.
    1
}

#[derive(Debug, Default)]
pub struct PatchCascadeSummaryOptions<'a> {
    pub title: Option<&'a str>,
    pub workspace_uris: Option<&'a [String]>,
    pub project_id: Option<&'a str>,
    pub patched_trajectory_metadata: Option<&'a [u8]>,
    pub status_enum: Option<u64>,
    /// When `Some`, forces rewriting `#4` (`trajectory_id`) for multi-head coexistence.
    pub force_trajectory_id: Option<&'a str>,
    /// When `Some`, forces rewriting `#17.#6` (`cascade_id`) for multi-head coexistence.
    pub force_cascade_id: Option<&'a str>,
    /// When `true`, strips field `#20` (`source`, e.g. `CORTEX_TRAJECTORY_SOURCE_CLI = 17`).
    pub strip_source_field: bool,
    /// When `true` and `title` is non-empty, replaces existing `#1` title and `#15.#1` annotation title.
    pub force_title: bool,
}

/// Wire-safely patches an existing `CascadeTrajectorySummary` protobuf (`raw_summary`),
/// preserving all unknown trailing fields (such as `#22`, `#28`) verbatim.
pub fn patch_cascade_trajectory_summary(
    raw_summary_bytes: &[u8],
    options: &PatchCascadeSummaryOptions<'_>,
) -> AdapterResult<Vec<u8>> {
    let fields = parse_proto_fields(raw_summary_bytes)?;
    let has_workspaces = options
        .workspace_uris
        .map(|u| !u.is_empty())
        .unwrap_or(false);
    let has_project_id = options.project_id.is_some();

    let existing_workspaces: Vec<&[u8]> = fields
        .iter()
        .filter(|f| f.field_number == 9 && f.wire_type == 2)
        .filter_map(|f| f.bytes.as_deref())
        .collect();

    let patched_workspaces = if let Some(uris) = options.workspace_uris.filter(|u| !u.is_empty()) {
        remap_workspace_field_entries(&existing_workspaces, uris)
    } else {
        Vec::new()
    };

    let mut out = Vec::with_capacity(fields.len() + 6);
    let mut emitted_workspaces = false;
    let mut emitted_metadata = false;
    let mut emitted_status = false;
    let mut emitted_trajectory_id = false;
    let mut has_title_field = false;
    let mut has_annotations_field = false;

    let trimmed_title = options.title.map(str::trim).filter(|s| !s.is_empty());

    for field in fields {
        if options.strip_source_field && field.field_number == 20 && field.wire_type == 0 {
            continue;
        }

        if field.field_number == 1 && field.wire_type == 2 {
            let is_non_empty = field.bytes.as_deref().is_some_and(|b| !b.is_empty());
            if options.force_title {
                if let Some(title) = trimmed_title {
                    if !has_title_field {
                        out.push(string_field(1, title));
                        has_title_field = true;
                    }
                    continue;
                }
            } else if !is_non_empty && trimmed_title.is_some() {
                continue;
            }
            if is_non_empty {
                has_title_field = true;
            }
        }
        if field.field_number == 15 && field.wire_type == 2 {
            if let Some(title) = trimmed_title {
                match field.bytes.as_deref() {
                    Some([]) => continue,
                    Some(ann_bytes) => {
                        if let Some(patched_ann) =
                            patch_summary_annotations_title(ann_bytes, title, options.force_title)
                        {
                            if !has_annotations_field {
                                out.push(bytes_field(15, patched_ann));
                                has_annotations_field = true;
                            }
                            continue;
                        }
                    }
                    None => continue,
                }
            }
            if field.bytes.as_ref().is_some_and(|b| !b.is_empty()) {
                has_annotations_field = true;
            }
        }

        if let Some(tid) = options.force_trajectory_id {
            if field.field_number == 4 && field.wire_type == 2 {
                if !emitted_trajectory_id {
                    out.push(string_field(4, tid));
                    emitted_trajectory_id = true;
                }
                continue;
            }
        }

        if let Some(status_val) = options.status_enum {
            if field.field_number == 5 && field.wire_type == 0 {
                if !emitted_status {
                    out.push(varint_field(5, status_val));
                    emitted_status = true;
                }
                continue;
            }
        }

        if has_workspaces && field.field_number == 9 && field.wire_type == 2 {
            if !emitted_workspaces {
                for ws in &patched_workspaces {
                    out.push(bytes_field(9, ws.clone()));
                }
                emitted_workspaces = true;
            }
            continue;
        }

        if field.field_number == 17 && field.wire_type == 2 {
            if let Some(ref meta_bytes) = field.bytes {
                if !emitted_metadata {
                    let patched_meta = patch_trajectory_metadata_blob(
                        meta_bytes,
                        &PatchTrajectoryMetadataOptions {
                            workspace_uris: options.workspace_uris,
                            project_id: options.project_id,
                            cascade_id: options.force_cascade_id,
                            force_cascade_id: options.force_cascade_id.is_some(),
                            created_at_iso: None,
                        },
                    )?;
                    out.push(bytes_field(
                        17,
                        strip_opaque_fields_for_summary_metadata(&patched_meta),
                    ));
                    emitted_metadata = true;
                }
                continue;
            }
        }

        out.push(field);
    }

    if !has_title_field {
        if let Some(title) = options.title.map(str::trim).filter(|s| !s.is_empty()) {
            out.insert(0, string_field(1, title));
        }
    }

    if let Some(tid) = options.force_trajectory_id {
        if !emitted_trajectory_id {
            out.push(string_field(4, tid));
        }
    }

    if let Some(status_val) = options.status_enum {
        if !emitted_status {
            out.push(varint_field(5, status_val));
        }
    }

    if has_workspaces && !emitted_workspaces {
        for ws in patched_workspaces {
            out.push(bytes_field(9, ws));
        }
    }

    if !has_annotations_field {
        if let Some(title) = options.title.map(str::trim).filter(|s| !s.is_empty()) {
            let ann = encode_proto_fields(&[string_field(1, title)])?;
            out.push(bytes_field(15, ann));
        }
    }

    if !emitted_metadata
        && (options.patched_trajectory_metadata.is_some()
            || has_workspaces
            || has_project_id
            || options.force_cascade_id.is_some())
    {
        let base_meta = if let Some(patched) = options.patched_trajectory_metadata {
            let re_patched = if options.force_cascade_id.is_some() {
                patch_trajectory_metadata_blob(
                    patched,
                    &PatchTrajectoryMetadataOptions {
                        workspace_uris: options.workspace_uris,
                        project_id: options.project_id,
                        cascade_id: options.force_cascade_id,
                        force_cascade_id: true,
                        created_at_iso: None,
                    },
                )?
            } else {
                patched.to_vec()
            };
            strip_opaque_fields_for_summary_metadata(&re_patched)
        } else {
            patch_trajectory_metadata_blob(
                &[],
                &PatchTrajectoryMetadataOptions {
                    workspace_uris: options.workspace_uris,
                    project_id: options.project_id,
                    cascade_id: options.force_cascade_id,
                    force_cascade_id: options.force_cascade_id.is_some(),
                    created_at_iso: None,
                },
            )?
        };
        out.push(bytes_field(17, base_meta));
    }

    encode_proto_fields(&out)
}

pub struct SynthesizeCascadeSummaryInput<'a> {
    pub title: &'a str,
    pub step_count: u64,
    pub trajectory_id: &'a str,
    pub cascade_id: &'a str,
    pub created_at_iso: &'a str,
    pub last_modified_iso: &'a str,
    pub last_user_input_iso: Option<&'a str>,
    pub last_user_input_step_index: Option<i64>,
    pub status: Option<&'a str>,
    pub workspace_uris: &'a [String],
    pub project_id: &'a str,
    pub patched_trajectory_metadata: Option<&'a [u8]>,
}

/// Synthesizes a valid Antigravity 2.36 `CascadeTrajectorySummary` protobuf when `raw_summary.pb`
/// was not captured.
pub fn synthesize_cascade_trajectory_summary(
    input: &SynthesizeCascadeSummaryInput<'_>,
) -> AdapterResult<Vec<u8>> {
    let mut fields = Vec::new();
    let trimmed_title = input.title.trim();

    if !trimmed_title.is_empty() {
        fields.push(string_field(1, trimmed_title));
    }

    fields.push(varint_field(2, input.step_count));
    fields.push(bytes_field(
        3,
        encode_protobuf_timestamp(Some(input.last_modified_iso)),
    ));
    let traj_id = if input.trajectory_id.is_empty() {
        input.cascade_id
    } else {
        input.trajectory_id
    };
    fields.push(string_field(4, traj_id));
    fields.push(varint_field(5, map_cascade_run_status_to_enum(input.status)));
    fields.push(bytes_field(
        7,
        encode_protobuf_timestamp(Some(input.created_at_iso)),
    ));

    for uri in input.workspace_uris {
        fields.push(bytes_field(9, build_workspace_message(uri)));
    }

    fields.push(bytes_field(
        10,
        encode_protobuf_timestamp(Some(
            input.last_user_input_iso.unwrap_or(input.last_modified_iso),
        )),
    ));

    if !trimmed_title.is_empty() {
        let ann = encode_proto_fields(&[string_field(1, trimmed_title)])?;
        fields.push(bytes_field(15, ann));
    }

    if let Some(idx) = input.last_user_input_step_index {
        if idx >= 0 {
            fields.push(varint_field(16, idx as u64));
        }
    }

    let meta_bytes = if let Some(patched) = input.patched_trajectory_metadata {
        let updated = patch_trajectory_metadata_blob(
            patched,
            &PatchTrajectoryMetadataOptions {
                workspace_uris: Some(input.workspace_uris),
                project_id: Some(input.project_id),
                cascade_id: Some(input.cascade_id),
                force_cascade_id: true,
                created_at_iso: Some(input.created_at_iso),
            },
        )?;
        strip_opaque_fields_for_summary_metadata(&updated)
    } else {
        patch_trajectory_metadata_blob(
            &[],
            &PatchTrajectoryMetadataOptions {
                workspace_uris: Some(input.workspace_uris),
                project_id: Some(input.project_id),
                cascade_id: Some(input.cascade_id),
                force_cascade_id: true,
                created_at_iso: Some(input.created_at_iso),
            },
        )?
    };

    fields.push(bytes_field(17, meta_bytes));
    encode_proto_fields(&fields)
}

/// Extracts a conversation's raw `CascadeTrajectorySummary` bytes from `agyhub_summaries_proto.pb`
/// or `jetbox_summaries_proto.pb` (`SummariesState` field 1 map entry).
pub fn extract_raw_summary_from_summaries_proto(
    proto_bytes: &[u8],
    conversation_id: &str,
) -> Option<Vec<u8>> {
    if proto_bytes.is_empty() {
        return None;
    }
    let top_fields = parse_proto_fields(proto_bytes).ok()?;
    for field in &top_fields {
        if field.field_number != 1 || field.wire_type != 2 {
            continue;
        }
        let Some(entry_bytes) = field.bytes.as_deref() else {
            continue;
        };
        let Ok(entry_fields) = parse_proto_fields(entry_bytes) else {
            continue;
        };
        if read_string_field(&entry_fields, 1).as_deref() == Some(conversation_id) {
            return read_bytes_field(&entry_fields, 2).map(|b| b.to_vec());
        }
    }
    None
}

/// Lists all `conversation_id` keys present in `SummariesState` field 1.
pub fn list_summaries_state_conversation_ids(proto_bytes: &[u8]) -> AdapterResult<Vec<String>> {
    list_summaries_state_map_keys(proto_bytes, 1)
}

/// Lists all `conversation_id` keys present in `SummariesState` field 2 (`file_mod_times`).
pub fn list_summaries_state_mod_time_ids(proto_bytes: &[u8]) -> AdapterResult<Vec<String>> {
    list_summaries_state_map_keys(proto_bytes, 2)
}

fn list_summaries_state_map_keys(
    proto_bytes: &[u8],
    map_field_number: u32,
) -> AdapterResult<Vec<String>> {
    if proto_bytes.is_empty() {
        return Ok(Vec::new());
    }
    let top_fields = parse_proto_fields(proto_bytes)?;
    let mut ids = Vec::new();
    for field in &top_fields {
        if field.field_number != map_field_number || field.wire_type != 2 {
            continue;
        }
        let Some(entry_bytes) = field.bytes.as_deref() else {
            continue;
        };
        if let Ok(entry_fields) = parse_proto_fields(entry_bytes) {
            if let Some(key) = read_string_field(&entry_fields, 1) {
                if !key.is_empty() {
                    ids.push(key);
                }
            }
        }
    }
    Ok(ids)
}

pub struct UpsertSummariesStateEntry<'a> {
    pub conversation_id: &'a str,
    pub raw_summary: &'a [u8],
    pub mod_time_unix_sec: Option<u64>,
    /// Antigravity Desktop 2.38.0 (`agyhub_summaries_proto.pb`) stores field 1 ONLY for Desktop
    /// entries (`false`) and uses field 2 (`true`) only for CLI entries mirrored into Desktop;
    /// CLI (`jetbox_summaries_proto.pb`) uses field 1 ONLY (`false`).
    pub include_mod_time_map: bool,
}

/// Reads an existing `SummariesState` protobuf, replaces or inserts the entry for
/// `conversation_id`, and preserves all sibling conversations and unknown fields verbatim.
pub fn upsert_summaries_state_proto(
    existing_bytes: Option<&[u8]>,
    entry: &UpsertSummariesStateEntry<'_>,
) -> AdapterResult<Vec<u8>> {
    let mod_time_sec = entry
        .mod_time_unix_sec
        .unwrap_or_else(|| Utc::now().timestamp().max(0) as u64);

    let mut retained: Vec<ProtoField> = Vec::new();

    if let Some(existing) = existing_bytes.filter(|b| !b.is_empty()) {
        let existing_fields = parse_proto_fields(existing)?;
        for field in existing_fields {
            if (field.field_number == 1 || field.field_number == 2) && field.wire_type == 2 {
                if let Some(ref entry_bytes) = field.bytes {
                    if let Ok(map_entry_fields) = parse_proto_fields(entry_bytes) {
                        if read_string_field(&map_entry_fields, 1).as_deref()
                            == Some(entry.conversation_id)
                        {
                            continue;
                        }
                    }
                }
            }
            retained.push(field);
        }
    }

    let summary_map_entry = encode_proto_fields(&[
        string_field(1, entry.conversation_id),
        bytes_field(2, entry.raw_summary.to_vec()),
    ])?;
    retained.push(bytes_field(1, summary_map_entry));

    if entry.include_mod_time_map {
        let mod_time_map_entry = encode_proto_fields(&[
            string_field(1, entry.conversation_id),
            varint_field(2, mod_time_sec),
        ])?;
        retained.push(bytes_field(2, mod_time_map_entry));
    }

    encode_proto_fields(&retained)
}

/// Removes every `SummariesState` field-1 (`summaries`) and field-2 (`file_mod_times`) map entry
/// whose key is in `conversation_ids`, preserving all sibling conversations and unknown fields
/// verbatim. Returns `(bytes, changed)`.
pub fn remove_summaries_state_entries(
    existing_bytes: &[u8],
    conversation_ids: &HashSet<String>,
) -> AdapterResult<(Vec<u8>, bool)> {
    if existing_bytes.is_empty() || conversation_ids.is_empty() {
        return Ok((existing_bytes.to_vec(), false));
    }
    let existing_fields = parse_proto_fields(existing_bytes)?;
    let mut retained: Vec<ProtoField> = Vec::with_capacity(existing_fields.len());
    let mut changed = false;

    for field in existing_fields {
        if (field.field_number == 1 || field.field_number == 2) && field.wire_type == 2 {
            if let Some(ref entry_bytes) = field.bytes {
                if let Ok(map_entry_fields) = parse_proto_fields(entry_bytes) {
                    if let Some(key) = read_string_field(&map_entry_fields, 1) {
                        if conversation_ids.contains(key.as_str()) {
                            changed = true;
                            continue;
                        }
                    }
                }
            }
        }
        retained.push(field);
    }

    if !changed {
        return Ok((existing_bytes.to_vec(), false));
    }
    Ok((encode_proto_fields(&retained)?, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proto_wire_preserves_unknown_fields_and_siblings_verbatim() {
        let orig_meta = encode_proto_fields(&[
            bytes_field(
                1,
                encode_proto_fields(&[
                    string_field(1, "file:///machine-a/proj"),
                    string_field(2, "file:///machine-a/proj"),
                    bytes_field(3, b"git-meta".to_vec()),
                    string_field(4, "main"),
                ])
                .unwrap(),
            ),
            string_field(6, "orig-conv-id"),
            string_field(7, "file:///machine-a/proj"),
            bytes_field(15, b"opaque-blob-15".to_vec()),
            string_field(18, "machine-a-proj-uuid"),
            varint_field(25, 1),
        ])
        .unwrap();

        let target_uris = vec!["file:///machine-b/proj".to_string()];
        let patched_meta = patch_trajectory_metadata_blob(
            &orig_meta,
            &PatchTrajectoryMetadataOptions {
                workspace_uris: Some(&target_uris),
                project_id: Some("machine-b-proj-uuid"),
                cascade_id: Some("fork-conv-id"),
                force_cascade_id: true,
                created_at_iso: None,
            },
        )
        .unwrap();

        let parsed = parse_proto_fields(&patched_meta).unwrap();
        assert_eq!(read_string_field(&parsed, 6).as_deref(), Some("fork-conv-id"));
        assert_eq!(
            read_string_field(&parsed, 7).as_deref(),
            Some("file:///machine-b/proj")
        );
        assert_eq!(
            read_bytes_field(&parsed, 15),
            Some(b"opaque-blob-15".as_slice())
        );
        assert_eq!(
            read_string_field(&parsed, 18).as_deref(),
            Some("machine-b-proj-uuid")
        );
        assert_eq!(read_varint_field(&parsed, 25), Some(1));

        // Verify Workspace #4 branch name was preserved
        let ws = parse_proto_fields(read_bytes_field(&parsed, 1).unwrap()).unwrap();
        assert_eq!(
            read_string_field(&ws, 1).as_deref(),
            Some("file:///machine-b/proj")
        );
        assert_eq!(
            read_string_field(&ws, 2).as_deref(),
            Some("file:///machine-b/proj")
        );
        assert_eq!(read_string_field(&ws, 4).as_deref(), Some("main"));

        // Summary patching preserves unknown #22/#28 and strips #15 inside #17
        let orig_summary = encode_proto_fields(&[
            string_field(1, "Original Title"),
            varint_field(2, 12),
            string_field(4, "orig-conv-id"),
            varint_field(5, 2),
            bytes_field(17, orig_meta),
            varint_field(22, 999),
            string_field(28, "future-field-28"),
        ])
        .unwrap();

        let patched_summary = patch_cascade_trajectory_summary(
            &orig_summary,
            &PatchCascadeSummaryOptions {
                title: Some("Original Title"),
                workspace_uris: Some(&target_uris),
                project_id: Some("machine-b-proj-uuid"),
                patched_trajectory_metadata: None,
                status_enum: Some(1),
                force_trajectory_id: Some("fork-conv-id"),
                force_cascade_id: Some("fork-conv-id"),
                strip_source_field: false,
                force_title: false,
            },
        )
        .unwrap();

        let s_fields = parse_proto_fields(&patched_summary).unwrap();
        assert_eq!(read_string_field(&s_fields, 4).as_deref(), Some("fork-conv-id"));
        assert_eq!(read_varint_field(&s_fields, 5), Some(1));
        assert_eq!(read_varint_field(&s_fields, 22), Some(999));
        assert_eq!(
            read_string_field(&s_fields, 28).as_deref(),
            Some("future-field-28")
        );
        let embedded_meta = parse_proto_fields(read_bytes_field(&s_fields, 17).unwrap()).unwrap();
        assert!(read_bytes_field(&embedded_meta, 15).is_none());
        assert_eq!(
            read_string_field(&embedded_meta, 6).as_deref(),
            Some("fork-conv-id")
        );
    }
}
