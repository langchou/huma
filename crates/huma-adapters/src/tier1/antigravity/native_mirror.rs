use crate::error::{AdapterError, AdapterResult};
use crate::generic::sqlite_driver::{
    is_valid_sqlite_bytes, list_sqlite_columns, list_sqlite_tables, remove_sqlite_sidecars,
    sqlite_db_content_equals, try_snapshot_sqlite_db_bytes,
};
use crate::generic::triage::{should_include_artifact, ResolvedTriagePolicy};
use crate::generic::utils::{
    atomic_write_file, backup_existing_file, canonicalize_path, collapse_whitespace,
    file_url_to_path, format_sqlite_timestamp, normalize_safe_relative_path,
    normalize_timestamp_str, now_iso, path_to_file_url, resolve_path_lexical, safe_stat_mtime_ms,
    sanitize_safe_id,
};
use crate::tier1::antigravity::proto_wire::{
    extract_raw_summary_from_summaries_proto, list_summaries_state_conversation_ids,
    parse_proto_fields, patch_cascade_trajectory_summary, patch_trajectory_metadata_blob,
    read_bytes_field, read_string_field, synthesize_cascade_trajectory_summary,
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
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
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

/// Summary returned by [`reconcile_antigravity_mirrored_summaries`] and
/// [`reconcile_antigravity_mirrored_summaries_in_dir`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityProtoReconcileReport {
    pub checked: usize,
    pub reinjected: usize,
    pub project_ids_repaired: usize,
    pub language_server_running: bool,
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

/// Reconciles mirrored Antigravity conversations against the host's default
/// `~/.gemini/antigravity` directory and `~/.gemini/config/projects` registry:
/// 1. Repairs any `project_id == "outside-of-project"` (or empty) rows in
///    `conversation_summaries.db` (plus their `raw_summary` and `conversations/<id>.db`
///    `trajectory_metadata_blob`) when `workspace_uris` matches a Machine B project.
/// 2. Checks whether any of `conversation_ids` present in `conversation_summaries.db` are
///    missing from `agyhub_summaries_proto.pb` field 1 (e.g., overwritten when Antigravity's
///    `language_server` flushed RAM on idle or quit).
/// 3. If any are missing (or had their `project_id` repaired) and
///    `!skip_if_ls_running || !language_server_running`, atomically re-injects all missing
///    summaries into `agyhub_summaries_proto.pb` in a single atomic write.
pub fn reconcile_antigravity_mirrored_summaries(
    conversation_ids: &[String],
    skip_if_ls_running: bool,
) -> Result<AntigravityProtoReconcileReport, AdapterError> {
    let env = AdapterEnv::current();
    let base_dir = env.home_dir.join(".gemini").join("antigravity");
    let projects_dir = env.home_dir.join(".gemini").join("config").join("projects");
    reconcile_antigravity_mirrored_summaries_with_options(
        &env,
        &base_dir,
        &projects_dir,
        conversation_ids,
        skip_if_ls_running,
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
    let home = base_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(base_dir);
    let env = AdapterEnv::with_home(home);
    reconcile_antigravity_mirrored_summaries_with_options(
        &env,
        base_dir,
        projects_dir,
        conversation_ids,
        skip_if_ls_running,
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
    if env.is_tcc_protected(base_dir) {
        return Err(AdapterError::TccProtectedPath {
            path: base_dir.display().to_string(),
        });
    }

    let language_server_running = language_server_running_override
        .unwrap_or_else(|| detect_running_antigravity_language_server(env, base_dir, None).0);

    let mut unique_ids: Vec<String> = Vec::with_capacity(conversation_ids.len());
    let mut seen_ids: HashSet<String> = HashSet::with_capacity(conversation_ids.len());
    for raw_id in conversation_ids {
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
        language_server_running,
    };

    if unique_ids.is_empty() {
        return Ok(report);
    }

    let summaries_db_path = base_dir.join("conversation_summaries.db");
    if !summaries_db_path.is_file() {
        return Ok(report);
    }

    let mut found_rows: Vec<ReconcileSummaryRow> = Vec::new();
    let has_raw_summary_col: bool;
    let has_project_id_col: bool;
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

    // 1. Repair any `project_id == "outside-of-project"` (or empty) rows whose `workspace_uris`
    //    now resolve to a registered project in `projects_dir`.
    let mut db_updates: Vec<(String, String, Vec<u8>)> = Vec::new();
    for row in &mut found_rows {
        let cur_pid = row.project_id.trim();
        if !cur_pid.is_empty() && cur_pid != "outside-of-project" {
            continue;
        }
        let ws_paths = parse_workspace_uris(Some(&row.workspace_uris_raw));
        if ws_paths.is_empty() {
            continue;
        }
        let candidates: Vec<PathBuf> = ws_paths.iter().map(PathBuf::from).collect();
        let repaired_pid = resolve_antigravity_project_id_from_candidates(
            env,
            projects_dir,
            &candidates,
            "outside-of-project",
        );
        if repaired_pid == "outside-of-project" {
            continue;
        }

        let target_workspace_uris: Vec<String> = ws_paths
            .iter()
            .map(|p| path_to_file_url(&resolve_path_lexical(env, p)))
            .collect();

        let mut trajectory_id = row.conversation_id.clone();
        let mut patched_trajectory_metadata: Option<Vec<u8>> = None;

        let conv_db_path = base_dir
            .join("conversations")
            .join(format!("{}.db", row.conversation_id));
        if conv_db_path.is_file() {
            let conv_bytes =
                try_snapshot_sqlite_db_bytes(&conv_db_path).or_else(|| fs::read(&conv_db_path).ok());
            if let Some(raw_db_bytes) = conv_bytes.filter(|b| is_valid_sqlite_bytes(b)) {
                if let Ok(prepared) = prepare_patched_conversation_db_bytes(
                    &raw_db_bytes,
                    &PrepareConversationDbOptions {
                        conversation_id: &row.conversation_id,
                        workspace_uris: &target_workspace_uris,
                        project_id: &repaired_pid,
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

        let repaired_raw_summary = build_final_raw_summary_bytes(&BuildFinalRawSummaryInput {
            captured_raw_summary_bytes: row.raw_summary.as_deref(),
            title: &row.title,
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
            project_id: &repaired_pid,
            patched_trajectory_metadata: patched_trajectory_metadata.as_deref(),
            force_rewrite_ids: false,
        })?;

        row.project_id = repaired_pid.clone();
        row.raw_summary = Some(repaired_raw_summary.clone());
        row.was_repaired = true;
        db_updates.push((
            row.conversation_id.clone(),
            repaired_pid,
            repaired_raw_summary,
        ));
    }

    if !db_updates.is_empty() && has_project_id_col {
        let _ = backup_existing_file_rate_limited(
            base_dir,
            &summaries_db_path,
            "conversation_summaries",
            ".db",
            Duration::from_secs(BACKUP_RATE_LIMIT_SECS),
        )?;
        let conn = Connection::open(&summaries_db_path)?;
        let _ = conn.busy_timeout(Duration::from_millis(3000));
        for (conv_id, repaired_pid, repaired_raw_summary) in &db_updates {
            if has_raw_summary_col {
                conn.execute(
                    "UPDATE conversation_summaries SET project_id = ?1, raw_summary = ?2 WHERE conversation_id = ?3",
                    rusqlite::params![repaired_pid, repaired_raw_summary, conv_id],
                )?;
            } else {
                conn.execute(
                    "UPDATE conversation_summaries SET project_id = ?1 WHERE conversation_id = ?2",
                    rusqlite::params![repaired_pid, conv_id],
                )?;
            }
        }
        report.project_ids_repaired = db_updates.len();
    }

    // 2. Check `agyhub_summaries_proto.pb` field 1 for missing (or freshly repaired) conversations
    //    and atomically re-inject them when safe (`!skip_if_ls_running || !language_server_running`).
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

    let mut missing_count = 0usize;
    let mut stale_updated_count = 0usize;
    let mut rows_to_upsert: Vec<&ReconcileSummaryRow> = Vec::new();
    for row in &found_rows {
        let is_missing = !existing_proto_ids.contains(&row.conversation_id);
        if is_missing {
            missing_count += 1;
            rows_to_upsert.push(row);
        } else if row.was_repaired {
            rows_to_upsert.push(row);
        } else {
            // Also detect stale proto entries whose raw bytes or embedded `project_id` differ
            // from `conversation_summaries.db` (e.g., if `project_id` was repaired in SQLite
            // during an earlier pass while LS was running and LS exited without deleting the entry).
            let proto_entry_stale = existing_proto_bytes
                .as_deref()
                .and_then(|b| extract_raw_summary_from_summaries_proto(b, &row.conversation_id))
                .is_some_and(|proto_raw| {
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

    if !rows_to_upsert.is_empty() && (!skip_if_ls_running || !language_server_running) {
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

            let is_cli_entry = row.source == "CORTEX_TRAJECTORY_SOURCE_CLI"
                || row.app_data_dir == "antigravity-cli";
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
}
