//! Zero-`git`-dependency lossless, idempotent `v1 -> v2` repository migration engine
//! (`PHASE1_SPEC.md` §8.1).
//!
//! Directly traverses `<v1_home>/config.json`, `<v1_home>/device-paths.json`,
//! `<v1_home>/repo/projects/*/project.yaml`, `sessions/*/meta.yaml`, `turns/*.json`,
//! `artifacts/**`, `context.md`, `merges/*`, and `<v1_home>/cache/blobs/sha256/<p>/<sha>`
//! in pure Rust — **zero `git` subprocess calls** and **strictly read-only** with respect to
//! `<v1_home>`.

use crate::cas::{
    pack_entry_for_snapshot, pack_entry_for_synthesize_note, pack_entry_for_turn, LocalCasStore,
};
use crate::crypto::legacy::{decode_v1_payload, LegacySecret};
use crate::db::{LocalChunkRecord, OutboxEventRecord, V2Database};
use crate::error::{CoreError, CoreResult};
use crate::hash::{
    hash_snapshot, hash_turn, sha256_bytes, to_canonical_json_bytes, SnapshotHashInput,
    TurnHashInput,
};
use crate::hlc::{Hlc, MAX_PHYSICAL_MS};
use crate::ids::{
    display_slugify, sanitize_device_id, ContentHash, HarnessId, HeadId, OrgId, ProjectId,
    SessionId, GLOBAL_PROJECT_ID,
};
use crate::model::{
    ArtifactEntry, ArtifactKind, CodeProvenance, DlpStatus, HeadStatus, HwalEvent,
    HwalEventPayload, LocalHeadBinding, Project, ProjectKind, Session, SessionHead,
    SessionVisibility, SnapshotKind, SnapshotObject, TagOp, TokenUsage, ToolCall, TurnObject,
    TurnRole, TurnStatus, TurnType,
};
use crate::traits::{CasStore, PackEntry};
use crate::wal::hwal_event_to_outbox_record;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use uuid::Uuid;

/// Verification report written into `<v2_home>/.migrated-from-v1.json` (`PHASE1_SPEC.md` §8.1).
pub const MIGRATION_REPORT_FILENAME: &str = ".migrated-from-v1.json";

/// Migrated v1 configuration summary written into `<v2_home>/migrated-config.json`.
pub const MIGRATED_CONFIG_FILENAME: &str = "migrated-config.json";

/// Device paths mapping copied read-only from `<v1_home>/device-paths.json` if present.
pub const DEVICE_PATHS_FILENAME: &str = "device-paths.json";

/// Suffix identifying v1 externalized large-blob pointer files inside `artifacts/**`.
pub const BLOB_POINTER_SUFFIX: &str = ".huma-blob.json";

/// Branch segment used for root heads migrated from v1 (`<device>:<harness>:v1-migrated`).
pub const V1_MIGRATED_HEAD_BRANCH: &str = "v1-migrated";

/// Domain prefix for deterministic idempotent outbox event IDs generated during migration.
const V1_MIGRATION_EVENT_DOMAIN: &[u8] = b"huma:v1-migrate:event:v2\0";

static MIGRATE_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// Public Configuration, Progress & Report DTOs
// ---------------------------------------------------------------------------

/// Options governing a `v1 -> v2` migration run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationOptions {
    /// Optional explicit local device ID override. When `None`, uses `<v1_home>/config.json`'s
    /// `deviceId`, falling back to `"v1-local-device"`.
    pub local_device_id: Option<String>,
    /// Target organization identifier (defaults to [`OrgId::local`]).
    pub org_id: OrgId,
    /// Optional v1 encryption passphrase or raw key (`hex:...`, `base64:...`, 64-char hex,
    /// 44-char base64, or passphrase) for decoding legacy `HUMAENC1`-encrypted cached blobs.
    pub legacy_decryption_secret: Option<String>,
    /// Whether to enqueue deterministic idempotent `outbox_events` for future Mode A remote sync.
    pub enqueue_outbox_events: bool,
}

impl Default for MigrationOptions {
    fn default() -> Self {
        Self {
            local_device_id: None,
            org_id: OrgId::local(),
            legacy_decryption_secret: None,
            enqueue_outbox_events: true,
        }
    }
}

/// High-level phase reported via the `progress_cb` callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationPhase {
    ReadingConfig,
    ScanningProjects,
    MigratingProject,
    MigratingSession,
    WritingReport,
    Completed,
}

/// Incremental progress update emitted by [`migrate_v1_repo`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationProgress {
    pub phase: MigrationPhase,
    pub projects_completed: usize,
    pub projects_total: usize,
    pub sessions_completed: usize,
    pub sessions_total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_session_slug: Option<String>,
}

/// Preserved harness enable/disable entry from `<v1_home>/config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigratedHarnessConfig {
    #[serde(default)]
    pub detected: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_at: Option<String>,
}

/// Preserved v1 configuration summary saved into `<v2_home>/migrated-config.json` and embedded
/// inside [`MigrationReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigratedConfigSummary {
    pub source_config_found: bool,
    pub device_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    pub auto_sync: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_remote: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_profile: Option<String>,
    pub harnesses: BTreeMap<String, MigratedHarnessConfig>,
    pub remotes: BTreeMap<String, Value>,
    pub device_paths_copied: bool,
}

/// Record of a v1 `.huma-blob.json` whose cached payload was not present locally on disk.
///
/// Migration does not fail on missing blobs; instead the artifact entry is recorded with an empty
/// chunk list, `native_mirror_hydrated` is marked `false` (`0`), and this record is emitted for
/// deferred lazy hydration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingBlobRecord {
    pub project_id: ProjectId,
    pub session_id: SessionId,
    pub v1_session_slug: String,
    pub relative_path: String,
    pub sha256: ContentHash,
    pub size_bytes: u64,
    pub storage_key: String,
}

/// Per-session deterministic verification manifest included in `.migrated-from-v1.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigratedSessionManifest {
    pub project_id: ProjectId,
    pub v1_session_id: String,
    pub v1_session_slug: String,
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub snapshot_hash: ContentHash,
    pub pack_hash: ContentHash,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tip_turn_hash: Option<ContentHash>,
    pub turn_count: u64,
    pub artifact_count: u64,
    pub merge_count: u64,
    pub has_native_mirror: bool,
    pub native_mirror_hydrated: bool,
    /// Deterministic SHA-256 over canonical JSON of turn hashes, artifact checksums, and merges.
    pub content_manifest_sha256: ContentHash,
    /// Logical artifact path -> raw content SHA-256 checksum.
    pub artifact_checksums: BTreeMap<String, ContentHash>,
}

/// Complete verification report returned by [`migrate_v1_repo`] and persisted to
/// `<v2_home>/.migrated-from-v1.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationReport {
    pub schema_version: u32,
    pub migrated_at: String,
    pub v1_home: String,
    pub v2_home: String,
    pub report_path: String,
    pub migrated_config_path: String,
    pub config_summary: MigratedConfigSummary,
    pub v1_project_count: u64,
    pub v2_project_count: u64,
    pub v1_session_count: u64,
    pub v2_session_count: u64,
    pub v1_turn_count: u64,
    pub v2_turn_count: u64,
    /// Logical v1 artifacts (post-RC-4 deduplication, including `context.md` when present).
    pub v1_artifact_count: u64,
    /// Verified `snapshot_artifacts` entries persisted in v2 across migrated sessions.
    pub v2_artifact_count: u64,
    pub context_files_migrated: u64,
    pub merges_migrated: u64,
    pub rc4_duplicates_skipped: u64,
    pub chunks_written_new: u64,
    pub packs_written: u64,
    pub missing_blobs: Vec<MissingBlobRecord>,
    /// Overall deterministic SHA-256 manifest checksum across all migrated sessions.
    pub manifest_checksum_sha256: ContentHash,
    pub sessions: Vec<MigratedSessionManifest>,
}

// ---------------------------------------------------------------------------
// v1 On-Disk Schema Deserialization Models
// ---------------------------------------------------------------------------

fn default_true() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1ConfigFile {
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    device_name: Option<String>,
    #[serde(default)]
    default_branch: Option<String>,
    #[serde(default)]
    auto_sync: bool,
    #[serde(default)]
    default_remote: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    resource_profile: Option<String>,
    #[serde(default)]
    harnesses: BTreeMap<String, MigratedHarnessConfig>,
    #[serde(default)]
    remotes: BTreeMap<String, Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1ProjectMeta {
    #[serde(default)]
    fingerprint: Option<String>,
    name: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    git_root_commit: Option<String>,
    #[serde(default)]
    git_remote_url: Option<String>,
    #[serde(default)]
    harnesses: Vec<String>,
    created_at: String,
    #[serde(default)]
    updated_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1SessionMeta {
    id: String,
    #[serde(default)]
    slug: Option<String>,
    title: String,
    source_harness: String,
    #[serde(default)]
    source_conversation_id: Option<String>,
    source_device: String,
    #[serde(default)]
    code_commit_sha: Option<String>,
    #[serde(default)]
    code_branch: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    created_at: String,
    #[serde(default)]
    updated_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1TurnFile {
    id: String,
    #[serde(default)]
    sequence: u64,
    #[serde(default)]
    step_index: Option<u64>,
    role: String,
    #[serde(default, rename = "type")]
    turn_type: Option<String>,
    #[serde(default)]
    source_harness: Option<String>,
    #[serde(default)]
    source_device: Option<String>,
    created_at: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    content: String,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ToolCall>,
    #[serde(default)]
    usage: Option<TokenUsage>,
    #[serde(default)]
    parent_turn_id: Option<String>,
    #[serde(default)]
    metadata: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1BlobPointer {
    sha256: String,
    #[serde(default)]
    size_bytes: u64,
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    original_filename: Option<String>,
    #[serde(default)]
    storage_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1MergeConflictResolution {
    topic: String,
    resolution: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chosen_side: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1MergeRecord {
    #[serde(default = "default_v1_schema_version")]
    schema_version: u32,
    id: String,
    merged_at: String,
    base_commit: String,
    ours_branch: String,
    ours_commit: String,
    theirs_branch: String,
    theirs_commit: String,
    strategy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    llm_provider: Option<String>,
    #[serde(default)]
    conflicts_resolved: Vec<V1MergeConflictResolution>,
    summary: String,
}

fn default_v1_schema_version() -> u32 {
    1
}

/// Wrapper packed into `HPACK1` (`PackEntryKind::SynthesizeNote`) for legacy v1 merge records.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MigratedV1MergeNote {
    kind: &'static str,
    session_id: SessionId,
    head_id: HeadId,
    source_file: String,
    record: V1MergeRecord,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionManifestHashPayload {
    project_id: ProjectId,
    session_id: SessionId,
    head_id: HeadId,
    turn_hashes: Vec<ContentHash>,
    artifact_checksums: BTreeMap<String, ContentHash>,
    merge_checksums: Vec<(String, ContentHash)>,
}

struct DiscoveredProject {
    dir_name: String,
    project_dir: PathBuf,
    meta: V1ProjectMeta,
    project_id: ProjectId,
    session_dirs: Vec<(String, PathBuf)>,
}

// ---------------------------------------------------------------------------
// Public Entry Point
// ---------------------------------------------------------------------------

/// Migrates an existing v1 `~/.huma` home directory into a v2 SQLite + FastCDC CAS store
/// without invoking `git` and without mutating anything under `v1_home`.
///
/// Re-running `migrate_v1_repo` against the same `v1_home`, `db`, and `cas` is 100% idempotent:
/// deterministic UUIDv7 `SessionId`s, deterministic `TurnHash`es, deterministic `SnapshotHash`es,
/// deterministic `HPACK1` batches, and content-addressed FastCDC chunks ensure zero duplicate
/// sessions, heads, turns, artifacts, packs, or chunks.
pub fn migrate_v1_repo<F>(
    v1_home: &Path,
    v2_home: &Path,
    db: &V2Database,
    cas: &LocalCasStore,
    opts: &MigrationOptions,
    mut progress_cb: F,
) -> CoreResult<MigrationReport>
where
    F: FnMut(MigrationProgress),
{
    let repo_dir = v1_home.join("repo");
    if !repo_dir.is_dir() {
        return Err(CoreError::Migration(format!(
            "v1 repository directory not found at '{}'",
            repo_dir.display()
        )));
    }

    fs::create_dir_all(v2_home)?;

    // -----------------------------------------------------------------------
    // Step 1: Read <v1_home>/config.json & copy <v1_home>/device-paths.json
    // -----------------------------------------------------------------------
    progress_cb(MigrationProgress {
        phase: MigrationPhase::ReadingConfig,
        projects_completed: 0,
        projects_total: 0,
        sessions_completed: 0,
        sessions_total: 0,
        current_project_id: None,
        current_session_slug: None,
    });

    let config_summary = read_and_persist_v1_config(v1_home, v2_home, opts)?;
    let local_device_id = opts
        .local_device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&config_summary.device_id)
        .to_string();
    let local_device_sanitized = sanitize_device_id(&local_device_id);
    let migrated_config_path = v2_home.join(MIGRATED_CONFIG_FILENAME);

    // -----------------------------------------------------------------------
    // Step 2: Discover projects and sessions (deterministic sorted traversal)
    // -----------------------------------------------------------------------
    progress_cb(MigrationProgress {
        phase: MigrationPhase::ScanningProjects,
        projects_completed: 0,
        projects_total: 0,
        sessions_completed: 0,
        sessions_total: 0,
        current_project_id: None,
        current_session_slug: None,
    });

    let projects_root = repo_dir.join("projects");
    let discovered_projects = discover_v1_projects(&projects_root)?;
    let projects_total = discovered_projects.len();
    let sessions_total: usize = discovered_projects
        .iter()
        .map(|p| p.session_dirs.len())
        .sum();

    let legacy_secret = opts
        .legacy_decryption_secret
        .as_deref()
        .map(LegacySecret::Text);

    // -----------------------------------------------------------------------
    // Step 3: Migrate each project and all of its sessions
    // -----------------------------------------------------------------------
    let mut v1_project_count = 0u64;
    let mut v1_session_count = 0u64;
    let mut v1_turn_count = 0u64;
    let mut v1_artifact_count = 0u64;
    let mut context_files_migrated = 0u64;
    let mut merges_migrated = 0u64;
    let mut rc4_duplicates_skipped = 0u64;
    let mut chunks_written_new = 0u64;
    let mut packs_written = 0u64;
    let mut missing_blobs: Vec<MissingBlobRecord> = Vec::new();
    let mut session_manifests: Vec<MigratedSessionManifest> = Vec::new();
    let mut migrated_project_ids: Vec<ProjectId> = Vec::new();

    let mut projects_completed = 0usize;
    let mut sessions_completed = 0usize;

    for proj in &discovered_projects {
        progress_cb(MigrationProgress {
            phase: MigrationPhase::MigratingProject,
            projects_completed,
            projects_total,
            sessions_completed,
            sessions_total,
            current_project_id: Some(proj.project_id.to_string()),
            current_session_slug: None,
        });

        let project_record = build_v2_project(proj, &opts.org_id, &local_device_id)?;
        let project_outbox = if opts.enqueue_outbox_events {
            Some(build_project_outbox_event(&project_record)?)
        } else {
            None
        };

        db.with_immediate_tx(|tx| {
            tx.upsert_project(&project_record)?;
            if let Some(ref ev) = project_outbox {
                tx.enqueue_outbox_event(ev)?;
            }
            Ok(())
        })?;

        v1_project_count += 1;
        migrated_project_ids.push(proj.project_id.clone());

        let mut extra_project_harnesses: BTreeSet<HarnessId> =
            project_record.harnesses.iter().copied().collect();

        for (session_dir_name, session_dir) in &proj.session_dirs {
            progress_cb(MigrationProgress {
                phase: MigrationPhase::MigratingSession,
                projects_completed,
                projects_total,
                sessions_completed,
                sessions_total,
                current_project_id: Some(proj.project_id.to_string()),
                current_session_slug: Some(session_dir_name.clone()),
            });

            let outcome = migrate_single_v1_session(
                v1_home,
                db,
                cas,
                proj,
                session_dir_name,
                session_dir,
                &opts.org_id,
                &local_device_id,
                &local_device_sanitized,
                legacy_secret,
                opts.enqueue_outbox_events,
            )?;

            extra_project_harnesses.extend(outcome.observed_harnesses);
            v1_session_count += 1;
            v1_turn_count += outcome.manifest.turn_count;
            v1_artifact_count += outcome.manifest.artifact_count;
            context_files_migrated += u64::from(outcome.had_context);
            merges_migrated += outcome.manifest.merge_count;
            rc4_duplicates_skipped += outcome.rc4_duplicates_skipped;
            chunks_written_new += outcome.chunks_written_new;
            packs_written += 1;
            missing_blobs.extend(outcome.missing_blobs);
            session_manifests.push(outcome.manifest);

            sessions_completed += 1;
        }

        // Union any harnesses observed inside sessions/turns back onto the project's OR-Set.
        let updated_harnesses: Vec<HarnessId> = extra_project_harnesses.into_iter().collect();
        if updated_harnesses != project_record.harnesses {
            let mut updated_proj = project_record;
            updated_proj.harnesses = updated_harnesses;
            db.upsert_project(&updated_proj)?;
        }

        projects_completed += 1;
    }

    // -----------------------------------------------------------------------
    // Step 4: Verify persisted v2 counts & write <v2_home>/.migrated-from-v1.json
    // -----------------------------------------------------------------------
    progress_cb(MigrationProgress {
        phase: MigrationPhase::WritingReport,
        projects_completed,
        projects_total,
        sessions_completed,
        sessions_total,
        current_project_id: None,
        current_session_slug: None,
    });

    session_manifests.sort_by(|a, b| {
        a.project_id
            .cmp(&b.project_id)
            .then_with(|| a.v1_session_slug.cmp(&b.v1_session_slug))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    missing_blobs.sort_by(|a, b| {
        a.project_id
            .cmp(&b.project_id)
            .then_with(|| a.v1_session_slug.cmp(&b.v1_session_slug))
            .then_with(|| a.relative_path.cmp(&b.relative_path))
    });

    let mut v2_project_count = 0u64;
    for pid in &migrated_project_ids {
        if db.get_project(pid)?.is_some() {
            v2_project_count += 1;
        }
    }

    let mut v2_session_count = 0u64;
    let mut v2_turn_count = 0u64;
    let mut v2_artifact_count = 0u64;
    for manifest in &session_manifests {
        if db.get_session(manifest.session_id)?.is_some() {
            v2_session_count += 1;
        }
        let chain = db.get_head_turn_chain(manifest.session_id, &manifest.head_id)?;
        v2_turn_count += chain.len() as u64;
        if let Some(snap) = db.get_snapshot(&manifest.snapshot_hash)? {
            v2_artifact_count += snap.artifacts.len() as u64;
        }
    }

    let manifest_canonical = to_canonical_json_bytes(&session_manifests)?;
    let manifest_checksum_sha256 = ContentHash::from_bytes(sha256_bytes(&manifest_canonical));

    let report_path = v2_home.join(MIGRATION_REPORT_FILENAME);
    let report = MigrationReport {
        schema_version: 2,
        migrated_at: Utc::now().to_rfc3339(),
        v1_home: v1_home.display().to_string(),
        v2_home: v2_home.display().to_string(),
        report_path: report_path.display().to_string(),
        migrated_config_path: migrated_config_path.display().to_string(),
        config_summary,
        v1_project_count,
        v2_project_count,
        v1_session_count,
        v2_session_count,
        v1_turn_count,
        v2_turn_count,
        v1_artifact_count,
        v2_artifact_count,
        context_files_migrated,
        merges_migrated,
        rc4_duplicates_skipped,
        chunks_written_new,
        packs_written,
        missing_blobs,
        manifest_checksum_sha256,
        sessions: session_manifests,
    };

    let report_json = format!("{}\n", serde_json::to_string_pretty(&report)?);
    atomic_write_file(&report_path, report_json.as_bytes())?;

    progress_cb(MigrationProgress {
        phase: MigrationPhase::Completed,
        projects_completed,
        projects_total,
        sessions_completed,
        sessions_total,
        current_project_id: None,
        current_session_slug: None,
    });

    Ok(report)
}

// ---------------------------------------------------------------------------
// Step 1: Config & Device Paths Migration (Read-Only on v1_home)
// ---------------------------------------------------------------------------

fn read_and_persist_v1_config(
    v1_home: &Path,
    v2_home: &Path,
    opts: &MigrationOptions,
) -> CoreResult<MigratedConfigSummary> {
    let v1_config_path = v1_home.join("config.json");
    let (source_config_found, parsed) = if v1_config_path.is_file() {
        let raw = fs::read_to_string(&v1_config_path)?;
        let cfg: V1ConfigFile = serde_json::from_str(&raw).map_err(|e| {
            CoreError::Migration(format!(
                "failed to parse v1 config '{}': {e}",
                v1_config_path.display()
            ))
        })?;
        (true, cfg)
    } else {
        (false, V1ConfigFile::default())
    };

    let v1_device_paths = v1_home.join(DEVICE_PATHS_FILENAME);
    let device_paths_copied = if v1_device_paths.is_file() {
        let bytes = fs::read(&v1_device_paths)?;
        atomic_write_file(&v2_home.join(DEVICE_PATHS_FILENAME), &bytes)?;
        true
    } else {
        false
    };

    let device_id = parsed
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            opts.local_device_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| "v1-local-device".to_string());

    let summary = MigratedConfigSummary {
        source_config_found,
        device_id,
        device_name: parsed.device_name,
        default_branch: parsed.default_branch,
        auto_sync: parsed.auto_sync,
        default_remote: parsed.default_remote,
        language: parsed.language,
        resource_profile: parsed.resource_profile,
        harnesses: parsed.harnesses,
        remotes: parsed.remotes,
        device_paths_copied,
    };

    let config_json = format!("{}\n", serde_json::to_string_pretty(&summary)?);
    atomic_write_file(&v2_home.join(MIGRATED_CONFIG_FILENAME), config_json.as_bytes())?;

    Ok(summary)
}

// ---------------------------------------------------------------------------
// Step 2: Project & Session Discovery
// ---------------------------------------------------------------------------

fn discover_v1_projects(projects_root: &Path) -> CoreResult<Vec<DiscoveredProject>> {
    if !projects_root.is_dir() {
        return Ok(Vec::new());
    }

    let mut proj_entries: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(projects_root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            proj_entries.push((name, entry.path()));
        }
    }
    proj_entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut projects = Vec::new();
    for (dir_name, project_dir) in proj_entries {
        let meta_path = project_dir.join("project.yaml");
        if !meta_path.is_file() {
            continue;
        }
        let raw_yaml = fs::read_to_string(&meta_path)?;
        let meta: V1ProjectMeta = serde_yaml::from_str(&raw_yaml).map_err(|e| {
            CoreError::Migration(format!(
                "failed to parse v1 project metadata '{}': {e}",
                meta_path.display()
            ))
        })?;

        let raw_fp = meta
            .fingerprint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&dir_name);
        let project_id = ProjectId::new(raw_fp)?;

        let sessions_root = project_dir.join("sessions");
        let mut session_dirs: Vec<(String, PathBuf)> = Vec::new();
        if sessions_root.is_dir() {
            for s_entry in fs::read_dir(&sessions_root)? {
                let s_entry = s_entry?;
                if s_entry.file_type()?.is_dir() {
                    let s_path = s_entry.path();
                    if s_path.join("meta.yaml").is_file() {
                        let s_name = s_entry.file_name().to_string_lossy().into_owned();
                        session_dirs.push((s_name, s_path));
                    }
                }
            }
            session_dirs.sort_by(|a, b| a.0.cmp(&b.0));
        }

        projects.push(DiscoveredProject {
            dir_name,
            project_dir,
            meta,
            project_id,
            session_dirs,
        });
    }

    Ok(projects)
}

fn build_v2_project(
    discovered: &DiscoveredProject,
    org_id: &OrgId,
    local_device_id: &str,
) -> CoreResult<Project> {
    let kind = match discovered.meta.kind.as_deref().map(str::trim) {
        Some("git") => ProjectKind::Git,
        Some("directory") => ProjectKind::Directory,
        Some("global") => ProjectKind::Global,
        _ => {
            if discovered.project_id.as_str() == GLOBAL_PROJECT_ID {
                ProjectKind::Global
            } else if discovered.project_id.as_str().starts_with("git-") {
                ProjectKind::Git
            } else {
                ProjectKind::Directory
            }
        }
    };

    let mut harnesses: BTreeSet<HarnessId> = BTreeSet::new();
    for raw_h in &discovered.meta.harnesses {
        if let Ok(hid) = HarnessId::from_str(raw_h) {
            harnesses.insert(hid);
        }
    }

    let ts_str = discovered
        .meta
        .updated_at
        .as_deref()
        .unwrap_or(&discovered.meta.created_at);
    let ts_ms = parse_rfc3339_ms(ts_str)
        .or_else(|| parse_rfc3339_ms(&discovered.meta.created_at))
        .unwrap_or(0);
    let node_id = Hlc::node_id_from_device(local_device_id);
    let hlc = Hlc::new(ts_ms.min(MAX_PHYSICAL_MS), 0, node_id)?;

    let name = if discovered.meta.name.trim().is_empty() {
        discovered.dir_name.clone()
    } else {
        discovered.meta.name.clone()
    };

    Ok(Project {
        project_id: discovered.project_id.clone(),
        org_id: org_id.clone(),
        name,
        name_hlc: hlc,
        kind,
        git_root_commit: discovered.meta.git_root_commit.clone(),
        git_remote_url: discovered.meta.git_remote_url.clone(),
        harnesses: harnesses.into_iter().collect(),
        created_at: discovered.meta.created_at.clone(),
        updated_hlc: hlc,
    })
}

// ---------------------------------------------------------------------------
// Step 3: Single v1 Session Migration
// ---------------------------------------------------------------------------

struct SingleSessionOutcome {
    manifest: MigratedSessionManifest,
    observed_harnesses: BTreeSet<HarnessId>,
    had_context: bool,
    rc4_duplicates_skipped: u64,
    chunks_written_new: u64,
    missing_blobs: Vec<MissingBlobRecord>,
}

#[allow(clippy::too_many_arguments)]
fn migrate_single_v1_session(
    v1_home: &Path,
    db: &V2Database,
    cas: &LocalCasStore,
    proj: &DiscoveredProject,
    session_dir_name: &str,
    session_dir: &Path,
    org_id: &OrgId,
    local_device_id: &str,
    local_device_sanitized: &str,
    legacy_secret: Option<LegacySecret<'_>>,
    enqueue_outbox_events: bool,
) -> CoreResult<SingleSessionOutcome> {
    let _ = &proj.project_dir;

    let meta_path = session_dir.join("meta.yaml");
    let raw_meta = fs::read_to_string(&meta_path)?;
    let meta: V1SessionMeta = serde_yaml::from_str(&raw_meta).map_err(|e| {
        CoreError::Migration(format!(
            "failed to parse v1 session metadata '{}': {e}",
            meta_path.display()
        ))
    })?;

    let origin_harness =
        HarnessId::from_str(&meta.source_harness).unwrap_or(HarnessId::Manual);
    let source_conv_id = meta
        .source_conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let raw_source_device = if meta.source_device.trim().is_empty() {
        local_device_id
    } else {
        meta.source_device.trim()
    };
    // Always store the sanitized 24-char device identifier so `sessions.origin_device_id`,
    // `session_heads.owner_device_id`, `turns.source_device`, `HeadId`, and live v2 ingest
    // (`resolve_device_id`) agree and never split a single machine across two IDs.
    let source_device = sanitize_device_id(raw_source_device);

    // Parse all turns and sort deterministically by (sequence, createdAt, id).
    let mut v1_turns = read_v1_turns(&session_dir.join("turns"))?;
    v1_turns.sort_by(|a, b| {
        a.sequence
            .cmp(&b.sequence)
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });

    // Derive deterministic UUIDv7 SessionId so reruns are 100% idempotent (PHASE1_SPEC §8.1).
    let session_id = derive_migrated_session_id(
        &proj.project_id,
        origin_harness,
        source_conv_id.as_deref(),
        &meta,
        session_dir_name,
        &v1_turns,
    );

    let head_id = HeadId::new(&source_device, origin_harness, V1_MIGRATED_HEAD_BRANCH);

    let session_updated_at = meta
        .updated_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&meta.created_at)
        .to_string();
    let session_created_ms = parse_rfc3339_ms(&meta.created_at)
        .or_else(|| v1_turns.first().and_then(|t| parse_rfc3339_ms(&t.created_at)))
        .unwrap_or(0);
    let session_updated_ms = parse_rfc3339_ms(&session_updated_at).unwrap_or(session_created_ms);
    let session_node = Hlc::node_id_from_device(&source_device);
    let session_hlc = Hlc::new(session_updated_ms.min(MAX_PHYSICAL_MS), 0, session_node)?;

    let display_slug = meta
        .slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| display_slugify(s, "session", 48))
        .unwrap_or_else(|| display_slugify(&meta.title, "session", 48));

    let session_record = Session {
        session_id,
        org_id: org_id.clone(),
        project_id: proj.project_id.clone(),
        display_slug,
        title: if meta.title.trim().is_empty() {
            "Untitled Session".to_string()
        } else {
            meta.title.clone()
        },
        title_hlc: session_hlc,
        origin_harness,
        origin_conversation_id: source_conv_id.clone(),
        origin_device_id: source_device.clone(),
        visibility: SessionVisibility::Private,
        visibility_hlc: session_hlc,
        archived: false,
        archived_hlc: session_hlc,
        created_at: meta.created_at.clone(),
        updated_hlc: session_hlc,
    };

    // Reconstruct causal turn DAG and compute deterministic TurnHashes.
    let mut observed_harnesses: BTreeSet<HarnessId> = BTreeSet::new();
    observed_harnesses.insert(origin_harness);

    let mut v1_id_to_hash: HashMap<String, ContentHash> = HashMap::with_capacity(v1_turns.len());
    let mut prev_turn_hash: Option<ContentHash> = None;
    let mut v2_turns: Vec<TurnObject> = Vec::with_capacity(v1_turns.len());

    let mut hlc_cursor_initialized = false;
    let mut hlc_cursor_ms = 0u64;
    let mut hlc_cursor_logical = 0u16;

    let session_code_prov = if meta.code_commit_sha.is_some() || meta.code_branch.is_some() {
        Some(CodeProvenance {
            commit_sha: meta.code_commit_sha.clone(),
            branch: meta.code_branch.clone(),
            worktree: None,
            pr_url: None,
        })
    } else {
        None
    };

    for (idx, v1_turn) in v1_turns.iter().enumerate() {
        let turn_harness = v1_turn
            .source_harness
            .as_deref()
            .and_then(|h| HarnessId::from_str(h).ok())
            .unwrap_or(origin_harness);
        observed_harnesses.insert(turn_harness);

        let turn_device = v1_turn
            .source_device
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(sanitize_device_id)
            .unwrap_or_else(|| source_device.clone());

        let role = TurnRole::from_str(v1_turn.role.trim()).map_err(|e| {
            CoreError::Migration(format!(
                "invalid turn role '{}' in session '{}': {e}",
                v1_turn.role, session_dir_name
            ))
        })?;
        let turn_type = v1_turn
            .turn_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(TurnType::from_str)
            .transpose()
            .map_err(|e| {
                CoreError::Migration(format!(
                    "invalid turn type in session '{}': {e}",
                    session_dir_name
                ))
            })?
            .unwrap_or(TurnType::Message);
        let status = v1_turn
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(TurnStatus::from_str)
            .transpose()
            .unwrap_or(Some(TurnStatus::Completed))
            .unwrap_or(TurnStatus::Completed);

        let parent_turn_ids: Vec<ContentHash> = match v1_turn
            .parent_turn_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(pid) => match v1_id_to_hash.get(pid) {
                Some(parent_hash) => vec![parent_hash.clone()],
                None => prev_turn_hash.clone().into_iter().collect(),
            },
            None => prev_turn_hash.clone().into_iter().collect(),
        };

        let turn_hash = hash_turn(&TurnHashInput {
            session_id,
            parent_turn_ids: parent_turn_ids.clone(),
            step_index: v1_turn.step_index,
            role,
            turn_type,
            source_harness: turn_harness,
            content: v1_turn.content.clone(),
            thinking: v1_turn.thinking.clone(),
            tool_calls: v1_turn.tool_calls.clone(),
            created_at: v1_turn.created_at.clone(),
        })?;

        let raw_turn_ms = parse_rfc3339_ms(&v1_turn.created_at)
            .unwrap_or(session_created_ms)
            .min(MAX_PHYSICAL_MS);
        let (phys_ms, logical) = if !hlc_cursor_initialized {
            hlc_cursor_initialized = true;
            (raw_turn_ms, 0u16)
        } else if raw_turn_ms > hlc_cursor_ms {
            (raw_turn_ms, 0u16)
        } else if hlc_cursor_logical == u16::MAX {
            (hlc_cursor_ms.saturating_add(1).min(MAX_PHYSICAL_MS), 0u16)
        } else {
            (hlc_cursor_ms, hlc_cursor_logical + 1)
        };
        hlc_cursor_ms = phys_ms;
        hlc_cursor_logical = logical;

        let turn_hlc = Hlc::new(phys_ms, logical, Hlc::node_id_from_device(&turn_device))?;
        let seq_hint = if v1_turn.sequence > 0 {
            v1_turn.sequence
        } else {
            (idx as u64) + 1
        };

        let turn_obj = TurnObject {
            turn_hash: turn_hash.clone(),
            session_id,
            parent_turn_ids,
            seq_hint,
            step_index: v1_turn.step_index,
            role,
            turn_type,
            source_harness: turn_harness,
            source_device: turn_device,
            model: v1_turn.model.clone(),
            status,
            code_provenance: session_code_prov.clone(),
            usage: v1_turn.usage.clone(),
            content: v1_turn.content.clone(),
            thinking: v1_turn.thinking.clone(),
            tool_calls: v1_turn.tool_calls.clone(),
            pack_hash: None,
            dlp_redactions: 0,
            created_at: v1_turn.created_at.clone(),
            hlc: turn_hlc,
            metadata: v1_turn.metadata.clone(),
        };

        v1_id_to_hash.insert(v1_turn.id.clone(), turn_hash.clone());
        prev_turn_hash = Some(turn_hash);
        v2_turns.push(turn_obj);
    }

    let tip_turn_hash = prev_turn_hash;
    let last_turn_at = v2_turns.last().map(|t| t.created_at.clone());

    // Read merges/*.json, *.yaml, *.yml
    let merge_records = read_v1_merges(&session_dir.join("merges"))?;

    // Process artifacts/** (with RC-4 preference for .huma-blob.json) + context.md
    let mut snapshot_artifacts: Vec<ArtifactEntry> = Vec::new();
    let mut chunk_records: Vec<LocalChunkRecord> = Vec::new();
    let mut all_required_chunks: BTreeSet<ContentHash> = BTreeSet::new();
    let mut missing_blobs: Vec<MissingBlobRecord> = Vec::new();
    let mut chunks_written_new = 0u64;
    let mut rc4_duplicates_skipped = 0u64;
    let mut has_native_mirror = false;
    let mut any_blob_missing = false;

    let artifacts_root = session_dir.join("artifacts");
    let raw_artifact_files = list_files_recursive_posix(&artifacts_root)?;

    // RC-4: identify all logical paths that have a `.huma-blob.json` pointer so stale inline
    // duplicates left behind by legacy v1 commits are skipped cleanly.
    let mut pointer_logical_paths: HashSet<String> = HashSet::new();
    for rel in &raw_artifact_files {
        if let Some(logical) = rel.strip_suffix(BLOB_POINTER_SUFFIX) {
            let safe_logical = sanitize_relative_artifact_path(logical)?;
            pointer_logical_paths.insert(safe_logical);
        }
    }

    let mut seen_logical_paths: BTreeSet<String> = BTreeSet::new();
    for rel in &raw_artifact_files {
        if let Some(logical_raw) = rel.strip_suffix(BLOB_POINTER_SUFFIX) {
            let logical_path = sanitize_relative_artifact_path(logical_raw)?;
            if !seen_logical_paths.insert(logical_path.clone()) {
                continue;
            }
            let pointer_abs = join_posix_rel(&artifacts_root, rel);
            let raw_ptr = fs::read_to_string(&pointer_abs)?;
            let pointer: V1BlobPointer = serde_json::from_str(&raw_ptr).map_err(|e| {
                CoreError::Migration(format!(
                    "failed to parse v1 blob pointer '{}': {e}",
                    pointer_abs.display()
                ))
            })?;

            let expected_sha = ContentHash::parse(pointer.sha256.trim().to_ascii_lowercase())?;
            let artifact_kind = classify_artifact_kind(&logical_path);
            if artifact_kind == ArtifactKind::NativeMirror {
                has_native_mirror = true;
            }
            let storage_key = pointer.storage_key.unwrap_or_else(|| {
                format!(
                    "blobs/sha256/{}/{}",
                    expected_sha.prefix2(),
                    expected_sha.as_str()
                )
            });

            let blob_cache_path = v1_home
                .join("cache")
                .join("blobs")
                .join("sha256")
                .join(expected_sha.prefix2())
                .join(expected_sha.as_str());

            let mime_type = pointer
                .mime_type
                .filter(|m| !m.trim().is_empty())
                .or_else(|| guess_mime_type(&logical_path));

            if blob_cache_path.is_file() {
                let on_disk_bytes = fs::read(&blob_cache_path)?;
                let decoded_raw = decode_v1_payload(&on_disk_bytes, legacy_secret)?;
                let actual_sha = ContentHash::from_bytes(sha256_bytes(&decoded_raw));
                if actual_sha != expected_sha {
                    return Err(CoreError::CasCorrupt {
                        expected: expected_sha.to_string(),
                        actual: actual_sha.to_string(),
                    });
                }

                let detailed = cas.put_blob_chunked_detailed(&decoded_raw)?;
                chunks_written_new += detailed.receipt.new_chunks_written as u64;
                for c in &detailed.chunks {
                    all_required_chunks.insert(c.chunk_hash.clone());
                    chunk_records.push(LocalChunkRecord {
                        chunk_hash: c.chunk_hash.clone(),
                        raw_bytes: c.raw_bytes,
                        wire_bytes: c.wire_bytes,
                        cached_locally: true,
                        last_accessed_at: session_updated_at.clone(),
                        created_at: session_updated_at.clone(),
                    });
                }

                snapshot_artifacts.push(ArtifactEntry {
                    relative_path: logical_path,
                    artifact_kind,
                    content_sha256: expected_sha,
                    size_bytes: decoded_raw.len() as u64,
                    mime_type,
                    chunk_hashes: detailed.receipt.chunk_hashes,
                    dlp_status: DlpStatus::Clean,
                });
            } else {
                // Missing local blob cache: DO NOT fail migration; mark unhydrated for lazy fetch.
                any_blob_missing = true;
                let logical_for_report = pointer
                    .original_filename
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| logical_path.clone());
                missing_blobs.push(MissingBlobRecord {
                    project_id: proj.project_id.clone(),
                    session_id,
                    v1_session_slug: session_dir_name.to_string(),
                    relative_path: logical_for_report,
                    sha256: expected_sha.clone(),
                    size_bytes: pointer.size_bytes,
                    storage_key,
                });

                snapshot_artifacts.push(ArtifactEntry {
                    relative_path: logical_path,
                    artifact_kind,
                    content_sha256: expected_sha,
                    size_bytes: pointer.size_bytes,
                    mime_type,
                    chunk_hashes: Vec::new(),
                    dlp_status: DlpStatus::Clean,
                });
            }
        } else {
            let logical_path = sanitize_relative_artifact_path(rel)?;
            // RC-4: skip stale inline file when a `.huma-blob.json` pointer exists for same path.
            if pointer_logical_paths.contains(&logical_path) {
                rc4_duplicates_skipped += 1;
                continue;
            }
            if !seen_logical_paths.insert(logical_path.clone()) {
                continue;
            }

            let abs_path = join_posix_rel(&artifacts_root, rel);
            let raw_bytes = fs::read(&abs_path)?;
            let artifact_kind = classify_artifact_kind(&logical_path);
            if artifact_kind == ArtifactKind::NativeMirror {
                has_native_mirror = true;
            }

            let detailed = cas.put_blob_chunked_detailed(&raw_bytes)?;
            chunks_written_new += detailed.receipt.new_chunks_written as u64;
            for c in &detailed.chunks {
                all_required_chunks.insert(c.chunk_hash.clone());
                chunk_records.push(LocalChunkRecord {
                    chunk_hash: c.chunk_hash.clone(),
                    raw_bytes: c.raw_bytes,
                    wire_bytes: c.wire_bytes,
                    cached_locally: true,
                    last_accessed_at: session_updated_at.clone(),
                    created_at: session_updated_at.clone(),
                });
            }

            snapshot_artifacts.push(ArtifactEntry {
                relative_path: logical_path.clone(),
                artifact_kind,
                content_sha256: detailed.receipt.content_sha256,
                size_bytes: detailed.receipt.total_raw_bytes,
                mime_type: guess_mime_type(&logical_path),
                chunk_hashes: detailed.receipt.chunk_hashes,
                dlp_status: DlpStatus::Clean,
            });
        }
    }

    // Import <session_dir>/context.md if present.
    let mut context_blob_sha256: Option<ContentHash> = None;
    let mut had_context = false;
    let context_path = session_dir.join("context.md");
    if context_path.is_file() {
        let context_bytes = fs::read(&context_path)?;
        let detailed = cas.put_blob_chunked_detailed(&context_bytes)?;
        chunks_written_new += detailed.receipt.new_chunks_written as u64;
        for c in &detailed.chunks {
            all_required_chunks.insert(c.chunk_hash.clone());
            chunk_records.push(LocalChunkRecord {
                chunk_hash: c.chunk_hash.clone(),
                raw_bytes: c.raw_bytes,
                wire_bytes: c.wire_bytes,
                cached_locally: true,
                last_accessed_at: session_updated_at.clone(),
                created_at: session_updated_at.clone(),
            });
        }
        context_blob_sha256 = Some(detailed.receipt.content_sha256.clone());
        had_context = true;

        if seen_logical_paths.insert("context.md".to_string()) {
            snapshot_artifacts.push(ArtifactEntry {
                relative_path: "context.md".to_string(),
                artifact_kind: ArtifactKind::Context,
                content_sha256: detailed.receipt.content_sha256,
                size_bytes: detailed.receipt.total_raw_bytes,
                mime_type: Some("text/markdown".to_string()),
                chunk_hashes: detailed.receipt.chunk_hashes,
                dlp_status: DlpStatus::Clean,
            });
        }
    }

    snapshot_artifacts.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));

    // Advance deterministic HLC for snapshot & head.
    let snap_base_ms = session_updated_ms.max(hlc_cursor_ms).min(MAX_PHYSICAL_MS);
    let (snap_ms, snap_logical) = if !hlc_cursor_initialized || snap_base_ms > hlc_cursor_ms {
        (snap_base_ms, 0u16)
    } else if hlc_cursor_logical == u16::MAX {
        (hlc_cursor_ms.saturating_add(1).min(MAX_PHYSICAL_MS), 0u16)
    } else {
        (hlc_cursor_ms, hlc_cursor_logical + 1)
    };
    let snapshot_hlc = Hlc::new(snap_ms, snap_logical, session_node)?;
    let (head_ms, head_logical) = if snap_logical == u16::MAX {
        (snap_ms.saturating_add(1).min(MAX_PHYSICAL_MS), 0u16)
    } else {
        (snap_ms, snap_logical + 1)
    };
    let head_hlc = Hlc::new(head_ms, head_logical, session_node)?;

    let snapshot_hash = hash_snapshot(&SnapshotHashInput {
        session_id,
        head_id: head_id.clone(),
        parent_snapshot_hash: None,
        tip_turn_hash: tip_turn_hash.clone(),
        snapshot_kind: SnapshotKind::HeadLatest,
        checkpoint_name: None,
        context_blob_sha256: context_blob_sha256.clone(),
        artifacts: snapshot_artifacts.clone(),
        created_at: session_updated_at.clone(),
    })?;

    let mut snapshot_obj = SnapshotObject {
        snapshot_hash: snapshot_hash.clone(),
        session_id,
        head_id: head_id.clone(),
        parent_snapshot_hash: None,
        tip_turn_hash: tip_turn_hash.clone(),
        snapshot_kind: SnapshotKind::HeadLatest,
        checkpoint_name: None,
        context_blob_sha256,
        artifacts: snapshot_artifacts.clone(),
        pack_hash: None,
        created_at: session_updated_at.clone(),
        hlc: snapshot_hlc,
    };

    // Pack all turns, merge records (0x03 SynthesizeNote), and SnapshotObject into HPACK1.
    let mut pack_entries: Vec<PackEntry> =
        Vec::with_capacity(v2_turns.len() + merge_records.len() + 1);
    for turn in &v2_turns {
        pack_entries.push(pack_entry_for_turn(turn)?);
    }
    let mut merge_checksums: Vec<(String, ContentHash)> = Vec::with_capacity(merge_records.len());
    for (file_name, merge_rec) in &merge_records {
        let note = MigratedV1MergeNote {
            kind: "v1_merge_record",
            session_id,
            head_id: head_id.clone(),
            source_file: file_name.clone(),
            record: merge_rec.clone(),
        };
        let entry = pack_entry_for_synthesize_note(&note)?;
        merge_checksums.push((merge_rec.id.clone(), entry.record_hash.clone()));
        pack_entries.push(entry);
    }
    pack_entries.push(pack_entry_for_snapshot(&snapshot_obj)?);

    let pack_receipt = cas.write_pack(&pack_entries)?;
    let pack_hash = pack_receipt.pack_hash;
    for turn in &mut v2_turns {
        turn.pack_hash = Some(pack_hash.clone());
    }
    snapshot_obj.pack_hash = Some(pack_hash.clone());

    let native_mirror_hydrated = has_native_mirror && !any_blob_missing;
    let head_record = SessionHead {
        session_id,
        head_id: head_id.clone(),
        owner_device_id: source_device.clone(),
        owner_actor_id: None,
        harness: origin_harness,
        source_conversation_id: source_conv_id.clone(),
        head_snapshot_hash: Some(snapshot_hash.clone()),
        tip_turn_hash: tip_turn_hash.clone(),
        forked_from: None,
        status: HeadStatus::Active,
        turn_count: v2_turns.len() as u64,
        artifact_count: snapshot_obj.artifacts.len() as u64,
        has_native_mirror,
        native_mirror_hydrated,
        native_mirror_redacted: false,
        last_turn_at,
        updated_hlc: head_hlc,
    };

    // Bind `(source_harness, source_conversation_id)` in `local_head_bindings` when owned by
    // the local device so subsequent v2 ingests continue onto this exact migrated head.
    let owned_by_local_device = source_device == local_device_id
        || sanitize_device_id(&source_device) == local_device_sanitized;
    let local_binding = if owned_by_local_device {
        source_conv_id.as_ref().map(|cid| LocalHeadBinding {
            harness: origin_harness,
            source_conversation_id: cid.clone(),
            session_id,
            head_id: head_id.clone(),
            bound_project_id: proj.project_id.clone(),
            last_ingested_mtime_ms: None,
            last_ingested_turn_cnt: v2_turns.len() as u64,
            bound_at: session_updated_at.clone(),
        })
    } else {
        None
    };

    // Deduplicate and normalize session tags.
    let clean_tags: Vec<String> = meta
        .tags
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .map(ToString::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    // Prepare deterministic idempotent outbox events if enabled.
    let mut outbox_events: Vec<OutboxEventRecord> = Vec::new();
    if enqueue_outbox_events {
        let sess_event = HwalEvent {
            event_id: deterministic_event_uuid(
                session_hlc.physical_ms,
                &format!("session_upsert:{session_id}"),
            ),
            hlc: session_hlc,
            payload: HwalEventPayload::SessionUpsert {
                project_id: session_record.project_id.clone(),
                session_id,
                display_slug: session_record.display_slug.clone(),
                title: session_record.title.clone(),
                origin_harness: session_record.origin_harness,
                origin_conversation_id: session_record.origin_conversation_id.clone(),
                origin_device_id: session_record.origin_device_id.clone(),
                visibility: session_record.visibility,
                archived: session_record.archived,
                created_at: session_record.created_at.clone(),
            },
        };
        outbox_events.push(hwal_event_to_outbox_record(
            &sess_event,
            &session_updated_at,
        )?);

        let head_event = HwalEvent {
            event_id: deterministic_event_uuid(
                head_hlc.physical_ms,
                &format!("head_advance:{session_id}:{head_id}:{snapshot_hash}"),
            ),
            hlc: head_hlc,
            payload: HwalEventPayload::HeadAdvance {
                project_id: proj.project_id.clone(),
                session_id,
                head_id: head_id.clone(),
                harness: origin_harness,
                source_conversation_id: source_conv_id.clone(),
                snapshot_hash: snapshot_hash.clone(),
                tip_turn_hash: tip_turn_hash.clone(),
                pack_hash: pack_hash.clone(),
                required_chunks: all_required_chunks.into_iter().collect(),
                turn_blob_chunks: Vec::new(),
                forked_from: None,
            },
        };
        outbox_events.push(hwal_event_to_outbox_record(
            &head_event,
            &session_updated_at,
        )?);

        for tag in &clean_tags {
            let tag_event = HwalEvent {
                event_id: deterministic_event_uuid(
                    session_hlc.physical_ms,
                    &format!("tag_delta:{session_id}:add:{tag}"),
                ),
                hlc: session_hlc,
                payload: HwalEventPayload::TagDelta {
                    session_id,
                    tag: tag.clone(),
                    op: TagOp::Add,
                },
            };
            outbox_events.push(hwal_event_to_outbox_record(
                &tag_event,
                &session_updated_at,
            )?);
        }
    }

    // Commit entire migrated session atomically in ONE SQLite IMMEDIATE transaction.
    db.with_immediate_tx(|tx| {
        tx.upsert_session(&session_record)?;
        tx.upsert_head(&head_record)?;

        if let Some(ref binding) = local_binding {
            tx.upsert_binding(binding)?;
        }

        for turn in &v2_turns {
            tx.insert_turn(turn)?;
        }

        for chunk in &chunk_records {
            tx.upsert_local_chunk(chunk)?;
        }

        tx.insert_snapshot(&snapshot_obj)?;

        for tag in &clean_tags {
            tx.add_session_tag(session_id, tag, session_hlc)?;
        }

        for ev in &outbox_events {
            tx.enqueue_outbox_event(ev)?;
        }

        Ok(())
    })?;

    // Compute per-session deterministic content SHA-256 verification checksum.
    let artifact_checksums: BTreeMap<String, ContentHash> = snapshot_artifacts
        .iter()
        .map(|a| (a.relative_path.clone(), a.content_sha256.clone()))
        .collect();
    let manifest_payload = SessionManifestHashPayload {
        project_id: proj.project_id.clone(),
        session_id,
        head_id: head_id.clone(),
        turn_hashes: v2_turns.iter().map(|t| t.turn_hash.clone()).collect(),
        artifact_checksums: artifact_checksums.clone(),
        merge_checksums,
    };
    let content_manifest_sha256 =
        ContentHash::from_bytes(sha256_bytes(&to_canonical_json_bytes(&manifest_payload)?));

    let manifest = MigratedSessionManifest {
        project_id: proj.project_id.clone(),
        v1_session_id: meta.id,
        v1_session_slug: session_dir_name.to_string(),
        session_id,
        head_id,
        snapshot_hash,
        pack_hash,
        tip_turn_hash,
        turn_count: v2_turns.len() as u64,
        artifact_count: snapshot_artifacts.len() as u64,
        merge_count: merge_records.len() as u64,
        has_native_mirror,
        native_mirror_hydrated,
        content_manifest_sha256,
        artifact_checksums,
    };

    Ok(SingleSessionOutcome {
        manifest,
        observed_harnesses,
        had_context,
        rc4_duplicates_skipped,
        chunks_written_new,
        missing_blobs,
    })
}

// ---------------------------------------------------------------------------
// Internal Helpers
// ---------------------------------------------------------------------------

fn derive_migrated_session_id(
    project_id: &ProjectId,
    origin_harness: HarnessId,
    source_conversation_id: Option<&str>,
    meta: &V1SessionMeta,
    session_dir_name: &str,
    turns: &[V1TurnFile],
) -> SessionId {
    if let Some(conv_id) = source_conversation_id {
        let created_ms = turns
            .first()
            .and_then(|t| parse_rfc3339_ms(&t.created_at))
            .or_else(|| parse_rfc3339_ms(&meta.created_at))
            .unwrap_or(0);
        return SessionId::deterministic_v7(created_ms, project_id, origin_harness, conv_id);
    }

    let created_ms = parse_rfc3339_ms(&meta.created_at)
        .or_else(|| turns.first().and_then(|t| parse_rfc3339_ms(&t.created_at)))
        .unwrap_or(0);
    let trimmed_id = meta.id.trim();
    if !trimmed_id.is_empty() {
        SessionId::deterministic_v1_migration(created_ms, trimmed_id)
    } else {
        SessionId::deterministic_v1_migration(
            created_ms,
            format!("{}/{}", project_id.as_str(), session_dir_name),
        )
    }
}

fn build_project_outbox_event(project: &Project) -> CoreResult<OutboxEventRecord> {
    let ev = HwalEvent {
        event_id: deterministic_event_uuid(
            project.updated_hlc.physical_ms,
            &format!("project_upsert:{}", project.project_id.as_str()),
        ),
        hlc: project.updated_hlc,
        payload: HwalEventPayload::ProjectUpsert {
            project_id: project.project_id.clone(),
            org_id: project.org_id.clone(),
            name: project.name.clone(),
            project_kind: project.kind,
            git_root_commit: project.git_root_commit.clone(),
            git_remote_url: project.git_remote_url.clone(),
            harnesses: project.harnesses.clone(),
            created_at: project.created_at.clone(),
        },
    };
    hwal_event_to_outbox_record(&ev, &project.created_at)
}

fn deterministic_event_uuid(ts_ms: u64, key: &str) -> Uuid {
    let mut hasher = Sha256::new();
    hasher.update(V1_MIGRATION_EVENT_DOMAIN);
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();

    let ts = ts_ms & MAX_PHYSICAL_MS;
    let mut bytes = [0u8; 16];
    bytes[0] = ((ts >> 40) & 0xFF) as u8;
    bytes[1] = ((ts >> 32) & 0xFF) as u8;
    bytes[2] = ((ts >> 24) & 0xFF) as u8;
    bytes[3] = ((ts >> 16) & 0xFF) as u8;
    bytes[4] = ((ts >> 8) & 0xFF) as u8;
    bytes[5] = (ts & 0xFF) as u8;
    bytes[6] = 0x70 | (digest[0] & 0x0F);
    bytes[7] = digest[1];
    bytes[8] = 0x80 | (digest[2] & 0x3F);
    bytes[9..16].copy_from_slice(&digest[3..10]);
    Uuid::from_bytes(bytes)
}

fn read_v1_turns(turns_dir: &Path) -> CoreResult<Vec<V1TurnFile>> {
    if !turns_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(turns_dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                files.push(path);
            }
        }
    }
    files.sort();

    let mut turns = Vec::with_capacity(files.len());
    for file in files {
        let raw = fs::read_to_string(&file)?;
        let turn: V1TurnFile = serde_json::from_str(&raw).map_err(|e| {
            CoreError::Migration(format!("failed to parse v1 turn '{}': {e}", file.display()))
        })?;
        turns.push(turn);
    }
    Ok(turns)
}

fn read_v1_merges(merges_dir: &Path) -> CoreResult<Vec<(String, V1MergeRecord)>> {
    if !merges_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(merges_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".json") || name.ends_with(".yaml") || name.ends_with(".yml") {
            files.push((name, entry.path()));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut merges = Vec::with_capacity(files.len());
    for (name, path) in files {
        let raw = fs::read_to_string(&path)?;
        let rec: V1MergeRecord = if name.ends_with(".json") {
            serde_json::from_str(&raw).map_err(|e| {
                CoreError::Migration(format!(
                    "failed to parse v1 merge JSON '{}': {e}",
                    path.display()
                ))
            })?
        } else {
            serde_yaml::from_str(&raw).map_err(|e| {
                CoreError::Migration(format!(
                    "failed to parse v1 merge YAML '{}': {e}",
                    path.display()
                ))
            })?
        };
        merges.push((name, rec));
    }
    Ok(merges)
}

fn list_files_recursive_posix(root: &Path) -> CoreResult<Vec<String>> {
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    collect_files_recursive_posix(root, "", &mut out)?;
    out.sort();
    Ok(out)
}

fn collect_files_recursive_posix(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<String>,
) -> CoreResult<()> {
    let mut entries: Vec<(String, PathBuf, bool)> = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if ft.is_dir() {
            entries.push((name, entry.path(), true));
        } else if ft.is_file() {
            entries.push((name, entry.path(), false));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path, is_dir) in entries {
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if is_dir {
            collect_files_recursive_posix(&path, &rel, out)?;
        } else {
            out.push(rel);
        }
    }
    Ok(())
}

fn join_posix_rel(root: &Path, rel: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for segment in rel.split('/') {
        if !segment.is_empty() {
            path.push(segment);
        }
    }
    path
}

fn sanitize_relative_artifact_path(input: &str) -> CoreResult<String> {
    let normalized = input.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in normalized.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                return Err(CoreError::Migration(format!(
                    "unsafe path traversal in v1 artifact path: '{input}'"
                )));
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return Err(CoreError::Migration(format!(
            "empty v1 artifact relative path: '{input}'"
        )));
    }
    Ok(parts.join("/"))
}

fn classify_artifact_kind(relative_path: &str) -> ArtifactKind {
    if relative_path == ".huma-native" || relative_path.starts_with(".huma-native/") {
        ArtifactKind::NativeMirror
    } else if relative_path == "context.md" {
        ArtifactKind::Context
    } else {
        ArtifactKind::User
    }
}

fn guess_mime_type(relative_path: &str) -> Option<String> {
    let ext = Path::new(relative_path)
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "md" | "markdown" => "text/markdown",
        "json" | "jsonl" => "application/json",
        "yaml" | "yml" => "application/yaml",
        "txt" | "log" | "pbtxt" => "text/plain",
        "db" | "sqlite" | "sqlite3" => "application/x-sqlite3",
        "pb" => "application/x-protobuf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "ts" | "tsx" => "text/typescript",
        "rs" => "text/x-rust",
        "py" => "text/x-python",
        _ => return None,
    };
    Some(mime.to_string())
}

fn parse_rfc3339_ms(raw: &str) -> Option<u64> {
    DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|dt| dt.timestamp_millis().max(0) as u64)
}

fn atomic_write_file(dest: &Path, bytes: &[u8]) -> CoreResult<()> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("migrate");
    let seq = MIGRATE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_path = dest.with_file_name(format!(".{file_name}.tmp-{pid}-{seq}"));

    if let Err(err) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Io(err));
    }
    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Io(err));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_and_sanitize_artifact_paths_enforces_safety() {
        assert_eq!(
            classify_artifact_kind(".huma-native/antigravity/conversation.db"),
            ArtifactKind::NativeMirror
        );
        assert_eq!(classify_artifact_kind("context.md"), ArtifactKind::Context);
        assert_eq!(classify_artifact_kind("notes/plan.md"), ArtifactKind::User);

        assert_eq!(
            sanitize_relative_artifact_path("./notes\\plan.md").unwrap(),
            "notes/plan.md"
        );
        assert!(sanitize_relative_artifact_path("../etc/passwd").is_err());
        assert!(sanitize_relative_artifact_path("a/../../b").is_err());
        assert!(sanitize_relative_artifact_path("").is_err());
    }

    #[test]
    fn deterministic_migration_event_uuid_is_stable_and_v7() {
        let u1 = deterministic_event_uuid(1_733_162_400_000, "session_upsert:abc");
        let u2 = deterministic_event_uuid(1_733_162_400_000, "session_upsert:abc");
        let u3 = deterministic_event_uuid(1_733_162_400_000, "session_upsert:def");
        assert_eq!(u1, u2);
        assert_ne!(u1, u3);
        assert_eq!(u1.get_version_num(), 7);
    }
}
