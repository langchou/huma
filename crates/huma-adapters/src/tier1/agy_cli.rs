//! Tier 1 Adapter #2: `agy-cli` (Antigravity CLI `agy`).
//!
//! Shares protobuf wire codec, `conversation_summaries.db` reader/upserter, transcript parser,
//! and `.db` patching helpers cleanly with [`crate::tier1::antigravity`].
//!
//! Key CLI specifics:
//! - Honors `ANTIGRAVITY_CLI_HOME` env override; defaults to `~/.gemini/antigravity-cli`
//! - `jetbox_summaries_proto.pb` uses field 1 ONLY (`include_mod_time_map = false`)
//! - `cache/last_conversations.json` + `cache/conversation_metadata.json` (`is_internal` filter)
//! - Cross-surface `.db`/`.pb` portability with Desktop `antigravity` AND cross-harness transcript synthesis
//! - Multi-head `opts.target_conversation_id` coexistence + strict shell-metacharacter ID sanitization

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::materialize_handoff_bundle;
use crate::generic::sqlite_driver::{
    is_valid_sqlite_bytes, remove_sqlite_sidecars, sqlite_db_content_equals,
    try_snapshot_sqlite_db_bytes,
};
use crate::generic::triage::{should_include_artifact, ResolvedTriagePolicy};
use crate::generic::utils::{
    any_path_matches_project, atomic_write_file, backup_existing_file, collapse_whitespace,
    derive_session_title, filter_turns_since_step, is_safe_id, is_safe_path_segment,
    normalize_safe_relative_path, now_iso, parse_timestamp_ms, path_to_file_url,
    resolve_path_lexical, safe_stat_mtime_ms, sanitize_safe_id, shell_quote_double,
};
use crate::tier1::antigravity::native_mirror::{
    build_final_raw_summary_bytes, find_artifact_by_paths, is_placeholder_only_annotations_pbtxt,
    prepare_patched_conversation_db_bytes, resolve_non_placeholder_native_title,
    upsert_conversation_summary_row, upsert_summaries_state_proto_file, BuildFinalRawSummaryInput,
    PrepareConversationDbOptions, UpsertConversationSummaryRowInput, AGY_CLI_NATIVE_ANNOTATIONS_KEY,
    AGY_CLI_NATIVE_DB_KEY, AGY_CLI_NATIVE_PB_KEY, AGY_CLI_NATIVE_RAW_SUMMARY_KEY,
    AGY_CLI_NATIVE_SUMMARY_KEY, AGY_CLI_NATIVE_TRANSCRIPT_FULL_KEY, AGY_CLI_NATIVE_TRANSCRIPT_KEY,
    ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY, ANTIGRAVITY_NATIVE_DB_KEY, ANTIGRAVITY_NATIVE_PB_KEY,
    ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY, ANTIGRAVITY_NATIVE_SUMMARY_KEY,
    ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY, ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY,
    CLI_SUMMARIES_PROTO_FILENAME,
};
use crate::tier1::antigravity::summary_db::{
    list_brain_conversation_dirs, read_antigravity_summaries, read_conversation_raw_summary_blob,
    AntigravitySummaryRow, BrainConversationDir,
};
use crate::tier1::antigravity::transcript::{
    collect_antigravity_artifacts, parse_antigravity_transcript_files,
    serialize_turns_to_antigravity_jsonl, synthesize_antigravity_context,
};
use crate::tier1::antigravity::transcript_has_user_input;
use crate::types::{
    AdapterEnv, ExportOptions, ExportedArtifact, ExportedSession, HarnessAdapter,
    HarnessDetection, HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode,
    RestoreOptions, RestoreResult,
};
use chrono::{SecondsFormat, TimeZone, Utc};
use huma_core::ids::HarnessId;
use huma_core::model::{ArtifactKind, TurnRole};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct AgyCliAdapter {
    pub agy_cli_dir_override: Option<PathBuf>,
}

impl AgyCliAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_dir(agy_cli_dir: PathBuf) -> Self {
        Self {
            agy_cli_dir_override: Some(agy_cli_dir),
        }
    }

    pub fn resolve_dir(&self, env: &AdapterEnv) -> PathBuf {
        if let Some(ref custom) = self.agy_cli_dir_override {
            return custom.clone();
        }
        if let Some(env_home) = env.env_var("ANTIGRAVITY_CLI_HOME") {
            return resolve_path_lexical(env, env_home);
        }
        env.home_dir.join(".gemini").join("antigravity-cli")
    }
}

fn read_last_conversations_by_id(agy_cli_dir: &Path) -> HashMap<String, Vec<String>> {
    let mut result: HashMap<String, Vec<String>> = HashMap::new();
    let cache_path = agy_cli_dir.join("cache").join("last_conversations.json");
    let Ok(raw) = fs::read_to_string(&cache_path) else {
        return result;
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
        return result;
    };
    for (workspace_path, val) in map {
        if let Some(conv_id) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            let ws = workspace_path.trim();
            if !ws.is_empty() {
                result
                    .entry(conv_id.to_string())
                    .or_default()
                    .push(ws.to_string());
            }
        }
    }
    result
}

#[derive(Debug, Clone)]
struct ConvMetaEntry {
    is_internal: bool,
    last_modified_time: Option<String>,
}

fn read_conversation_metadata_map(agy_cli_dir: &Path) -> HashMap<String, ConvMetaEntry> {
    let mut result = HashMap::new();
    let meta_path = agy_cli_dir.join("cache").join("conversation_metadata.json");
    let Ok(raw) = fs::read_to_string(&meta_path) else {
        return result;
    };
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(&raw) else {
        return result;
    };
    let Some(Value::Object(convs)) = root.get("conversations") else {
        return result;
    };
    for (conv_id, entry) in convs {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let is_internal = obj
            .get("is_internal")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let last_modified_time = obj
            .get("last_modified_time")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        result.insert(
            conv_id.clone(),
            ConvMetaEntry {
                is_internal,
                last_modified_time,
            },
        );
    }
    result
}

fn update_last_conversations_cache(
    agy_cli_dir: &Path,
    workspace_path: &str,
    conversation_id: &str,
) -> AdapterResult<()> {
    let cache_path = agy_cli_dir.join("cache").join("last_conversations.json");
    let mut map = fs::read_to_string(&cache_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    map.insert(
        workspace_path.to_string(),
        Value::String(conversation_id.to_string()),
    );
    let json = serde_json::to_string_pretty(&Value::Object(map))?;
    atomic_write_file(&cache_path, format!("{json}\n").as_bytes())
}

fn update_conversation_metadata_cache(
    agy_cli_dir: &Path,
    conversation_id: &str,
    last_modified_time_iso: &str,
) -> AdapterResult<()> {
    let meta_path = agy_cli_dir.join("cache").join("conversation_metadata.json");
    let mut root = fs::read_to_string(&meta_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let mut conversations = root
        .get("conversations")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    conversations.insert(
        conversation_id.to_string(),
        serde_json::json!({
            "is_internal": false,
            "last_modified_time": last_modified_time_iso,
        }),
    );
    root.insert("conversations".to_string(), Value::Object(conversations));
    let json = serde_json::to_string_pretty(&Value::Object(root))?;
    atomic_write_file(&meta_path, format!("{json}\n").as_bytes())
}

fn collect_agy_cli_native_mirror(
    agy_cli_dir: &Path,
    conversation_id: &str,
    db_row: Option<&AntigravitySummaryRow>,
    triage_policy: &ResolvedTriagePolicy,
    include_native_mirror: bool,
) -> AdapterResult<Vec<ExportedArtifact>> {
    if !include_native_mirror {
        return Ok(Vec::new());
    }
    let safe_id = sanitize_safe_id(conversation_id)?;
    let mut mirror = Vec::new();
    let db_path = agy_cli_dir
        .join("conversations")
        .join(format!("{safe_id}.db"));
    let pb_path = agy_cli_dir
        .join("conversations")
        .join(format!("{safe_id}.pb"));

    let mut captured_primary = false;
    if db_path.is_file() {
        if let Some(clean_bytes) = try_snapshot_sqlite_db_bytes(&db_path) {
            mirror.push(ExportedArtifact {
                relative_path: AGY_CLI_NATIVE_DB_KEY.to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: clean_bytes,
                mime_type: Some("application/vnd.sqlite3".to_string()),
                summary: None,
            });
            captured_primary = true;
        }
    }
    if !captured_primary && pb_path.is_file() {
        if let Ok(bytes) = fs::read(&pb_path) {
            mirror.push(ExportedArtifact {
                relative_path: AGY_CLI_NATIVE_PB_KEY.to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes,
                mime_type: Some("application/octet-stream".to_string()),
                summary: None,
            });
        }
    }

    if let Some(row) = db_row {
        if let Ok(json_str) = serde_json::to_string_pretty(row) {
            mirror.push(ExportedArtifact {
                relative_path: AGY_CLI_NATIVE_SUMMARY_KEY.to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: format!("{json_str}\n").into_bytes(),
                mime_type: Some("application/json".to_string()),
                summary: None,
            });
        }
    }

    if let Some(raw_summary) = read_conversation_raw_summary_blob(agy_cli_dir, &safe_id) {
        if !raw_summary.is_empty() {
            mirror.push(ExportedArtifact {
                relative_path: AGY_CLI_NATIVE_RAW_SUMMARY_KEY.to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: raw_summary,
                mime_type: Some("application/x-protobuf".to_string()),
                summary: None,
            });
        }
    }

    let annotations_path = agy_cli_dir
        .join("annotations")
        .join(format!("{safe_id}.pbtxt"));
    if annotations_path.is_file() {
        if let Ok(bytes) = fs::read(&annotations_path) {
            mirror.push(ExportedArtifact {
                relative_path: AGY_CLI_NATIVE_ANNOTATIONS_KEY.to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes,
                mime_type: Some("text/plain".to_string()),
                summary: None,
            });
        }
    }

    let logs_dir = agy_cli_dir
        .join("brain")
        .join(&safe_id)
        .join(".system_generated")
        .join("logs");
    let transcript_path = logs_dir.join("transcript.jsonl");
    if transcript_path.is_file() {
        if let Ok(bytes) = fs::read(&transcript_path) {
            mirror.push(ExportedArtifact {
                relative_path: AGY_CLI_NATIVE_TRANSCRIPT_KEY.to_string(),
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
                AGY_CLI_NATIVE_TRANSCRIPT_FULL_KEY,
                Some(meta.len()),
                triage_policy,
            )
        {
            if let Ok(bytes) = fs::read(&transcript_full_path) {
                mirror.push(ExportedArtifact {
                    relative_path: AGY_CLI_NATIVE_TRANSCRIPT_FULL_KEY.to_string(),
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

pub fn build_agy_cli_resume_command(
    conversation_id: &str,
    target_cwd: Option<&Path>,
) -> AdapterResult<String> {
    let safe_id = sanitize_safe_id(conversation_id)?;
    if let Some(cwd) = target_cwd {
        Ok(format!(
            "cd {} && agy --resume {safe_id}",
            shell_quote_double(&cwd.to_string_lossy())
        ))
    } else {
        Ok(format!("agy --resume {safe_id}"))
    }
}

pub fn build_agy_cli_prompt_command(handoff_path: &Path, target_cwd: Option<&Path>) -> String {
    let quoted_handoff = shell_quote_double(&handoff_path.to_string_lossy());
    let prompt_expr = format!("$(cat {quoted_handoff})");
    if let Some(cwd) = target_cwd {
        format!(
            "cd {} && agy -i \"{prompt_expr}\"",
            shell_quote_double(&cwd.to_string_lossy())
        )
    } else {
        format!("agy -i \"{prompt_expr}\"")
    }
}

#[async_trait::async_trait]
impl HarnessAdapter for AgyCliAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::AgyCli
    }

    fn display_name(&self) -> &'static str {
        "Antigravity CLI (agy)"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let agy_cli_dir = self.resolve_dir(env);
        let brain_dir = agy_cli_dir.join("brain");
        let conversations_dir = agy_cli_dir.join("conversations");
        let local_bin_agy = env.home_dir.join(".local").join("bin").join("agy");

        for cand in [&brain_dir, &conversations_dir, &agy_cli_dir] {
            if !env.is_tcc_protected(cand) && cand.exists() {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(cand.clone()),
                    details: None,
                });
            }
        }

        if !env.is_tcc_protected(&local_bin_agy) && local_bin_agy.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(agy_cli_dir),
                details: Some(format!(
                    "Detected agy binary at {}",
                    local_bin_agy.display()
                )),
            });
        }

        Ok(HarnessDetection {
            harness: self.id(),
            display_name: self.display_name().to_string(),
            detected: false,
            data_dir: None,
            details: None,
        })
    }

    async fn list_sessions(&self, filter: &ListFilter) -> AdapterResult<Vec<LiveSessionSummary>> {
        let env = filter.effective_env();
        let agy_cli_dir = self.resolve_dir(&env);
        if env.is_tcc_protected(&agy_cli_dir) || !agy_cli_dir.exists() {
            return Ok(Vec::new());
        }

        let db_rows = read_antigravity_summaries(&agy_cli_dir);
        let db_map: HashMap<String, AntigravitySummaryRow> = db_rows
            .into_iter()
            .map(|r| (r.conversation_id.clone(), r))
            .collect();

        let brain_dirs = list_brain_conversation_dirs(&agy_cli_dir);
        let brain_map: HashMap<String, BrainConversationDir> = brain_dirs
            .into_iter()
            .map(|b| (b.conversation_id.clone(), b))
            .collect();

        let last_conv_workspaces = read_last_conversations_by_id(&agy_cli_dir);
        let conv_metadata = read_conversation_metadata_map(&agy_cli_dir);

        let conversations_dir = agy_cli_dir.join("conversations");
        let mut conv_file_ids: HashSet<String> = HashSet::new();
        if let Ok(rd) = fs::read_dir(&conversations_dir) {
            for entry in rd.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(stem) = name.strip_suffix(".db") {
                    conv_file_ids.insert(stem.to_string());
                } else if let Some(stem) = name.strip_suffix(".pb") {
                    conv_file_ids.insert(stem.to_string());
                }
            }
        }

        let mut all_ids: HashSet<String> = HashSet::new();
        all_ids.extend(db_map.keys().cloned());
        all_ids.extend(brain_map.keys().cloned());
        all_ids.extend(conv_file_ids.iter().cloned());

        let default_opts = ExportOptions {
            env: Some(env.clone()),
            include_tool_results: false,
            include_system_messages: false,
            include_native_mirror: false,
            include_full_transcript: false,
            since_step_index: None,
        };

        let mut summaries = Vec::new();
        for conv_id in all_ids {
            let db_row = db_map.get(&conv_id);
            let brain_info = brain_map.get(&conv_id);
            let meta_entry = conv_metadata.get(&conv_id);
            let has_native_store = conv_file_ids.contains(&conv_id);

            // Cross-surface guard: skip Desktop rows mirrored without local CLI files
            if db_row.and_then(|r| r.app_data_dir.as_deref()) == Some("antigravity")
                && brain_info.is_none()
                && !has_native_store
            {
                continue;
            }

            if !filter.include_subagents {
                let is_subagent = db_row.is_some_and(|r| {
                    r.nesting_depth > 0 || !r.parent_conversation_id.trim().is_empty()
                });
                let is_internal = meta_entry.is_some_and(|m| m.is_internal);
                let is_racing_subagent = db_row.is_none()
                    && brain_info
                        .and_then(|b| b.transcript_path.as_ref())
                        .is_some_and(|tp| !transcript_has_user_input(tp));
                if is_subagent || is_internal || is_racing_subagent {
                    continue;
                }
            }

            let has_transcript = brain_info.and_then(|b| b.transcript_path.as_ref()).is_some();
            if let Some(row) = db_row {
                if row.step_count == 0
                    && !has_transcript
                    && row.title.trim().is_empty()
                    && row.preview.trim().is_empty()
                {
                    continue;
                }
            }
            if !has_transcript && !has_native_store && db_row.is_none_or(|r| r.step_count == 0) {
                continue;
            }

            let workspace_paths = match db_row {
                Some(row) if !row.workspace_paths.is_empty() => row.workspace_paths.clone(),
                _ => last_conv_workspaces
                    .get(&conv_id)
                    .cloned()
                    .unwrap_or_default(),
            };

            if let Some(ref target_proj) = filter.project_path {
                if workspace_paths.is_empty()
                    || !any_path_matches_project(&env, &workspace_paths, target_proj)
                {
                    continue;
                }
            }

            let mut fallback_prompt: Option<String> = None;
            if db_row.is_none_or(|r| r.title.trim().is_empty() && r.preview.trim().is_empty()) {
                if let Some(b) = brain_info {
                    let parsed = parse_antigravity_transcript_files(
                        &b.dir_path,
                        &conv_id,
                        &default_opts,
                        HarnessId::AgyCli,
                    );
                    fallback_prompt = parsed.first_user_prompt;
                }
            }

            let title = derive_session_title(
                &[
                    db_row.map(|r| r.title.as_str()),
                    db_row.map(|r| r.preview.as_str()),
                    fallback_prompt.as_deref(),
                ],
                "Antigravity CLI",
                &conv_id,
            );

            let conv_file_mtime_ms = [
                conversations_dir.join(format!("{conv_id}.db")),
                conversations_dir.join(format!("{conv_id}.db-wal")),
                conversations_dir.join(format!("{conv_id}.pb")),
            ]
            .iter()
            .filter_map(|p| safe_stat_mtime_ms(p))
            .max();
            let conv_file_mtime_iso = conv_file_mtime_ms
                .and_then(|ms| Utc.timestamp_millis_opt(ms).single())
                .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true));

            let updated_at = db_row
                .map(|r| r.last_modified_time.clone())
                .or_else(|| meta_entry.and_then(|m| m.last_modified_time.clone()))
                .or_else(|| brain_info.map(|b| b.mtime_iso.clone()))
                .or(conv_file_mtime_iso)
                .unwrap_or_else(now_iso);

            let updated_mtime_ms = parse_timestamp_ms(&updated_at).or(conv_file_mtime_ms);
            if let (Some(cutoff), Some(actual)) = (filter.modified_after_ms, updated_mtime_ms) {
                if actual < cutoff {
                    continue;
                }
            }

            let harness_project_id = db_row.and_then(|r| {
                let p = r.project_id.trim();
                if p.is_empty() || p == "outside-of-project" {
                    None
                } else {
                    Some(p.to_string())
                }
            });
            let parent_conversation_id = db_row.and_then(|r| {
                let p = r.parent_conversation_id.trim();
                (!p.is_empty()).then(|| p.to_string())
            });

            summaries.push(LiveSessionSummary {
                harness: HarnessId::AgyCli,
                conversation_id: conv_id,
                title,
                project_path: workspace_paths.first().cloned(),
                workspace_paths,
                updated_at,
                updated_mtime_ms,
                step_count: db_row.map(|r| r.step_count),
                status: db_row
                    .map(|r| r.status.clone())
                    .filter(|s| !s.is_empty()),
                harness_project_id,
                parent_conversation_id,
                has_transcript,
                has_native_store,
            });
        }

        summaries.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        if let Some(limit) = filter.limit.filter(|&l| l > 0) {
            summaries.truncate(limit);
        }
        Ok(summaries)
    }

    async fn export_session(
        &self,
        conversation_id: &str,
        opts: &ExportOptions,
    ) -> AdapterResult<ExportedSession> {
        if !is_safe_path_segment(conversation_id) {
            return Err(AdapterError::Other(format!(
                "Invalid Antigravity CLI conversation ID \"{conversation_id}\"."
            )));
        }
        let env = opts.effective_env();
        let agy_cli_dir = self.resolve_dir(&env);
        if env.is_tcc_protected(&agy_cli_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: agy_cli_dir.display().to_string(),
            });
        }
        let brain_conv_dir = agy_cli_dir.join("brain").join(conversation_id);
        let conv_db_path = agy_cli_dir
            .join("conversations")
            .join(format!("{conversation_id}.db"));
        let conv_pb_path = agy_cli_dir
            .join("conversations")
            .join(format!("{conversation_id}.pb"));

        let db_row = read_antigravity_summaries(&agy_cli_dir)
            .into_iter()
            .find(|r| r.conversation_id == conversation_id);
        let last_conv_workspaces = read_last_conversations_by_id(&agy_cli_dir);

        if !brain_conv_dir.exists()
            && db_row.is_none()
            && !conv_db_path.is_file()
            && !conv_pb_path.is_file()
        {
            return Err(AdapterError::ConversationNotFound {
                harness: self.id(),
                conversation_id: conversation_id.to_string(),
            });
        }

        let triage_policy = ResolvedTriagePolicy::from_export_options(opts, &env);
        let parsed = parse_antigravity_transcript_files(
            &brain_conv_dir,
            conversation_id,
            opts,
            HarnessId::AgyCli,
        );
        let user_artifacts = collect_antigravity_artifacts(&brain_conv_dir, &triage_policy);
        let native_mirror = collect_agy_cli_native_mirror(
            &agy_cli_dir,
            conversation_id,
            db_row.as_ref(),
            &triage_policy,
            opts.include_native_mirror,
        )?;

        let mut artifacts = user_artifacts.clone();
        artifacts.extend(native_mirror);

        let workspace_paths = match &db_row {
            Some(row) if !row.workspace_paths.is_empty() => row.workspace_paths.clone(),
            _ => last_conv_workspaces
                .get(conversation_id)
                .cloned()
                .unwrap_or_default(),
        };
        let project_path = workspace_paths.first().cloned();
        let title = derive_session_title(
            &[
                db_row.as_ref().map(|r| r.title.as_str()),
                db_row.as_ref().map(|r| r.preview.as_str()),
                parsed.first_user_prompt.as_deref(),
            ],
            "Antigravity CLI",
            conversation_id,
        );

        let context_markdown = synthesize_antigravity_context(
            HarnessId::AgyCli,
            &title,
            conversation_id,
            project_path.as_deref(),
            &parsed,
            &user_artifacts,
        );

        let now = now_iso();
        let created_at = parsed
            .first_timestamp
            .or_else(|| db_row.as_ref().map(|r| r.last_modified_time.clone()))
            .unwrap_or_else(|| now.clone());
        let updated_at = db_row
            .as_ref()
            .map(|r| r.last_modified_time.clone())
            .or(parsed.last_timestamp)
            .unwrap_or(now);

        let mut meta_map = Map::new();
        if let Some(ref row) = db_row {
            if !row.project_id.is_empty() {
                meta_map.insert(
                    "antigravityProjectId".to_string(),
                    Value::String(row.project_id.clone()),
                );
            }
            if !row.status.is_empty() {
                meta_map.insert(
                    "antigravityStatus".to_string(),
                    Value::String(row.status.clone()),
                );
            }
        }
        if !parsed.models_used.is_empty() {
            meta_map.insert(
                "modelsUsed".to_string(),
                Value::Array(
                    parsed
                        .models_used
                        .iter()
                        .map(|m| Value::String(m.clone()))
                        .collect(),
                ),
            );
        }

        let turns = filter_turns_since_step(parsed.turns, opts.since_step_index);

        Ok(ExportedSession {
            harness: self.id(),
            conversation_id: conversation_id.to_string(),
            title,
            project_path,
            workspace_paths,
            code_commit_sha: None,
            code_branch: None,
            tags: vec!["agy-cli".to_string()],
            created_at,
            updated_at,
            turns,
            artifacts,
            context_markdown: Some(context_markdown),
            metadata: if meta_map.is_empty() {
                None
            } else {
                Some(Value::Object(meta_map))
            },
        })
    }

    async fn restore_head(
        &self,
        snapshot: &HydratedHeadSnapshot,
        opts: &RestoreOptions,
    ) -> AdapterResult<RestoreResult> {
        let env = opts.effective_env();
        let agy_cli_dir = self.resolve_dir(&env);
        let target_cwd = opts
            .target_project_path
            .as_deref()
            .map(|p| resolve_path_lexical(&env, p))
            .unwrap_or_else(|| env.home_dir.clone());

        if opts.mode == RestoreMode::Handoff || opts.dry_run {
            let handoff_bundle =
                materialize_handoff_bundle(&env, snapshot, opts.out_dir.as_deref())?;
            let prompt_launch =
                build_agy_cli_prompt_command(&handoff_bundle.handoff_path, Some(&target_cwd));
            return Ok(RestoreResult {
                harness: self.id(),
                mode: RestoreMode::Handoff,
                conversation_id: opts.target_conversation_id.clone(),
                native_path: None,
                backup_path: None,
                handoff_path: Some(handoff_bundle.handoff_path.clone()),
                launch_command: Some(prompt_launch.clone()),
                instructions: format!(
                    "Materialized Antigravity CLI handoff bundle at: {}\nContinue interactively in agy CLI: {prompt_launch}",
                    handoff_bundle.handoff_path.display()
                ),
                warnings: Vec::new(),
            });
        }

        if opts.mode == RestoreMode::AgyCli {
            let handoff_bundle =
                materialize_handoff_bundle(&env, snapshot, opts.out_dir.as_deref())?;
            let prompt_launch =
                build_agy_cli_prompt_command(&handoff_bundle.handoff_path, Some(&target_cwd));
            return Ok(RestoreResult {
                harness: self.id(),
                mode: RestoreMode::AgyCli,
                conversation_id: opts.target_conversation_id.clone(),
                native_path: None,
                backup_path: None,
                handoff_path: Some(handoff_bundle.handoff_path.clone()),
                launch_command: Some(prompt_launch.clone()),
                instructions: format!(
                    "Handoff bundle ready at: {}\nLaunch Antigravity CLI with:\n  {prompt_launch}",
                    handoff_bundle.handoff_path.display()
                ),
                warnings: Vec::new(),
            });
        }

        if env.is_tcc_protected(&agy_cli_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: agy_cli_dir.display().to_string(),
            });
        }
        let handoff_bundle = materialize_handoff_bundle(&env, snapshot, opts.out_dir.as_deref())?;
        let prompt_launch =
            build_agy_cli_prompt_command(&handoff_bundle.handoff_path, Some(&target_cwd));

        // Cross-surface read: `.huma-native/agy-cli/*` OR `.huma-native/antigravity/*`
        let db_artifact = find_artifact_by_paths(
            &snapshot.artifacts,
            &[AGY_CLI_NATIVE_DB_KEY, ANTIGRAVITY_NATIVE_DB_KEY],
        );
        let pb_artifact = find_artifact_by_paths(
            &snapshot.artifacts,
            &[AGY_CLI_NATIVE_PB_KEY, ANTIGRAVITY_NATIVE_PB_KEY],
        );
        let (native_artifact, native_kind) = match (db_artifact, pb_artifact) {
            (Some(db), _) => (Some(db), "db"),
            (None, Some(pb)) => (Some(pb), "pb"),
            (None, None) => (None, "db"),
        };

        if let Some(art) = native_artifact {
            if art.bytes.is_empty() {
                return Err(AdapterError::RestoreFailed {
                    harness: self.id(),
                    message: format!(
                        "Native Antigravity CLI .{native_kind} blob for \"{}\" is empty or not hydrated locally.",
                        snapshot.session.display_slug
                    ),
                });
            }
            if native_kind == "db" && !is_valid_sqlite_bytes(&art.bytes) {
                return Err(AdapterError::RestoreFailed {
                    harness: self.id(),
                    message: format!(
                        "Native Antigravity CLI .db mirror for \"{}\" is not a valid SQLite database.",
                        snapshot.session.display_slug
                    ),
                });
            }
        }

        let saved_summary: Option<AntigravitySummaryRow> = find_artifact_by_paths(
            &snapshot.artifacts,
            &[AGY_CLI_NATIVE_SUMMARY_KEY, ANTIGRAVITY_NATIVE_SUMMARY_KEY],
        )
        .and_then(|a| serde_json::from_slice::<AntigravitySummaryRow>(&a.bytes).ok());

        let raw_summary_artifact = find_artifact_by_paths(
            &snapshot.artifacts,
            &[
                AGY_CLI_NATIVE_RAW_SUMMARY_KEY,
                ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY,
            ],
        );
        let annotations_artifact = find_artifact_by_paths(
            &snapshot.artifacts,
            &[
                AGY_CLI_NATIVE_ANNOTATIONS_KEY,
                ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY,
            ],
        );

        let orig_conv_id = saved_summary
            .as_ref()
            .map(|s| s.conversation_id.clone())
            .or_else(|| snapshot.head.source_conversation_id.clone())
            .or_else(|| snapshot.session.origin_conversation_id.clone());

        // Strict security: explicit `target_conversation_id` MUST be sanitized (error on traversal
        // or shell metacharacters). Implicit saved/source IDs that are unsafe are replaced with UUIDv4.
        let conversation_id = if let Some(explicit) = opts.target_conversation_id.as_deref() {
            sanitize_safe_id(explicit)?
        } else {
            let safe_saved = saved_summary
                .as_ref()
                .map(|s| s.conversation_id.trim())
                .filter(|s| is_safe_id(s))
                .map(ToString::to_string);
            let safe_source = if matches!(
                snapshot.head.harness,
                HarnessId::AgyCli | HarnessId::Antigravity
            ) {
                snapshot
                    .head
                    .source_conversation_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| is_safe_id(s))
                    .map(ToString::to_string)
            } else {
                None
            };
            safe_saved
                .or(safe_source)
                .unwrap_or_else(|| Uuid::new_v4().to_string())
        };

        let force_rewrite_ids = opts.target_conversation_id.is_some()
            && orig_conv_id.as_deref() != Some(conversation_id.as_str());

        let target_workspace_uris = vec![path_to_file_url(&target_cwd)];
        let workspace_uris_json = serde_json::to_string(&target_workspace_uris)?;
        let resolved_project_id = "default-cli-project";

        let mut final_conv_bytes: Option<Vec<u8>> = native_artifact.map(|a| a.bytes.clone());
        let mut trajectory_id = conversation_id.clone();
        let mut step_count_from_db: Option<u64> = None;
        let mut patched_trajectory_metadata: Option<Vec<u8>> = None;

        if let Some(ref raw_bytes) = final_conv_bytes {
            if native_kind == "db" {
                let prepared = prepare_patched_conversation_db_bytes(
                    raw_bytes,
                    &PrepareConversationDbOptions {
                        conversation_id: &conversation_id,
                        workspace_uris: &target_workspace_uris,
                        project_id: resolved_project_id,
                        created_at_iso: Some(&snapshot.session.created_at),
                        force_rewrite_ids,
                    },
                )?;
                final_conv_bytes = Some(prepared.db_bytes);
                if let Some(tid) = prepared.trajectory_id {
                    trajectory_id = tid;
                }
                step_count_from_db = prepared.step_count_from_db;
                patched_trajectory_metadata = prepared.patched_trajectory_metadata;
            }
        }

        let target_conv_path = agy_cli_dir
            .join("conversations")
            .join(format!("{conversation_id}.{native_kind}"));
        let brain_conv_dir = agy_cli_dir.join("brain").join(&conversation_id);
        let logs_dir = brain_conv_dir.join(".system_generated").join("logs");
        let transcript_path = logs_dir.join("transcript.jsonl");

        // Collision guard
        if let Some(ref conv_bytes) = final_conv_bytes {
            if target_conv_path.is_file() && !opts.force {
                let matches_existing = if native_kind == "db" {
                    sqlite_db_content_equals(&target_conv_path, conv_bytes)
                } else {
                    fs::read(&target_conv_path)
                        .map(|b| b == *conv_bytes)
                        .unwrap_or(false)
                };
                if !matches_existing {
                    return Err(AdapterError::RestoreFailed {
                        harness: self.id(),
                        message: format!(
                            "Antigravity CLI conversation file \"{}\" already exists with different content. Pass force to overwrite it safely.",
                            target_conv_path.display()
                        ),
                    });
                }
            }
        } else if transcript_path.is_file() && !opts.force {
            return Err(AdapterError::RestoreFailed {
                harness: self.id(),
                message: format!(
                    "Antigravity CLI transcript already exists at \"{}\". Pass force to overwrite it safely.",
                    transcript_path.display()
                ),
            });
        }

        let summaries_db_path = agy_cli_dir.join("conversation_summaries.db");
        let summaries_backup = backup_existing_file(
            &agy_cli_dir,
            &summaries_db_path,
            "conversation_summaries",
            ".db",
        )?;
        let conv_backup = if final_conv_bytes.is_some() {
            backup_existing_file(
                &agy_cli_dir,
                &target_conv_path,
                &format!("conversation-{conversation_id}"),
                &format!(".{native_kind}"),
            )?
        } else {
            None
        };

        if let Some(ref conv_bytes) = final_conv_bytes {
            atomic_write_file(&target_conv_path, conv_bytes)?;
            if native_kind == "db" {
                remove_sqlite_sidecars(&target_conv_path);
            }
        }

        fs::create_dir_all(&brain_conv_dir)?;
        let mut wrote_mirrored_transcript = false;

        for art in &snapshot.artifacts {
            let Some(safe_rel) = normalize_safe_relative_path(&art.relative_path) else {
                continue;
            };
            if safe_rel == AGY_CLI_NATIVE_TRANSCRIPT_KEY
                || safe_rel == ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY
            {
                atomic_write_file(&transcript_path, &art.bytes)?;
                wrote_mirrored_transcript = true;
                continue;
            }
            if safe_rel == AGY_CLI_NATIVE_TRANSCRIPT_FULL_KEY
                || safe_rel == ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY
            {
                atomic_write_file(&logs_dir.join("transcript_full.jsonl"), &art.bytes)?;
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

        if !wrote_mirrored_transcript {
            let synthesized = serialize_turns_to_antigravity_jsonl(&snapshot.turns);
            atomic_write_file(&transcript_path, synthesized.as_bytes())?;
        }

        let resolved_title = resolve_non_placeholder_native_title(
            saved_summary.as_ref().map(|s| s.title.as_str()),
            &snapshot.session.title,
        );

        let annotations_target = agy_cli_dir
            .join("annotations")
            .join(format!("{conversation_id}.pbtxt"));
        if let Some(ann) = annotations_artifact
            .filter(|a| !a.bytes.is_empty() && !is_placeholder_only_annotations_pbtxt(&a.bytes))
        {
            atomic_write_file(&annotations_target, &ann.bytes)?;
        } else if !annotations_target.is_file() && !resolved_title.is_empty() {
            let title_json = serde_json::to_string(&resolved_title)?;
            atomic_write_file(
                &annotations_target,
                format!("title:{title_json}\n").as_bytes(),
            )?;
        }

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
            project_id: resolved_project_id,
            patched_trajectory_metadata: patched_trajectory_metadata.as_deref(),
            force_rewrite_ids,
        })?;

        // CLI writes field 1 ONLY (`include_mod_time_map = false`) to `jetbox_summaries_proto.pb`
        let (proto_path, proto_backup) = upsert_summaries_state_proto_file(
            &agy_cli_dir,
            CLI_SUMMARIES_PROTO_FILENAME,
            &conversation_id,
            &final_raw_summary,
            None,
            false,
        )?;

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
                project_id: resolved_project_id,
                agent_name: saved_summary
                    .as_ref()
                    .and_then(|s| s.agent_name.as_deref())
                    .unwrap_or(""),
                parent_conversation_id: saved_summary
                    .as_ref()
                    .map(|s| s.parent_conversation_id.as_str())
                    .unwrap_or(""),
                nesting_depth: saved_summary.as_ref().map(|s| s.nesting_depth).unwrap_or(0),
                app_data_dir: "antigravity-cli",
                raw_summary: &final_raw_summary,
                group_id: saved_summary
                    .as_ref()
                    .and_then(|s| s.group_id.as_deref())
                    .unwrap_or(""),
            },
        )?;

        let target_cwd_str = target_cwd.to_string_lossy().into_owned();
        update_last_conversations_cache(&agy_cli_dir, &target_cwd_str, &conversation_id)?;
        update_conversation_metadata_cache(&agy_cli_dir, &conversation_id, &resolved_last_mod_iso)?;

        let has_native_mirror = final_conv_bytes.is_some();
        let launch_command = if has_native_mirror {
            build_agy_cli_resume_command(&conversation_id, Some(&target_cwd))?
        } else {
            prompt_launch
        };
        let native_path = if has_native_mirror {
            target_conv_path
        } else {
            transcript_path
        };

        let backup_path = summaries_backup.or(conv_backup).or(proto_backup);
        let instructions = format!(
            "Restored Antigravity CLI session \"{resolved_title}\" ({conversation_id}) to {}\n  Native Path: {}\n  Index Proto: {}\n  Resume CLI:  {launch_command}",
            agy_cli_dir.display(),
            native_path.display(),
            proto_path.display()
        );

        Ok(RestoreResult {
            harness: self.id(),
            mode: RestoreMode::Native,
            conversation_id: Some(conversation_id),
            native_path: Some(native_path),
            backup_path,
            handoff_path: Some(handoff_bundle.handoff_path),
            launch_command: Some(launch_command),
            instructions,
            warnings: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use serde_json::json;
    use tempfile::TempDir;

    #[tokio::test]
    async fn agy_cli_skips_subagent_race_empty_stubs_and_falls_back_to_preview() {
        let tmp = TempDir::new().unwrap();
        let env = AdapterEnv::with_home(tmp.path());
        let cli_dir = tmp.path().join(".gemini/antigravity-cli");
        fs::create_dir_all(cli_dir.join("conversations")).unwrap();

        // 1. Subagent race (`db_row == None`, transcript has only SYSTEM_MESSAGE) -> skip
        let race_subagent = "clirace1-1111-2222-3333-444455556666";
        let logs = cli_dir
            .join("brain")
            .join(race_subagent)
            .join(".system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(
            logs.join("transcript.jsonl"),
            format!(
                "{}\n",
                json!({
                    "step_index": 0,
                    "type": "SYSTEM_MESSAGE",
                    "created_at": "2026-12-05T10:00:00Z",
                    "content": "swarm assignment"
                })
            ),
        )
        .unwrap();

        // 2. Empty 0-step `0001-01-01` `.db` ghost stub -> skip
        let empty_stub = "clistub1-1111-2222-3333-444455556666";
        fs::write(
            cli_dir
                .join("conversations")
                .join(format!("{empty_stub}.db")),
            b"empty-db-stub",
        )
        .unwrap();

        // 3. Row with empty `title` and non-empty `preview` -> keep & use preview title
        let preview_id = "cliprev1-1111-2222-3333-444455556666";
        fs::write(
            cli_dir
                .join("conversations")
                .join(format!("{preview_id}.db")),
            b"preview-db",
        )
        .unwrap();

        {
            let conn = Connection::open(cli_dir.join("conversation_summaries.db")).unwrap();
            conn.execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT,
                    preview TEXT,
                    step_count INTEGER,
                    last_modified_time DATETIME,
                    workspace_uris TEXT,
                    status TEXT,
                    source TEXT,
                    project_id TEXT,
                    agent_name TEXT,
                    parent_conversation_id TEXT,
                    nesting_depth INTEGER,
                    app_data_dir TEXT
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, '', '', 0, '0001-01-01 00:00:00+00:00', '', 'IDLE', '', 'default-cli-project', '', '', 0, 'antigravity-cli')",
                [empty_stub],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, '', 'CLI preview recovered title', 2, '2026-12-05T10:05:00Z', '[]', 'IDLE', '', 'default-cli-project', '', '', 0, 'antigravity-cli')",
                [preview_id],
            )
            .unwrap();
        }

        let adapter = AgyCliAdapter::new();
        let listed = adapter
            .list_sessions(&ListFilter {
                env: Some(env.clone()),
                include_subagents: false,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].conversation_id, preview_id);
        assert_eq!(listed[0].title, "CLI preview recovered title");

        let exported = adapter
            .export_session(
                preview_id,
                &ExportOptions {
                    env: Some(env),
                    include_native_mirror: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(exported.title, "CLI preview recovered title");
    }

    #[tokio::test]
    async fn v233_agy_cli_restore_omits_generic_placeholder_titles() {
        use crate::tier1::antigravity::proto_wire::{
            parse_proto_fields, read_bytes_field, read_string_field,
        };
        use crate::types::HydratedBranchHead;
        use huma_core::hlc::Hlc;
        use huma_core::ids::{ContentHash, HeadId, ProjectId, SessionId};
        use huma_core::model::{
            HeadStatus, Session, SessionHead, SessionVisibility, SnapshotKind, SnapshotObject,
        };

        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let cli_dir = home.join(".gemini").join("antigravity-cli");
        let ws = home.join("code").join("huma");
        fs::create_dir_all(&cli_dir).unwrap();
        fs::create_dir_all(&ws).unwrap();
        let env = AdapterEnv::with_home(&home);

        let conv_id = "fffd3476-1111-4222-8333-444455556666";
        let session_id = SessionId::new_random_v7();
        let head_id = HeadId::new("pc-a", HarnessId::AgyCli, "main");
        let snap_hash = ContentHash::parse("c".repeat(64)).unwrap();
        let created_at = "2026-12-05T10:00:00Z".to_string();
        let zero_hlc = Hlc::zero([0u8; 8]);
        let snapshot = HydratedHeadSnapshot {
            session: Session {
                session_id,
                org_id: huma_core::ids::OrgId::local(),
                project_id: ProjectId::new("git-1111222233334444").unwrap(),
                origin_device_id: "pc-a".to_string(),
                origin_harness: HarnessId::AgyCli,
                origin_conversation_id: Some(conv_id.to_string()),
                display_slug: "fffd3476".to_string(),
                title: "Antigravity CLI Session fffd3476".to_string(),
                title_hlc: zero_hlc,
                visibility: SessionVisibility::Private,
                visibility_hlc: zero_hlc,
                archived: false,
                archived_hlc: zero_hlc,
                created_at: created_at.clone(),
                updated_hlc: zero_hlc,
            },
            head: SessionHead {
                session_id,
                head_id: head_id.clone(),
                owner_device_id: "pc-a".to_string(),
                owner_actor_id: None,
                harness: HarnessId::AgyCli,
                source_conversation_id: Some(conv_id.to_string()),
                head_snapshot_hash: Some(snap_hash.clone()),
                tip_turn_hash: None,
                forked_from: None,
                status: HeadStatus::Active,
                turn_count: 0,
                artifact_count: 0,
                has_native_mirror: false,
                native_mirror_hydrated: false,
                native_mirror_redacted: false,
                last_turn_at: None,
                updated_hlc: zero_hlc,
            },
            snapshot: SnapshotObject {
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
                created_at,
                hlc: zero_hlc,
            },
            turns: Vec::new(),
            artifacts: Vec::new(),
            context_markdown: None,
            extra_heads: Vec::<HydratedBranchHead>::new(),
        };

        let adapter = AgyCliAdapter::new();
        adapter
            .restore_head(
                &snapshot,
                &RestoreOptions {
                    env: Some(env),
                    target_project_path: Some(ws),
                    target_conversation_id: Some(conv_id.to_string()),
                    mode: RestoreMode::Native,
                    force: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert!(!cli_dir
            .join("annotations")
            .join(format!("{conv_id}.pbtxt"))
            .exists());
        let conn = Connection::open(cli_dir.join("conversation_summaries.db")).unwrap();
        let (title, raw_summary): (String, Vec<u8>) = conn
            .query_row(
                "SELECT title, raw_summary FROM conversation_summaries WHERE conversation_id = ?1",
                [conv_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(title, "");
        let fields = parse_proto_fields(&raw_summary).unwrap();
        assert_eq!(read_string_field(&fields, 1), None);
        assert_eq!(read_bytes_field(&fields, 15), None);
    }
}
