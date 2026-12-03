//! Pure-Rust v2 Sessions facade delegating directly to in-process [`V2Engine`].
//!
//! Zero external `huma` CLI or `git` subprocess calls.

use crate::engine::{IngestSessionsParams, V2Engine};
use crate::error::IpcResult;
use crate::types::{ListSessionsResponse, ProjectSummary, SessionDetailResponse};
use serde_json::Value;

pub fn list_projects_sync(engine: &V2Engine) -> IpcResult<Vec<ProjectSummary>> {
    engine.list_projects_sync()
}

pub async fn list_sessions(
    engine: &V2Engine,
    project_fingerprint: Option<String>,
    harness: Option<String>,
    include_live: Option<bool>,
    include_subagents: Option<bool>,
) -> IpcResult<ListSessionsResponse> {
    engine
        .list_sessions(
            project_fingerprint.as_deref(),
            harness.as_deref(),
            include_live.unwrap_or(false),
            include_subagents.unwrap_or(false),
        )
        .await
}

pub fn get_session_detail(
    engine: &V2Engine,
    project_fingerprint: &str,
    session_slug: &str,
    session_id: Option<&str>,
    head_id: Option<&str>,
    ref_name: Option<&str>,
) -> IpcResult<SessionDetailResponse> {
    engine.get_session_detail(
        project_fingerprint,
        session_slug,
        session_id,
        head_id,
        ref_name,
    )
}

#[allow(clippy::too_many_arguments)]
pub async fn snapshot_now(
    engine: &V2Engine,
    message: Option<String>,
    all: Option<bool>,
    project_fingerprint: Option<String>,
    session_slug: Option<String>,
    harness: Option<String>,
    include_full_transcript: Option<bool>,
    include_large_artifacts: Option<bool>,
) -> IpcResult<Value> {
    engine
        .snapshot_now(IngestSessionsParams {
            message,
            all: all.unwrap_or(true),
            project_fingerprint,
            session_slug,
            harness,
            include_full_transcript: include_full_transcript.unwrap_or(false),
            include_native_mirror: include_large_artifacts.unwrap_or(true),
            snapshot_kind: None,
            checkpoint_name: None,
            force: true,
        })
        .await
}

#[allow(clippy::too_many_arguments)]
pub async fn checkout_session(
    engine: &V2Engine,
    target: String,
    project_fingerprint: Option<String>,
    session_slug: Option<String>,
    session_id: Option<String>,
    head_id: Option<String>,
    target_conversation_id: Option<String>,
    to: Option<String>,
    mode: Option<String>,
    force: Option<bool>,
    dry_run: Option<bool>,
    out_dir: Option<String>,
) -> IpcResult<Value> {
    engine
        .checkout_session(
            &target,
            project_fingerprint.as_deref(),
            session_slug.as_deref(),
            session_id.as_deref(),
            head_id.as_deref(),
            target_conversation_id.as_deref(),
            to.as_deref(),
            mode.as_deref(),
            force.unwrap_or(false),
            dry_run.unwrap_or(false),
            out_dir.as_deref(),
        )
        .await
}
