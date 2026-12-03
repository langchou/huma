//! Human-readable Git repository layout exporter (`export_to_git_layout`, `PHASE1_SPEC.md` §8.2).
//!
//! Exports one project, all projects, or a single multi-head session from [`V2Database`] +
//! [`LocalCasStore`] into a clean, deterministic, inspectable filesystem directory tree ready for
//! `git init`, code review, or external backup — **zero `git` binary required**.
//!
//! Output layout:
//! ```text
//! <out_dir>/
//!   <project_id>/
//!     project.yaml
//!     sessions/
//!       <display_slug>_<id8>/
//!         meta.yaml
//!         heads/
//!           <sanitized_head_id>/
//!             turns/
//!               0001_<turn_hash8>.json
//!             context.md
//!             artifacts/
//!               <relative_path>
//! ```

use crate::cas::LocalCasStore;
use crate::db::{SessionListFilter, V2Database};
use crate::error::{CoreError, CoreResult};
use crate::hash::sha256_bytes;
use crate::hlc::Hlc;
use crate::ids::{display_slugify, ContentHash, HarnessId, HeadId, OrgId, ProjectId, SessionId};
use crate::model::{
    ArtifactEntry, ArtifactKind, DlpStatus, HeadForkOrigin, HeadStatus, Project, ProjectKind,
    Session, SessionHead, SessionVisibility, TurnObject,
};
use crate::traits::{CasStore, PackEntryKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// SHA-256 of the empty byte slice `b""`.
const EMPTY_CONTENT_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Page size used when enumerating all sessions of a project from SQLite.
const SESSION_EXPORT_PAGE_SIZE: usize = 500;

// ---------------------------------------------------------------------------
// Public Options, Report & Exported Metadata DTOs
// ---------------------------------------------------------------------------

/// Options controlling [`export_to_git_layout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportGitOptions {
    /// Destination root directory where the exported tree will be written.
    pub out_dir: PathBuf,
    /// Optional project filter (`None` = export all projects unless `session_id` is set).
    pub project_id: Option<ProjectId>,
    /// Optional single-session filter (exports that session and its parent `project.yaml`).
    pub session_id: Option<SessionId>,
    /// Optional single-head filter within the exported session(s) (`None` = export all heads).
    pub head_id: Option<HeadId>,
    /// Whether archived sessions are included (default: `true`).
    pub include_archived: bool,
}

impl ExportGitOptions {
    /// Exports every project and session in the database into `out_dir`.
    pub fn all(out_dir: impl Into<PathBuf>) -> Self {
        Self {
            out_dir: out_dir.into(),
            project_id: None,
            session_id: None,
            head_id: None,
            include_archived: true,
        }
    }

    /// Exports all sessions belonging to `project_id` into `out_dir`.
    pub fn for_project(out_dir: impl Into<PathBuf>, project_id: ProjectId) -> Self {
        Self {
            out_dir: out_dir.into(),
            project_id: Some(project_id),
            session_id: None,
            head_id: None,
            include_archived: true,
        }
    }

    /// Exports a single session (all of its heads) plus its parent `project.yaml` into `out_dir`.
    pub fn for_session(out_dir: impl Into<PathBuf>, session_id: SessionId) -> Self {
        Self {
            out_dir: out_dir.into(),
            project_id: None,
            session_id: Some(session_id),
            head_id: None,
            include_archived: true,
        }
    }
}

/// Marker written as `<artifact>.unhydrated.json` when an artifact's chunks are not locally
/// available or were stripped by DLP policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnhydratedArtifactMarker {
    pub status: String,
    pub reason: String,
    pub relative_path: String,
    pub artifact_kind: ArtifactKind,
    pub content_sha256: ContentHash,
    pub size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub dlp_status: DlpStatus,
    pub expected_chunk_hashes: Vec<ContentHash>,
    pub missing_chunk_hashes: Vec<ContentHash>,
}

/// Summary record for an artifact that could not be materialized locally during export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedUnhydratedArtifact {
    pub project_id: ProjectId,
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub relative_path: String,
    pub artifact_kind: ArtifactKind,
    pub content_sha256: ContentHash,
    pub size_bytes: u64,
    pub reason: String,
    pub marker_path: PathBuf,
    pub missing_chunk_hashes: Vec<ContentHash>,
}

/// On-disk directory mapping for an exported session and each of its exported heads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedSessionLocation {
    pub project_id: ProjectId,
    pub session_id: SessionId,
    pub session_dir: PathBuf,
    pub head_dirs: BTreeMap<HeadId, PathBuf>,
}

/// Result returned by [`export_to_git_layout`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportGitReport {
    pub out_dir: PathBuf,
    pub projects_exported: usize,
    pub sessions_exported: usize,
    pub heads_exported: usize,
    pub turns_exported: usize,
    pub artifacts_exported: usize,
    pub context_files_exported: usize,
    pub skipped_unhydrated_artifacts: Vec<SkippedUnhydratedArtifact>,
    pub exported_sessions: Vec<ExportedSessionLocation>,
}

/// Human-readable `project.yaml` schema written per exported project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedProjectYaml {
    pub schema_version: u32,
    pub project_id: ProjectId,
    pub org_id: OrgId,
    pub name: String,
    pub kind: ProjectKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_root_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_remote_url: Option<String>,
    pub harnesses: Vec<HarnessId>,
    pub created_at: String,
    pub updated_hlc: Hlc,
}

/// Head summary entry embedded inside `<session_dir>/meta.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedHeadSummary {
    pub head_id: HeadId,
    pub sanitized_head_dir: String,
    pub owner_device_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_actor_id: Option<String>,
    pub harness: HarnessId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_snapshot_hash: Option<ContentHash>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tip_turn_hash: Option<ContentHash>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<HeadForkOrigin>,
    pub status: HeadStatus,
    pub turn_count: u64,
    pub artifact_count: u64,
    pub has_native_mirror: bool,
    pub native_mirror_hydrated: bool,
    pub native_mirror_redacted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_turn_at: Option<String>,
    pub updated_hlc: Hlc,
}

/// Human-readable `meta.yaml` schema written per exported session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedSessionMetaYaml {
    pub schema_version: u32,
    pub session_id: SessionId,
    pub org_id: OrgId,
    pub project_id: ProjectId,
    pub display_slug: String,
    pub title: String,
    pub origin_harness: HarnessId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_conversation_id: Option<String>,
    pub origin_device_id: String,
    pub visibility: SessionVisibility,
    pub archived: bool,
    pub tags: Vec<String>,
    pub created_at: String,
    pub updated_hlc: Hlc,
    pub heads: Vec<ExportedHeadSummary>,
}

// ---------------------------------------------------------------------------
// Public Helper & Entry Point
// ---------------------------------------------------------------------------

/// Converts a canonical [`HeadId`] (e.g. `"mac-studio:antigravity:main"`) into a cross-platform,
/// Git-friendly directory name without colons or path separators
/// (e.g. `"mac-studio__antigravity__main"`).
pub fn sanitize_head_id(head_id: &HeadId) -> String {
    let raw = head_id.as_str();
    let mut out = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        if ch == ':' {
            out.push_str("__");
        } else if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| c == '.' || c == '-');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "head".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Exports selected projects and multi-head sessions from `db` + `cas` into a deterministic,
/// human-readable Git-ready directory tree at `opts.out_dir` without calling the `git` binary
/// (`PHASE1_SPEC.md` §8.2).
pub fn export_to_git_layout(
    db: &V2Database,
    cas: &LocalCasStore,
    opts: &ExportGitOptions,
) -> CoreResult<ExportGitReport> {
    fs::create_dir_all(&opts.out_dir)?;

    let targets = resolve_export_targets(db, opts)?;

    let mut report = ExportGitReport {
        out_dir: opts.out_dir.clone(),
        projects_exported: 0,
        sessions_exported: 0,
        heads_exported: 0,
        turns_exported: 0,
        artifacts_exported: 0,
        context_files_exported: 0,
        skipped_unhydrated_artifacts: Vec::new(),
        exported_sessions: Vec::new(),
    };

    for (project, mut sessions) in targets {
        let project_dir = opts.out_dir.join(project.project_id.as_str());
        fs::create_dir_all(&project_dir)?;

        let project_yaml = ExportedProjectYaml {
            schema_version: 2,
            project_id: project.project_id.clone(),
            org_id: project.org_id.clone(),
            name: project.name.clone(),
            kind: project.kind,
            git_root_commit: project.git_root_commit.clone(),
            git_remote_url: project.git_remote_url.clone(),
            harnesses: project.harnesses.clone(),
            created_at: project.created_at.clone(),
            updated_hlc: project.updated_hlc,
        };
        let project_yaml_str = serde_yaml::to_string(&project_yaml)?;
        fs::write(project_dir.join("project.yaml"), project_yaml_str)?;
        report.projects_exported += 1;

        sessions.sort_by_key(|s| s.session_id);

        let sessions_root = project_dir.join("sessions");
        let mut used_session_dirs: HashSet<String> = HashSet::with_capacity(sessions.len());

        for session in sessions {
            let session_folder = allocate_session_dir_name(&session, &mut used_session_dirs);
            let session_dir = sessions_root.join(&session_folder);
            fs::create_dir_all(&session_dir)?;

            let mut all_heads = db.list_heads(session.session_id)?;
            all_heads.sort_by(|a, b| a.head_id.cmp(&b.head_id));

            let heads_to_export: Vec<SessionHead> = match &opts.head_id {
                Some(filter_head) => all_heads
                    .into_iter()
                    .filter(|h| &h.head_id == filter_head)
                    .collect(),
                None => all_heads,
            };

            let mut used_head_dirs: HashSet<String> = HashSet::with_capacity(heads_to_export.len());
            let mut head_dir_names: Vec<(SessionHead, String)> =
                Vec::with_capacity(heads_to_export.len());
            for head in heads_to_export {
                let dir_name = allocate_head_dir_name(&head.head_id, &mut used_head_dirs);
                head_dir_names.push((head, dir_name));
            }

            let tags = db.list_active_session_tags(session.session_id)?;
            let head_summaries: Vec<ExportedHeadSummary> = head_dir_names
                .iter()
                .map(|(h, dir_name)| ExportedHeadSummary {
                    head_id: h.head_id.clone(),
                    sanitized_head_dir: dir_name.clone(),
                    owner_device_id: h.owner_device_id.clone(),
                    owner_actor_id: h.owner_actor_id.clone(),
                    harness: h.harness,
                    source_conversation_id: h.source_conversation_id.clone(),
                    head_snapshot_hash: h.head_snapshot_hash.clone(),
                    tip_turn_hash: h.tip_turn_hash.clone(),
                    forked_from: h.forked_from.clone(),
                    status: h.status,
                    turn_count: h.turn_count,
                    artifact_count: h.artifact_count,
                    has_native_mirror: h.has_native_mirror,
                    native_mirror_hydrated: h.native_mirror_hydrated,
                    native_mirror_redacted: h.native_mirror_redacted,
                    last_turn_at: h.last_turn_at.clone(),
                    updated_hlc: h.updated_hlc,
                })
                .collect();

            let meta_yaml = ExportedSessionMetaYaml {
                schema_version: 2,
                session_id: session.session_id,
                org_id: session.org_id.clone(),
                project_id: session.project_id.clone(),
                display_slug: session.display_slug.clone(),
                title: session.title.clone(),
                origin_harness: session.origin_harness,
                origin_conversation_id: session.origin_conversation_id.clone(),
                origin_device_id: session.origin_device_id.clone(),
                visibility: session.visibility,
                archived: session.archived,
                tags,
                created_at: session.created_at.clone(),
                updated_hlc: session.updated_hlc,
                heads: head_summaries,
            };
            fs::write(
                session_dir.join("meta.yaml"),
                serde_yaml::to_string(&meta_yaml)?,
            )?;

            let mut head_locations: BTreeMap<HeadId, PathBuf> = BTreeMap::new();
            let heads_root = session_dir.join("heads");

            for (head, dir_name) in head_dir_names {
                let head_dir = heads_root.join(&dir_name);
                export_single_head(db, cas, &project.project_id, &head, &head_dir, &mut report)?;
                head_locations.insert(head.head_id, head_dir);
                report.heads_exported += 1;
            }

            report.exported_sessions.push(ExportedSessionLocation {
                project_id: project.project_id.clone(),
                session_id: session.session_id,
                session_dir,
                head_dirs: head_locations,
            });
            report.sessions_exported += 1;
        }
    }

    Ok(report)
}

// ---------------------------------------------------------------------------
// Internal Target Resolution & Single-Head Export
// ---------------------------------------------------------------------------

fn resolve_export_targets(
    db: &V2Database,
    opts: &ExportGitOptions,
) -> CoreResult<Vec<(Project, Vec<Session>)>> {
    if let Some(session_id) = opts.session_id {
        let session = db
            .get_session(session_id)?
            .ok_or_else(|| CoreError::NotFound {
                entity: "Session",
                id: session_id.to_string(),
            })?;
        if let Some(ref pid) = opts.project_id {
            if &session.project_id != pid {
                return Err(CoreError::NotFound {
                    entity: "Session",
                    id: format!("{pid}/{session_id}"),
                });
            }
        }
        let project = db
            .get_project(&session.project_id)?
            .ok_or_else(|| CoreError::NotFound {
                entity: "Project",
                id: session.project_id.to_string(),
            })?;
        return Ok(vec![(project, vec![session])]);
    }

    let mut projects = if let Some(ref pid) = opts.project_id {
        let project = db.get_project(pid)?.ok_or_else(|| CoreError::NotFound {
            entity: "Project",
            id: pid.to_string(),
        })?;
        vec![project]
    } else {
        db.list_projects(None)?
    };
    projects.sort_by(|a, b| a.project_id.cmp(&b.project_id));

    let mut out = Vec::with_capacity(projects.len());
    for project in projects {
        let sessions = list_all_project_sessions(db, &project.project_id, opts.include_archived)?;
        out.push((project, sessions));
    }
    Ok(out)
}

fn list_all_project_sessions(
    db: &V2Database,
    project_id: &ProjectId,
    include_archived: bool,
) -> CoreResult<Vec<Session>> {
    let mut sessions = Vec::new();
    let mut offset = 0usize;
    loop {
        let page = db.list_sessions(&SessionListFilter {
            org_id: None,
            project_id: Some(project_id.clone()),
            harness: None,
            include_archived,
            limit: SESSION_EXPORT_PAGE_SIZE,
            offset,
        })?;
        let count = page.len();
        sessions.extend(page.into_iter().map(|item| item.session));
        if count < SESSION_EXPORT_PAGE_SIZE {
            break;
        }
        offset += count;
    }
    Ok(sessions)
}

fn export_single_head(
    db: &V2Database,
    cas: &LocalCasStore,
    project_id: &ProjectId,
    head: &SessionHead,
    head_dir: &Path,
    report: &mut ExportGitReport,
) -> CoreResult<()> {
    let turns_dir = head_dir.join("turns");
    fs::create_dir_all(&turns_dir)?;

    // Strictly walk ONLY this head's causal turn chain (zero cross-head turn interleaving).
    let mut turns = db.get_head_turn_chain(head.session_id, &head.head_id)?;
    enrich_turns_from_local_packs(cas, &mut turns)?;

    for (idx, turn) in turns.iter().enumerate() {
        let seq_num = idx + 1;
        let filename = format!("{seq_num:04}_{}.json", turn.turn_hash.short8());
        let json = format!("{}\n", serde_json::to_string_pretty(turn)?);
        fs::write(turns_dir.join(filename), json)?;
        report.turns_exported += 1;
    }

    // Export head's latest snapshot context.md and artifacts.
    let Some(ref snap_hash) = head.head_snapshot_hash else {
        return Ok(());
    };
    let Some(snapshot) = db.get_snapshot(snap_hash)? else {
        return Ok(());
    };

    let artifacts_root = head_dir.join("artifacts");
    for entry in &snapshot.artifacts {
        if entry.artifact_kind == ArtifactKind::Context && entry.relative_path == "context.md" {
            let dest = head_dir.join("context.md");
            export_artifact_entry(
                cas,
                project_id,
                head,
                entry,
                &dest,
                true,
                report,
            )?;
        } else {
            let safe_rel = sanitize_export_relative_path(&entry.relative_path)?;
            let dest = join_posix_rel(&artifacts_root, &safe_rel);
            export_artifact_entry(
                cas,
                project_id,
                head,
                entry,
                &dest,
                false,
                report,
            )?;
        }
    }

    Ok(())
}

fn export_artifact_entry(
    cas: &LocalCasStore,
    project_id: &ProjectId,
    head: &SessionHead,
    entry: &ArtifactEntry,
    dest_path: &Path,
    is_context_file: bool,
    report: &mut ExportGitReport,
) -> CoreResult<()> {
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent)?;
    }

    // Case 1: Stripped by DLP policy -> write clean .unhydrated.json marker instead of crashing.
    if entry.dlp_status == DlpStatus::StrippedByPolicy {
        let reason = "stripped_by_dlp_policy".to_string();
        write_unhydrated_marker(
            project_id,
            head,
            entry,
            dest_path,
            "stripped_by_policy",
            &reason,
            Vec::new(),
            report,
        )?;
        return Ok(());
    }

    // Case 2: Empty chunk list on a non-empty blob (e.g., missing v1 blob during migration).
    let is_truly_empty =
        entry.size_bytes == 0 && entry.content_sha256.as_str() == EMPTY_CONTENT_SHA256;
    if entry.chunk_hashes.is_empty() && !is_truly_empty {
        let reason = "artifact_not_hydrated_locally".to_string();
        write_unhydrated_marker(
            project_id,
            head,
            entry,
            dest_path,
            "unhydrated",
            &reason,
            Vec::new(),
            report,
        )?;
        return Ok(());
    }

    // Case 3: Check whether all FastCDC chunks exist locally in CAS.
    let missing_chunks: Vec<ContentHash> = entry
        .chunk_hashes
        .iter()
        .filter(|h| !cas.has_chunk(h.as_str()))
        .cloned()
        .collect();
    if !missing_chunks.is_empty() {
        let reason = format!(
            "missing {} of {} FastCDC chunk(s) in local CAS",
            missing_chunks.len(),
            entry.chunk_hashes.len()
        );
        write_unhydrated_marker(
            project_id,
            head,
            entry,
            dest_path,
            "unhydrated",
            &reason,
            missing_chunks,
            report,
        )?;
        return Ok(());
    }

    // Case 4: All chunks present -> reconstruct exact raw bytes & verify SHA-256 integrity.
    let chunk_strs: Vec<String> = entry.chunk_hashes.iter().map(ToString::to_string).collect();
    let Some(bytes) = cas.read_blob_from_chunks(&chunk_strs)? else {
        let reason = "chunk_missing_during_read".to_string();
        write_unhydrated_marker(
            project_id,
            head,
            entry,
            dest_path,
            "unhydrated",
            &reason,
            entry.chunk_hashes.clone(),
            report,
        )?;
        return Ok(());
    };

    let actual_sha = ContentHash::from_bytes(sha256_bytes(&bytes));
    if actual_sha != entry.content_sha256 {
        return Err(CoreError::CasCorrupt {
            expected: entry.content_sha256.to_string(),
            actual: actual_sha.to_string(),
        });
    }

    fs::write(dest_path, &bytes)?;
    if is_context_file {
        report.context_files_exported += 1;
    } else {
        report.artifacts_exported += 1;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_unhydrated_marker(
    project_id: &ProjectId,
    head: &SessionHead,
    entry: &ArtifactEntry,
    dest_path: &Path,
    status: &str,
    reason: &str,
    missing_chunk_hashes: Vec<ContentHash>,
    report: &mut ExportGitReport,
) -> CoreResult<()> {
    let marker_path = append_unhydrated_suffix(dest_path);
    let marker = UnhydratedArtifactMarker {
        status: status.to_string(),
        reason: reason.to_string(),
        relative_path: entry.relative_path.clone(),
        artifact_kind: entry.artifact_kind,
        content_sha256: entry.content_sha256.clone(),
        size_bytes: entry.size_bytes,
        mime_type: entry.mime_type.clone(),
        dlp_status: entry.dlp_status,
        expected_chunk_hashes: entry.chunk_hashes.clone(),
        missing_chunk_hashes: missing_chunk_hashes.clone(),
    };
    let json = format!("{}\n", serde_json::to_string_pretty(&marker)?);
    fs::write(&marker_path, json)?;

    report
        .skipped_unhydrated_artifacts
        .push(SkippedUnhydratedArtifact {
            project_id: project_id.clone(),
            session_id: head.session_id,
            head_id: head.head_id.clone(),
            relative_path: entry.relative_path.clone(),
            artifact_kind: entry.artifact_kind,
            content_sha256: entry.content_sha256.clone(),
            size_bytes: entry.size_bytes,
            reason: reason.to_string(),
            marker_path,
            missing_chunk_hashes,
        });
    Ok(())
}

fn append_unhydrated_suffix(dest_path: &Path) -> PathBuf {
    let mut os = dest_path.as_os_str().to_os_string();
    os.push(".unhydrated.json");
    PathBuf::from(os)
}

/// Enriches SQLite turn rows with full `thinking`, `tool_calls`, `metadata`, `code_provenance`,
/// and `usage` from their local `.hpack` batches when cached locally.
fn enrich_turns_from_local_packs(cas: &LocalCasStore, turns: &mut [TurnObject]) -> CoreResult<()> {
    let mut pack_cache: HashMap<ContentHash, HashMap<ContentHash, TurnObject>> = HashMap::new();
    for turn in turns.iter_mut() {
        let Some(ref pack_hash) = turn.pack_hash else {
            continue;
        };
        if !pack_cache.contains_key(pack_hash) {
            let mut by_hash = HashMap::new();
            if let Some(entries) = cas.read_pack(pack_hash.as_str())? {
                for entry in entries {
                    if entry.kind == PackEntryKind::TurnObject {
                        if let Ok(full_turn) = serde_json::from_slice::<TurnObject>(&entry.payload) {
                            by_hash.insert(full_turn.turn_hash.clone(), full_turn);
                        }
                    }
                }
            }
            pack_cache.insert(pack_hash.clone(), by_hash);
        }

        if let Some(full) = pack_cache
            .get(pack_hash)
            .and_then(|map| map.get(&turn.turn_hash))
        {
            turn.thinking = full.thinking.clone();
            turn.tool_calls = full.tool_calls.clone();
            turn.metadata = full.metadata.clone();
            if full.code_provenance.is_some() {
                turn.code_provenance = full.code_provenance.clone();
            }
            if full.usage.is_some() {
                turn.usage = full.usage.clone();
            }
        }
    }
    Ok(())
}

fn allocate_session_dir_name(session: &Session, used: &mut HashSet<String>) -> String {
    let safe_slug = display_slugify(&session.display_slug, "session", 48);
    let id8 = session.session_id.short_id8();
    let base = format!("{safe_slug}_{id8}");
    if used.insert(base.clone()) {
        return base;
    }

    // Disambiguate rare collision when two sessions share slug and top-32 timestamp bits (same 65s window).
    let simple = session.session_id.as_uuid().simple().to_string();
    let tail8 = &simple[simple.len().saturating_sub(8)..];
    let disambiguated = format!("{safe_slug}_{id8}_{tail8}");
    if used.insert(disambiguated.clone()) {
        return disambiguated;
    }

    let full = format!("{safe_slug}_{simple}");
    used.insert(full.clone());
    full
}

fn allocate_head_dir_name(head_id: &HeadId, used: &mut HashSet<String>) -> String {
    let base = sanitize_head_id(head_id);
    if used.insert(base.clone()) {
        return base;
    }
    let suffix = &ContentHash::from_bytes(sha256_bytes(head_id.as_str().as_bytes()));
    let disambiguated = format!("{base}_{}", suffix.short8());
    used.insert(disambiguated.clone());
    disambiguated
}

fn sanitize_export_relative_path(input: &str) -> CoreResult<String> {
    let normalized = input.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in normalized.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                return Err(CoreError::InvalidIdentifier {
                    kind: "ArtifactPath",
                    value: input.to_string(),
                    reason: "artifact path must not contain '..' traversal segments".to_string(),
                });
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return Err(CoreError::InvalidIdentifier {
            kind: "ArtifactPath",
            value: input.to_string(),
            reason: "artifact path must not be empty".to_string(),
        });
    }
    Ok(parts.join("/"))
}

fn join_posix_rel(root: &Path, rel: &str) -> PathBuf {
    let mut out = root.to_path_buf();
    for seg in rel.split('/') {
        if !seg.is_empty() {
            out.push(seg);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_head_id_is_cross_platform_and_readable() {
        let h = HeadId::new("Mac-Studio.local", HarnessId::Antigravity, "v1-migrated");
        assert_eq!(
            sanitize_head_id(&h),
            "mac-studio__antigravity__v1-migrated"
        );
        let h2 = HeadId::parse("pc-2:claude-code:fork-9a8b7c6d").unwrap();
        assert_eq!(sanitize_head_id(&h2), "pc-2__claude-code__fork-9a8b7c6d");
    }

    #[test]
    fn sanitize_export_relative_path_blocks_traversal() {
        assert_eq!(
            sanitize_export_relative_path(".huma-native/antigravity/conversation.db").unwrap(),
            ".huma-native/antigravity/conversation.db"
        );
        assert!(sanitize_export_relative_path("../escape.txt").is_err());
        assert!(sanitize_export_relative_path("a/../../b").is_err());
        assert!(sanitize_export_relative_path("").is_err());
    }
}
