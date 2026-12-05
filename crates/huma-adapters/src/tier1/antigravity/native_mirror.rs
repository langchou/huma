use crate::error::{AdapterError, AdapterResult};
use crate::generic::sqlite_driver::{
    is_valid_sqlite_bytes, list_sqlite_columns, list_sqlite_tables, remove_sqlite_sidecars,
    sqlite_db_content_equals, try_snapshot_sqlite_db_bytes,
};
use crate::generic::triage::{should_include_artifact, ResolvedTriagePolicy};
use crate::generic::utils::{
    append_path_suffix, atomic_write_file, backup_existing_file, canonicalize_path,
    collapse_whitespace, file_url_to_path, format_sqlite_timestamp, is_generic_placeholder_title,
    normalize_safe_relative_path, normalize_timestamp_str, now_iso, path_to_file_url,
    resolve_path_lexical, safe_stat_mtime_ms, sanitize_safe_id,
};
use crate::tier1::antigravity::proto_wire::{
    cascade_summary_has_cli_source, extract_raw_summary_from_summaries_proto,
    extract_trajectory_metadata_workspaces_and_project, list_summaries_state_conversation_ids,
    list_summaries_state_mod_time_ids, parse_proto_fields, patch_cascade_trajectory_summary,
    patch_trajectory_metadata_blob, read_bytes_field, read_string_field,
    remove_summaries_state_entries, synthesize_cascade_trajectory_summary,
    upsert_summaries_state_proto, PatchCascadeSummaryOptions, PatchTrajectoryMetadataOptions,
    SynthesizeCascadeSummaryInput, UpsertSummariesStateEntry,
};
use crate::tier1::antigravity::summary_db::{
    parse_workspace_uris, read_conversation_raw_summary_blob, AntigravitySummaryRow,
};
use crate::types::{
    AdapterEnv, ExportedArtifact, HydratedArtifact, HydratedHeadSnapshot, RestoreMode,
    RestoreOptions, RestoreResult,
};
use huma_core::ids::HarnessId;
use huma_core::model::{ArtifactKind, TurnRole};
use rusqlite::{params_from_iter, types::Value as SqlValue, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;
use uuid::Uuid;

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

/// Minimum interval (10 minutes) between repeated full backups of shared Antigravity index files
/// (`conversation_summaries.db`, `agyhub_summaries_proto.pb`, `jetbox_summaries_proto.pb`).
pub const BACKUP_RATE_LIMIT_SECS: u64 = 10 * 60;

/// Backs up `file_path` into `<base_dir>/.huma-backups/<backup_stem>.<iso-stamp><extension>`,
/// skipping the copy when an existing backup with the same `backup_stem` and `extension` is
/// newer than `min_interval`.
pub fn backup_existing_file_rate_limited(
    base_dir: &Path,
    file_path: &Path,
    backup_stem: &str,
    extension: &str,
    min_interval: Duration,
) -> AdapterResult<Option<PathBuf>> {
    let Ok(meta) = fs::metadata(file_path) else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Ok(None);
    }

    let backups_dir = base_dir.join(".huma-backups");
    if backups_dir.is_dir() && !min_interval.is_zero() {
        let prefix = format!("{backup_stem}.");
        let now = SystemTime::now();
        if let Ok(entries) = fs::read_dir(&backups_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with(&prefix) || !name.ends_with(extension) {
                    continue;
                }
                if let Ok(entry_meta) = entry.metadata() {
                    if let Ok(modified) = entry_meta.modified() {
                        match now.duration_since(modified) {
                            Ok(age) if age < min_interval => return Ok(None),
                            Err(_) => return Ok(None),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    backup_existing_file(base_dir, file_path, backup_stem, extension)
}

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
/// 2. Exact match in `<projects_config_dir>/*.json` (canonicalized path, lexical path, raw path, or `file://` URI)
/// 3. Longest parent-directory prefix match
/// 4. Unambiguous project directory basename match (ONLY when exactly 1 registered project shares that folder name)
/// 5. `fallback_project_id` (`"outside-of-project"` for Desktop, `"default-cli-project"` for CLI)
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

    let resolved_base = resolve_path_lexical(env, antigravity_base_dir);
    let Some(gemini_dir) = resolved_base.parent() else {
        return fallback_project_id.to_string();
    };
    let projects_config_dir = gemini_dir.join("config").join("projects");
    resolve_antigravity_machine_project_id_in_projects_dir(
        env,
        &projects_config_dir,
        target_project_path,
        explicit_project_id,
        fallback_project_id,
    )
}

/// Variant of [`resolve_antigravity_machine_project_id`] scanning an explicit `projects_config_dir`.
pub fn resolve_antigravity_machine_project_id_in_projects_dir(
    env: &AdapterEnv,
    projects_config_dir: &Path,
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
    let raw_target_str = target_proj.to_string_lossy();
    let trimmed_target = raw_target_str.trim();
    if trimmed_target.is_empty() {
        return fallback_project_id.to_string();
    }

    if env.is_tcc_protected(projects_config_dir) || !projects_config_dir.is_dir() {
        return fallback_project_id.to_string();
    }

    let decoded_target_str = file_url_to_path(trimmed_target);
    let decoded_target_path = Path::new(&decoded_target_str);

    let target_canonical = canonicalize_path(env, decoded_target_path)
        .to_string_lossy()
        .replace('\\', "/");
    let target_canonical_norm = target_canonical.trim_end_matches('/');

    let target_lexical_buf = resolve_path_lexical(env, decoded_target_path);
    let target_lexical = target_lexical_buf.to_string_lossy().replace('\\', "/");
    let target_lexical_norm = target_lexical.trim_end_matches('/');

    let target_raw = decoded_target_str.replace('\\', "/");
    let target_raw_norm = target_raw.trim_end_matches('/');

    let target_file_uri = path_to_file_url(&target_lexical_buf);
    let target_file_uri_norm = target_file_uri.trim_end_matches('/');

    let target_basename = Path::new(target_lexical_norm)
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let mut entries: Vec<PathBuf> = fs::read_dir(projects_config_dir)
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
    let mut basename_matches: BTreeSet<String> = BTreeSet::new();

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
                .or_else(|| {
                    res.get("localFolder")
                        .and_then(|lf| lf.get("folderUri"))
                        .and_then(Value::as_str)
                })
                .or_else(|| {
                    res.get("folder")
                        .and_then(|f| f.get("folderUri"))
                        .and_then(Value::as_str)
                })
                .or_else(|| res.get("folderUri").and_then(Value::as_str));
            let Some(uri_str) = uri.map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };

            let local_path = file_url_to_path(uri_str);
            let cand_canonical = canonicalize_path(env, &local_path)
                .to_string_lossy()
                .replace('\\', "/");
            let cand_canonical_norm = cand_canonical.trim_end_matches('/');

            let cand_lexical_buf = resolve_path_lexical(env, &local_path);
            let cand_lexical = cand_lexical_buf.to_string_lossy().replace('\\', "/");
            let cand_lexical_norm = cand_lexical.trim_end_matches('/');

            let cand_raw = local_path.replace('\\', "/");
            let cand_raw_norm = cand_raw.trim_end_matches('/');

            let cand_uri_norm = uri_str.trim_end_matches('/');

            if cand_canonical_norm == target_canonical_norm
                || cand_lexical_norm == target_lexical_norm
                || (!cand_raw_norm.is_empty() && cand_raw_norm == target_raw_norm)
                || (!cand_uri_norm.is_empty() && cand_uri_norm == target_file_uri_norm)
            {
                return project_id;
            }

            if !cand_canonical_norm.is_empty()
                && target_canonical_norm.starts_with(&format!("{cand_canonical_norm}/"))
            {
                let len = cand_canonical_norm.len();
                if best_prefix.as_ref().is_none_or(|(_, best_len)| len > *best_len) {
                    best_prefix = Some((project_id.clone(), len));
                }
            } else if !cand_lexical_norm.is_empty()
                && target_lexical_norm.starts_with(&format!("{cand_lexical_norm}/"))
            {
                let len = cand_lexical_norm.len();
                if best_prefix.as_ref().is_none_or(|(_, best_len)| len > *best_len) {
                    best_prefix = Some((project_id.clone(), len));
                }
            }

            if let Some(ref want_base) = target_basename {
                let cand_base = Path::new(cand_lexical_norm)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty());
                if cand_base.as_deref() == Some(want_base.as_str()) {
                    basename_matches.insert(project_id.clone());
                }
            }
        }
    }

    if let Some((id, _)) = best_prefix {
        return id;
    }

    if basename_matches.len() == 1 {
        if let Some(only_match) = basename_matches.into_iter().next() {
            return only_match;
        }
    }

    fallback_project_id.to_string()
}

fn resolve_antigravity_project_id_from_candidates(
    env: &AdapterEnv,
    projects_config_dir: &Path,
    candidates: &[PathBuf],
    fallback_project_id: &str,
) -> String {
    for cand in candidates {
        if cand.as_os_str().is_empty() {
            continue;
        }
        let resolved = resolve_antigravity_machine_project_id_in_projects_dir(
            env,
            projects_config_dir,
            Some(cand.as_path()),
            None,
            fallback_project_id,
        );
        if resolved != fallback_project_id {
            return resolved;
        }
    }
    fallback_project_id.to_string()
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
                strip_source_field: false,
                force_title: false,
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

/// Rate-limited backup + atomic upsert of a conversation's summary into `agyhub_summaries_proto.pb`
/// (Desktop 2.38.0: field 1 ONLY for Desktop entries; field 2 only for CLI entries mirrored in Desktop)
/// or `jetbox_summaries_proto.pb` (CLI: field 1 ONLY).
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
    let backup_path = backup_existing_file_rate_limited(
        base_dir,
        &proto_path,
        backup_stem,
        ".pb",
        Duration::from_secs(BACKUP_RATE_LIMIT_SECS),
    )?;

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

/// Returns `true` when an Antigravity Desktop `language_server` process is currently running
/// against the host's default `~/.gemini/antigravity` directory.
pub fn is_antigravity_language_server_running() -> bool {
    let env = AdapterEnv::current();
    let agy_dir = env.home_dir.join(".gemini").join("antigravity");
    detect_running_antigravity_language_server(&env, &agy_dir, None).0
}

/// Summary returned by [`reconcile_antigravity_mirrored_summaries`],
/// [`reconcile_antigravity_mirrored_summaries_in_dir`], and
/// [`reconcile_antigravity_mirrored_summaries_full`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityProtoReconcileReport {
    pub checked: usize,
    pub reinjected: usize,
    pub project_ids_repaired: usize,
    pub cli_clobbers_healed: usize,
    #[serde(default)]
    pub empty_stubs_quarantined: usize,
    pub language_server_running: bool,
}

/// Input parameters for [`reconcile_antigravity_mirrored_summaries_full`] and its testable variants.
#[derive(Debug, Clone)]
pub struct AntigravityReconcileInput<'a> {
    pub conversation_ids: &'a [String],
    pub title_hints: &'a HashMap<String, String>,
    pub huma_mirrored_cli_ids: &'a [String],
    pub empty_stub_ids: &'a [String],
    pub skip_if_ls_running: bool,
}

struct ReconcileSummaryRow {
    conversation_id: String,
    title: String,
    step_count: u64,
    last_modified_time: String,
    last_user_input_time: Option<String>,
    last_user_input_step_index: Option<i64>,
    workspace_uris_raw: String,
    status: String,
    source: String,
    project_id: String,
    app_data_dir: String,
    raw_summary: Option<Vec<u8>>,
    was_repaired: bool,
}

struct ReconcileDbUpdate {
    conversation_id: String,
    project_id: String,
    source: Option<String>,
    app_data_dir: Option<String>,
    title: Option<String>,
    workspace_uris: Option<String>,
    raw_summary: Vec<u8>,
}

fn is_generic_home_dir_path(env: &AdapterEnv, raw_path: &str) -> bool {
    let decoded = file_url_to_path(raw_path);
    let trimmed = decoded.trim().replace('\\', "/");
    let norm = trimmed.trim_end_matches('/');
    if norm.is_empty()
        || norm == "/"
        || (norm.len() == 2
            && norm.as_bytes()[0].is_ascii_alphabetic()
            && norm.as_bytes()[1] == b':')
    {
        return true;
    }
    let env_home = resolve_path_lexical(env, &env.home_dir)
        .to_string_lossy()
        .replace('\\', "/");
    let env_home_norm = env_home.trim_end_matches('/');
    let matches_env_home = if env.is_windows {
        norm.eq_ignore_ascii_case(env_home_norm)
    } else {
        norm == env_home_norm
    };
    if matches_env_home {
        return true;
    }
    let segs: Vec<&str> = norm.trim_start_matches('/').split('/').collect();
    if segs.len() == 2 && matches!(segs[0], "Users" | "home") && !segs[1].is_empty() {
        return true;
    }
    // Windows home root: `C:/Users/<user>` (or `/C:/Users/<user>`)
    segs.len() == 3
        && segs[0].len() == 2
        && segs[0].as_bytes()[0].is_ascii_alphabetic()
        && segs[0].as_bytes()[1] == b':'
        && segs[1].eq_ignore_ascii_case("users")
        && !segs[2].is_empty()
}

fn resolve_default_antigravity_cli_dir(env: &AdapterEnv) -> PathBuf {
    if let Some(env_home) = env.env_var("ANTIGRAVITY_CLI_HOME") {
        return resolve_path_lexical(env, env_home);
    }
    env.home_dir.join(".gemini").join("antigravity-cli")
}

fn is_project_id_registered_in_projects_dir(
    env: &AdapterEnv,
    projects_config_dir: &Path,
    candidate_project_id: &str,
) -> bool {
    let want = candidate_project_id.trim();
    if want.is_empty() || want == "outside-of-project" || want == "default-cli-project" {
        return false;
    }
    if env.is_tcc_protected(projects_config_dir) || !projects_config_dir.is_dir() {
        return false;
    }
    let Ok(rd) = fs::read_dir(projects_config_dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let abs_path = entry.path();
        if abs_path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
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
        let pid = parsed
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_name.as_str());
        if pid == want {
            return true;
        }
    }
    false
}

fn read_desktop_conv_db_metadata(conv_db_path: &Path) -> (Vec<String>, Option<String>) {
    if !conv_db_path.is_file() {
        return (Vec::new(), None);
    }
    let conv_bytes =
        try_snapshot_sqlite_db_bytes(conv_db_path).or_else(|| fs::read(conv_db_path).ok());
    let Some(raw_db_bytes) = conv_bytes.filter(|b| is_valid_sqlite_bytes(b)) else {
        return (Vec::new(), None);
    };
    let Ok(tmp_dir) = TempDir::new() else {
        return (Vec::new(), None);
    };
    let staged = tmp_dir.path().join("meta.db");
    if fs::write(&staged, &raw_db_bytes).is_err() {
        return (Vec::new(), None);
    }
    let Ok(conn) = Connection::open_with_flags(
        &staged,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return (Vec::new(), None);
    };
    let _ = conn.busy_timeout(Duration::from_millis(3000));
    if !list_sqlite_tables(&conn).contains("trajectory_metadata_blob") {
        return (Vec::new(), None);
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT data FROM trajectory_metadata_blob
         ORDER BY CASE WHEN id = 'main' THEN 0 ELSE 1 END ASC, id ASC",
    ) else {
        return (Vec::new(), None);
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, Option<Vec<u8>>>(0)) else {
        return (Vec::new(), None);
    };
    for data in rows.flatten().flatten() {
        if data.is_empty() {
            continue;
        }
        let (ws, pid) = extract_trajectory_metadata_workspaces_and_project(&data);
        if !ws.is_empty() || pid.is_some() {
            return (ws, pid);
        }
    }
    (Vec::new(), None)
}

/// Defensively reads `SELECT count(*) FROM steps` from raw SQLite `.db` bytes.
///
/// Returns `Some(0)` ONLY when `raw_db_bytes` is a valid SQLite database whose `steps` table
/// explicitly exists and contains 0 rows. Returns `None` on encrypted `.pb` bytes, corrupt/invalid
/// data, unknown schemas (no `steps` table), or any SQLite/IO error.
pub fn read_antigravity_sqlite_step_count_from_bytes(raw_db_bytes: &[u8]) -> Option<usize> {
    if !is_valid_sqlite_bytes(raw_db_bytes) {
        return None;
    }
    let tmp_dir = TempDir::new().ok()?;
    let staged = tmp_dir.path().join("steps-probe.db");
    fs::write(&staged, raw_db_bytes).ok()?;
    let conn = Connection::open_with_flags(
        &staged,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(3000));
    if !list_sqlite_tables(&conn).contains("steps") {
        return None;
    }
    let cnt = conn
        .query_row::<i64, _, _>("SELECT count(*) FROM steps", [], |r| r.get(0))
        .ok()?;
    usize::try_from(cnt).ok()
}

/// Defensively reads `SELECT count(*) FROM steps` from an Antigravity SQLite `.db` conversation
/// file (taking a WAL-aware read-only snapshot).
///
/// Returns `None` for non-`.db` files (such as encrypted `.pb`), missing files, unknown schemas,
/// or any read/SQLite error. Returns `Some(0)` ONLY when the `steps` table explicitly exists and
/// `COUNT(*) == 0`.
pub fn read_antigravity_sqlite_step_count(db_path: &Path) -> Option<usize> {
    if !db_path.is_file() {
        return None;
    }
    let is_db_ext = db_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("db"));
    if !is_db_ext {
        return None;
    }
    let raw_db_bytes =
        try_snapshot_sqlite_db_bytes(db_path).or_else(|| fs::read(db_path).ok())?;
    read_antigravity_sqlite_step_count_from_bytes(&raw_db_bytes)
}

/// Deletes matching `conversation_id` rows from `<base_dir>/conversation_summaries.db` and prunes
/// their `f1` (`summaries`) and `f2` (`file_mod_times`) entries from `<base_dir>/<proto_filename>`.
///
/// Preserves all sibling non-matching rows and unknown protobuf fields verbatim. Performs
/// rate-limited backups only when at least one row or proto entry actually changes.
pub fn prune_antigravity_summary_entries(
    base_dir: &Path,
    proto_filename: &str,
    conversation_ids: &[String],
) -> AdapterResult<usize> {
    let mut id_set: HashSet<String> = HashSet::with_capacity(conversation_ids.len());
    let mut ordered_ids: Vec<String> = Vec::with_capacity(conversation_ids.len());
    for raw_id in conversation_ids {
        let Ok(safe_id) = sanitize_safe_id(raw_id) else {
            continue;
        };
        if id_set.insert(safe_id.clone()) {
            ordered_ids.push(safe_id);
        }
    }
    if ordered_ids.is_empty() {
        return Ok(0);
    }

    let mut deleted_rows = 0usize;
    let summaries_db_path = base_dir.join("conversation_summaries.db");
    if summaries_db_path.is_file() {
        let mut present_ids: Vec<&str> = Vec::new();
        {
            let ro_conn = Connection::open_with_flags(
                &summaries_db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            let _ = ro_conn.busy_timeout(Duration::from_millis(3000));
            if list_sqlite_columns(&ro_conn, "conversation_summaries").contains("conversation_id") {
                let mut check_stmt = ro_conn.prepare(
                    "SELECT 1 FROM conversation_summaries WHERE conversation_id = ?1 LIMIT 1",
                )?;
                for cid in &ordered_ids {
                    let mut rows = check_stmt.query([cid.as_str()])?;
                    if rows.next()?.is_some() {
                        present_ids.push(cid.as_str());
                    }
                }
            }
        }
        if !present_ids.is_empty() {
            let _ = backup_existing_file_rate_limited(
                base_dir,
                &summaries_db_path,
                "conversation_summaries",
                ".db",
                Duration::from_secs(BACKUP_RATE_LIMIT_SECS),
            )?;
            let rw_conn = Connection::open(&summaries_db_path)?;
            let _ = rw_conn.busy_timeout(Duration::from_millis(3000));
            let mut del_stmt = rw_conn
                .prepare("DELETE FROM conversation_summaries WHERE conversation_id = ?1")?;
            for cid in present_ids {
                deleted_rows += del_stmt.execute([cid])?;
            }
        }
    }

    let proto_path = base_dir.join(proto_filename);
    if proto_path.is_file() {
        let existing_bytes = fs::read(&proto_path)?;
        if !existing_bytes.is_empty() {
            let (next_bytes, changed) = remove_summaries_state_entries(&existing_bytes, &id_set)?;
            if changed {
                let stem = proto_filename
                    .strip_suffix(".pb")
                    .unwrap_or(proto_filename);
                let _ = backup_existing_file_rate_limited(
                    base_dir,
                    &proto_path,
                    stem,
                    ".pb",
                    Duration::from_secs(BACKUP_RATE_LIMIT_SECS),
                )?;
                atomic_write_file(&proto_path, &next_bytes)?;
            }
        }
    }

    Ok(deleted_rows)
}

fn collision_safe_quarantine_path(quarantine_dir: &Path, safe_id: &str, ext: &str) -> PathBuf {
    let dst = quarantine_dir.join(format!("{safe_id}{ext}"));
    if !dst.exists() {
        return dst;
    }
    let stamp = now_iso().replace([':', '.'], "-");
    let nonce = &Uuid::new_v4().simple().to_string()[..8];
    quarantine_dir.join(format!("{safe_id}.{stamp}-{nonce}{ext}"))
}

fn is_non_symlink_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

fn quarantine_empty_desktop_stubs(
    base_dir: &Path,
    desktop_conv_id_set: &HashSet<&str>,
    empty_stub_ids: &[String],
) -> AdapterResult<Vec<String>> {
    if empty_stub_ids.is_empty() {
        return Ok(Vec::new());
    }
    let conversations_dir = base_dir.join("conversations");
    if !fs::symlink_metadata(&conversations_dir).is_ok_and(|m| m.file_type().is_dir()) {
        return Ok(Vec::new());
    }
    let annotations_dir = base_dir.join("annotations");
    let quarantine_dir = base_dir
        .join(".huma-backups")
        .join("empty-stub-quarantine");
    let mut seen: HashSet<String> = HashSet::with_capacity(empty_stub_ids.len());
    let mut quarantined: Vec<String> = Vec::new();

    for raw_id in empty_stub_ids {
        let Ok(safe_id) = sanitize_safe_id(raw_id) else {
            continue;
        };
        // Double-intersection safety: only consider IDs explicitly present in BOTH
        // `input.empty_stub_ids` AND `input.conversation_ids`.
        if !desktop_conv_id_set.contains(safe_id.as_str()) || !seen.insert(safe_id.clone()) {
            continue;
        }
        let conv_db = conversations_dir.join(format!("{safe_id}.db"));
        let conv_pb = conversations_dir.join(format!("{safe_id}.pb"));
        // Strictly target non-symlink SQLite `.db` mirrors with explicitly verified 0 steps;
        // never follow symlinks and never touch `.pb`.
        if !is_non_symlink_regular_file(&conv_db) || fs::symlink_metadata(&conv_pb).is_ok() {
            continue;
        }
        if read_antigravity_sqlite_step_count(&conv_db) != Some(0) {
            continue;
        }
        if fs::create_dir_all(&quarantine_dir).is_err() {
            continue;
        }
        let dst_db = collision_safe_quarantine_path(&quarantine_dir, &safe_id, ".db");
        if move_file_preserving_data(&conv_db, &dst_db).is_err() {
            // Skip locked or in-use files cleanly.
            continue;
        }
        for suffix in ["-wal", "-shm"] {
            let src_sidecar = append_path_suffix(&conv_db, suffix);
            if is_non_symlink_regular_file(&src_sidecar) {
                let dst_sidecar = append_path_suffix(&dst_db, suffix);
                let _ = move_file_preserving_data(&src_sidecar, &dst_sidecar);
            }
        }
        let ann_src = annotations_dir.join(format!("{safe_id}.pbtxt"));
        if is_non_symlink_regular_file(&ann_src) {
            let ann_dst = collision_safe_quarantine_path(&quarantine_dir, &safe_id, ".pbtxt");
            let _ = move_file_preserving_data(&ann_src, &ann_dst);
        }
        quarantined.push(safe_id);
    }

    if !quarantined.is_empty() {
        prune_antigravity_summary_entries(base_dir, DESKTOP_SUMMARIES_PROTO_FILENAME, &quarantined)?;
    }

    Ok(quarantined)
}

/// Returns `true` when `pbtxt` bytes contain solely a single `title:"<placeholder>"` line
/// (such as `"Antigravity CLI Session <8hex>"`) with no other annotation fields.
pub(crate) fn is_placeholder_only_annotations_pbtxt(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() != 1 {
        return false;
    }
    let Some(rest) = lines[0].strip_prefix("title:") else {
        return false;
    };
    let Ok(parsed_title) = serde_json::from_str::<String>(rest.trim()) else {
        return false;
    };
    is_generic_placeholder_title(&parsed_title)
}

/// Resolves a non-placeholder Antigravity native title from `saved_summary` or
/// `fallback_session_title`, returning an empty string when only blank or generic placeholder
/// titles (e.g. `"Antigravity CLI Session <8hex>"`, `"Antigravity Session <8hex>"`) exist.
pub(crate) fn resolve_non_placeholder_native_title(
    saved_summary_title: Option<&str>,
    fallback_session_title: &str,
) -> String {
    saved_summary_title
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_generic_placeholder_title(s))
        .or_else(|| {
            let fallback = fallback_session_title.trim();
            (!fallback.is_empty() && !is_generic_placeholder_title(fallback)).then_some(fallback)
        })
        .unwrap_or("")
        .to_string()
}

fn move_file_preserving_data(src: &Path, dst: &Path) -> AdapterResult<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst)?;
            if let Err(err) = fs::remove_file(src) {
                let _ = fs::remove_file(dst);
                return Err(AdapterError::Io(err));
            }
            Ok(())
        }
    }
}

fn quarantine_huma_cli_duplicates(
    env: &AdapterEnv,
    base_dir: &Path,
    cli_dir: &Path,
    desktop_conv_id_set: &HashSet<&str>,
    huma_mirrored_cli_ids: &[String],
) -> AdapterResult<()> {
    if huma_mirrored_cli_ids.is_empty() || env.is_tcc_protected(cli_dir) {
        return Ok(());
    }
    let cli_conversations_dir = cli_dir.join("conversations");
    if !cli_conversations_dir.is_dir() {
        return Ok(());
    }
    let quarantine_dir = base_dir
        .join(".huma-backups")
        .join("cli-clobber-quarantine");
    let mut seen_cli: HashSet<String> = HashSet::with_capacity(huma_mirrored_cli_ids.len());

    for raw_id in huma_mirrored_cli_ids {
        let Ok(safe_id) = sanitize_safe_id(raw_id) else {
            continue;
        };
        if !desktop_conv_id_set.contains(safe_id.as_str()) || !seen_cli.insert(safe_id.clone()) {
            continue;
        }
        for ext in [".db", ".pb"] {
            let src = cli_conversations_dir.join(format!("{safe_id}{ext}"));
            if !src.is_file() {
                continue;
            }
            if fs::create_dir_all(&quarantine_dir).is_err() {
                continue;
            }
            let mut dst = quarantine_dir.join(format!("{safe_id}{ext}"));
            if dst.exists() {
                let stamp = now_iso().replace([':', '.'], "-");
                let nonce = &Uuid::new_v4().simple().to_string()[..8];
                dst = quarantine_dir.join(format!("{safe_id}.{stamp}-{nonce}{ext}"));
            }
            if move_file_preserving_data(&src, &dst).is_err() {
                continue;
            }
            if ext == ".db" {
                for suffix in ["-wal", "-shm"] {
                    let src_sidecar = append_path_suffix(&src, suffix);
                    if src_sidecar.is_file() {
                        let dst_sidecar = append_path_suffix(&dst, suffix);
                        let _ = move_file_preserving_data(&src_sidecar, &dst_sidecar);
                    }
                }
            }
        }
    }
    Ok(())
}

/// Reconciles mirrored Antigravity conversations against the host's default
/// `~/.gemini/antigravity` directory and `~/.gemini/config/projects` registry.
pub fn reconcile_antigravity_mirrored_summaries(
    conversation_ids: &[String],
    skip_if_ls_running: bool,
) -> Result<AntigravityProtoReconcileReport, AdapterError> {
    let empty_hints = HashMap::new();
    reconcile_antigravity_mirrored_summaries_full(&AntigravityReconcileInput {
        conversation_ids,
        title_hints: &empty_hints,
        huma_mirrored_cli_ids: &[],
        empty_stub_ids: &[],
        skip_if_ls_running,
    })
}

/// Full reconciler addressing CLI auto-import clobbers, duplicate Huma-created CLI mirror
/// quarantine, `outside-of-project` / `default-cli-project` `project_id` repair, missing title
/// recovery, `agyhub_summaries_proto.pb` field-2 cleanup, and field-1 re-injection.
pub fn reconcile_antigravity_mirrored_summaries_full(
    input: &AntigravityReconcileInput<'_>,
) -> Result<AntigravityProtoReconcileReport, AdapterError> {
    let env = AdapterEnv::current();
    let base_dir = env.home_dir.join(".gemini").join("antigravity");
    let cli_dir = resolve_default_antigravity_cli_dir(&env);
    let projects_dir = env.home_dir.join(".gemini").join("config").join("projects");
    reconcile_antigravity_mirrored_summaries_full_with_options(
        &env,
        &base_dir,
        &cli_dir,
        &projects_dir,
        input,
        None,
    )
}

/// Testable directory-scoped variant of [`reconcile_antigravity_mirrored_summaries`].
pub fn reconcile_antigravity_mirrored_summaries_in_dir(
    base_dir: &Path,
    projects_dir: &Path,
    conversation_ids: &[String],
    skip_if_ls_running: bool,
) -> Result<AntigravityProtoReconcileReport, AdapterError> {
    let cli_dir = base_dir
        .parent()
        .unwrap_or(base_dir)
        .join("antigravity-cli");
    let empty_hints = HashMap::new();
    reconcile_antigravity_mirrored_summaries_full_in_dirs(
        base_dir,
        &cli_dir,
        projects_dir,
        &AntigravityReconcileInput {
            conversation_ids,
            title_hints: &empty_hints,
            huma_mirrored_cli_ids: &[],
            empty_stub_ids: &[],
            skip_if_ls_running,
        },
    )
}

/// Testable directory-scoped variant of [`reconcile_antigravity_mirrored_summaries_full`].
pub fn reconcile_antigravity_mirrored_summaries_full_in_dirs(
    base_dir: &Path,
    cli_dir: &Path,
    projects_dir: &Path,
    input: &AntigravityReconcileInput<'_>,
) -> Result<AntigravityProtoReconcileReport, AdapterError> {
    let home = base_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(base_dir);
    let env = AdapterEnv::with_home(home);
    reconcile_antigravity_mirrored_summaries_full_with_options(
        &env,
        base_dir,
        cli_dir,
        projects_dir,
        input,
        None,
    )
}

/// Full-control variant of [`reconcile_antigravity_mirrored_summaries`] accepting an explicit
/// [`AdapterEnv`] and optional `language_server_running_override` for deterministic testing.
pub fn reconcile_antigravity_mirrored_summaries_with_options(
    env: &AdapterEnv,
    base_dir: &Path,
    projects_dir: &Path,
    conversation_ids: &[String],
    skip_if_ls_running: bool,
    language_server_running_override: Option<bool>,
) -> Result<AntigravityProtoReconcileReport, AdapterError> {
    let cli_dir = base_dir
        .parent()
        .unwrap_or(base_dir)
        .join("antigravity-cli");
    let empty_hints = HashMap::new();
    reconcile_antigravity_mirrored_summaries_full_with_options(
        env,
        base_dir,
        &cli_dir,
        projects_dir,
        &AntigravityReconcileInput {
            conversation_ids,
            title_hints: &empty_hints,
            huma_mirrored_cli_ids: &[],
            empty_stub_ids: &[],
            skip_if_ls_running,
        },
        language_server_running_override,
    )
}

/// Full-control variant of [`reconcile_antigravity_mirrored_summaries_full`] accepting explicit
/// [`AdapterEnv`], Desktop/CLI/projects directories, and optional `language_server_running_override`.
pub fn reconcile_antigravity_mirrored_summaries_full_with_options(
    env: &AdapterEnv,
    base_dir: &Path,
    cli_dir: &Path,
    projects_dir: &Path,
    input: &AntigravityReconcileInput<'_>,
    language_server_running_override: Option<bool>,
) -> Result<AntigravityProtoReconcileReport, AdapterError> {
    if env.is_tcc_protected(base_dir) {
        return Err(AdapterError::TccProtectedPath {
            path: base_dir.display().to_string(),
        });
    }

    let language_server_running = language_server_running_override
        .unwrap_or_else(|| detect_running_antigravity_language_server(env, base_dir, None).0);

    let mut unique_ids: Vec<String> = Vec::with_capacity(input.conversation_ids.len());
    let mut seen_ids: HashSet<String> = HashSet::with_capacity(input.conversation_ids.len());
    for raw_id in input.conversation_ids {
        let Ok(safe_id) = sanitize_safe_id(raw_id) else {
            continue;
        };
        if seen_ids.insert(safe_id.clone()) {
            unique_ids.push(safe_id);
        }
    }

    let mut report = AntigravityProtoReconcileReport {
        checked: 0,
        reinjected: 0,
        project_ids_repaired: 0,
        cli_clobbers_healed: 0,
        empty_stubs_quarantined: 0,
        language_server_running,
    };

    if unique_ids.is_empty() {
        return Ok(report);
    }

    // 1. Quarantine Huma-created duplicate CLI `.db`/`.pb` copies of Desktop Antigravity sessions
    //    BEFORE Antigravity LS restarts so LS cannot re-import & re-clobber Desktop rows on reboot.
    let desktop_id_set: HashSet<&str> = unique_ids.iter().map(String::as_str).collect();
    quarantine_huma_cli_duplicates(
        env,
        base_dir,
        cli_dir,
        &desktop_id_set,
        input.huma_mirrored_cli_ids,
    )?;

    // 1b. When `language_server` is not running (or caller opted out of skipping), safely
    //     quarantine verified 0-step empty SQLite `.db` Huma-mirrored stubs and prune them from
    //     `conversation_summaries.db` + `agyhub_summaries_proto.pb` `f1`/`f2` (leaving
    //     `auto_mirror_records` intact so they are never re-mirrored).
    if !input.skip_if_ls_running || !language_server_running {
        let quarantined =
            quarantine_empty_desktop_stubs(base_dir, &desktop_id_set, input.empty_stub_ids)?;
        if !quarantined.is_empty() {
            report.empty_stubs_quarantined = quarantined.len();
            let quarantined_set: HashSet<String> = quarantined.into_iter().collect();
            unique_ids.retain(|id| !quarantined_set.contains(id));
            if unique_ids.is_empty() {
                return Ok(report);
            }
        }
    }

    let summaries_db_path = base_dir.join("conversation_summaries.db");
    if !summaries_db_path.is_file() {
        return Ok(report);
    }

    let mut found_rows: Vec<ReconcileSummaryRow> = Vec::new();
    let has_raw_summary_col: bool;
    let has_project_id_col: bool;
    let has_source_col: bool;
    let has_title_col: bool;
    let has_workspace_uris_col: bool;
    let has_app_data_dir_col: bool;
    {
        let conn = Connection::open_with_flags(
            &summaries_db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let _ = conn.busy_timeout(Duration::from_millis(3000));
        let cols = list_sqlite_columns(&conn, "conversation_summaries");
        if !cols.contains("conversation_id") {
            return Ok(report);
        }
        has_raw_summary_col = cols.contains("raw_summary");
        has_project_id_col = cols.contains("project_id");
        has_source_col = cols.contains("source");
        has_title_col = cols.contains("title");
        has_workspace_uris_col = cols.contains("workspace_uris");
        has_app_data_dir_col = cols.contains("app_data_dir");

        let sel_col = |name: &str, default_expr: &str| -> String {
            if cols.contains(name) {
                format!("`{name}`")
            } else {
                default_expr.to_string()
            }
        };

        let sql = format!(
            "SELECT
                `conversation_id`,
                {title},
                {step_count},
                {last_modified_time},
                {last_user_input_time},
                {last_user_input_step_index},
                {workspace_uris},
                {status},
                {source},
                {project_id},
                {app_data_dir},
                {raw_summary}
             FROM conversation_summaries
             WHERE conversation_id = ?1
             LIMIT 1",
            title = sel_col("title", "''"),
            step_count = sel_col("step_count", "0"),
            last_modified_time = sel_col("last_modified_time", "''"),
            last_user_input_time = sel_col("last_user_input_time", "NULL"),
            last_user_input_step_index = sel_col("last_user_input_step_index", "NULL"),
            workspace_uris = sel_col("workspace_uris", "''"),
            status = sel_col("status", "''"),
            source = sel_col("source", "''"),
            project_id = sel_col("project_id", "''"),
            app_data_dir = sel_col("app_data_dir", "''"),
            raw_summary = sel_col("raw_summary", "NULL"),
        );

        let mut stmt = conn.prepare(&sql)?;
        for conv_id in &unique_ids {
            let mut rows = stmt.query([conv_id.as_str()])?;
            if let Some(row) = rows.next()? {
                let title: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
                let step_count: i64 = row.get::<_, Option<i64>>(2)?.unwrap_or(0);
                let last_mod_raw: String = row.get::<_, Option<String>>(3)?.unwrap_or_default();
                let last_user_raw: Option<String> = row.get::<_, Option<String>>(4)?;
                let last_user_step: Option<i64> = row.get::<_, Option<i64>>(5)?;
                let workspace_uris_raw: String = row.get::<_, Option<String>>(6)?.unwrap_or_default();
                let status: String = row.get::<_, Option<String>>(7)?.unwrap_or_default();
                let source: String = row.get::<_, Option<String>>(8)?.unwrap_or_default();
                let project_id: String = row.get::<_, Option<String>>(9)?.unwrap_or_default();
                let app_data_dir: String = row.get::<_, Option<String>>(10)?.unwrap_or_default();
                let raw_summary: Option<Vec<u8>> = row
                    .get::<_, Option<Vec<u8>>>(11)?
                    .filter(|b| !b.is_empty());

                let last_modified_time =
                    normalize_timestamp_str(&last_mod_raw).unwrap_or_else(now_iso);
                let last_user_input_time = last_user_raw
                    .as_deref()
                    .and_then(normalize_timestamp_str);

                found_rows.push(ReconcileSummaryRow {
                    conversation_id: conv_id.clone(),
                    title,
                    step_count: step_count.max(0) as u64,
                    last_modified_time,
                    last_user_input_time,
                    last_user_input_step_index: last_user_step,
                    workspace_uris_raw,
                    status,
                    source,
                    project_id,
                    app_data_dir,
                    raw_summary,
                    was_repaired: false,
                });
            }
        }
    }

    report.checked = found_rows.len();
    if found_rows.is_empty() {
        return Ok(report);
    }

    // 2. Heal CLI-clobbered rows (`source == "CORTEX_TRAJECTORY_SOURCE_CLI"`,
    //    `project_id == "default-cli-project"`, or `raw_summary` field #20 == 17), repair
    //    `outside-of-project`/empty `project_id` rows, and restore missing/placeholder titles
    //    from non-placeholder `title_hints`.
    let mut db_updates: Vec<ReconcileDbUpdate> = Vec::new();
    let mut repaired_project_id_count = 0usize;
    let mut healed_cli_clobber_count = 0usize;

    for row in &mut found_rows {
        let cur_source = row.source.trim();
        let cur_pid = row.project_id.trim();
        let cur_title = row.title.trim();
        let raw_has_cli_source = row
            .raw_summary
            .as_deref()
            .is_some_and(cascade_summary_has_cli_source);
        let is_cli_clobbered = cur_source == "CORTEX_TRAJECTORY_SOURCE_CLI"
            || cur_pid == "default-cli-project"
            || raw_has_cli_source;
        let needs_pid_repair =
            cur_pid.is_empty() || cur_pid == "outside-of-project" || cur_pid == "default-cli-project";
        let title_hint = input
            .title_hints
            .get(&row.conversation_id)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !is_generic_placeholder_title(s));
        let needs_title_restore = (cur_title.is_empty() || is_generic_placeholder_title(cur_title))
            && title_hint.is_some();

        if !is_cli_clobbered && !needs_pid_repair && !needs_title_restore {
            continue;
        }

        let conv_db_path = base_dir
            .join("conversations")
            .join(format!("{}.db", row.conversation_id));

        let db_ws_paths = parse_workspace_uris(Some(&row.workspace_uris_raw));
        let (recovered_ws_uris, recovered_pid) = if is_cli_clobbered || needs_pid_repair {
            read_desktop_conv_db_metadata(&conv_db_path)
        } else {
            (Vec::new(), None)
        };
        let mut recovered_ws_paths: Vec<String> = Vec::new();
        for uri in &recovered_ws_uris {
            let local = file_url_to_path(uri);
            let trimmed = local.trim();
            if !trimmed.is_empty() && !recovered_ws_paths.iter().any(|p| p == trimmed) {
                recovered_ws_paths.push(trimmed.to_string());
            }
        }

        let recovered_non_home: Vec<String> = recovered_ws_paths
            .iter()
            .filter(|p| !is_generic_home_dir_path(env, p))
            .cloned()
            .collect();
        let db_non_home: Vec<String> = db_ws_paths
            .iter()
            .filter(|p| !is_generic_home_dir_path(env, p))
            .cloned()
            .collect();

        let effective_ws_paths: Vec<String> = if !recovered_non_home.is_empty() {
            recovered_non_home.clone()
        } else if !db_non_home.is_empty() {
            db_non_home.clone()
        } else if !recovered_ws_paths.is_empty() {
            recovered_ws_paths.clone()
        } else {
            db_ws_paths.clone()
        };

        let mut pid_candidates: Vec<PathBuf> = Vec::new();
        for p in recovered_non_home.iter().chain(db_non_home.iter()) {
            let pb = PathBuf::from(p);
            if !pid_candidates.contains(&pb) {
                pid_candidates.push(pb);
            }
        }

        let new_pid = if is_cli_clobbered || needs_pid_repair {
            let resolved = resolve_antigravity_project_id_from_candidates(
                env,
                projects_dir,
                &pid_candidates,
                "outside-of-project",
            );
            if resolved != "outside-of-project" {
                resolved
            } else if let Some(ref rec_pid) = recovered_pid {
                if is_project_id_registered_in_projects_dir(env, projects_dir, rec_pid) {
                    rec_pid.clone()
                } else {
                    "outside-of-project".to_string()
                }
            } else if !is_cli_clobbered && !cur_pid.is_empty() {
                cur_pid.to_string()
            } else {
                "outside-of-project".to_string()
            }
        } else {
            cur_pid.to_string()
        };

        let pid_repaired = new_pid != cur_pid && new_pid != "outside-of-project";
        let pid_changed = new_pid != cur_pid;
        let ws_changed = !recovered_non_home.is_empty() && effective_ws_paths != db_ws_paths;
        let new_title = if needs_title_restore {
            title_hint.unwrap_or(cur_title).to_string()
        } else {
            row.title.clone()
        };
        let title_changed = needs_title_restore && new_title != row.title;

        if !is_cli_clobbered && !pid_repaired && !ws_changed && !title_changed {
            continue;
        }

        let target_workspace_uris: Vec<String> = effective_ws_paths
            .iter()
            .map(|p| path_to_file_url(&resolve_path_lexical(env, p)))
            .collect();
        let next_workspace_uris_json = if ws_changed {
            serde_json::to_string(&target_workspace_uris).ok()
        } else {
            None
        };

        let mut trajectory_id = row.conversation_id.clone();
        let mut patched_trajectory_metadata: Option<Vec<u8>> = None;

        if (is_cli_clobbered || pid_changed || ws_changed) && conv_db_path.is_file() {
            let conv_bytes =
                try_snapshot_sqlite_db_bytes(&conv_db_path).or_else(|| fs::read(&conv_db_path).ok());
            if let Some(raw_db_bytes) = conv_bytes.filter(|b| is_valid_sqlite_bytes(b)) {
                if let Ok(prepared) = prepare_patched_conversation_db_bytes(
                    &raw_db_bytes,
                    &PrepareConversationDbOptions {
                        conversation_id: &row.conversation_id,
                        workspace_uris: &target_workspace_uris,
                        project_id: &new_pid,
                        created_at_iso: Some(&row.last_modified_time),
                        force_rewrite_ids: false,
                    },
                ) {
                    if prepared.db_bytes != raw_db_bytes {
                        atomic_write_file(&conv_db_path, &prepared.db_bytes)?;
                        remove_sqlite_sidecars(&conv_db_path);
                    }
                    if let Some(tid) = prepared.trajectory_id {
                        trajectory_id = tid;
                    }
                    patched_trajectory_metadata = prepared.patched_trajectory_metadata;
                }
            }
        }

        let repaired_raw_summary = if let Some(captured) =
            row.raw_summary.as_deref().filter(|b| !b.is_empty())
        {
            patch_cascade_trajectory_summary(
                captured,
                &PatchCascadeSummaryOptions {
                    title: (!new_title.trim().is_empty()).then_some(new_title.as_str()),
                    workspace_uris: (!target_workspace_uris.is_empty())
                        .then_some(target_workspace_uris.as_slice()),
                    project_id: Some(&new_pid),
                    patched_trajectory_metadata: patched_trajectory_metadata.as_deref(),
                    status_enum: Some(1),
                    force_trajectory_id: None,
                    force_cascade_id: None,
                    strip_source_field: is_cli_clobbered,
                    force_title: title_changed,
                },
            )
            .or_else(|_| {
                synthesize_cascade_trajectory_summary(&SynthesizeCascadeSummaryInput {
                    title: &new_title,
                    step_count: row.step_count,
                    trajectory_id: &trajectory_id,
                    cascade_id: &row.conversation_id,
                    created_at_iso: &row.last_modified_time,
                    last_modified_iso: &row.last_modified_time,
                    last_user_input_iso: row.last_user_input_time.as_deref(),
                    last_user_input_step_index: row.last_user_input_step_index,
                    status: (!row.status.trim().is_empty())
                        .then_some(row.status.as_str())
                        .or(Some("CASCADE_RUN_STATUS_IDLE")),
                    workspace_uris: &target_workspace_uris,
                    project_id: &new_pid,
                    patched_trajectory_metadata: patched_trajectory_metadata.as_deref(),
                })
            })?
        } else {
            synthesize_cascade_trajectory_summary(&SynthesizeCascadeSummaryInput {
                title: &new_title,
                step_count: row.step_count,
                trajectory_id: &trajectory_id,
                cascade_id: &row.conversation_id,
                created_at_iso: &row.last_modified_time,
                last_modified_iso: &row.last_modified_time,
                last_user_input_iso: row.last_user_input_time.as_deref(),
                last_user_input_step_index: row.last_user_input_step_index,
                status: (!row.status.trim().is_empty())
                    .then_some(row.status.as_str())
                    .or(Some("CASCADE_RUN_STATUS_IDLE")),
                workspace_uris: &target_workspace_uris,
                project_id: &new_pid,
                patched_trajectory_metadata: patched_trajectory_metadata.as_deref(),
            })?
        };

        row.project_id = new_pid.clone();
        if is_cli_clobbered {
            row.source.clear();
            row.app_data_dir = "antigravity".to_string();
            healed_cli_clobber_count += 1;
        }
        if pid_repaired {
            repaired_project_id_count += 1;
        }
        if title_changed {
            row.title = new_title.clone();
        }
        if let Some(ref next_ws_json) = next_workspace_uris_json {
            row.workspace_uris_raw = next_ws_json.clone();
        }
        row.raw_summary = Some(repaired_raw_summary.clone());
        row.was_repaired = true;

        db_updates.push(ReconcileDbUpdate {
            conversation_id: row.conversation_id.clone(),
            project_id: new_pid,
            source: is_cli_clobbered.then(String::new),
            app_data_dir: is_cli_clobbered.then(|| "antigravity".to_string()),
            title: title_changed.then_some(new_title),
            workspace_uris: next_workspace_uris_json,
            raw_summary: repaired_raw_summary,
        });
    }

    if !db_updates.is_empty() {
        let _ = backup_existing_file_rate_limited(
            base_dir,
            &summaries_db_path,
            "conversation_summaries",
            ".db",
            Duration::from_secs(BACKUP_RATE_LIMIT_SECS),
        )?;
        let conn = Connection::open(&summaries_db_path)?;
        let _ = conn.busy_timeout(Duration::from_millis(3000));
        for upd in &db_updates {
            let mut set_clauses: Vec<&str> = Vec::new();
            let mut vals: Vec<SqlValue> = Vec::new();
            if has_project_id_col {
                set_clauses.push("project_id = ?");
                vals.push(SqlValue::Text(upd.project_id.clone()));
            }
            if has_source_col {
                if let Some(ref src) = upd.source {
                    set_clauses.push("source = ?");
                    vals.push(SqlValue::Text(src.clone()));
                }
            }
            if has_app_data_dir_col {
                if let Some(ref app_dir) = upd.app_data_dir {
                    set_clauses.push("app_data_dir = ?");
                    vals.push(SqlValue::Text(app_dir.clone()));
                }
            }
            if has_title_col {
                if let Some(ref title) = upd.title {
                    set_clauses.push("title = ?");
                    vals.push(SqlValue::Text(title.clone()));
                }
            }
            if has_workspace_uris_col {
                if let Some(ref ws) = upd.workspace_uris {
                    set_clauses.push("workspace_uris = ?");
                    vals.push(SqlValue::Text(ws.clone()));
                }
            }
            if has_raw_summary_col {
                set_clauses.push("raw_summary = ?");
                vals.push(SqlValue::Blob(upd.raw_summary.clone()));
            }
            if set_clauses.is_empty() {
                continue;
            }
            vals.push(SqlValue::Text(upd.conversation_id.clone()));
            let sql = format!(
                "UPDATE conversation_summaries SET {} WHERE conversation_id = ?",
                set_clauses.join(", ")
            );
            conn.execute(&sql, params_from_iter(vals))?;
        }
        report.project_ids_repaired = repaired_project_id_count;
        report.cli_clobbers_healed = healed_cli_clobber_count;
    }

    // 3. Clean Desktop mirrored entries out of `agyhub_summaries_proto.pb` field 2 (preserving all
    //    genuine CLI entries in field 2) and re-inject/update field 1 when missing, repaired, or
    //    stale (`!skip_if_ls_running || !language_server_running`).
    let proto_path = base_dir.join(DESKTOP_SUMMARIES_PROTO_FILENAME);
    let existing_proto_bytes = if proto_path.is_file() {
        fs::read(&proto_path).ok()
    } else {
        None
    };
    let existing_proto_ids: HashSet<String> = existing_proto_bytes
        .as_deref()
        .and_then(|b| list_summaries_state_conversation_ids(b).ok())
        .map(|ids| ids.into_iter().collect())
        .unwrap_or_default();
    let existing_mod_time_ids: HashSet<String> = existing_proto_bytes
        .as_deref()
        .and_then(|b| list_summaries_state_mod_time_ids(b).ok())
        .map(|ids| ids.into_iter().collect())
        .unwrap_or_default();

    let mut missing_count = 0usize;
    let mut stale_updated_count = 0usize;
    let mut rows_to_upsert: Vec<&ReconcileSummaryRow> = Vec::new();
    for row in &found_rows {
        let is_cli_entry = row.source.trim() == "CORTEX_TRAJECTORY_SOURCE_CLI"
            || row.app_data_dir.trim() == "antigravity-cli";
        let is_missing = !existing_proto_ids.contains(&row.conversation_id);
        let in_f2_needs_strip = !is_cli_entry && existing_mod_time_ids.contains(&row.conversation_id);
        if is_missing {
            missing_count += 1;
            rows_to_upsert.push(row);
        } else if row.was_repaired || in_f2_needs_strip {
            stale_updated_count += 1;
            rows_to_upsert.push(row);
        } else {
            let proto_entry_stale = existing_proto_bytes
                .as_deref()
                .and_then(|b| extract_raw_summary_from_summaries_proto(b, &row.conversation_id))
                .is_some_and(|proto_raw| {
                    if !is_cli_entry && cascade_summary_has_cli_source(&proto_raw) {
                        return true;
                    }
                    if let Some(db_raw) = row.raw_summary.as_deref().filter(|r| !r.is_empty()) {
                        if proto_raw.as_slice() != db_raw {
                            return true;
                        }
                    }
                    let db_pid = row.project_id.trim();
                    if !db_pid.is_empty() && db_pid != "outside-of-project" {
                        let proto_pid = parse_proto_fields(&proto_raw)
                            .ok()
                            .and_then(|fields| read_bytes_field(&fields, 17).map(ToOwned::to_owned))
                            .and_then(|meta| parse_proto_fields(&meta).ok())
                            .and_then(|meta_fields| read_string_field(&meta_fields, 18));
                        if proto_pid.as_deref() != Some(db_pid) {
                            return true;
                        }
                    }
                    false
                });
            if proto_entry_stale {
                stale_updated_count += 1;
                rows_to_upsert.push(row);
            }
        }
    }

    if !rows_to_upsert.is_empty() && (!input.skip_if_ls_running || !language_server_running) {
        let _ = backup_existing_file_rate_limited(
            base_dir,
            &proto_path,
            "agyhub_summaries_proto",
            ".pb",
            Duration::from_secs(BACKUP_RATE_LIMIT_SECS),
        )?;

        let mut next_proto_bytes = existing_proto_bytes.unwrap_or_default();
        for row in rows_to_upsert {
            let summary_bytes = match row.raw_summary.as_deref().filter(|b| !b.is_empty()) {
                Some(raw) => raw.to_vec(),
                None => {
                    let ws_uris: Vec<String> = parse_workspace_uris(Some(&row.workspace_uris_raw))
                        .into_iter()
                        .map(|p| path_to_file_url(&resolve_path_lexical(env, p)))
                        .collect();
                    build_final_raw_summary_bytes(&BuildFinalRawSummaryInput {
                        captured_raw_summary_bytes: None,
                        title: &row.title,
                        step_count: row.step_count,
                        trajectory_id: &row.conversation_id,
                        cascade_id: &row.conversation_id,
                        created_at_iso: &row.last_modified_time,
                        last_modified_iso: &row.last_modified_time,
                        last_user_input_iso: row.last_user_input_time.as_deref(),
                        last_user_input_step_index: row.last_user_input_step_index,
                        status: (!row.status.trim().is_empty())
                            .then_some(row.status.as_str())
                            .or(Some("CASCADE_RUN_STATUS_IDLE")),
                        workspace_uris: &ws_uris,
                        project_id: if row.project_id.trim().is_empty() {
                            "outside-of-project"
                        } else {
                            row.project_id.trim()
                        },
                        patched_trajectory_metadata: None,
                        force_rewrite_ids: false,
                    })?
                }
            };

            let is_cli_entry = row.source.trim() == "CORTEX_TRAJECTORY_SOURCE_CLI"
                || row.app_data_dir.trim() == "antigravity-cli";
            let conv_mod_sec = if is_cli_entry {
                let db_p = base_dir
                    .join("conversations")
                    .join(format!("{}.db", row.conversation_id));
                safe_stat_mtime_ms(&db_p).map(|ms| (ms / 1000).max(0) as u64)
            } else {
                None
            };

            next_proto_bytes = upsert_summaries_state_proto(
                (!next_proto_bytes.is_empty()).then_some(next_proto_bytes.as_slice()),
                &UpsertSummariesStateEntry {
                    conversation_id: &row.conversation_id,
                    raw_summary: &summary_bytes,
                    mod_time_unix_sec: conv_mod_sec,
                    include_mod_time_map: is_cli_entry,
                },
            )?;
        }

        atomic_write_file(&proto_path, &next_proto_bytes)?;
        report.reinjected = missing_count + stale_updated_count;
    }

    Ok(report)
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
        let local = file_url_to_path(&target_proj.to_string_lossy());
        let abs = resolve_path_lexical(env, local);
        target_workspace_uris.push(path_to_file_url(&abs));
    } else if let Some(ref summary) = saved_summary {
        for p in &summary.workspace_paths {
            let local = file_url_to_path(p);
            if local.trim().is_empty() {
                continue;
            }
            let abs = resolve_path_lexical(env, local);
            target_workspace_uris.push(path_to_file_url(&abs));
        }
    }
    let workspace_uris_json = if target_workspace_uris.is_empty() {
        String::new()
    } else {
        serde_json::to_string(&target_workspace_uris)?
    };

    let mut project_path_candidates: Vec<PathBuf> = Vec::new();
    if let Some(ref explicit_path) = opts.target_project_path {
        let local = file_url_to_path(&explicit_path.to_string_lossy());
        if !local.trim().is_empty() {
            project_path_candidates.push(PathBuf::from(local));
        }
    } else {
        for uri in &target_workspace_uris {
            let local = file_url_to_path(uri);
            if !local.trim().is_empty() {
                let cand = PathBuf::from(local);
                if !project_path_candidates.contains(&cand) {
                    project_path_candidates.push(cand);
                }
            }
        }
        if let Some(first_ws) = saved_summary
            .as_ref()
            .and_then(|s| s.workspace_paths.first())
        {
            let local = file_url_to_path(first_ws);
            if !local.trim().is_empty() {
                let cand = PathBuf::from(local);
                if !project_path_candidates.contains(&cand) {
                    project_path_candidates.push(cand);
                }
            }
        }
    }

    let mut resolved_project_id = "outside-of-project".to_string();
    for cand in &project_path_candidates {
        let matched = resolve_antigravity_machine_project_id(
            env,
            antigravity_dir,
            Some(cand.as_path()),
            None,
            "outside-of-project",
        );
        if matched != "outside-of-project" {
            resolved_project_id = matched;
            break;
        }
    }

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
            handoff_path: None,
            launch_command: None,
            instructions: format!(
                "[dry-run] Would restore native Antigravity .{native_kind} mirror ({} B) to {}, update {DESKTOP_SUMMARIES_PROTO_FILENAME} and conversation_summaries.db (projectId={resolved_project_id}).",
                final_conv_bytes.len(),
                target_conv_path.display()
            ),
            warnings,
        });
    }

    // 1. Rate-limited backup of conversation_summaries.db and backup of existing conversation file
    let summaries_db_path = antigravity_dir.join("conversation_summaries.db");
    let summaries_backup = backup_existing_file_rate_limited(
        antigravity_dir,
        &summaries_db_path,
        "conversation_summaries",
        ".db",
        Duration::from_secs(BACKUP_RATE_LIMIT_SECS),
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

    // 4. Restore annotations/<id>.pbtxt (never persist generic placeholder titles)
    let resolved_title = resolve_non_placeholder_native_title(
        saved_summary.as_ref().map(|s| s.title.as_str()),
        &snapshot.session.title,
    );

    let annotations_target = antigravity_dir
        .join("annotations")
        .join(format!("{conversation_id}.pbtxt"));
    if let Some(ann) = annotations_artifact
        .filter(|a| !a.bytes.is_empty() && !is_placeholder_only_annotations_pbtxt(&a.bytes))
    {
        atomic_write_file(&annotations_target, &ann.bytes)?;
    } else if !annotations_target.is_file() && !resolved_title.is_empty() {
        let title_json = serde_json::to_string(&resolved_title)?;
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

    // 6. Upsert Desktop sidebar index (`agyhub_summaries_proto.pb`) — Antigravity Desktop 2.38.0
    //    writes field 1 ONLY for Desktop entries (`include_mod_time_map = false`; field 2 is used
    //    only for CLI entries mirrored into Desktop).
    let (proto_path, proto_backup) = upsert_summaries_state_proto_file(
        antigravity_dir,
        DESKTOP_SUMMARIES_PROTO_FILENAME,
        &conversation_id,
        &final_raw_summary,
        None,
        false,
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
        handoff_path: None,
        launch_command: None,
        instructions,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tier1::antigravity::proto_wire::{
        bytes_field, encode_proto_fields, extract_raw_summary_from_summaries_proto,
        parse_proto_fields, read_bytes_field, read_string_field, string_field, varint_field,
    };
    use crate::types::HydratedBranchHead;
    use huma_core::hlc::Hlc;
    use huma_core::ids::{ContentHash, HeadId, ProjectId, SessionId};
    use huma_core::model::{
        DlpStatus, HeadStatus, Session, SessionHead, SessionVisibility, SnapshotKind,
        SnapshotObject, TurnObject, TurnStatus, TurnType,
    };
    use serde_json::json;

    fn build_minimal_conversation_db_bytes(conv_id: &str, old_project_id: &str) -> Vec<u8> {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("src.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE trajectory_meta (cascade_id TEXT, trajectory_id TEXT);
                 CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type TEXT);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO trajectory_meta (cascade_id, trajectory_id) VALUES (?1, ?1)",
                [conv_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps (idx, step_type) VALUES (0, 'USER_INPUT')",
                [],
            )
            .unwrap();
            let meta_blob = encode_proto_fields(&[
                string_field(6, conv_id),
                string_field(18, old_project_id),
                bytes_field(15, b"opaque-15".to_vec()),
            ])
            .unwrap();
            conn.execute(
                "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
                [&meta_blob],
            )
            .unwrap();
        }
        fs::read(&db_path).unwrap()
    }

    fn build_test_snapshot(
        conv_id: &str,
        title: &str,
        workspace_paths: Vec<String>,
        old_project_id: &str,
    ) -> HydratedHeadSnapshot {
        let session_id = SessionId::new_random_v7();
        let head_id = HeadId::new("pc-a", HarnessId::Antigravity, "main");
        let snap_hash = ContentHash::parse("a".repeat(64)).unwrap();
        let created_at = "2026-12-05T08:00:00Z".to_string();
        let zero_hlc = Hlc::zero([0u8; 8]);

        let db_bytes = build_minimal_conversation_db_bytes(conv_id, old_project_id);
        let summary_row = AntigravitySummaryRow {
            conversation_id: conv_id.to_string(),
            title: title.to_string(),
            preview: "test preview".to_string(),
            step_count: 1,
            last_modified_time: created_at.clone(),
            workspace_paths,
            status: "CASCADE_RUN_STATUS_IDLE".to_string(),
            project_id: old_project_id.to_string(),
            parent_conversation_id: String::new(),
            nesting_depth: 0,
            source: Some(String::new()),
            agent_name: Some(String::new()),
            last_user_input_time: Some(created_at.clone()),
            last_user_input_step_index: Some(0),
            app_data_dir: Some("antigravity".to_string()),
            group_id: Some(String::new()),
        };

        let raw_summary = encode_proto_fields(&[
            string_field(1, title),
            varint_field(2, 1),
            string_field(4, conv_id),
            varint_field(5, 1),
            bytes_field(
                17,
                encode_proto_fields(&[
                    string_field(6, conv_id),
                    string_field(18, old_project_id),
                ])
                .unwrap(),
            ),
        ])
        .unwrap();

        let session = Session {
            session_id,
            org_id: huma_core::ids::OrgId::local(),
            project_id: ProjectId::new("git-1111222233334444").unwrap(),
            display_slug: conv_id.to_string(),
            title: title.to_string(),
            title_hlc: zero_hlc,
            origin_harness: HarnessId::Antigravity,
            origin_conversation_id: Some(conv_id.to_string()),
            origin_device_id: "pc-a".to_string(),
            visibility: SessionVisibility::Private,
            visibility_hlc: zero_hlc,
            archived: false,
            archived_hlc: zero_hlc,
            created_at: created_at.clone(),
            updated_hlc: zero_hlc,
        };
        let head = SessionHead {
            session_id,
            head_id: head_id.clone(),
            owner_device_id: "pc-a".to_string(),
            owner_actor_id: None,
            harness: HarnessId::Antigravity,
            source_conversation_id: Some(conv_id.to_string()),
            head_snapshot_hash: Some(snap_hash.clone()),
            tip_turn_hash: None,
            forked_from: None,
            status: HeadStatus::Active,
            turn_count: 1,
            artifact_count: 3,
            has_native_mirror: true,
            native_mirror_hydrated: true,
            native_mirror_redacted: false,
            last_turn_at: Some(created_at.clone()),
            updated_hlc: zero_hlc,
        };
        let snapshot = SnapshotObject {
            snapshot_hash: snap_hash,
            session_id,
            head_id,
            parent_snapshot_hash: None,
            tip_turn_hash: None,
            snapshot_kind: SnapshotKind::HeadLatest,
            checkpoint_name: None,
            context_blob_sha256: None,
            artifacts: Vec::new(),
            pack_hash: None,
            created_at: created_at.clone(),
            hlc: zero_hlc,
        };
        let turn = TurnObject {
            turn_hash: ContentHash::parse("b".repeat(64)).unwrap(),
            session_id,
            parent_turn_ids: Vec::new(),
            seq_hint: 0,
            step_index: Some(0),
            role: TurnRole::User,
            turn_type: TurnType::Message,
            source_harness: HarnessId::Antigravity,
            source_device: "pc-a".to_string(),
            model: None,
            status: TurnStatus::Completed,
            code_provenance: None,
            usage: None,
            content: "hello antigravity".to_string(),
            thinking: None,
            tool_calls: Vec::new(),
            pack_hash: None,
            dlp_redactions: 0,
            created_at,
            hlc: zero_hlc,
            metadata: None,
        };

        let dummy_hash = ContentHash::parse("c".repeat(64)).unwrap();
        HydratedHeadSnapshot {
            session,
            head,
            snapshot,
            turns: vec![turn],
            artifacts: vec![
                HydratedArtifact {
                    relative_path: ANTIGRAVITY_NATIVE_DB_KEY.to_string(),
                    artifact_kind: ArtifactKind::NativeMirror,
                    content_sha256: dummy_hash.clone(),
                    bytes: db_bytes,
                    mime_type: Some("application/vnd.sqlite3".to_string()),
                    dlp_status: DlpStatus::Clean,
                },
                HydratedArtifact {
                    relative_path: ANTIGRAVITY_NATIVE_SUMMARY_KEY.to_string(),
                    artifact_kind: ArtifactKind::NativeMirror,
                    content_sha256: dummy_hash.clone(),
                    bytes: serde_json::to_vec(&summary_row).unwrap(),
                    mime_type: Some("application/json".to_string()),
                    dlp_status: DlpStatus::Clean,
                },
                HydratedArtifact {
                    relative_path: ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY.to_string(),
                    artifact_kind: ArtifactKind::NativeMirror,
                    content_sha256: dummy_hash,
                    bytes: raw_summary,
                    mime_type: Some("application/x-protobuf".to_string()),
                    dlp_status: DlpStatus::Clean,
                },
            ],
            context_markdown: Some("# context\n".to_string()),
            extra_heads: Vec::<HydratedBranchHead>::new(),
        }
    }

    fn write_project_json(projects_dir: &Path, filename: &str, project_id: &str, folder_uri: &str) {
        fs::create_dir_all(projects_dir).unwrap();
        fs::write(
            projects_dir.join(filename),
            serde_json::to_string_pretty(&json!({
                "id": project_id,
                "projectResources": {
                    "resources": [
                        { "gitFolder": { "folderUri": folder_uri } }
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn rc6_remaps_project_id_when_target_project_path_is_none_and_skips_handoff_and_field2() {
        let tmp = TempDir::new().unwrap();
        let env = AdapterEnv::with_home(tmp.path());
        let agy_dir = tmp.path().join(".gemini/antigravity");
        let projects_dir = tmp.path().join(".gemini/config/projects");
        let local_mmp = tmp.path().join("code/my mmp");
        fs::create_dir_all(&agy_dir).unwrap();
        fs::create_dir_all(&local_mmp).unwrap();

        let machine_b_uuid = "1b1a8a71-44ae-404d-b7bc-fc5f94fd8695";
        write_project_json(
            &projects_dir,
            "mmp.json",
            machine_b_uuid,
            &path_to_file_url(&local_mmp),
        );

        // Case 1: `opts.target_project_path` is `None`, while `saved_summary.workspace_paths`
        // contains a percent-encoded `file://` URI matching Machine B's project!
        let conv_id = "f36796d1-1111-2222-3333-444455556666";
        let snap = build_test_snapshot(
            conv_id,
            "RC6 Workspace URI Session",
            vec![path_to_file_url(&local_mmp)],
            "machine-a-orphan-uuid",
        );

        let res = restore_antigravity_native_mirror(
            &env,
            &agy_dir,
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: None,
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .unwrap();

        // Hygiene: Native restore MUST NOT emit a handoff markdown file!
        assert!(res.handoff_path.is_none());

        // Verify `conversation_summaries.db` has Machine B's real project_id + consistent `raw_summary`!
        let (db_pid, db_raw_summary): (String, Vec<u8>) = {
            let conn = Connection::open(agy_dir.join("conversation_summaries.db")).unwrap();
            conn.query_row(
                "SELECT project_id, raw_summary FROM conversation_summaries WHERE conversation_id = ?1",
                [conv_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(db_pid, machine_b_uuid);
        let sum_fields = parse_proto_fields(&db_raw_summary).unwrap();
        let sum_meta = parse_proto_fields(read_bytes_field(&sum_fields, 17).unwrap()).unwrap();
        assert_eq!(
            read_string_field(&sum_meta, 18).as_deref(),
            Some(machine_b_uuid)
        );

        // Verify `conversations/<id>.db` (`trajectory_metadata_blob.f18`) has Machine B's real project_id!
        let conv_db_meta: Vec<u8> = {
            let conn =
                Connection::open(agy_dir.join("conversations").join(format!("{conv_id}.db")))
                    .unwrap();
            conn.query_row(
                "SELECT data FROM trajectory_metadata_blob WHERE id = 'main'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let conv_meta_fields = parse_proto_fields(&conv_db_meta).unwrap();
        assert_eq!(
            read_string_field(&conv_meta_fields, 18).as_deref(),
            Some(machine_b_uuid)
        );

        // Verify `agyhub_summaries_proto.pb` contains field 1 entry with remapped project_id AND
        // 0 Desktop entries in field 2 (matching Antigravity Desktop 2.38.0)!
        let proto_bytes = fs::read(agy_dir.join(DESKTOP_SUMMARIES_PROTO_FILENAME)).unwrap();
        let top_fields = parse_proto_fields(&proto_bytes).unwrap();
        assert!(
            !top_fields.iter().any(|f| f.field_number == 2),
            "Desktop entries MUST NOT be written into field 2 of agyhub_summaries_proto.pb"
        );
        let proto_raw = extract_raw_summary_from_summaries_proto(&proto_bytes, conv_id).unwrap();
        let proto_sum_fields = parse_proto_fields(&proto_raw).unwrap();
        let proto_meta =
            parse_proto_fields(read_bytes_field(&proto_sum_fields, 17).unwrap()).unwrap();
        assert_eq!(
            read_string_field(&proto_meta, 18).as_deref(),
            Some(machine_b_uuid)
        );

        // Case 2: Unambiguous basename fallback (Machine A path `/Users/alice/work/my mmp` does
        // not exist on Machine B, but Machine B has exactly 1 project named `my mmp`).
        assert_eq!(
            resolve_antigravity_machine_project_id(
                &env,
                &agy_dir,
                Some(Path::new("/Users/alice/work/my mmp")),
                None,
                "outside-of-project",
            ),
            machine_b_uuid
        );

        // Case 3: Ambiguous basename (2 distinct Machine B projects with same folder basename)
        // MUST safely fall back to `"outside-of-project"`.
        let other_mmp = tmp.path().join("other/my mmp");
        fs::create_dir_all(&other_mmp).unwrap();
        write_project_json(
            &projects_dir,
            "mmp-2.json",
            "22222222-44ae-404d-b7bc-fc5f94fd8695",
            &path_to_file_url(&other_mmp),
        );
        assert_eq!(
            resolve_antigravity_machine_project_id(
                &env,
                &agy_dir,
                Some(Path::new("/Users/alice/work/my mmp")),
                None,
                "outside-of-project",
            ),
            "outside-of-project"
        );
    }

    #[test]
    fn rc2_reconciler_repairs_outside_of_project_and_reinjects_wiped_proto_entry() {
        let tmp = TempDir::new().unwrap();
        let agy_dir = tmp.path().join(".gemini/antigravity");
        let projects_dir = tmp.path().join(".gemini/config/projects");
        let local_mmp = tmp.path().join("code/mmp");
        fs::create_dir_all(&agy_dir).unwrap();
        fs::create_dir_all(&local_mmp).unwrap();

        let real_project_uuid = "1b1a8a71-44ae-404d-b7bc-fc5f94fd8695";
        write_project_json(
            &projects_dir,
            "mmp.json",
            real_project_uuid,
            &path_to_file_url(&local_mmp),
        );

        let conv_id = "f5a1e67c-aaaa-bbbb-cccc-111122223333";
        let conv_db_bytes = build_minimal_conversation_db_bytes(conv_id, "outside-of-project");
        let conv_db_path = agy_dir.join("conversations").join(format!("{conv_id}.db"));
        atomic_write_file(&conv_db_path, &conv_db_bytes).unwrap();

        let bad_raw_summary = encode_proto_fields(&[
            string_field(1, "Wiped & Misfiled Session"),
            varint_field(2, 5),
            string_field(4, conv_id),
            varint_field(5, 1),
            bytes_field(
                17,
                encode_proto_fields(&[
                    string_field(6, conv_id),
                    string_field(18, "outside-of-project"),
                ])
                .unwrap(),
            ),
        ])
        .unwrap();

        let ws_uris_json = serde_json::to_string(&vec![path_to_file_url(&local_mmp)]).unwrap();
        upsert_conversation_summary_row(
            &agy_dir.join("conversation_summaries.db"),
            &UpsertConversationSummaryRowInput {
                conversation_id: conv_id,
                title: "Wiped & Misfiled Session",
                preview: "hello",
                step_count: 5,
                last_modified_time: "2026-12-05T09:04:48Z",
                last_user_input_time: Some("2026-12-05T09:04:48Z"),
                last_user_input_step_index: Some(4),
                workspace_uris: &ws_uris_json,
                status: "CASCADE_RUN_STATUS_IDLE",
                source: "",
                project_id: "outside-of-project",
                agent_name: "",
                parent_conversation_id: "",
                nesting_depth: 0,
                app_data_dir: "antigravity",
                raw_summary: &bad_raw_summary,
                group_id: "",
            },
        )
        .unwrap();

        // Simulate `language_server` flushing RAM and wiping `conv_id` from `agyhub_summaries_proto.pb`,
        // leaving only an unrelated sibling conversation!
        let sibling_summary = encode_proto_fields(&[string_field(1, "Native Sibling")]).unwrap();
        let wiped_proto = upsert_summaries_state_proto(
            None,
            &UpsertSummariesStateEntry {
                conversation_id: "native-sibling-001",
                raw_summary: &sibling_summary,
                mod_time_unix_sec: None,
                include_mod_time_map: false,
            },
        )
        .unwrap();
        fs::write(agy_dir.join(DESKTOP_SUMMARIES_PROTO_FILENAME), &wiped_proto).unwrap();

        // 1. When `language_server` IS running and `skip_if_ls_running = true`, do NOT touch
        //    `agyhub_summaries_proto.pb` (so `reinjected == 0`, `language_server_running == true`).
        let env = AdapterEnv::with_home(tmp.path());
        let skipped_rep = reconcile_antigravity_mirrored_summaries_with_options(
            &env,
            &agy_dir,
            &projects_dir,
            &[conv_id.to_string()],
            true,
            Some(true),
        )
        .unwrap();
        assert_eq!(skipped_rep.checked, 1);
        assert_eq!(skipped_rep.project_ids_repaired, 1);
        assert_eq!(skipped_rep.reinjected, 0);
        assert!(skipped_rep.language_server_running);
        let proto_while_running =
            fs::read(agy_dir.join(DESKTOP_SUMMARIES_PROTO_FILENAME)).unwrap();
        assert_eq!(
            list_summaries_state_conversation_ids(&proto_while_running).unwrap(),
            vec!["native-sibling-001".to_string()]
        );

        // Reset DB row back to `outside-of-project` to test the full `_in_dir` happy path end-to-end!
        {
            let conn = Connection::open(agy_dir.join("conversation_summaries.db")).unwrap();
            conn.execute(
                "UPDATE conversation_summaries SET project_id = 'outside-of-project', raw_summary = ?1 WHERE conversation_id = ?2",
                rusqlite::params![&bad_raw_summary, conv_id],
            )
            .unwrap();
        }
        atomic_write_file(&conv_db_path, &conv_db_bytes).unwrap();

        // 2. Run `reconcile_antigravity_mirrored_summaries_in_dir` (language_server stopped):
        //    MUST repair `outside-of-project` -> `real_project_uuid` AND re-inject `conv_id`!
        let rep = reconcile_antigravity_mirrored_summaries_in_dir(
            &agy_dir,
            &projects_dir,
            &[conv_id.to_string()],
            true,
        )
        .unwrap();
        assert_eq!(rep.checked, 1);
        assert_eq!(rep.project_ids_repaired, 1);
        assert_eq!(rep.reinjected, 1);
        assert!(!rep.language_server_running);

        // Verify `conversation_summaries.db` updated
        let (db_pid, db_raw): (String, Vec<u8>) = {
            let conn = Connection::open(agy_dir.join("conversation_summaries.db")).unwrap();
            conn.query_row(
                "SELECT project_id, raw_summary FROM conversation_summaries WHERE conversation_id = ?1",
                [conv_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(db_pid, real_project_uuid);
        let db_sum_meta = parse_proto_fields(
            read_bytes_field(&parse_proto_fields(&db_raw).unwrap(), 17).unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_string_field(&db_sum_meta, 18).as_deref(),
            Some(real_project_uuid)
        );

        // Verify `conversations/<id>.db` metadata blob updated
        let conv_meta_blob: Vec<u8> = {
            let conn = Connection::open(&conv_db_path).unwrap();
            conn.query_row(
                "SELECT data FROM trajectory_metadata_blob WHERE id = 'main'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            read_string_field(&parse_proto_fields(&conv_meta_blob).unwrap(), 18).as_deref(),
            Some(real_project_uuid)
        );

        // Verify `agyhub_summaries_proto.pb` has BOTH sibling AND re-injected `conv_id` with repaired project_id!
        let proto_after = fs::read(agy_dir.join(DESKTOP_SUMMARIES_PROTO_FILENAME)).unwrap();
        let ids_after = list_summaries_state_conversation_ids(&proto_after).unwrap();
        assert!(ids_after.contains(&"native-sibling-001".to_string()));
        assert!(ids_after.contains(&conv_id.to_string()));
        let reinjected_raw =
            extract_raw_summary_from_summaries_proto(&proto_after, conv_id).unwrap();
        let reinjected_meta = parse_proto_fields(
            read_bytes_field(&parse_proto_fields(&reinjected_raw).unwrap(), 17).unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_string_field(&reinjected_meta, 18).as_deref(),
            Some(real_project_uuid)
        );

        // Running reconciler a second time is a no-op (0 repaired, 0 reinjected).
        let rep2 = reconcile_antigravity_mirrored_summaries_in_dir(
            &agy_dir,
            &projects_dir,
            &[conv_id.to_string()],
            true,
        )
        .unwrap();
        assert_eq!(rep2.checked, 1);
        assert_eq!(rep2.project_ids_repaired, 0);
        assert_eq!(rep2.reinjected, 0);

        // 3. Deferred post-LS-exit stale proto edge case: SQLite already holds repaired
        //    `real_project_uuid` (e.g., repaired while LS was running), while `agyhub_summaries_proto.pb`
        //    still contains `conv_id` with stale `outside-of-project` raw bytes (LS exited without
        //    wiping the entry). Post-LS-exit reconcile MUST detect the stale proto entry and update it!
        let stale_proto = upsert_summaries_state_proto(
            Some(&wiped_proto),
            &UpsertSummariesStateEntry {
                conversation_id: conv_id,
                raw_summary: &bad_raw_summary,
                mod_time_unix_sec: None,
                include_mod_time_map: false,
            },
        )
        .unwrap();
        fs::write(agy_dir.join(DESKTOP_SUMMARIES_PROTO_FILENAME), &stale_proto).unwrap();

        let rep3 = reconcile_antigravity_mirrored_summaries_in_dir(
            &agy_dir,
            &projects_dir,
            &[conv_id.to_string()],
            true,
        )
        .unwrap();
        assert_eq!(rep3.checked, 1);
        assert_eq!(rep3.project_ids_repaired, 0);
        assert_eq!(rep3.reinjected, 1);
        let updated_proto = fs::read(agy_dir.join(DESKTOP_SUMMARIES_PROTO_FILENAME)).unwrap();
        let updated_raw =
            extract_raw_summary_from_summaries_proto(&updated_proto, conv_id).unwrap();
        let updated_meta = parse_proto_fields(
            read_bytes_field(&parse_proto_fields(&updated_raw).unwrap(), 17).unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_string_field(&updated_meta, 18).as_deref(),
            Some(real_project_uuid)
        );
    }

    #[test]
    fn hygiene_rate_limits_backups_to_one_set_across_10_consecutive_restores() {
        let tmp = TempDir::new().unwrap();
        let env = AdapterEnv::with_home(tmp.path());
        let agy_dir = tmp.path().join(".gemini/antigravity");
        fs::create_dir_all(&agy_dir).unwrap();

        // Seed existing `conversation_summaries.db` and `agyhub_summaries_proto.pb` so the first
        // restore creates the initial backup set, and restores 2..=10 hit the 10-minute rate limit!
        upsert_conversation_summary_row(
            &agy_dir.join("conversation_summaries.db"),
            &UpsertConversationSummaryRowInput {
                conversation_id: "seed-existing-0",
                title: "Seed",
                preview: "seed",
                step_count: 1,
                last_modified_time: "2026-12-05T07:00:00Z",
                last_user_input_time: None,
                last_user_input_step_index: None,
                workspace_uris: "",
                status: "CASCADE_RUN_STATUS_IDLE",
                source: "",
                project_id: "outside-of-project",
                agent_name: "",
                parent_conversation_id: "",
                nesting_depth: 0,
                app_data_dir: "antigravity",
                raw_summary: &encode_proto_fields(&[string_field(1, "Seed")]).unwrap(),
                group_id: "",
            },
        )
        .unwrap();
        let seed_proto = upsert_summaries_state_proto(
            None,
            &UpsertSummariesStateEntry {
                conversation_id: "seed-existing-0",
                raw_summary: &encode_proto_fields(&[string_field(1, "Seed")]).unwrap(),
                mod_time_unix_sec: None,
                include_mod_time_map: false,
            },
        )
        .unwrap();
        fs::write(agy_dir.join(DESKTOP_SUMMARIES_PROTO_FILENAME), &seed_proto).unwrap();

        for idx in 0..10usize {
            let conv_id = format!("conv-rate-limit-{idx:02}");
            let snap = build_test_snapshot(
                &conv_id,
                &format!("Rate Limit Restore #{idx}"),
                Vec::new(),
                "outside-of-project",
            );
            let res = restore_antigravity_native_mirror(
                &env,
                &agy_dir,
                &snap,
                &RestoreOptions {
                    env: Some(env.clone()),
                    mode: RestoreMode::Native,
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(res.handoff_path.is_none());
            if idx == 0 {
                assert!(
                    res.backup_path.is_some(),
                    "first restore must create initial backup"
                );
            }
        }

        let backups_dir = agy_dir.join(".huma-backups");
        let backup_names: Vec<String> = fs::read_dir(&backups_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let db_backups: Vec<&String> = backup_names
            .iter()
            .filter(|n| n.starts_with("conversation_summaries.") && n.ends_with(".db"))
            .collect();
        let proto_backups: Vec<&String> = backup_names
            .iter()
            .filter(|n| n.starts_with("agyhub_summaries_proto.") && n.ends_with(".pb"))
            .collect();

        assert_eq!(
            db_backups.len(),
            1,
            "10 restores in a row must create only 1 conversation_summaries.db backup, got {db_backups:?}"
        );
        assert_eq!(
            proto_backups.len(),
            1,
            "10 restores in a row must create only 1 agyhub_summaries_proto.pb backup, got {proto_backups:?}"
        );
    }

    #[test]
    fn v231_reconciler_heals_cli_auto_import_clobber_strips_f2_and_quarantines_duplicate_cli_db() {
        use crate::tier1::antigravity::proto_wire::{
            build_workspace_message, read_varint_field, CORTEX_TRAJECTORY_SOURCE_CLI_ENUM,
        };

        let tmp = TempDir::new().unwrap();
        let agy_dir = tmp.path().join(".gemini/antigravity");
        let cli_dir = tmp.path().join(".gemini/antigravity-cli");
        let projects_dir = tmp.path().join(".gemini/config/projects");
        let local_huma = tmp.path().join("code/huma");
        fs::create_dir_all(agy_dir.join("conversations")).unwrap();
        fs::create_dir_all(cli_dir.join("conversations")).unwrap();
        fs::create_dir_all(&local_huma).unwrap();

        let huma_uuid = "2736b478-60f6-42b0-9763-133a4062d095";
        let huma_uri = path_to_file_url(&local_huma);
        write_project_json(&projects_dir, "huma.json", huma_uuid, &huma_uri);

        // Simulate exact live clobber (`23ff7628`/`f36796d1`):
        // - Desktop `conversations/<id>.db` still holds un-clobbered `workspace_uris = [huma_uri]`
        // - `conversation_summaries.db` was clobbered by LS CLI auto-import:
        //   `source = "CORTEX_TRAJECTORY_SOURCE_CLI"`, `project_id = "default-cli-project"`,
        //   `title = ""`, `workspace_uris = ["file:///Users/jonty"]`, `raw_summary` with `f20 = 17`
        //   and `f17.f18 = "default-cli-project"` and no `f15`
        // - `agyhub_summaries_proto.pb` has `clobbered_id` in BOTH field 1 and field 2 (`in_f2 = true`)
        // - `antigravity-cli/conversations/<clobbered_id>.db` (+ `-wal`) exists as Huma-created dup
        // - `antigravity-cli/conversations/<genuine_cli_id>.db` exists as an unrelated genuine CLI session!
        let clobbered_id = "23ff7628-aaaa-bbbb-cccc-111122223333";
        let genuine_cli_id = "99999999-aaaa-bbbb-cccc-444455556666";
        let real_title = "Implement Antigravity Native Sync v2.3";

        let desktop_db_path = agy_dir
            .join("conversations")
            .join(format!("{clobbered_id}.db"));
        {
            let conn = Connection::open(&desktop_db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE trajectory_meta (cascade_id TEXT, trajectory_id TEXT);
                 CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type TEXT);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO trajectory_meta (cascade_id, trajectory_id) VALUES (?1, ?1)",
                [clobbered_id],
            )
            .unwrap();
            conn.execute("INSERT INTO steps (idx, step_type) VALUES (0, 'USER_INPUT')", [])
                .unwrap();
            let intact_meta = encode_proto_fields(&[
                bytes_field(1, build_workspace_message(&huma_uri)),
                string_field(6, clobbered_id),
                string_field(7, &huma_uri),
                string_field(18, "outside-of-project"),
                bytes_field(15, b"opaque-desktop-blob".to_vec()),
            ])
            .unwrap();
            conn.execute(
                "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
                [&intact_meta],
            )
            .unwrap();
        }

        // Duplicate CLI `.db` + `-wal` (Huma-mirrored) AND unrelated genuine CLI `.db`
        let dup_cli_db = cli_dir
            .join("conversations")
            .join(format!("{clobbered_id}.db"));
        let dup_cli_wal = append_path_suffix(&dup_cli_db, "-wal");
        fs::write(&dup_cli_db, b"huma-duplicate-cli-db").unwrap();
        fs::write(&dup_cli_wal, b"huma-duplicate-cli-wal").unwrap();
        let genuine_cli_db = cli_dir
            .join("conversations")
            .join(format!("{genuine_cli_id}.db"));
        fs::write(&genuine_cli_db, b"genuine-cli-db-keep-me").unwrap();

        let clobbered_raw = encode_proto_fields(&[
            string_field(1, ""),
            varint_field(2, 1667),
            string_field(4, clobbered_id),
            varint_field(5, 1),
            bytes_field(9, build_workspace_message("file:///Users/jonty")),
            bytes_field(
                17,
                encode_proto_fields(&[
                    bytes_field(1, build_workspace_message("file:///Users/jonty")),
                    string_field(6, clobbered_id),
                    string_field(7, "file:///Users/jonty"),
                    string_field(18, "default-cli-project"),
                ])
                .unwrap(),
            ),
            varint_field(20, CORTEX_TRAJECTORY_SOURCE_CLI_ENUM),
            varint_field(22, 42),
        ])
        .unwrap();

        upsert_conversation_summary_row(
            &agy_dir.join("conversation_summaries.db"),
            &UpsertConversationSummaryRowInput {
                conversation_id: clobbered_id,
                title: "",
                preview: "sync preview",
                step_count: 1667,
                last_modified_time: "2026-12-05T09:15:50Z",
                last_user_input_time: Some("2026-12-05T09:15:50Z"),
                last_user_input_step_index: Some(1660),
                workspace_uris: r#"["file:///Users/jonty"]"#,
                status: "CASCADE_RUN_STATUS_IDLE",
                source: "CORTEX_TRAJECTORY_SOURCE_CLI",
                project_id: "default-cli-project",
                agent_name: "",
                parent_conversation_id: "",
                nesting_depth: 0,
                app_data_dir: "antigravity-cli",
                raw_summary: &clobbered_raw,
                group_id: "",
            },
        )
        .unwrap();

        let genuine_cli_raw = encode_proto_fields(&[
            string_field(1, "Genuine CLI Session"),
            varint_field(20, CORTEX_TRAJECTORY_SOURCE_CLI_ENUM),
        ])
        .unwrap();
        let proto_with_cli = upsert_summaries_state_proto(
            None,
            &UpsertSummariesStateEntry {
                conversation_id: genuine_cli_id,
                raw_summary: &genuine_cli_raw,
                mod_time_unix_sec: Some(1_764_925_000),
                include_mod_time_map: true,
            },
        )
        .unwrap();
        let clobbered_proto = upsert_summaries_state_proto(
            Some(&proto_with_cli),
            &UpsertSummariesStateEntry {
                conversation_id: clobbered_id,
                raw_summary: &clobbered_raw,
                mod_time_unix_sec: Some(1_764_926_577),
                include_mod_time_map: true,
            },
        )
        .unwrap();
        fs::write(
            agy_dir.join(DESKTOP_SUMMARIES_PROTO_FILENAME),
            &clobbered_proto,
        )
        .unwrap();

        let mut title_hints = HashMap::new();
        title_hints.insert(clobbered_id.to_string(), real_title.to_string());

        let rep = reconcile_antigravity_mirrored_summaries_full_in_dirs(
            &agy_dir,
            &cli_dir,
            &projects_dir,
            &AntigravityReconcileInput {
                conversation_ids: &[clobbered_id.to_string()],
                title_hints: &title_hints,
                huma_mirrored_cli_ids: &[clobbered_id.to_string()],
                empty_stub_ids: &[],
                skip_if_ls_running: true,
            },
        )
        .unwrap();

        assert_eq!(rep.checked, 1);
        assert_eq!(rep.cli_clobbers_healed, 1);
        assert_eq!(rep.project_ids_repaired, 1);
        assert_eq!(rep.reinjected, 1);
        assert!(!rep.language_server_running);

        // 1. Duplicate CLI `.db` & `-wal` quarantined (moved, NOT deleted); genuine CLI `.db` untouched!
        assert!(!dup_cli_db.exists());
        assert!(!dup_cli_wal.exists());
        let quarantine_dir = agy_dir.join(".huma-backups/cli-clobber-quarantine");
        assert_eq!(
            fs::read(quarantine_dir.join(format!("{clobbered_id}.db"))).unwrap(),
            b"huma-duplicate-cli-db"
        );
        assert_eq!(
            fs::read(quarantine_dir.join(format!("{clobbered_id}.db-wal"))).unwrap(),
            b"huma-duplicate-cli-wal"
        );
        assert_eq!(fs::read(&genuine_cli_db).unwrap(), b"genuine-cli-db-keep-me");

        // 2. `conversation_summaries.db` fully healed
        let (db_source, db_pid, db_title, db_ws, db_app_dir, db_raw): (
            String,
            String,
            String,
            String,
            String,
            Vec<u8>,
        ) = {
            let conn = Connection::open(agy_dir.join("conversation_summaries.db")).unwrap();
            conn.query_row(
                "SELECT source, project_id, title, workspace_uris, app_data_dir, raw_summary
                 FROM conversation_summaries WHERE conversation_id = ?1",
                [clobbered_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap()
        };
        assert_eq!(db_source, "");
        assert_eq!(db_pid, huma_uuid);
        assert_eq!(db_title, real_title);
        assert_eq!(db_app_dir, "antigravity");
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&db_ws).unwrap(),
            vec![huma_uri.clone()]
        );

        let sum_fields = parse_proto_fields(&db_raw).unwrap();
        assert_eq!(read_string_field(&sum_fields, 1).as_deref(), Some(real_title));
        assert!(
            read_varint_field(&sum_fields, 20).is_none(),
            "field 20 (CORTEX_TRAJECTORY_SOURCE_CLI) must be stripped from raw_summary"
        );
        assert_eq!(read_varint_field(&sum_fields, 22), Some(42));
        let f15 = parse_proto_fields(read_bytes_field(&sum_fields, 15).unwrap()).unwrap();
        assert_eq!(read_string_field(&f15, 1).as_deref(), Some(real_title));
        let f17 = parse_proto_fields(read_bytes_field(&sum_fields, 17).unwrap()).unwrap();
        assert_eq!(read_string_field(&f17, 18).as_deref(), Some(huma_uuid));

        // 3. Desktop `conversations/<id>.db` metadata updated & opaque f15 preserved
        let conv_meta_blob: Vec<u8> = {
            let conn = Connection::open(&desktop_db_path).unwrap();
            conn.query_row(
                "SELECT data FROM trajectory_metadata_blob WHERE id = 'main'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let conv_meta_fields = parse_proto_fields(&conv_meta_blob).unwrap();
        assert_eq!(
            read_string_field(&conv_meta_fields, 18).as_deref(),
            Some(huma_uuid)
        );
        assert_eq!(
            read_bytes_field(&conv_meta_fields, 15),
            Some(b"opaque-desktop-blob".as_slice())
        );

        // 4. `agyhub_summaries_proto.pb`: clobbered_id in f1, NOT in f2; genuine_cli_id in BOTH f1 and f2!
        let proto_after = fs::read(agy_dir.join(DESKTOP_SUMMARIES_PROTO_FILENAME)).unwrap();
        let f1_ids = list_summaries_state_conversation_ids(&proto_after).unwrap();
        let f2_ids = list_summaries_state_mod_time_ids(&proto_after).unwrap();
        assert!(f1_ids.contains(&clobbered_id.to_string()));
        assert!(f1_ids.contains(&genuine_cli_id.to_string()));
        assert!(
            !f2_ids.contains(&clobbered_id.to_string()),
            "healed Desktop conversation must be stripped from field 2: {f2_ids:?}"
        );
        assert!(
            f2_ids.contains(&genuine_cli_id.to_string()),
            "genuine CLI conversation must remain in field 2: {f2_ids:?}"
        );
        let proto_healed_raw =
            extract_raw_summary_from_summaries_proto(&proto_after, clobbered_id).unwrap();
        assert!(!cascade_summary_has_cli_source(&proto_healed_raw));
        assert_eq!(proto_healed_raw, db_raw);

        // 5. Idempotent second run -> zero edits!
        let rep2 = reconcile_antigravity_mirrored_summaries_full_in_dirs(
            &agy_dir,
            &cli_dir,
            &projects_dir,
            &AntigravityReconcileInput {
                conversation_ids: &[clobbered_id.to_string()],
                title_hints: &title_hints,
                huma_mirrored_cli_ids: &[clobbered_id.to_string()],
                empty_stub_ids: &[],
                skip_if_ls_running: true,
            },
        )
        .unwrap();
        assert_eq!(rep2.checked, 1);
        assert_eq!(rep2.cli_clobbers_healed, 0);
        assert_eq!(rep2.project_ids_repaired, 0);
        assert_eq!(rep2.reinjected, 0);

        // 6. Verify Windows home path recognition & ANTIGRAVITY_CLI_HOME resolution helper
        let win_env = AdapterEnv::with_home(Path::new("C:/Users/Alice"))
            .with_windows(true)
            .with_env("ANTIGRAVITY_CLI_HOME", tmp.path().join("custom-cli").to_string_lossy());
        assert!(is_generic_home_dir_path(&win_env, "file:///C:/Users/Bob"));
        assert!(is_generic_home_dir_path(&win_env, "c:\\users\\alice\\"));
        assert!(!is_generic_home_dir_path(&win_env, "file:///C:/Users/Bob/code/huma"));
        assert_eq!(
            resolve_default_antigravity_cli_dir(&win_env),
            resolve_path_lexical(&win_env, tmp.path().join("custom-cli"))
        );
    }

    fn build_zero_step_conversation_db_bytes(conv_id: &str) -> Vec<u8> {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("empty.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE trajectory_meta (cascade_id TEXT, trajectory_id TEXT);
                 CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type TEXT);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO trajectory_meta (cascade_id, trajectory_id) VALUES (?1, ?1)",
                [conv_id],
            )
            .unwrap();
        }
        fs::read(&db_path).unwrap()
    }

    #[test]
    fn v233_placeholder_title_never_persisted_into_annotations_db_or_proto() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let agy_dir = home.join(".gemini").join("antigravity");
        let ws = home.join("code").join("huma");
        fs::create_dir_all(&agy_dir).unwrap();
        fs::create_dir_all(&ws).unwrap();
        let env = AdapterEnv::with_home(&home);

        let conv_id = "43947660-1111-4222-8333-444455556666";
        let placeholder = "Antigravity CLI Session 43947660";
        let mut snap = build_test_snapshot(
            conv_id,
            placeholder,
            vec![ws.to_string_lossy().into_owned()],
            "old-pid",
        );
        // Strip captured annotations & raw_summary so we verify synthesized fallback omits
        // placeholder titles from annotations/<id>.pbtxt, SQLite `title`, and proto `f1`/`f15`.
        snap.artifacts.retain(|a| {
            a.relative_path != ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY
                && a.relative_path != ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY
        });

        restore_antigravity_native_mirror(
            &env,
            &agy_dir,
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(ws.clone()),
                target_conversation_id: Some(conv_id.to_string()),
                mode: RestoreMode::Native,
                force: true,
                ..Default::default()
            },
        )
        .unwrap();

        let ann_path = agy_dir.join("annotations").join(format!("{conv_id}.pbtxt"));
        assert!(
            !ann_path.exists(),
            "placeholder title must NOT create annotations/<id>.pbtxt"
        );

        let conn = Connection::open(agy_dir.join("conversation_summaries.db")).unwrap();
        let (db_title, raw_summary): (String, Vec<u8>) = conn
            .query_row(
                "SELECT title, raw_summary FROM conversation_summaries WHERE conversation_id = ?1",
                [conv_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(db_title, "");
        let fields = parse_proto_fields(&raw_summary).unwrap();
        assert_eq!(read_string_field(&fields, 1), None);
        assert_eq!(read_bytes_field(&fields, 15), None);

        // Cached single-line placeholder-only annotations.pbtxt artifact must also be omitted.
        let conv_id_2 = "482f233f-1111-4222-8333-444455556666";
        let mut snap2 = build_test_snapshot(
            conv_id_2,
            "Antigravity Session 482f233f",
            vec![ws.to_string_lossy().into_owned()],
            "old-pid",
        );
        snap2.artifacts.push(HydratedArtifact {
            relative_path: ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY.to_string(),
            artifact_kind: ArtifactKind::NativeMirror,
            content_sha256: ContentHash::parse("b".repeat(64)).unwrap(),
            bytes: b"title:\"Antigravity CLI Session 482f233f\"\n".to_vec(),
            mime_type: Some("text/plain".to_string()),
            dlp_status: DlpStatus::Clean,
        });
        restore_antigravity_native_mirror(
            &env,
            &agy_dir,
            &snap2,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(ws.clone()),
                target_conversation_id: Some(conv_id_2.to_string()),
                mode: RestoreMode::Native,
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!agy_dir
            .join("annotations")
            .join(format!("{conv_id_2}.pbtxt"))
            .exists());

        // A real non-placeholder title MUST still be persisted normally.
        let conv_id_3 = "582784f7-1111-4222-8333-444455556666";
        let mut snap3 = build_test_snapshot(
            conv_id_3,
            "Antigravity CLI Session 582784f7",
            vec![ws.to_string_lossy().into_owned()],
            "old-pid",
        );
        snap3.session.title = "Real Architecture Review".to_string();
        restore_antigravity_native_mirror(
            &env,
            &agy_dir,
            &snap3,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(ws),
                target_conversation_id: Some(conv_id_3.to_string()),
                mode: RestoreMode::Native,
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        let ann3 =
            fs::read_to_string(agy_dir.join("annotations").join(format!("{conv_id_3}.pbtxt")))
                .unwrap();
        assert_eq!(ann3, "title:\"Real Architecture Review\"\n");
        let db_title_3: String = conn
            .query_row(
                "SELECT title FROM conversation_summaries WHERE conversation_id = ?1",
                [conv_id_3],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(db_title_3, "Real Architecture Review");
    }

    #[test]
    fn v233_reconciler_quarantines_zero_step_db_stubs_and_preserves_real_and_pb() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let agy_dir = home.join(".gemini").join("antigravity");
        let cli_dir = home.join(".gemini").join("antigravity-cli");
        let projects_dir = home.join(".gemini").join("config").join("projects");
        fs::create_dir_all(agy_dir.join("conversations")).unwrap();
        fs::create_dir_all(agy_dir.join("annotations")).unwrap();
        fs::create_dir_all(&cli_dir).unwrap();
        fs::create_dir_all(&projects_dir).unwrap();
        let env = AdapterEnv::with_home(&home);

        let empty_stub_id = "aaaa1111-1111-4111-8111-111111111111";
        let real_db_id = "bbbb2222-2222-4222-8222-222222222222";
        let encrypted_pb_id = "cccc3333-3333-4333-8333-333333333333";
        let unlisted_empty_id = "dddd4444-4444-4444-8444-444444444444";
        let unknown_schema_id = "eeee5555-5555-4555-8555-555555555555";

        // Write conversation files
        let empty_db_path = agy_dir.join("conversations").join(format!("{empty_stub_id}.db"));
        fs::write(&empty_db_path, build_zero_step_conversation_db_bytes(empty_stub_id)).unwrap();
        fs::write(append_path_suffix(&empty_db_path, "-wal"), b"wal-bytes").unwrap();
        fs::write(append_path_suffix(&empty_db_path, "-shm"), b"shm-bytes").unwrap();
        fs::write(
            agy_dir.join("annotations").join(format!("{empty_stub_id}.pbtxt")),
            b"title:\"Antigravity CLI Session aaaa1111\"\n",
        )
        .unwrap();

        let real_db_path = agy_dir.join("conversations").join(format!("{real_db_id}.db"));
        fs::write(&real_db_path, build_minimal_conversation_db_bytes(real_db_id, "outside-of-project")).unwrap();

        let enc_pb_path = agy_dir.join("conversations").join(format!("{encrypted_pb_id}.pb"));
        fs::write(&enc_pb_path, b"encrypted-protobuf-opaque-bytes").unwrap();

        let unlisted_db_path = agy_dir.join("conversations").join(format!("{unlisted_empty_id}.db"));
        fs::write(&unlisted_db_path, build_zero_step_conversation_db_bytes(unlisted_empty_id)).unwrap();

        let unknown_db_path = agy_dir.join("conversations").join(format!("{unknown_schema_id}.db"));
        {
            let conn = Connection::open(&unknown_db_path).unwrap();
            conn.execute_batch("CREATE TABLE unrelated (id INTEGER PRIMARY KEY);")
                .unwrap();
        }

        // Verify defensive step-count helper semantics
        assert_eq!(read_antigravity_sqlite_step_count(&empty_db_path), Some(0));
        assert_eq!(read_antigravity_sqlite_step_count(&real_db_path), Some(1));
        assert_eq!(read_antigravity_sqlite_step_count(&enc_pb_path), None);
        assert_eq!(read_antigravity_sqlite_step_count(&unknown_db_path), None);

        // Seed `conversation_summaries.db` + `agyhub_summaries_proto.pb` (both f1 & f2)
        let summaries_db = agy_dir.join("conversation_summaries.db");
        let mut proto_bytes = Vec::new();
        for (cid, title, steps) in [
            (empty_stub_id, "", 0u64),
            (real_db_id, "Real 1-step", 1u64),
            (encrypted_pb_id, "Encrypted PB", 0u64),
            (unlisted_empty_id, "Unlisted Stub", 0u64),
            (unknown_schema_id, "Unknown Schema", 0u64),
        ] {
            let raw = synthesize_cascade_trajectory_summary(&SynthesizeCascadeSummaryInput {
                title,
                step_count: steps,
                trajectory_id: cid,
                cascade_id: cid,
                created_at_iso: "2026-12-05T10:00:00Z",
                last_modified_iso: "2026-12-05T10:00:00Z",
                last_user_input_iso: None,
                last_user_input_step_index: None,
                status: Some("CASCADE_RUN_STATUS_IDLE"),
                workspace_uris: &[],
                project_id: "outside-of-project",
                patched_trajectory_metadata: None,
            })
            .unwrap();
            upsert_conversation_summary_row(
                &summaries_db,
                &UpsertConversationSummaryRowInput {
                    conversation_id: cid,
                    title,
                    preview: "",
                    step_count: steps,
                    last_modified_time: "2026-12-05T10:00:00Z",
                    last_user_input_time: None,
                    last_user_input_step_index: None,
                    workspace_uris: "[]",
                    status: "CASCADE_RUN_STATUS_IDLE",
                    source: "",
                    project_id: "outside-of-project",
                    agent_name: "",
                    parent_conversation_id: "",
                    nesting_depth: 0,
                    app_data_dir: "antigravity",
                    raw_summary: &raw,
                    group_id: "",
                },
            )
            .unwrap();
            proto_bytes = upsert_summaries_state_proto(
                (!proto_bytes.is_empty()).then_some(proto_bytes.as_slice()),
                &UpsertSummariesStateEntry {
                    conversation_id: cid,
                    raw_summary: &raw,
                    mod_time_unix_sec: Some(1_764_928_800),
                    include_mod_time_map: true,
                },
            )
            .unwrap();
        }
        let proto_path = agy_dir.join(DESKTOP_SUMMARIES_PROTO_FILENAME);
        fs::write(&proto_path, &proto_bytes).unwrap();

        let conv_ids = vec![
            empty_stub_id.to_string(),
            real_db_id.to_string(),
            encrypted_pb_id.to_string(),
            unknown_schema_id.to_string(),
        ];
        let empty_stub_ids = vec![
            empty_stub_id.to_string(),
            real_db_id.to_string(),
            encrypted_pb_id.to_string(),
            unlisted_empty_id.to_string(),
            unknown_schema_id.to_string(),
        ];
        let empty_hints = HashMap::new();
        let input = AntigravityReconcileInput {
            conversation_ids: &conv_ids,
            title_hints: &empty_hints,
            huma_mirrored_cli_ids: &[],
            empty_stub_ids: &empty_stub_ids,
            skip_if_ls_running: true,
        };

        // 1. While `language_server` is running -> ZERO stubs quarantined!
        let rep_ls = reconcile_antigravity_mirrored_summaries_full_with_options(
            &env,
            &agy_dir,
            &cli_dir,
            &projects_dir,
            &input,
            Some(true),
        )
        .unwrap();
        assert_eq!(rep_ls.empty_stubs_quarantined, 0);
        assert!(empty_db_path.is_file());

        // 2. When `language_server` is stopped -> ONLY `empty_stub_id` quarantined & pruned!
        let rep = reconcile_antigravity_mirrored_summaries_full_with_options(
            &env,
            &agy_dir,
            &cli_dir,
            &projects_dir,
            &input,
            Some(false),
        )
        .unwrap();
        assert_eq!(rep.empty_stubs_quarantined, 1);
        assert!(!empty_db_path.exists());
        assert!(!append_path_suffix(&empty_db_path, "-wal").exists());
        assert!(!append_path_suffix(&empty_db_path, "-shm").exists());
        assert!(!agy_dir
            .join("annotations")
            .join(format!("{empty_stub_id}.pbtxt"))
            .exists());

        let qdir = agy_dir.join(".huma-backups").join("empty-stub-quarantine");
        assert!(qdir.join(format!("{empty_stub_id}.db")).is_file());
        assert!(qdir.join(format!("{empty_stub_id}.db-wal")).is_file());
        assert!(qdir.join(format!("{empty_stub_id}.db-shm")).is_file());
        assert!(qdir.join(format!("{empty_stub_id}.pbtxt")).is_file());

        // All real / encrypted / unlisted / unknown-schema files remain untouched!
        assert!(real_db_path.is_file());
        assert!(enc_pb_path.is_file());
        assert!(unlisted_db_path.is_file());
        assert!(unknown_db_path.is_file());

        // `empty_stub_id` removed from SQLite and BOTH proto f1 & f2!
        let conn = Connection::open(&summaries_db).unwrap();
        let remaining_db_ids: Vec<String> = {
            let mut st = conn
                .prepare("SELECT conversation_id FROM conversation_summaries ORDER BY conversation_id")
                .unwrap();
            st.query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert!(!remaining_db_ids.contains(&empty_stub_id.to_string()));
        assert!(remaining_db_ids.contains(&real_db_id.to_string()));
        assert!(remaining_db_ids.contains(&encrypted_pb_id.to_string()));
        assert!(remaining_db_ids.contains(&unlisted_empty_id.to_string()));
        assert!(remaining_db_ids.contains(&unknown_schema_id.to_string()));

        let proto_after = fs::read(&proto_path).unwrap();
        let f1_ids = list_summaries_state_conversation_ids(&proto_after).unwrap();
        let f2_ids = list_summaries_state_mod_time_ids(&proto_after).unwrap();
        assert!(!f1_ids.contains(&empty_stub_id.to_string()));
        assert!(!f2_ids.contains(&empty_stub_id.to_string()));
        assert!(f1_ids.contains(&real_db_id.to_string()));
        assert!(f1_ids.contains(&encrypted_pb_id.to_string()));
        assert!(f1_ids.contains(&unlisted_empty_id.to_string()));
        assert!(f2_ids.contains(&unlisted_empty_id.to_string()));
        assert!(f1_ids.contains(&unknown_schema_id.to_string()));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside_db = tmp.path().join("outside-empty.db");
            let sym_id = "ffff6666-6666-4666-8666-666666666666";
            fs::write(&outside_db, build_zero_step_conversation_db_bytes(sym_id)).unwrap();
            let sym_path = agy_dir.join("conversations").join(format!("{sym_id}.db"));
            symlink(&outside_db, &sym_path).unwrap();
            let sym_ids = vec![sym_id.to_string()];
            let sym_rep = reconcile_antigravity_mirrored_summaries_full_with_options(
                &env,
                &agy_dir,
                &cli_dir,
                &projects_dir,
                &AntigravityReconcileInput {
                    conversation_ids: &sym_ids,
                    title_hints: &empty_hints,
                    huma_mirrored_cli_ids: &[],
                    empty_stub_ids: &sym_ids,
                    skip_if_ls_running: true,
                },
                Some(false),
            )
            .unwrap();
            assert_eq!(sym_rep.empty_stubs_quarantined, 0);
            assert!(fs::symlink_metadata(&sym_path).is_ok());
            assert!(outside_db.is_file());
        }
    }
}
