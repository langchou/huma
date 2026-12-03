use crate::cli::{run_git_checked, run_git_sync, run_huma_json};
use crate::config::read_json_object;
use crate::error::{IpcError, IpcResult};
use crate::git::git_session_commits_sync;
use crate::paths::{validate_cli_value, validate_git_ref_arg, validate_safe_segment, HumaPaths};
use crate::types::{
    ListSessionsResponse, ProjectSummary, SessionArtifactEntry, SessionDetailResponse,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
struct TurnTimestampOnly {
    #[serde(rename = "createdAt")]
    created_at: Option<String>,
}

fn read_project_meta_file(proj_dir: &Path) -> Option<Value> {
    let meta_yaml = proj_dir.join("project.yaml");
    if meta_yaml.is_file() {
        return fs::read_to_string(&meta_yaml)
            .ok()
            .and_then(|s| serde_yaml::from_str::<Value>(&s).ok())
            .filter(Value::is_object);
    }
    let meta_yml = proj_dir.join("project.yml");
    if meta_yml.is_file() {
        return fs::read_to_string(&meta_yml)
            .ok()
            .and_then(|s| serde_yaml::from_str::<Value>(&s).ok())
            .filter(Value::is_object);
    }
    let meta_json = proj_dir.join("project.json");
    if meta_json.is_file() {
        return fs::read_to_string(&meta_json)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(Value::is_object);
    }
    None
}

fn read_session_meta_file(session_dir: &Path) -> Option<Value> {
    let meta_yaml = session_dir.join("meta.yaml");
    if meta_yaml.is_file() {
        return fs::read_to_string(&meta_yaml)
            .ok()
            .and_then(|s| serde_yaml::from_str::<Value>(&s).ok())
            .filter(Value::is_object);
    }
    let meta_yml = session_dir.join("meta.yml");
    if meta_yml.is_file() {
        return fs::read_to_string(&meta_yml)
            .ok()
            .and_then(|s| serde_yaml::from_str::<Value>(&s).ok())
            .filter(Value::is_object);
    }
    let meta_json = session_dir.join("meta.json");
    if meta_json.is_file() {
        return fs::read_to_string(&meta_json)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(Value::is_object);
    }
    None
}

fn session_has_meta_file(session_dir: &Path) -> bool {
    session_dir.join("meta.yaml").is_file()
        || session_dir.join("meta.yml").is_file()
        || session_dir.join("meta.json").is_file()
}

fn count_files_recursive(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        if let Ok(ft) = entry.file_type() {
            if ft.is_dir() {
                count += count_files_recursive(&entry.path());
            } else if ft.is_file() {
                count += 1;
            } else if ft.is_symlink() {
                let p = entry.path();
                if p.is_file() {
                    count += 1;
                }
            }
        } else {
            let p = entry.path();
            if p.is_dir() {
                count += count_files_recursive(&p);
            } else if p.is_file() {
                count += 1;
            }
        }
    }
    count
}

fn parse_turn_created_at(raw: &str) -> Option<String> {
    serde_json::from_str::<TurnTimestampOnly>(raw)
        .ok()
        .and_then(|t| t.created_at)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_turn_filename_seq(name: &str) -> Option<u64> {
    let underscore = name.find('_')?;
    if underscore == 0 {
        return None;
    }
    let prefix = &name[..underscore];
    if !prefix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    prefix.parse::<u64>().ok()
}

pub(crate) fn compare_turn_filenames(a: &str, b: &str) -> std::cmp::Ordering {
    if let (Some(seq_a), Some(seq_b)) = (parse_turn_filename_seq(a), parse_turn_filename_seq(b)) {
        if seq_a != seq_b {
            return seq_a.cmp(&seq_b);
        }
    }
    a.cmp(b)
}

/// Counts `turns/*.json` filenames via `fs::read_dir` and reads ONLY the single last sorted `.json`
/// file to extract `lastTurnAt` (falling back to `meta.updatedAt` if that file is unreadable or
/// lacks `createdAt`). Returns `(0, None)` when no turns exist.
fn scan_session_turns_fast(
    session_dir: &Path,
    meta_updated_at: Option<&str>,
) -> (usize, Option<String>) {
    let turns_dir = session_dir.join("turns");
    if let Ok(entries) = fs::read_dir(&turns_dir) {
        let mut count = 0usize;
        let mut last_name: Option<String> = None;
        let mut last_path: Option<PathBuf> = None;

        for entry in entries.flatten() {
            let is_dir = entry
                .file_type()
                .map(|ft| ft.is_dir())
                .unwrap_or_else(|_| entry.path().is_dir());
            if is_dir {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") {
                continue;
            }
            count += 1;
            if last_name
                .as_deref()
                .map_or(true, |prev| compare_turn_filenames(name.as_str(), prev).is_gt())
            {
                last_name = Some(name);
                last_path = Some(entry.path());
            }
        }

        if count > 0 {
            let last_turn_at = last_path
                .and_then(|p| fs::read_to_string(&p).ok())
                .and_then(|raw| parse_turn_created_at(&raw))
                .or_else(|| {
                    meta_updated_at
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                });
            return (count, last_turn_at);
        }
    }

    // Legacy fallback: single `turns.jsonl` file
    let turns_jsonl = session_dir.join("turns.jsonl");
    if turns_jsonl.is_file() {
        if let Ok(raw) = fs::read_to_string(&turns_jsonl) {
            let mut count = 0usize;
            let mut last_line: Option<&str> = None;
            for line in raw.lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    count += 1;
                    last_line = Some(trimmed);
                }
            }
            if count > 0 {
                let last_turn_at = last_line
                    .and_then(parse_turn_created_at)
                    .or_else(|| {
                        meta_updated_at
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                    });
                return (count, last_turn_at);
            }
        }
    }

    (0, None)
}

fn count_session_merges_fast(session_dir: &Path) -> usize {
    let merges_dir = session_dir.join("merges");
    if let Ok(entries) = fs::read_dir(&merges_dir) {
        let mut count = 0usize;
        for entry in entries.flatten() {
            let is_dir = entry
                .file_type()
                .map(|ft| ft.is_dir())
                .unwrap_or_else(|_| entry.path().is_dir());
            if is_dir {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".json") || name.ends_with(".yaml") || name.ends_with(".yml") {
                count += 1;
            }
        }
        if count > 0 {
            return count;
        }
    }

    let merges_json = session_dir.join("merges.json");
    if merges_json.is_file() {
        if let Ok(raw) = fs::read_to_string(&merges_json) {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw) {
                return arr.len();
            }
        }
    }

    0
}

fn is_valid_hex_sha(s: &str) -> bool {
    s.len() >= 7 && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn resolve_git_dir(repo_dir: &Path) -> Option<PathBuf> {
    let dot_git = repo_dir.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    if dot_git.is_file() {
        let raw = fs::read_to_string(&dot_git).ok()?;
        let rest = raw.trim().strip_prefix("gitdir:")?.trim();
        if rest.is_empty() {
            return None;
        }
        let candidate = PathBuf::from(rest);
        let resolved = if candidate.is_absolute() {
            candidate
        } else {
            repo_dir.join(candidate)
        };
        if resolved.is_dir() {
            return Some(resolved);
        }
    }
    None
}

fn resolve_git_ref_sha(git_dir: &Path, ref_target: &str) -> Option<String> {
    if ref_target.is_empty()
        || ref_target.starts_with('/')
        || ref_target.contains("..")
        || ref_target.contains('\0')
    {
        return None;
    }

    // 1. Loose ref file: .git/refs/heads/<branch>
    let loose = git_dir.join(ref_target);
    if loose.is_file() {
        if let Ok(raw) = fs::read_to_string(&loose) {
            let trimmed = raw.trim();
            if is_valid_hex_sha(trimmed) {
                return Some(trimmed.to_string());
            }
        }
    }

    // 2. Packed refs fallback: .git/packed-refs
    let packed = git_dir.join("packed-refs");
    if packed.is_file() {
        if let Ok(raw) = fs::read_to_string(&packed) {
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
                    continue;
                }
                let mut parts = trimmed.split_whitespace();
                if let (Some(sha), Some(name)) = (parts.next(), parts.next()) {
                    if name == ref_target && is_valid_hex_sha(sha) {
                        return Some(sha.to_string());
                    }
                }
            }
        }
    }

    None
}

/// Reads `.git/HEAD` (and loose/packed refs) directly in pure Rust (<0.1ms, zero subprocesses).
/// Returns `(branch, head_commit, head_short_sha)`.
pub(crate) fn read_git_head_fast(
    repo_dir: &Path,
) -> (Option<String>, Option<String>, Option<String>) {
    let Some(git_dir) = resolve_git_dir(repo_dir) else {
        return (None, None, None);
    };
    let Ok(raw_head) = fs::read_to_string(git_dir.join("HEAD")) else {
        return (None, None, None);
    };
    let trimmed = raw_head.trim();
    if let Some(ref_raw) = trimmed.strip_prefix("ref:") {
        let ref_target = ref_raw.trim();
        let branch = ref_target
            .strip_prefix("refs/heads/")
            .filter(|b| !b.is_empty())
            .map(ToString::to_string);
        let head_commit = resolve_git_ref_sha(&git_dir, ref_target);
        let head_short_sha = head_commit
            .as_deref()
            .map(|sha| sha.chars().take(7).collect());
        (branch, head_commit, head_short_sha)
    } else if is_valid_hex_sha(trimmed) {
        let head_commit = Some(trimmed.to_string());
        let head_short_sha = Some(trimmed.chars().take(7).collect());
        (None, head_commit, head_short_sha)
    } else {
        (None, None, None)
    }
}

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
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let Some(meta) = read_project_meta_file(&proj_dir) else {
            continue;
        };

        let fp = meta
            .get("fingerprint")
            .and_then(Value::as_str)
            .unwrap_or(&dir_name);

        let sessions_dir = proj_dir.join("sessions");
        let session_count = fs::read_dir(&sessions_dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| {
                        let p = e.path();
                        p.is_dir() && session_has_meta_file(&p)
                    })
                    .count()
            })
            .unwrap_or(0);

        let local_paths = device_paths
            .get(fp)
            .or_else(|| device_paths.get(&dir_name))
            .cloned()
            .unwrap_or_default();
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

/// Pure-Rust native repository reader for `list_sessions` (`include_live == Some(false)`).
/// Performs zero subprocess spawns, reads only `project.yaml`, `meta.yaml`, directory listings,
/// and the single last sorted `turns/*.json` file per session for `lastTurnAt`.
pub fn list_sessions_repo_fast_sync(
    paths: &HumaPaths,
    project_fingerprint: Option<&str>,
    harness: Option<&str>,
) -> IpcResult<ListSessionsResponse> {
    if !paths.is_initialized() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }

    let target_fp = match project_fingerprint.map(str::trim).filter(|s| !s.is_empty()) {
        Some(fp) => Some(validate_safe_segment(fp, "projectFingerprint")?),
        None => None,
    };
    let target_harness = match harness.map(str::trim).filter(|s| !s.is_empty()) {
        Some(h) => Some(validate_cli_value(h, "harness")?),
        None => None,
    };

    if !paths.projects_dir.is_dir() {
        return Ok(ListSessionsResponse {
            projects: Vec::new(),
            sessions: Vec::new(),
            live_sessions: Vec::new(),
            untracked_live_sessions: Vec::new(),
        });
    }

    let device_paths = read_device_paths_map(paths);
    let mut projects = Vec::new();
    let mut sessions = Vec::new();

    let Ok(project_entries) = fs::read_dir(&paths.projects_dir) else {
        return Ok(ListSessionsResponse {
            projects,
            sessions,
            live_sessions: Vec::new(),
            untracked_live_sessions: Vec::new(),
        });
    };

    for entry in project_entries.flatten() {
        let is_dir = entry
            .file_type()
            .map(|ft| ft.is_dir())
            .unwrap_or_else(|_| entry.path().is_dir());
        if !is_dir {
            continue;
        }
        let proj_dir = entry.path();
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let Some(proj_meta) = read_project_meta_file(&proj_dir) else {
            continue;
        };

        let fp = proj_meta
            .get("fingerprint")
            .and_then(Value::as_str)
            .unwrap_or(&dir_name)
            .to_string();
        let project_name = proj_meta
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&fp)
            .to_string();

        let should_collect_sessions = target_fp
            .as_deref()
            .map_or(true, |want| want == fp || want == dir_name);

        let sessions_dir = proj_dir.join("sessions");
        let mut session_count = 0usize;

        if let Ok(sess_entries) = fs::read_dir(&sessions_dir) {
            for sess_entry in sess_entries.flatten() {
                let sess_is_dir = sess_entry
                    .file_type()
                    .map(|ft| ft.is_dir())
                    .unwrap_or_else(|_| sess_entry.path().is_dir());
                if !sess_is_dir {
                    continue;
                }
                let sess_dir = sess_entry.path();

                if !should_collect_sessions {
                    if session_has_meta_file(&sess_dir) {
                        session_count += 1;
                    }
                    continue;
                }

                let Some(meta) = read_session_meta_file(&sess_dir) else {
                    continue;
                };
                session_count += 1;

                if let Some(ref want_harness) = target_harness {
                    if meta.get("sourceHarness").and_then(Value::as_str)
                        != Some(want_harness.as_str())
                    {
                        continue;
                    }
                }

                let meta_updated_at = meta.get("updatedAt").and_then(Value::as_str);
                let (turn_count, last_turn_at) = scan_session_turns_fast(&sess_dir, meta_updated_at);
                let artifact_count = count_files_recursive(&sess_dir.join("artifacts"));
                let merge_count = count_session_merges_fast(&sess_dir);

                sessions.push(json!({
                    "projectFingerprint": fp,
                    "projectName": project_name,
                    "meta": meta,
                    "turnCount": turn_count,
                    "artifactCount": artifact_count,
                    "mergeCount": merge_count,
                    "lastTurnAt": last_turn_at,
                }));
            }
        }

        let local_paths = device_paths
            .get(&fp)
            .or_else(|| device_paths.get(&dir_name))
            .cloned()
            .unwrap_or_default();
        projects.push(ProjectSummary {
            meta: proj_meta,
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

    sessions.sort_by(|a, b| {
        let ua = a
            .get("meta")
            .and_then(|m| m.get("updatedAt"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let ub = b
            .get("meta")
            .and_then(|m| m.get("updatedAt"))
            .and_then(Value::as_str)
            .unwrap_or("");
        ub.cmp(ua).then_with(|| {
            let fa = a
                .get("projectFingerprint")
                .and_then(Value::as_str)
                .unwrap_or("");
            let fb = b
                .get("projectFingerprint")
                .and_then(Value::as_str)
                .unwrap_or("");
            fa.cmp(fb).then_with(|| {
                let sa = a
                    .get("meta")
                    .and_then(|m| m.get("slug"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let sb = b
                    .get("meta")
                    .and_then(|m| m.get("slug"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                sa.cmp(sb)
            })
        })
    });

    Ok(ListSessionsResponse {
        projects,
        sessions,
        live_sessions: Vec::new(),
        untracked_live_sessions: Vec::new(),
    })
}

/// Pure-Rust native status reader for `get_status` (`include_live == Some(false)`).
/// Reads `config.json`, `.git/HEAD` (+ loose/packed ref SHA), and counts projects & sessions
/// via `list_projects_sync` (zero turn/artifact/merge directory scans and zero subprocess spawns).
pub fn get_status_repo_fast_sync(paths: &HumaPaths) -> IpcResult<Value> {
    if !paths.is_initialized() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }

    let config = read_json_object(&paths.config_path)?;
    let (branch, head_commit, head_short_sha) = read_git_head_fast(&paths.repo_dir);
    let projects = list_projects_sync(paths);

    let total_projects = projects.len() as u64;
    let total_sessions: u64 = projects.iter().map(|p| p.session_count as u64).sum();

    let device_id = config
        .get("deviceId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let device_name = config
        .get("deviceName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let default_branch = config
        .get("defaultBranch")
        .and_then(Value::as_str)
        .unwrap_or("main")
        .to_string();
    let default_remote = config
        .get("defaultRemote")
        .cloned()
        .unwrap_or(Value::Null);
    let auto_sync = config
        .get("autoSync")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let harnesses = config
        .get("harnesses")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let remotes = config
        .get("remotes")
        .cloned()
        .unwrap_or_else(|| json!({}));

    Ok(json!({
        "initialized": true,
        "humaHome": paths.home.to_string_lossy().into_owned(),
        "repoDir": paths.repo_dir.to_string_lossy().into_owned(),
        "deviceId": device_id,
        "deviceName": device_name,
        "branch": branch,
        "currentBranch": branch,
        "defaultBranch": default_branch,
        "defaultRemote": default_remote,
        "autoSync": auto_sync,
        "headCommit": head_commit,
        "headShortSha": head_short_sha,
        "isClean": true,
        "currentProject": Value::Null,
        "currentProjectRegistered": false,
        "currentProjectSessions": 0,
        "totalProjects": total_projects,
        "totalSessions": total_sessions,
        "projectsCount": total_projects,
        "sessionsCount": total_sessions,
        "pending": {
            "totalFiles": 0,
            "byProject": {},
            "otherFiles": []
        },
        "detectedHarnesses": harnesses,
        "harnesses": harnesses,
        "remotes": remotes,
        "liveSessions": [],
        "untrackedLiveSessions": [],
    }))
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

    if include_live == Some(false) {
        let paths_owned = paths.clone();
        let fp_owned = project_fingerprint;
        let harness_owned = harness;
        return tokio::task::spawn_blocking(move || {
            list_sessions_repo_fast_sync(&paths_owned, fp_owned.as_deref(), harness_owned.as_deref())
        })
        .await
        .map_err(|e| IpcError::internal(format!("Fast list_sessions task failed: {e}")))?;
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
