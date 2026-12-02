use crate::cli::{run_git_checked, run_git_sync, run_huma_json};
use crate::error::{IpcError, IpcResult};
use crate::git::git_session_commits_sync;
use crate::paths::{validate_cli_value, validate_git_ref_arg, validate_safe_segment, HumaPaths};
use crate::types::{
    ListSessionsResponse, ProjectSummary, SessionArtifactEntry, SessionDetailResponse,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

fn read_device_paths_map(paths: &HumaPaths) -> HashMap<String, Vec<String>> {
    let mut map = HashMap::new();
    let Ok(raw) = fs::read_to_string(&paths.device_paths_path) else {
        return map;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return map;
    };
    if let Some(projects) = val.get("projects").and_then(Value::as_object) {
        for (fp, entry) in projects {
            let paths_vec = entry
                .get("paths")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            map.insert(fp.clone(), paths_vec);
        }
    }
    map
}

pub fn list_projects_sync(paths: &HumaPaths) -> Vec<ProjectSummary> {
    if !paths.projects_dir.is_dir() {
        return Vec::new();
    }
    let device_paths = read_device_paths_map(paths);
    let mut projects = Vec::new();

    let Ok(entries) = fs::read_dir(&paths.projects_dir) else {
        return Vec::new();
    };

    for entry in entries.flatten() {
        let proj_dir = entry.path();
        if !proj_dir.is_dir() {
            continue;
        }
        let fp = entry.file_name().to_string_lossy().into_owned();
        let meta_yaml = proj_dir.join("project.yaml");
        let meta_json = proj_dir.join("project.json");
        let meta = if meta_yaml.is_file() {
            fs::read_to_string(&meta_yaml)
                .ok()
                .and_then(|s| serde_yaml::from_str::<Value>(&s).ok())
        } else if meta_json.is_file() {
            fs::read_to_string(&meta_json)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        } else {
            None
        };

        let Some(meta) = meta else {
            continue;
        };

        let sessions_dir = proj_dir.join("sessions");
        let session_count = fs::read_dir(&sessions_dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().is_dir())
                    .count()
            })
            .unwrap_or(0);

        let local_paths = device_paths.get(&fp).cloned().unwrap_or_default();
        projects.push(ProjectSummary {
            meta,
            session_count,
            local_paths,
        });
    }

    projects.sort_by(|a, b| {
        let fa = a
            .meta
            .get("fingerprint")
            .and_then(Value::as_str)
            .unwrap_or("");
        let fb = b
            .meta
            .get("fingerprint")
            .and_then(Value::as_str)
            .unwrap_or("");
        fa.cmp(fb)
    });
    projects
}

pub async fn list_sessions(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    project_fingerprint: Option<String>,
    harness: Option<String>,
    include_live: Option<bool>,
    include_subagents: Option<bool>,
) -> IpcResult<ListSessionsResponse> {
    if !paths.is_initialized() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }

    let mut args = vec!["list".to_string()];
    if let Some(fp) = &project_fingerprint {
        args.push("-p".to_string());
        args.push(validate_safe_segment(fp, "projectFingerprint")?);
    } else {
        args.push("--all".to_string());
    }
    if let Some(h) = &harness {
        let trimmed = h.trim();
        if !trimmed.is_empty() {
            args.push("--harness".to_string());
            args.push(validate_cli_value(trimmed, "harness")?);
        }
    }
    if include_live == Some(false) {
        args.push("--repo-only".to_string());
    }
    if include_subagents == Some(true) {
        args.push("--include-subagents".to_string());
    }

    let paths_for_projects = paths.clone();
    let projects_task = tokio::task::spawn_blocking(move || list_projects_sync(&paths_for_projects));
    let cli_val = run_huma_json(paths.clone(), resource_dir, args).await?;
    let projects = projects_task.await.unwrap_or_default();

    let sessions = cli_val
        .get("sessions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let live_sessions = cli_val
        .get("liveSessions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let untracked_live_sessions = cli_val
        .get("untrackedLiveSessions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    Ok(ListSessionsResponse {
        projects,
        sessions,
        live_sessions,
        untracked_live_sessions,
    })
}

fn collect_artifacts_recursive(
    root: &Path,
    dir: &Path,
    map: &mut BTreeMap<String, SessionArtifactEntry>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_artifacts_recursive(root, &path, map);
            continue;
        }
        if !path.is_file() {
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if let Some(clean_name) = rel_str.strip_suffix(".huma-blob.json") {
            let size_bytes = fs::read_to_string(&path)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.get("sizeBytes").and_then(Value::as_u64))
                .unwrap_or(0);
            // Blob pointer takes precedence over stale inline duplicate
            map.insert(
                clean_name.to_string(),
                SessionArtifactEntry {
                    relative_name: clean_name.to_string(),
                    is_blob_pointer: true,
                    size_bytes,
                },
            );
        } else {
            let size_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            map.entry(rel_str.clone()).or_insert(SessionArtifactEntry {
                relative_name: rel_str,
                is_blob_pointer: false,
                size_bytes,
            });
        }
    }
}

fn sort_turns(turns: &mut [Value]) {
    turns.sort_by(|a, b| {
        let seq_a = a.get("sequence").and_then(Value::as_u64).unwrap_or(0);
        let seq_b = b.get("sequence").and_then(Value::as_u64).unwrap_or(0);
        seq_a.cmp(&seq_b).then_with(|| {
            let ca = a.get("createdAt").and_then(Value::as_str).unwrap_or("");
            let cb = b.get("createdAt").and_then(Value::as_str).unwrap_or("");
            ca.cmp(cb)
        })
    });
}

fn read_session_from_worktree(
    paths: &HumaPaths,
    project_fp: &str,
    session_slug: &str,
) -> IpcResult<SessionDetailResponse> {
    let session_dir = paths
        .projects_dir
        .join(project_fp)
        .join("sessions")
        .join(session_slug);

    if !session_dir.is_dir() {
        return Err(IpcError::not_found(format!(
            "Session \"{session_slug}\" not found in project \"{project_fp}\""
        )));
    }

    // 1. Read meta (meta.yaml / meta.yml / meta.json)
    let meta = if session_dir.join("meta.yaml").is_file() {
        let raw = fs::read_to_string(session_dir.join("meta.yaml"))?;
        serde_yaml::from_str::<Value>(&raw)
            .map_err(|e| IpcError::with_detail("PARSE_ERROR", "Invalid meta.yaml", e.to_string()))?
    } else if session_dir.join("meta.yml").is_file() {
        let raw = fs::read_to_string(session_dir.join("meta.yml"))?;
        serde_yaml::from_str::<Value>(&raw)
            .map_err(|e| IpcError::with_detail("PARSE_ERROR", "Invalid meta.yml", e.to_string()))?
    } else if session_dir.join("meta.json").is_file() {
        let raw = fs::read_to_string(session_dir.join("meta.json"))?;
        serde_json::from_str::<Value>(&raw)?
    } else {
        return Err(IpcError::not_found(format!(
            "Session metadata missing for \"{project_fp}/{session_slug}\""
        )));
    };

    // 2. Read turns (turns/*.json directory OR turns.jsonl fallback)
    let mut turns = Vec::new();
    let turns_dir = session_dir.join("turns");
    if turns_dir.is_dir() {
        let mut files: Vec<PathBuf> = fs::read_dir(&turns_dir)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        files.sort();
        for f in files {
            if let Ok(raw) = fs::read_to_string(&f) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    turns.push(v);
                }
            }
        }
    }
    if turns.is_empty() && session_dir.join("turns.jsonl").is_file() {
        if let Ok(raw) = fs::read_to_string(session_dir.join("turns.jsonl")) {
            for line in raw.lines() {
                let t = line.trim();
                if !t.is_empty() {
                    if let Ok(v) = serde_json::from_str::<Value>(t) {
                        turns.push(v);
                    }
                }
            }
        }
    }
    sort_turns(&mut turns);

    // 3. Read artifacts
    let mut artifacts_map = BTreeMap::new();
    let artifacts_dir = session_dir.join("artifacts");
    if artifacts_dir.is_dir() {
        collect_artifacts_recursive(&artifacts_dir, &artifacts_dir, &mut artifacts_map);
    }
    let artifacts: Vec<SessionArtifactEntry> = artifacts_map.into_values().collect();

    // 4. Read context.md
    let context = fs::read_to_string(session_dir.join("context.md")).unwrap_or_default();

    // 5. Read merges (merges/*.json|*.yaml|*.yml directory OR merges.json fallback)
    let mut merges = Vec::new();
    let merges_dir = session_dir.join("merges");
    if merges_dir.is_dir() {
        let mut files: Vec<PathBuf> = fs::read_dir(&merges_dir)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                matches!(
                    p.extension().and_then(|e| e.to_str()),
                    Some("json") | Some("yaml") | Some("yml")
                )
            })
            .collect();
        files.sort();
        for f in files {
            if let Ok(raw) = fs::read_to_string(&f) {
                let parsed = if f.extension().and_then(|e| e.to_str()) == Some("json") {
                    serde_json::from_str::<Value>(&raw).ok()
                } else {
                    serde_yaml::from_str::<Value>(&raw).ok()
                };
                if let Some(v) = parsed {
                    merges.push(v);
                }
            }
        }
    }
    if merges.is_empty() && session_dir.join("merges.json").is_file() {
        if let Ok(raw) = fs::read_to_string(session_dir.join("merges.json")) {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw) {
                merges = arr;
            }
        }
    }

    // 6. Per-session commit & merge history from Git
    let commits = git_session_commits_sync(&paths.repo_dir, project_fp, session_slug, 80);

    Ok(SessionDetailResponse {
        project_fingerprint: project_fp.to_string(),
        meta,
        turns,
        artifacts,
        context,
        merges,
        commits,
    })
}

fn read_session_from_git_ref(
    paths: &HumaPaths,
    project_fp: &str,
    session_slug: &str,
    ref_name: &str,
) -> IpcResult<SessionDetailResponse> {
    let valid_ref = validate_git_ref_arg(ref_name, "refName")?;
    let base_prefix = format!("projects/{project_fp}/sessions/{session_slug}");
    let tree_out = run_git_checked(
        &paths.repo_dir,
        &[
            "ls-tree".to_string(),
            "-r".to_string(),
            "--long".to_string(),
            valid_ref.clone(),
            "--".to_string(),
            base_prefix.clone(),
        ],
    )?;

    let mut file_sizes: Vec<(String, u64)> = Vec::new();
    for line in tree_out.lines() {
        // Format: `<mode> <type> <object> <size>\t<path>`
        let Some((header, path)) = line.split_once('\t') else {
            continue;
        };
        let size = header
            .split_whitespace()
            .last()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        file_sizes.push((path.to_string(), size));
    }

    if file_sizes.is_empty() {
        return Err(IpcError::not_found(format!(
            "Session \"{project_fp}/{session_slug}\" not found at ref \"{valid_ref}\""
        )));
    }

    let git_show_text = |rel_path: &str| -> Option<String> {
        run_git_sync(
            &paths.repo_dir,
            &["show".to_string(), format!("{valid_ref}:{rel_path}")],
        )
        .ok()
        .filter(|o| o.exit_code == 0)
        .map(|o| o.stdout)
    };

    let meta_yaml = format!("{base_prefix}/meta.yaml");
    let meta_json = format!("{base_prefix}/meta.json");
    let meta = if let Some(text) = git_show_text(&meta_yaml) {
        serde_yaml::from_str::<Value>(&text)
            .map_err(|e| IpcError::with_detail("PARSE_ERROR", "Invalid meta.yaml", e.to_string()))?
    } else if let Some(text) = git_show_text(&meta_json) {
        serde_json::from_str::<Value>(&text)?
    } else {
        return Err(IpcError::not_found(format!(
            "Session metadata not found at {valid_ref}:{base_prefix}"
        )));
    };

    let mut turns = Vec::new();
    let mut artifacts_map = BTreeMap::new();
    let mut merges = Vec::new();
    let mut context = String::new();

    for (rel_path, size) in &file_sizes {
        let Some(sub) = rel_path.strip_prefix(&format!("{base_prefix}/")) else {
            continue;
        };
        if sub == "context.md" {
            context = git_show_text(rel_path).unwrap_or_default();
        } else if sub.starts_with("turns/") && sub.ends_with(".json") {
            if let Some(raw) = git_show_text(rel_path) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    turns.push(v);
                }
            }
        } else if sub == "turns.jsonl" && turns.is_empty() {
            if let Some(raw) = git_show_text(rel_path) {
                for line in raw.lines() {
                    if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                        turns.push(v);
                    }
                }
            }
        } else if let Some(art_rel) = sub.strip_prefix("artifacts/") {
            if let Some(clean) = art_rel.strip_suffix(".huma-blob.json") {
                let ptr_size = git_show_text(rel_path)
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| v.get("sizeBytes").and_then(Value::as_u64))
                    .unwrap_or(*size);
                artifacts_map.insert(
                    clean.to_string(),
                    SessionArtifactEntry {
                        relative_name: clean.to_string(),
                        is_blob_pointer: true,
                        size_bytes: ptr_size,
                    },
                );
            } else {
                artifacts_map
                    .entry(art_rel.to_string())
                    .or_insert(SessionArtifactEntry {
                        relative_name: art_rel.to_string(),
                        is_blob_pointer: false,
                        size_bytes: *size,
                    });
            }
        } else if sub.starts_with("merges/") {
            if let Some(raw) = git_show_text(rel_path) {
                let parsed = if sub.ends_with(".json") {
                    serde_json::from_str::<Value>(&raw).ok()
                } else {
                    serde_yaml::from_str::<Value>(&raw).ok()
                };
                if let Some(v) = parsed {
                    merges.push(v);
                }
            }
        }
    }

    sort_turns(&mut turns);
    let commits = git_session_commits_sync(&paths.repo_dir, project_fp, session_slug, 80);

    Ok(SessionDetailResponse {
        project_fingerprint: project_fp.to_string(),
        meta,
        turns,
        artifacts: artifacts_map.into_values().collect(),
        context,
        merges,
        commits,
    })
}

pub async fn get_session_detail(
    paths: &HumaPaths,
    project_fingerprint: String,
    session_slug: String,
    ref_name: Option<String>,
) -> IpcResult<SessionDetailResponse> {
    if !paths.is_initialized() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }
    let fp = validate_safe_segment(&project_fingerprint, "projectFingerprint")?;
    let slug = validate_safe_segment(&session_slug, "sessionSlug")?;
    let paths_clone = paths.clone();

    tokio::task::spawn_blocking(move || match ref_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => read_session_from_git_ref(&paths_clone, &fp, &slug, r),
        None => read_session_from_worktree(&paths_clone, &fp, &slug),
    })
    .await
    .map_err(|e| IpcError::internal(format!("Session detail task failed: {e}")))?
}

#[allow(clippy::too_many_arguments)]
pub async fn snapshot_now(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    message: Option<String>,
    all: Option<bool>,
    project_fingerprint: Option<String>,
    session_slug: Option<String>,
    harness: Option<String>,
    include_full_transcript: Option<bool>,
    include_large_artifacts: Option<bool>,
) -> IpcResult<Value> {
    let mut args = vec!["commit".to_string()];
    if let Some(msg) = message {
        let trimmed = msg.trim();
        if !trimmed.is_empty() {
            args.push("-m".to_string());
            args.push(trimmed.to_string());
        }
    }
    let has_scope = project_fingerprint.is_some() || session_slug.is_some();
    if all.unwrap_or(!has_scope) {
        args.push("--all".to_string());
    }
    if let Some(fp) = project_fingerprint {
        args.push("-p".to_string());
        args.push(validate_safe_segment(&fp, "projectFingerprint")?);
    }
    if let Some(slug) = session_slug {
        args.push("-s".to_string());
        args.push(validate_safe_segment(&slug, "sessionSlug")?);
    }
    if let Some(h) = harness {
        let trimmed = h.trim();
        if !trimmed.is_empty() {
            args.push("--harness".to_string());
            args.push(validate_cli_value(trimmed, "harness")?);
        }
    }
    if include_full_transcript == Some(true) {
        args.push("--include-full-transcript".to_string());
    }
    if include_large_artifacts == Some(true) {
        args.push("--include-large-artifacts".to_string());
    }

    run_huma_json(paths.clone(), resource_dir, args).await
}

#[allow(clippy::too_many_arguments)]
pub async fn checkout_session(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    target: String,
    project_fingerprint: Option<String>,
    session_slug: Option<String>,
    to: Option<String>,
    mode: Option<String>,
    force: Option<bool>,
    dry_run: Option<bool>,
    out_dir: Option<String>,
) -> IpcResult<Value> {
    let valid_target = validate_git_ref_arg(&target, "target")?;
    let mut args = vec!["checkout".to_string(), valid_target];
    if let Some(fp) = project_fingerprint {
        args.push("-p".to_string());
        args.push(validate_safe_segment(&fp, "projectFingerprint")?);
    }
    if let Some(slug) = session_slug {
        args.push("-s".to_string());
        args.push(validate_safe_segment(&slug, "sessionSlug")?);
    }
    if let Some(t) = to {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            args.push("--to".to_string());
            args.push(validate_cli_value(trimmed, "to")?);
        }
    }
    if let Some(m) = mode {
        let trimmed = m.trim();
        if !trimmed.is_empty() {
            args.push("--mode".to_string());
            args.push(validate_cli_value(trimmed, "mode")?);
        }
    }
    if force == Some(true) {
        args.push("--force".to_string());
    }
    if dry_run == Some(true) {
        args.push("--dry-run".to_string());
    }
    if let Some(dir) = out_dir {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            args.push("--out-dir".to_string());
            args.push(validate_cli_value(trimmed, "outDir")?);
        }
    }
    run_huma_json(paths.clone(), resource_dir, args).await
}
