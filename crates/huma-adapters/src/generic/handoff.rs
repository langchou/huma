use crate::error::{AdapterError, AdapterResult};
use crate::generic::utils::{
    atomic_write_file, normalize_safe_relative_path, resolve_path_lexical, shell_quote_double,
};
use crate::types::{AdapterEnv, HydratedHeadSnapshot, RestoreMode, RestoreOptions, RestoreResult};
use huma_core::ids::HarnessId;
use huma_core::model::{ArtifactKind, TurnRole, TurnType};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterializedArtifactInfo {
    pub relative_path: String,
    pub local_path: Option<PathBuf>,
    pub size_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffBundle {
    pub bundle_dir: PathBuf,
    pub handoff_path: PathBuf,
    pub artifacts_dir: PathBuf,
    pub prompt_text: String,
    pub artifacts: Vec<MaterializedArtifactInfo>,
}

fn truncate_block(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(16)).collect();
    format!("{prefix}\n\n…[truncated]")
}

/// Builds a portable `HANDOFF.md` prompt from a hydrated v2 [`HydratedHeadSnapshot`].
pub fn build_handoff_prompt(
    snapshot: &HydratedHeadSnapshot,
    artifacts: &[MaterializedArtifactInfo],
    max_recent_turns: usize,
    max_turn_chars: usize,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("# Session Handoff: {}", snapshot.session.title));
    lines.push(String::new());
    lines.push(
        "You are continuing an AI coding session restored via `huma`. Review the context, recent turns, and materialized artifacts below before continuing the user's work."
            .to_string(),
    );
    lines.push(String::new());
    lines.push("## Session Metadata".to_string());
    lines.push(format!(
        "- **Session**: `{}` (ID: `{}`)",
        snapshot.session.display_slug, snapshot.session.session_id
    ));
    lines.push(format!(
        "- **Project**: `{}`",
        snapshot.session.project_id
    ));
    lines.push(format!(
        "- **Head**: `{}` (Snapshot: `{}`)",
        snapshot.head.head_id,
        snapshot.snapshot.snapshot_hash.short8()
    ));
    lines.push(format!(
        "- **Origin**: harness=`{}`, device=`{}`",
        snapshot.head.harness.as_str(),
        snapshot.head.owner_device_id
    ));

    if let Some(ctx) = snapshot
        .context_markdown
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(String::new());
        lines.push("## Context Summary (`context.md`)".to_string());
        lines.push(String::new());
        lines.push(ctx.to_string());
    }

    if let Some(latest_cp) = snapshot
        .turns
        .iter()
        .rev()
        .find(|t| t.turn_type == TurnType::Checkpoint && !t.content.trim().is_empty())
    {
        lines.push(String::new());
        lines.push(format!(
            "## Latest Checkpoint (Turn #{})",
            latest_cp.seq_hint
        ));
        lines.push(String::new());
        lines.push(truncate_block(latest_cp.content.trim(), 3200));
    }

    let meaningful: Vec<_> = snapshot
        .turns
        .iter()
        .filter(|t| {
            matches!(t.role, TurnRole::User | TurnRole::Assistant)
                && (!t.content.trim().is_empty() || !t.tool_calls.is_empty())
        })
        .collect();

    if !meaningful.is_empty() {
        let start = meaningful.len().saturating_sub(max_recent_turns);
        let recent = &meaningful[start..];
        lines.push(String::new());
        lines.push(format!(
            "## Recent Conversation Turns (showing {} of {})",
            recent.len(),
            meaningful.len()
        ));
        for turn in recent {
            let model_suffix = turn
                .model
                .as_deref()
                .map(|m| format!(" ({m})"))
                .unwrap_or_default();
            let role_upper = turn.role.as_str().to_ascii_uppercase();
            lines.push(String::new());
            lines.push(format!(
                "### #{:04} {role_upper}{model_suffix} · {}",
                turn.seq_hint, turn.created_at
            ));
            if !turn.content.trim().is_empty() {
                lines.push(truncate_block(turn.content.trim(), max_turn_chars));
            } else if !turn.tool_calls.is_empty() {
                let names: Vec<String> = turn
                    .tool_calls
                    .iter()
                    .map(|tc| format!("`{}`", tc.name))
                    .collect();
                lines.push(format!("_Tool calls_: {}", names.join(", ")));
            }
        }
    }

    if !artifacts.is_empty() {
        lines.push(String::new());
        lines.push("## Restored Artifacts".to_string());
        for art in artifacts {
            if let Some(ref local) = art.local_path {
                lines.push(format!(
                    "- `{}` ({} B) → `{}`",
                    art.relative_path,
                    art.size_bytes,
                    local.display()
                ));
            } else {
                lines.push(format!(
                    "- `{}` ({} B) — _blob not hydrated locally_",
                    art.relative_path, art.size_bytes
                ));
            }
        }
    }

    lines.push(String::new());
    lines.join("\n")
}

/// Materializes `HANDOFF.md` and non-native user artifacts into `out_dir` (or a hermetic default
/// cache directory under `env.home_dir/.huma/v2/cache/checkouts/...`).
pub fn materialize_handoff_bundle(
    env: &AdapterEnv,
    snapshot: &HydratedHeadSnapshot,
    out_dir: Option<&Path>,
) -> AdapterResult<HandoffBundle> {
    if let Some(dir) = out_dir {
        if env.is_tcc_protected(dir) {
            return Err(AdapterError::TccProtectedPath {
                path: dir.display().to_string(),
            });
        }
    }
    let bundle_dir = match out_dir {
        Some(dir) => dir.to_path_buf(),
        None => env
            .home_dir
            .join(".huma")
            .join("v2")
            .join("cache")
            .join("checkouts")
            .join(snapshot.session.project_id.as_str())
            .join(format!(
                "{}-{}",
                snapshot.session.display_slug,
                snapshot.snapshot.snapshot_hash.short8()
            )),
    };
    if env.is_tcc_protected(&bundle_dir) {
        return Err(AdapterError::TccProtectedPath {
            path: bundle_dir.display().to_string(),
        });
    }
    let artifacts_dir = bundle_dir.join("artifacts");
    if env.is_tcc_protected(&artifacts_dir) {
        return Err(AdapterError::TccProtectedPath {
            path: artifacts_dir.display().to_string(),
        });
    }
    fs::create_dir_all(&bundle_dir)?;
    fs::create_dir_all(&artifacts_dir)?;

    let mut materialized = Vec::new();
    for art in &snapshot.artifacts {
        if art.artifact_kind == ArtifactKind::NativeMirror {
            continue;
        }
        let Some(safe_rel) = normalize_safe_relative_path(&art.relative_path) else {
            continue;
        };
        if safe_rel == ".huma-native" || safe_rel.starts_with(".huma-native/") {
            continue;
        }
        let mut out_path = artifacts_dir.clone();
        for seg in safe_rel.split('/') {
            out_path.push(seg);
        }
        atomic_write_file(&out_path, &art.bytes)?;
        materialized.push(MaterializedArtifactInfo {
            relative_path: safe_rel,
            local_path: Some(out_path),
            size_bytes: art.bytes.len(),
        });
    }

    let prompt_text = build_handoff_prompt(snapshot, &materialized, 16, 1800);
    let handoff_path = bundle_dir.join("HANDOFF.md");
    atomic_write_file(&handoff_path, prompt_text.as_bytes())?;

    Ok(HandoffBundle {
        bundle_dir,
        handoff_path,
        artifacts_dir,
        prompt_text,
        artifacts: materialized,
    })
}

/// Convenience helper for adapters implementing `RestoreMode::Handoff` or fallback restore paths.
pub fn create_handoff_restore<F>(
    harness: HarnessId,
    display_name: &str,
    snapshot: &HydratedHeadSnapshot,
    opts: &RestoreOptions,
    launch_cmd_builder: Option<F>,
    cli_command: Option<&str>,
) -> AdapterResult<RestoreResult>
where
    F: FnOnce(&Path, &Path) -> String,
{
    let env = opts.effective_env();
    let bundle = materialize_handoff_bundle(&env, snapshot, opts.out_dir.as_deref())?;
    let target_cwd = opts
        .target_project_path
        .as_deref()
        .map(|p| resolve_path_lexical(&env, p))
        .unwrap_or_else(|| env.home_dir.clone());

    let launch_command = if let Some(builder) = launch_cmd_builder {
        builder(&bundle.handoff_path, &target_cwd)
    } else if let Some(cli) = cli_command {
        format!(
            "cd {} && {cli} \"Read {} and continue the restored session.\"",
            shell_quote_double(&target_cwd.to_string_lossy()),
            bundle.handoff_path.display()
        )
    } else {
        format!(
            "Open {} in {display_name} to continue.",
            bundle.handoff_path.display()
        )
    };

    let instructions = format!(
        "Materialized {display_name} handoff at {}\nContinue with: {launch_command}",
        bundle.handoff_path.display()
    );

    Ok(RestoreResult {
        harness,
        mode: RestoreMode::Handoff,
        conversation_id: opts.target_conversation_id.clone(),
        native_path: None,
        backup_path: None,
        handoff_path: Some(bundle.handoff_path),
        launch_command: Some(launch_command),
        instructions,
        warnings: Vec::new(),
    })
}
