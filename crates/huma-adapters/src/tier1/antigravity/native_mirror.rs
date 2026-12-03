use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::materialize_handoff_bundle;
use crate::generic::sqlite_driver::{
    is_valid_sqlite_bytes, list_sqlite_columns, list_sqlite_tables, remove_sqlite_sidecars,
    sqlite_db_content_equals, try_snapshot_sqlite_db_bytes,
};
use crate::generic::triage::{should_include_artifact, ResolvedTriagePolicy};
use crate::generic::utils::{
    atomic_write_file, backup_existing_file, canonicalize_path, collapse_whitespace,
    file_url_to_path, format_sqlite_timestamp, normalize_safe_relative_path, path_to_file_url,
    resolve_path_lexical, safe_stat_mtime_ms, sanitize_safe_id,
};
use crate::tier1::antigravity::proto_wire::{
    patch_cascade_trajectory_summary, patch_trajectory_metadata_blob,
    synthesize_cascade_trajectory_summary, upsert_summaries_state_proto,
    PatchCascadeSummaryOptions, PatchTrajectoryMetadataOptions, SynthesizeCascadeSummaryInput,
    UpsertSummariesStateEntry,
};
use crate::tier1::antigravity::summary_db::{
    read_conversation_raw_summary_blob, AntigravitySummaryRow,
};
use crate::types::{
    AdapterEnv, ExportedArtifact, HydratedArtifact, HydratedHeadSnapshot, RestoreMode,
    RestoreOptions, RestoreResult,
};
use huma_core::ids::HarnessId;
use huma_core::model::{ArtifactKind, TurnRole};
use rusqlite::{params_from_iter, types::Value as SqlValue, Connection, OpenFlags};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;

pub const ANTIGRAVITY_NATIVE_PREFIX: &str = ".huma-native/antigravity";
pub const ANTIGRAVITY_NATIVE_DB_KEY: &str = ".huma-native/antigravity/conversation.db";
pub const ANTIGRAVITY_NATIVE_PB_KEY: &str = ".huma-native/antigravity/conversation.pb";
pub const ANTIGRAVITY_NATIVE_SUMMARY_KEY: &str = ".huma-native/antigravity/summary.json";
pub const ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY: &str = ".huma-native/antigravity/raw_summary.pb";
pub const ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY: &str = ".huma-native/antigravity/annotations.pbtxt";
pub const ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY: &str = ".huma-native/antigravity/transcript.jsonl";
pub const ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY: &str =
    ".huma-native/antigravity/transcript_full.jsonl";

pub const AGY_CLI_NATIVE_PREFIX: &str = ".huma-native/agy-cli";
pub const AGY_CLI_NATIVE_DB_KEY: &str = ".huma-native/agy-cli/conversation.db";
pub const AGY_CLI_NATIVE_PB_KEY: &str = ".huma-native/agy-cli/conversation.pb";
pub const AGY_CLI_NATIVE_SUMMARY_KEY: &str = ".huma-native/agy-cli/summary.json";
pub const AGY_CLI_NATIVE_RAW_SUMMARY_KEY: &str = ".huma-native/agy-cli/raw_summary.pb";
pub const AGY_CLI_NATIVE_ANNOTATIONS_KEY: &str = ".huma-native/agy-cli/annotations.pbtxt";
pub const AGY_CLI_NATIVE_TRANSCRIPT_KEY: &str = ".huma-native/agy-cli/transcript.jsonl";
pub const AGY_CLI_NATIVE_TRANSCRIPT_FULL_KEY: &str = ".huma-native/agy-cli/transcript_full.jsonl";

pub const DESKTOP_SUMMARIES_PROTO_FILENAME: &str = "agyhub_summaries_proto.pb";
pub const CLI_SUMMARIES_PROTO_FILENAME: &str = "jetbox_summaries_proto.pb";

/// Full 21-column Antigravity 2.36 `conversation_summaries` schema (identical for Desktop & CLI).
/// Creating all 21 columns prevents Antigravity's GORM auto-migration from failing with
/// `corrupt_on_open` on fresh machines.
pub const ANTIGRAVITY_SUMMARIES_TABLE_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS `conversation_summaries` (
  `conversation_id` text,
  `title` text NOT NULL DEFAULT "",
  `preview` text NOT NULL DEFAULT "",
  `step_count` integer NOT NULL DEFAULT 0,
  `last_modified_time` datetime NOT NULL,
  `workspace_uris` text NOT NULL,
  `status` text NOT NULL DEFAULT "",
  `source` text NOT NULL DEFAULT "",
  `project_id` text NOT NULL DEFAULT "",
  `agent_name` text NOT NULL DEFAULT "",
  `parent_conversation_id` text NOT NULL DEFAULT "",
  `nesting_depth` integer NOT NULL DEFAULT 0,
  `battle_id` text NOT NULL DEFAULT "",
  `winning_conversation_id` text NOT NULL DEFAULT "",
  `not_fully_idle` numeric NOT NULL DEFAULT false,
  `killed` numeric NOT NULL DEFAULT false,
  `last_user_input_time` datetime NOT NULL,
  `last_user_input_step_index` integer NOT NULL DEFAULT -1,
  `app_data_dir` text NOT NULL DEFAULT "",
  `raw_summary` blob,
  `group_id` text NOT NULL DEFAULT "",
  PRIMARY KEY (`conversation_id`)
);
"#;

const ANTIGRAVITY_236_MIGRATION_COLUMNS: &[(&str, &str)] = &[
    ("battle_id", r#"`battle_id` text NOT NULL DEFAULT """#),
    (
        "winning_conversation_id",
        r#"`winning_conversation_id` text NOT NULL DEFAULT """#,
    ),
    (
        "not_fully_idle",
        "`not_fully_idle` numeric NOT NULL DEFAULT false",
    ),
    ("killed", "`killed` numeric NOT NULL DEFAULT false"),
    (
        "last_user_input_time",
        r#"`last_user_input_time` datetime NOT NULL DEFAULT """#,
    ),
    (
        "last_user_input_step_index",
        "`last_user_input_step_index` integer NOT NULL DEFAULT -1",
    ),
    (
        "app_data_dir",
        r#"`app_data_dir` text NOT NULL DEFAULT """#,
    ),
    ("raw_summary", "`raw_summary` blob"),
    ("group_id", r#"`group_id` text NOT NULL DEFAULT """#),
];

/// Resolves Machine B's Antigravity `projectId` by scanning `<geminiDir>/config/projects/*.json`.
///
/// Precedence:
/// 1. Explicit `explicit_project_id`
/// 2. Matching project UUID registered in `~/.gemini/config/projects/*.json` (exact, else longest parent prefix)
/// 3. `fallback_project_id` (`"outside-of-project"` for Desktop, `"default-cli-project"` for CLI)
///
/// NEVER copies an orphaned Machine A project UUID!
pub fn resolve_antigravity_machine_project_id(
    env: &AdapterEnv,
    antigravity_base_dir: &Path,
    target_project_path: Option<&Path>,
    explicit_project_id: Option<&str>,
    fallback_project_id: &str,
) -> String {
    if let Some(explicit) = explicit_project_id.map(str::trim).filter(|s| !s.is_empty()) {
        return explicit.to_string();
    }

    let Some(target_proj) = target_project_path else {
        return fallback_project_id.to_string();
    };
    if target_proj.as_os_str().is_empty() {
        return fallback_project_id.to_string();
    }

    let resolved_base = resolve_path_lexical(env, antigravity_base_dir);
    let Some(gemini_dir) = resolved_base.parent() else {
        return fallback_project_id.to_string();
    };
    let projects_config_dir = gemini_dir.join("config").join("projects");
    if env.is_tcc_protected(&projects_config_dir) || !projects_config_dir.is_dir() {
        return fallback_project_id.to_string();
    }

    let target_canonical = canonicalize_path(env, target_proj)
        .to_string_lossy()
        .replace('\\', "/");
    let target_norm = target_canonical.trim_end_matches('/');

    let mut entries: Vec<PathBuf> = fs::read_dir(&projects_config_dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
                .collect()
        })
        .unwrap_or_default();
    entries.sort();

    let mut best_prefix: Option<(String, usize)> = None;

    for abs_path in entries {
        let Ok(raw) = fs::read_to_string(&abs_path) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let fallback_name = abs_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let project_id = parsed
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or(fallback_name);

        let Some(resources) = parsed
            .get("projectResources")
            .and_then(|pr| pr.get("resources"))
            .and_then(Value::as_array)
        else {
            continue;
        };

        for res in resources {
            let uri = res
                .get("gitFolder")
                .and_then(|gf| gf.get("folderUri"))
                .and_then(Value::as_str)
                .or_else(|| res.get("folderUri").and_then(Value::as_str));
            let Some(uri_str) = uri.map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };

            let local_path = file_url_to_path(uri_str);
            let cand_canonical = canonicalize_path(env, &local_path)
                .to_string_lossy()
                .replace('\\', "/");
            let cand_norm = cand_canonical.trim_end_matches('/');

            if cand_norm == target_norm {
                return project_id;
            }
            if !cand_norm.is_empty() && target_norm.starts_with(&format!("{cand_norm}/")) {
                let len = cand_norm.len();
                if best_prefix.as_ref().is_none_or(|(_, best_len)| len > *best_len) {
                    best_prefix = Some((project_id.clone(), len));
                }
            }
        }
    }

    best_prefix
        .map(|(id, _)| id)
        .unwrap_or_else(|| fallback_project_id.to_string())
}

pub struct PrepareConversationDbOptions<'a> {
    pub conversation_id: &'a str,
    pub workspace_uris: &'a [String],
    pub project_id: &'a str,
    pub created_at_iso: Option<&'a str>,
    /// When `true` (e.g. v2 multi-head `target_conversation_id` differs from the original ID),
    /// rewrites `trajectory_meta.cascade_id` / `trajectory_meta.trajectory_id` AND forces
    /// `TrajectoryMetadata.#6 = conversation_id` so the restored fork coexists cleanly in RAM.
    pub force_rewrite_ids: bool,
}

pub struct PreparedConversationDbResult {
    pub db_bytes: Vec<u8>,
    pub trajectory_id: Option<String>,
    pub step_count_from_db: Option<u64>,
    pub patched_trajectory_metadata: Option<Vec<u8>>,
}

/// Opens a staged copy of `conversations/<id>.db` in an isolated `TempDir`, extracts
/// `trajectory_meta.trajectory_id` and `steps` count, wire-safely patches
/// `trajectory_metadata_blob.data` (and `trajectory_meta` when remapping IDs for multi-head
/// coexistence), and verifies `PRAGMA quick_check == "ok"`.
pub fn prepare_patched_conversation_db_bytes(
    raw_db_bytes: &[u8],
    opts: &PrepareConversationDbOptions<'_>,
) -> AdapterResult<PreparedConversationDbResult> {
    let tmp_dir = TempDir::new()?;
    let staged_path = tmp_dir.path().join("conversation.db");
    fs::write(&staged_path, raw_db_bytes)?;

    let mut trajectory_id: Option<String> = None;
    let mut step_count_from_db: Option<u64> = None;
    let mut patched_trajectory_metadata: Option<Vec<u8>> = None;
    let mut modified = false;

    {
        let conn = Connection::open_with_flags(
            &staged_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let _ = conn.busy_timeout(Duration::from_millis(3000));

        let tables = list_sqlite_tables(&conn);

        if tables.contains("trajectory_meta") {
            let meta_cols = list_sqlite_columns(&conn, "trajectory_meta");
            if opts.force_rewrite_ids {
                if meta_cols.contains("cascade_id") && meta_cols.contains("trajectory_id") {
                    if conn
                        .execute(
                            "UPDATE trajectory_meta SET cascade_id = ?1, trajectory_id = ?1",
                            [opts.conversation_id],
                        )
                        .is_ok()
                    {
                        modified = true;
                        trajectory_id = Some(opts.conversation_id.to_string());
                    }
                } else if meta_cols.contains("trajectory_id") {
                    if conn
                        .execute(
                            "UPDATE trajectory_meta SET trajectory_id = ?1",
                            [opts.conversation_id],
                        )
                        .is_ok()
                    {
                        modified = true;
                        trajectory_id = Some(opts.conversation_id.to_string());
                    }
                } else if meta_cols.contains("cascade_id")
                    && conn
                        .execute(
                            "UPDATE trajectory_meta SET cascade_id = ?1",
                            [opts.conversation_id],
                        )
                        .is_ok()
                {
                    modified = true;
                }
            }

            if trajectory_id.is_none() && meta_cols.contains("trajectory_id") {
                if let Ok(tid) = conn.query_row::<String, _, _>(
                    "SELECT trajectory_id FROM trajectory_meta LIMIT 1",
                    [],
                    |r| r.get(0),
                ) {
                    let trimmed = tid.trim();
                    if !trimmed.is_empty() {
                        trajectory_id = Some(trimmed.to_string());
                    }
                }
            }
        }

        if tables.contains("steps") {
            if let Ok(cnt) =
                conn.query_row::<i64, _, _>("SELECT count(*) FROM steps", [], |r| r.get(0))
            {
                if cnt >= 0 {
                    step_count_from_db = Some(cnt as u64);
                }
            }
        }

        if tables.contains("trajectory_metadata_blob") {
            let existing_rows: Vec<(String, Vec<u8>)> = {
                let mut stmt = conn.prepare("SELECT id, data FROM trajectory_metadata_blob")?;
                let iter = stmt.query_map([], |r| {
                    let id: String = r.get(0)?;
                    let data: Option<Vec<u8>> = r.get(1)?;
                    Ok((id, data.unwrap_or_default()))
                })?;
                iter.flatten().collect()
            };

            if !existing_rows.is_empty() {
                for (row_id, orig_bytes) in existing_rows {
                    match patch_trajectory_metadata_blob(
                        &orig_bytes,
                        &PatchTrajectoryMetadataOptions {
                            workspace_uris: Some(opts.workspace_uris),
                            project_id: Some(opts.project_id),
                            cascade_id: Some(opts.conversation_id),
                            force_cascade_id: opts.force_rewrite_ids,
                            created_at_iso: opts.created_at_iso,
                        },
                    ) {
                        Ok(patched) => {
                            if patched != orig_bytes {
                                conn.execute(
                                    "UPDATE trajectory_metadata_blob SET data = ?1 WHERE id = ?2",
                                    (&patched, &row_id),
                                )?;
                                modified = true;
                            }
                            if row_id == "main" || patched_trajectory_metadata.is_none() {
                                patched_trajectory_metadata = Some(patched);
                            }
                        }
                        Err(_) => {
                            if !orig_bytes.is_empty() && patched_trajectory_metadata.is_none() {
                                patched_trajectory_metadata = Some(orig_bytes);
                            }
                        }
                    }
                }
            } else if !opts.workspace_uris.is_empty() || !opts.project_id.is_empty() {
                let synthesized = patch_trajectory_metadata_blob(
                    &[],
                    &PatchTrajectoryMetadataOptions {
                        workspace_uris: Some(opts.workspace_uris),
                        project_id: Some(opts.project_id),
                        cascade_id: Some(opts.conversation_id),
                        force_cascade_id: opts.force_rewrite_ids,
                        created_at_iso: opts.created_at_iso,
                    },
                )?;
                conn.execute(
                    "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
                    [&synthesized],
                )?;
                patched_trajectory_metadata = Some(synthesized);
                modified = true;
            }
        }

        if modified {
            let qc: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
            if qc != "ok" {
                return Err(AdapterError::RestoreFailed {
                    harness: HarnessId::Antigravity,
                    message: format!("Patched conversation SQLite DB failed integrity check: {qc}"),
                });
            }
        }
    }

    let db_bytes = if modified {
        fs::read(&staged_path)?
    } else {
        raw_db_bytes.to_vec()
    };

    Ok(PreparedConversationDbResult {
        db_bytes,
        trajectory_id,
        step_count_from_db,
        patched_trajectory_metadata,
    })
}

pub struct BuildFinalRawSummaryInput<'a> {
    pub captured_raw_summary_bytes: Option<&'a [u8]>,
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
    pub force_rewrite_ids: bool,
}

/// Produces a Machine-B-remapped `CascadeTrajectorySummary` protobuf blob by patching a
/// captured `raw_summary.pb` when available, or cleanly synthesizing one otherwise.
pub fn build_final_raw_summary_bytes(
    input: &BuildFinalRawSummaryInput<'_>,
) -> AdapterResult<Vec<u8>> {
    if let Some(captured) = input.captured_raw_summary_bytes.filter(|b| !b.is_empty()) {
        if let Ok(patched) = patch_cascade_trajectory_summary(
            captured,
            &PatchCascadeSummaryOptions {
                title: Some(input.title),
                workspace_uris: Some(input.workspace_uris),
                project_id: Some(input.project_id),
                patched_trajectory_metadata: input.patched_trajectory_metadata,
                status_enum: Some(1),
                force_trajectory_id: input.force_rewrite_ids.then_some(input.trajectory_id),
                force_cascade_id: input.force_rewrite_ids.then_some(input.cascade_id),
            },
        ) {
            return Ok(patched);
        }
    }

    synthesize_cascade_trajectory_summary(&SynthesizeCascadeSummaryInput {
        title: input.title,
        step_count: input.step_count,
        trajectory_id: input.trajectory_id,
        cascade_id: input.cascade_id,
        created_at_iso: input.created_at_iso,
        last_modified_iso: input.last_modified_iso,
        last_user_input_iso: input.last_user_input_iso,
        last_user_input_step_index: input.last_user_input_step_index,
        status: input.status,
        workspace_uris: input.workspace_uris,
        project_id: input.project_id,
        patched_trajectory_metadata: input.patched_trajectory_metadata,
    })
}

/// Backs up and atomically upserts a conversation's summary into `agyhub_summaries_proto.pb`
/// (Desktop: field 1 + field 2) or `jetbox_summaries_proto.pb` (CLI: field 1 only).
pub fn upsert_summaries_state_proto_file(
    base_dir: &Path,
    filename: &str,
    conversation_id: &str,
    raw_summary: &[u8],
    mod_time_unix_sec: Option<u64>,
    include_mod_time_map: bool,
) -> AdapterResult<(PathBuf, Option<PathBuf>)> {
    let proto_path = base_dir.join(filename);
    let backup_stem = filename.strip_suffix(".pb").unwrap_or(filename);
    let backup_path = backup_existing_file(base_dir, &proto_path, backup_stem, ".pb")?;

    let existing_bytes = if proto_path.is_file() {
        fs::read(&proto_path).ok()
    } else {
        None
    };

    let next_bytes = upsert_summaries_state_proto(
        existing_bytes.as_deref(),
        &UpsertSummariesStateEntry {
            conversation_id,
            raw_summary,
            mod_time_unix_sec,
            include_mod_time_map,
        },
    )?;

    atomic_write_file(&proto_path, &next_bytes)?;
    Ok((proto_path, backup_path))
}

/// Checks whether an Antigravity Desktop `language_server` process is currently running against
/// `antigravity_dir` (ignoring `antigravity-cli`). Scoped strictly to real non-isolated home
/// unless `ps_output_override` is injected for testing.
pub fn detect_running_antigravity_language_server(
    env: &AdapterEnv,
    antigravity_dir: &Path,
    ps_output_override: Option<&str>,
) -> (bool, Vec<u32>) {
    if ps_output_override.is_none() {
        if env.is_isolated_home || env.is_windows {
            return (false, Vec::new());
        }
        let real_agy_dir = resolve_path_lexical(env, env.home_dir.join(".gemini").join("antigravity"));
        let target_dir = resolve_path_lexical(env, antigravity_dir);
        if target_dir != real_agy_dir {
            return (false, Vec::new());
        }
    }

    let owned_output: String;
    let output = match ps_output_override {
        Some(s) => s,
        None => {
            let Ok(res) = Command::new("ps")
                .args(["-ax", "-o", "pid=,command="])
                .output()
            else {
                return (false, Vec::new());
            };
            if !res.status.success() {
                return (false, Vec::new());
            }
            owned_output = String::from_utf8_lossy(&res.stdout).into_owned();
            &owned_output
        }
    };

    let mut pids = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((pid_str, cmd)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let cmd = cmd.trim();
        if !cmd.contains("language_server") {
            continue;
        }
        if cmd.contains("--app_data_dir antigravity-cli")
            || cmd.contains("--app_data_dir=antigravity-cli")
        {
            continue;
        }
        if cmd.contains("--app_data_dir antigravity")
            || cmd.contains("--app_data_dir=antigravity")
            || cmd.contains("Antigravity.app")
        {
            if let Ok(pid) = pid_str.parse::<u32>() {
                pids.push(pid);
            }
        }
    }

    (!pids.is_empty(), pids)
}

/// Captures native Antigravity per-conversation mirrors into `.huma-native/antigravity/*`.
/// Emits mirrors only when `.db` or `.pb` exists (matching v1 Desktop semantics),
/// honoring `include_native_mirror` and triage caps on `transcript_full.jsonl`.
pub fn collect_antigravity_native_mirror(
    antigravity_dir: &Path,
    conversation_id: &str,
    db_row: Option<&AntigravitySummaryRow>,
    triage_policy: &ResolvedTriagePolicy,
    include_native_mirror: bool,
) -> AdapterResult<Vec<ExportedArtifact>> {
    if !include_native_mirror {
        return Ok(Vec::new());
    }
    let safe_id = sanitize_safe_id(conversation_id)?;
    let db_path = antigravity_dir
        .join("conversations")
        .join(format!("{safe_id}.db"));
    let pb_path = antigravity_dir
        .join("conversations")
        .join(format!("{safe_id}.pb"));

    let mut primary: Option<ExportedArtifact> = None;
    if db_path.is_file() {
        if let Some(clean_bytes) = try_snapshot_sqlite_db_bytes(&db_path) {
            primary = Some(ExportedArtifact {
                relative_path: ANTIGRAVITY_NATIVE_DB_KEY.to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: clean_bytes,
                mime_type: Some("application/vnd.sqlite3".to_string()),
                summary: None,
            });
        }
    }

    if primary.is_none() && pb_path.is_file() {
        if let Ok(bytes) = fs::read(&pb_path) {
            primary = Some(ExportedArtifact {
                relative_path: ANTIGRAVITY_NATIVE_PB_KEY.to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes,
                mime_type: Some("application/octet-stream".to_string()),
                summary: None,
            });
        }
    }

    let Some(primary_artifact) = primary else {
        return Ok(Vec::new());
    };

    let mut mirror = vec![primary_artifact];

    if let Some(row) = db_row {
        if let Ok(json_str) = serde_json::to_string_pretty(row) {
            mirror.push(ExportedArtifact {
                relative_path: ANTIGRAVITY_NATIVE_SUMMARY_KEY.to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: format!("{json_str}\n").into_bytes(),
                mime_type: Some("application/json".to_string()),
                summary: None,
            });
        }
    }

    if let Some(raw_summary) = read_conversation_raw_summary_blob(antigravity_dir, &safe_id) {
        if !raw_summary.is_empty() {
            mirror.push(ExportedArtifact {
                relative_path: ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY.to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: raw_summary,
                mime_type: Some("application/x-protobuf".to_string()),
                summary: None,
            });
        }
    }

    let annotations_path = antigravity_dir
        .join("annotations")
        .join(format!("{safe_id}.pbtxt"));
    if annotations_path.is_file() {
        if let Ok(bytes) = fs::read(&annotations_path) {
            mirror.push(ExportedArtifact {
                relative_path: ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY.to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes,
                mime_type: Some("text/plain".to_string()),
                summary: None,
            });
        }
    }

    let logs_dir = antigravity_dir
        .join("brain")
        .join(&safe_id)
        .join(".system_generated")
        .join("logs");
    let transcript_path = logs_dir.join("transcript.jsonl");
    if transcript_path.is_file() {
        if let Ok(bytes) = fs::read(&transcript_path) {
            mirror.push(ExportedArtifact {
                relative_path: ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY.to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes,
                mime_type: Some("application/x-ndjson".to_string()),
                summary: None,
            });
        }
    }

    let transcript_full_path = logs_dir.join("transcript_full.jsonl");
    if let Ok(meta) = fs::metadata(&transcript_full_path) {
        if meta.is_file()
            && should_include_artifact(
                ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY,
                Some(meta.len()),
                triage_policy,
            )
        {
            if let Ok(bytes) = fs::read(&transcript_full_path) {
                mirror.push(ExportedArtifact {
                    relative_path: ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY.to_string(),
                    artifact_kind: ArtifactKind::NativeMirror,
                    bytes,
                    mime_type: Some("application/x-ndjson".to_string()),
                    summary: None,
                });
            }
        }
    }

    Ok(mirror)
}

pub struct UpsertConversationSummaryRowInput<'a> {
    pub conversation_id: &'a str,
    pub title: &'a str,
    pub preview: &'a str,
    pub step_count: u64,
    pub last_modified_time: &'a str,
    pub last_user_input_time: Option<&'a str>,
    pub last_user_input_step_index: Option<i64>,
    pub workspace_uris: &'a str,
    pub status: &'a str,
    pub source: &'a str,
    pub project_id: &'a str,
    pub agent_name: &'a str,
    pub parent_conversation_id: &'a str,
    pub nesting_depth: i64,
    pub app_data_dir: &'a str,
    pub raw_summary: &'a [u8],
    pub group_id: &'a str,
}

/// Creates `conversation_summaries.db` with all 21 Antigravity 2.36 columns when missing,
/// upgrades legacy 12-column DBs safely via `ALTER TABLE ADD COLUMN` (preventing GORM
/// `corrupt_on_open` wipe), creates required indexes, and dynamically upserts the row.
pub fn upsert_conversation_summary_row(
    db_path: &Path,
    row: &UpsertConversationSummaryRowInput<'_>,
) -> AdapterResult<()> {
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let conn = Connection::open(db_path)?;
    let _ = conn.busy_timeout(Duration::from_millis(3000));
    conn.execute_batch(ANTIGRAVITY_SUMMARIES_TABLE_DDL)?;

    let mut existing_cols = list_sqlite_columns(&conn, "conversation_summaries");
    for &(col_name, col_ddl) in ANTIGRAVITY_236_MIGRATION_COLUMNS {
        if !existing_cols.contains(col_name) {
            conn.execute_batch(&format!(
                "ALTER TABLE `conversation_summaries` ADD COLUMN {col_ddl};"
            ))?;
            existing_cols.insert(col_name.to_string());
        }
    }

    if existing_cols.contains("last_user_input_time") {
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS `idx_conversation_summaries_last_user_input_time` ON `conversation_summaries`(`last_user_input_time`);",
        )?;
    }
    if existing_cols.contains("last_modified_time") {
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS `idx_conversation_summaries_last_modified_time` ON `conversation_summaries`(`last_modified_time`);",
        )?;
    }

    let formatted_mod_time = format_sqlite_timestamp(row.last_modified_time);
    let formatted_user_input_time =
        format_sqlite_timestamp(row.last_user_input_time.unwrap_or(row.last_modified_time));

    let all_entries: Vec<(&str, SqlValue)> = vec![
        (
            "conversation_id",
            SqlValue::Text(row.conversation_id.to_string()),
        ),
        ("title", SqlValue::Text(row.title.to_string())),
        ("preview", SqlValue::Text(row.preview.to_string())),
        ("step_count", SqlValue::Integer(row.step_count as i64)),
        ("last_modified_time", SqlValue::Text(formatted_mod_time)),
        (
            "workspace_uris",
            SqlValue::Text(row.workspace_uris.to_string()),
        ),
        ("status", SqlValue::Text(row.status.to_string())),
        ("source", SqlValue::Text(row.source.to_string())),
        ("project_id", SqlValue::Text(row.project_id.to_string())),
        ("agent_name", SqlValue::Text(row.agent_name.to_string())),
        (
            "parent_conversation_id",
            SqlValue::Text(row.parent_conversation_id.to_string()),
        ),
        ("nesting_depth", SqlValue::Integer(row.nesting_depth)),
        ("battle_id", SqlValue::Text(String::new())),
        ("winning_conversation_id", SqlValue::Text(String::new())),
        ("not_fully_idle", SqlValue::Integer(0)),
        ("killed", SqlValue::Integer(0)),
        (
            "last_user_input_time",
            SqlValue::Text(formatted_user_input_time),
        ),
        (
            "last_user_input_step_index",
            SqlValue::Integer(row.last_user_input_step_index.unwrap_or(-1)),
        ),
        ("app_data_dir", SqlValue::Text(row.app_data_dir.to_string())),
        ("raw_summary", SqlValue::Blob(row.raw_summary.to_vec())),
        ("group_id", SqlValue::Text(row.group_id.to_string())),
    ];

    let mut cols: Vec<&str> = Vec::new();
    let mut vals: Vec<SqlValue> = Vec::new();
    for (k, v) in all_entries {
        if existing_cols.contains(k) {
            cols.push(k);
            vals.push(v);
        }
    }

    if !cols.contains(&"conversation_id") {
        return Err(AdapterError::RestoreFailed {
            harness: HarnessId::Antigravity,
            message: format!(
                "Antigravity conversation_summaries.db at \"{}\" is missing expected column \"conversation_id\"",
                db_path.display()
            ),
        });
    }

    let placeholders = vec!["?"; cols.len()].join(", ");
    let updates: Vec<String> = cols
        .iter()
        .copied()
        .filter(|&c| c != "conversation_id")
        .map(|c| format!("{c} = excluded.{c}"))
        .collect();

    let sql = if updates.is_empty() {
        format!(
            "INSERT OR IGNORE INTO conversation_summaries ({}) VALUES ({placeholders})",
            cols.join(", ")
        )
    } else {
        format!(
            "INSERT INTO conversation_summaries ({}) VALUES ({placeholders}) ON CONFLICT(conversation_id) DO UPDATE SET {}",
            cols.join(", "),
            updates.join(", ")
        )
    };

    conn.execute(&sql, params_from_iter(vals))?;
    Ok(())
}

pub fn find_artifact_by_paths<'a>(
    artifacts: &'a [HydratedArtifact],
    candidates: &[&str],
) -> Option<&'a HydratedArtifact> {
    for target in candidates {
        if let Some(found) = artifacts.iter().find(|a| a.relative_path == *target) {
            return Some(found);
        }
    }
    None
}

/// Restores a mirrored Antigravity native `.db` or `.pb` snapshot (accepting both
/// `.huma-native/antigravity/*` and cross-surface `.huma-native/agy-cli/*`), supporting
/// Machine B workspace/projectId remapping AND v2 multi-head `opts.target_conversation_id`
/// coexistence without overwriting parent conversations!
pub fn restore_antigravity_native_mirror(
    env: &AdapterEnv,
    antigravity_dir: &Path,
    snapshot: &HydratedHeadSnapshot,
    opts: &RestoreOptions,
) -> AdapterResult<RestoreResult> {
    if env.is_tcc_protected(antigravity_dir) {
        return Err(AdapterError::TccProtectedPath {
            path: antigravity_dir.display().to_string(),
        });
    }
    let handoff_bundle = materialize_handoff_bundle(env, snapshot, opts.out_dir.as_deref())?;

    let db_artifact = find_artifact_by_paths(
        &snapshot.artifacts,
        &[ANTIGRAVITY_NATIVE_DB_KEY, AGY_CLI_NATIVE_DB_KEY],
    );
    let pb_artifact = find_artifact_by_paths(
        &snapshot.artifacts,
        &[ANTIGRAVITY_NATIVE_PB_KEY, AGY_CLI_NATIVE_PB_KEY],
    );

    let (native_artifact, native_kind) = match (db_artifact, pb_artifact) {
        (Some(db), _) => (db, "db"),
        (None, Some(pb)) => (pb, "pb"),
        (None, None) => {
            return Err(AdapterError::RestoreFailed {
                harness: HarnessId::Antigravity,
                message: format!(
                    "Session \"{}\" does not contain a native Antigravity .db or .pb mirror ({ANTIGRAVITY_NATIVE_DB_KEY} / {ANTIGRAVITY_NATIVE_PB_KEY}).",
                    snapshot.session.display_slug
                ),
            });
        }
    };

    if native_artifact.bytes.is_empty() {
        return Err(AdapterError::RestoreFailed {
            harness: HarnessId::Antigravity,
            message: format!(
                "Native Antigravity .{native_kind} blob for \"{}\" is empty or not hydrated locally.",
                snapshot.session.display_slug
            ),
        });
    }
    if native_kind == "db" && !is_valid_sqlite_bytes(&native_artifact.bytes) {
        return Err(AdapterError::RestoreFailed {
            harness: HarnessId::Antigravity,
            message: format!(
                "Native Antigravity .db mirror for \"{}\" is not a valid SQLite database.",
                snapshot.session.display_slug
            ),
        });
    }

    let saved_summary: Option<AntigravitySummaryRow> = find_artifact_by_paths(
        &snapshot.artifacts,
        &[ANTIGRAVITY_NATIVE_SUMMARY_KEY, AGY_CLI_NATIVE_SUMMARY_KEY],
    )
    .and_then(|a| serde_json::from_slice::<AntigravitySummaryRow>(&a.bytes).ok());

    let raw_summary_artifact = find_artifact_by_paths(
        &snapshot.artifacts,
        &[
            ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY,
            AGY_CLI_NATIVE_RAW_SUMMARY_KEY,
        ],
    );
    let annotations_artifact = find_artifact_by_paths(
        &snapshot.artifacts,
        &[
            ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY,
            AGY_CLI_NATIVE_ANNOTATIONS_KEY,
        ],
    );

    let orig_conv_id = saved_summary
        .as_ref()
        .map(|s| s.conversation_id.clone())
        .or_else(|| snapshot.head.source_conversation_id.clone())
        .or_else(|| snapshot.session.origin_conversation_id.clone());

    let raw_conv_id = match opts.target_conversation_id.as_deref() {
        Some(explicit) => explicit.to_string(),
        None => orig_conv_id
            .clone()
            .unwrap_or_else(|| snapshot.session.session_id.to_string()),
    };
    let conversation_id = sanitize_safe_id(&raw_conv_id)?;
    let force_rewrite_ids = opts.target_conversation_id.is_some()
        && orig_conv_id.as_deref() != Some(conversation_id.as_str());

    // Resolve target workspace URIs and Machine B projectId
    let mut target_workspace_uris: Vec<String> = Vec::new();
    if let Some(ref target_proj) = opts.target_project_path {
        let abs = resolve_path_lexical(env, target_proj);
        target_workspace_uris.push(path_to_file_url(&abs));
    } else if let Some(ref summary) = saved_summary {
        for p in &summary.workspace_paths {
            let abs = resolve_path_lexical(env, p);
            target_workspace_uris.push(path_to_file_url(&abs));
        }
    }
    let workspace_uris_json = if target_workspace_uris.is_empty() {
        String::new()
    } else {
        serde_json::to_string(&target_workspace_uris)?
    };

    let resolved_project_id = resolve_antigravity_machine_project_id(
        env,
        antigravity_dir,
        opts.target_project_path.as_deref(),
        None,
        "outside-of-project",
    );

    // Patch conversations/<id>.db before collision guard & write
    let mut final_conv_bytes = native_artifact.bytes.clone();
    let mut trajectory_id = conversation_id.clone();
    let mut step_count_from_db: Option<u64> = None;
    let mut patched_trajectory_metadata: Option<Vec<u8>> = None;

    if native_kind == "db" {
        let prepared = prepare_patched_conversation_db_bytes(
            &native_artifact.bytes,
            &PrepareConversationDbOptions {
                conversation_id: &conversation_id,
                workspace_uris: &target_workspace_uris,
                project_id: &resolved_project_id,
                created_at_iso: Some(&snapshot.session.created_at),
                force_rewrite_ids,
            },
        )?;
        final_conv_bytes = prepared.db_bytes;
        if let Some(tid) = prepared.trajectory_id {
            trajectory_id = tid;
        }
        step_count_from_db = prepared.step_count_from_db;
        patched_trajectory_metadata = prepared.patched_trajectory_metadata;
    }

    let target_conv_path = antigravity_dir
        .join("conversations")
        .join(format!("{conversation_id}.{native_kind}"));

    if target_conv_path.is_file() && !opts.force {
        let matches_existing = if native_kind == "db" {
            sqlite_db_content_equals(&target_conv_path, &final_conv_bytes)
        } else {
            fs::read(&target_conv_path)
                .map(|b| b == final_conv_bytes)
                .unwrap_or(false)
        };
        if !matches_existing {
            return Err(AdapterError::RestoreFailed {
                harness: HarnessId::Antigravity,
                message: format!(
                    "Antigravity conversation file \"{}\" already exists with different content. Quit Antigravity and re-run with force to overwrite it.",
                    target_conv_path.display()
                ),
            });
        }
    }

    let (ls_running, ls_pids) =
        detect_running_antigravity_language_server(env, antigravity_dir, None);
    let mut warnings = Vec::new();
    if ls_running {
        let pid_list = ls_pids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        warnings.push(format!(
            "Antigravity Desktop is currently running (language_server PID {pid_list}). Because Antigravity caches {DESKTOP_SUMMARIES_PROTO_FILENAME} in RAM, fully quit Antigravity (Cmd+Q) and re-run with --force if the restored session does not appear after reopening."
        ));
    }

    if opts.dry_run {
        return Ok(RestoreResult {
            harness: HarnessId::Antigravity,
            mode: RestoreMode::Native,
            conversation_id: Some(conversation_id),
            native_path: Some(target_conv_path.clone()),
            backup_path: None,
            handoff_path: Some(handoff_bundle.handoff_path),
            launch_command: None,
            instructions: format!(
                "[dry-run] Would restore native Antigravity .{native_kind} mirror ({} B) to {}, update {DESKTOP_SUMMARIES_PROTO_FILENAME} and conversation_summaries.db (projectId={resolved_project_id}).",
                final_conv_bytes.len(),
                target_conv_path.display()
            ),
            warnings,
        });
    }

    // 1. Back up conversation_summaries.db and existing conversation file (+ sidecars)
    let summaries_db_path = antigravity_dir.join("conversation_summaries.db");
    let summaries_backup = backup_existing_file(
        antigravity_dir,
        &summaries_db_path,
        "conversation_summaries",
        ".db",
    )?;
    let conv_backup = backup_existing_file(
        antigravity_dir,
        &target_conv_path,
        &format!("conversation-{conversation_id}"),
        &format!(".{native_kind}"),
    )?;

    // 2. Atomically write patched conversations/<id>.db/.pb and clean stale -wal/-shm
    atomic_write_file(&target_conv_path, &final_conv_bytes)?;
    if native_kind == "db" {
        remove_sqlite_sidecars(&target_conv_path);
    }

    // 3. Hydrate brain/<id>/ user artifacts + mirrored raw transcripts
    let brain_conv_dir = antigravity_dir.join("brain").join(&conversation_id);
    fs::create_dir_all(&brain_conv_dir)?;

    for art in &snapshot.artifacts {
        if art.bytes.is_empty() && art.artifact_kind == ArtifactKind::NativeMirror {
            continue;
        }
        let Some(safe_rel) = normalize_safe_relative_path(&art.relative_path) else {
            continue;
        };

        if safe_rel == ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY
            || safe_rel == AGY_CLI_NATIVE_TRANSCRIPT_KEY
        {
            atomic_write_file(
                &brain_conv_dir
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript.jsonl"),
                &art.bytes,
            )?;
            continue;
        }
        if safe_rel == ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY
            || safe_rel == AGY_CLI_NATIVE_TRANSCRIPT_FULL_KEY
        {
            atomic_write_file(
                &brain_conv_dir
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript_full.jsonl"),
                &art.bytes,
            )?;
            continue;
        }
        if safe_rel == ".huma-native" || safe_rel.starts_with(".huma-native/") {
            continue;
        }

        let mut dst = brain_conv_dir.clone();
        for seg in safe_rel.split('/') {
            dst.push(seg);
        }
        atomic_write_file(&dst, &art.bytes)?;
    }

    // 4. Restore annotations/<id>.pbtxt
    let resolved_title = saved_summary
        .as_ref()
        .map(|s| s.title.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(snapshot.session.title.as_str())
        .to_string();

    let annotations_target = antigravity_dir
        .join("annotations")
        .join(format!("{conversation_id}.pbtxt"));
    if let Some(ann) = annotations_artifact.filter(|a| !a.bytes.is_empty()) {
        atomic_write_file(&annotations_target, &ann.bytes)?;
    } else if !annotations_target.is_file() && !resolved_title.trim().is_empty() {
        let title_json = serde_json::to_string(resolved_title.trim())?;
        atomic_write_file(&annotations_target, format!("title:{title_json}\n").as_bytes())?;
    }

    // 5. Patch or synthesize CascadeTrajectorySummary protobuf
    let preview = saved_summary
        .as_ref()
        .map(|s| s.preview.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            snapshot
                .turns
                .iter()
                .find(|t| t.role == TurnRole::User)
                .map(|t| {
                    collapse_whitespace(&t.content)
                        .chars()
                        .take(140)
                        .collect::<String>()
                })
                .unwrap_or_default()
        });

    let resolved_step_count = saved_summary
        .as_ref()
        .map(|s| s.step_count)
        .or(step_count_from_db)
        .unwrap_or(snapshot.turns.len() as u64);

    let resolved_last_mod_iso = saved_summary
        .as_ref()
        .map(|s| s.last_modified_time.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| snapshot.snapshot.created_at.clone());

    let resolved_last_user_input_iso = saved_summary
        .as_ref()
        .and_then(|s| s.last_user_input_time.clone())
        .unwrap_or_else(|| resolved_last_mod_iso.clone());

    let resolved_last_user_input_step_idx = saved_summary
        .as_ref()
        .and_then(|s| s.last_user_input_step_index)
        .unwrap_or(-1);

    let final_raw_summary = build_final_raw_summary_bytes(&BuildFinalRawSummaryInput {
        captured_raw_summary_bytes: raw_summary_artifact.map(|a| a.bytes.as_slice()),
        title: &resolved_title,
        step_count: resolved_step_count,
        trajectory_id: &trajectory_id,
        cascade_id: &conversation_id,
        created_at_iso: &snapshot.session.created_at,
        last_modified_iso: &resolved_last_mod_iso,
        last_user_input_iso: Some(&resolved_last_user_input_iso),
        last_user_input_step_index: Some(resolved_last_user_input_step_idx),
        status: saved_summary
            .as_ref()
            .map(|s| s.status.as_str())
            .filter(|s| !s.is_empty())
            .or(Some("CASCADE_RUN_STATUS_IDLE")),
        workspace_uris: &target_workspace_uris,
        project_id: &resolved_project_id,
        patched_trajectory_metadata: patched_trajectory_metadata.as_deref(),
        force_rewrite_ids,
    })?;

    // 6. Upsert Desktop sidebar index (`agyhub_summaries_proto.pb`) with field 1 + field 2
    let conv_mod_sec = safe_stat_mtime_ms(&target_conv_path)
        .map(|ms| (ms / 1000).max(0) as u64);
    let (proto_path, proto_backup) = upsert_summaries_state_proto_file(
        antigravity_dir,
        DESKTOP_SUMMARIES_PROTO_FILENAME,
        &conversation_id,
        &final_raw_summary,
        conv_mod_sec,
        true,
    )?;

    // 7. Upsert 21-column conversation_summaries.db
    upsert_conversation_summary_row(
        &summaries_db_path,
        &UpsertConversationSummaryRowInput {
            conversation_id: &conversation_id,
            title: &resolved_title,
            preview: &preview,
            step_count: resolved_step_count,
            last_modified_time: &resolved_last_mod_iso,
            last_user_input_time: Some(&resolved_last_user_input_iso),
            last_user_input_step_index: Some(resolved_last_user_input_step_idx),
            workspace_uris: &workspace_uris_json,
            status: "CASCADE_RUN_STATUS_IDLE",
            source: "",
            project_id: &resolved_project_id,
            agent_name: saved_summary
                .as_ref()
                .and_then(|s| s.agent_name.as_deref())
                .unwrap_or(""),
            parent_conversation_id: saved_summary
                .as_ref()
                .map(|s| s.parent_conversation_id.as_str())
                .unwrap_or(""),
            nesting_depth: saved_summary.as_ref().map(|s| s.nesting_depth).unwrap_or(0),
            app_data_dir: "antigravity",
            raw_summary: &final_raw_summary,
            group_id: saved_summary
                .as_ref()
                .and_then(|s| s.group_id.as_deref())
                .unwrap_or(""),
        },
    )?;

    let backup_path = summaries_backup.or(conv_backup).or(proto_backup);
    let instructions = format!(
        "Restored Antigravity native mirror for \"{resolved_title}\" ({conversation_id}):\n  Native:    {}\n  Sidebar:   {}\n  Brain Dir: {}\n  ProjectID: {resolved_project_id}",
        target_conv_path.display(),
        proto_path.display(),
        brain_conv_dir.display()
    );

    Ok(RestoreResult {
        harness: HarnessId::Antigravity,
        mode: RestoreMode::Native,
        conversation_id: Some(conversation_id),
        native_path: Some(target_conv_path),
        backup_path,
        handoff_path: Some(handoff_bundle.handoff_path),
        launch_command: None,
        instructions,
        warnings,
    })
}
