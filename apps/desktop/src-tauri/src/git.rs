use crate::cli::{run_git_checked, run_git_sync, run_huma_json, run_huma_json_allow_nonzero};
use crate::config::load_config;
use crate::error::{IpcError, IpcResult};
use crate::paths::{validate_git_ref_arg, validate_remote_name, validate_safe_segment, HumaPaths};
use crate::types::{
    CheckpointRef, CommitFileStat, DeleteBranchResponse, GitCommitDetailResponse, GitLogEntry,
    GitLogResponse, GitRefsResponse, LocalBranchRef, RemoteBranchRef,
};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

const RECORD_SEP: char = '\x1e';
const FIELD_SEP: char = '\x1f';
const MAX_RAW_DIFF_BYTES: usize = 1_500_000;

fn ensure_repo_initialized(paths: &HumaPaths) -> IpcResult<()> {
    if !paths.is_initialized() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }
    Ok(())
}

/// Parses git's `%(upstream:track)` string such as `"[ahead 2, behind 1]"`, `"[ahead 3]"`, `"[behind 1]"`.
pub fn parse_ahead_behind(track: &str) -> (Option<u64>, Option<u64>) {
    let trimmed = track.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return (None, None);
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let mut ahead: Option<u64> = None;
    let mut behind: Option<u64> = None;
    for part in inner.split(',') {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("ahead ") {
            if let Ok(n) = rest.trim().parse::<u64>() {
                ahead = Some(n);
            }
        } else if let Some(rest) = p.strip_prefix("behind ") {
            if let Ok(n) = rest.trim().parse::<u64>() {
                behind = Some(n);
            }
        }
    }
    (ahead, behind)
}

pub fn parse_for_each_ref_local(stdout: &str) -> Vec<LocalBranchRef> {
    let mut out = Vec::new();
    for rec in stdout.split(RECORD_SEP) {
        let rec = rec.trim_matches(|c| c == '\n' || c == '\r');
        if rec.is_empty() {
            continue;
        }
        let fields: Vec<&str> = rec.split(FIELD_SEP).collect();
        if fields.len() < 8 {
            continue;
        }
        let is_current = fields[0].trim() == "*";
        let name = fields[1].trim().to_string();
        if name.is_empty() {
            continue;
        }
        let commit_sha = fields[2].trim().to_string();
        let short_sha = fields[3].trim().to_string();
        let subject = fields[4].trim().to_string();
        let committed_at = fields[5].trim().to_string();
        let upstream_raw = fields[6].trim();
        let upstream = if upstream_raw.is_empty() {
            None
        } else {
            Some(upstream_raw.to_string())
        };
        let (ahead, behind) = parse_ahead_behind(fields[7]);
        let is_device_branch = name.starts_with("device/");

        out.push(LocalBranchRef {
            name,
            is_current,
            commit_sha,
            short_sha,
            subject,
            committed_at,
            is_device_branch,
            upstream,
            ahead,
            behind,
        });
    }
    out
}

pub fn parse_for_each_ref_remote(stdout: &str) -> Vec<RemoteBranchRef> {
    let mut out = Vec::new();
    for rec in stdout.split(RECORD_SEP) {
        let rec = rec.trim_matches(|c| c == '\n' || c == '\r');
        if rec.is_empty() {
            continue;
        }
        let fields: Vec<&str> = rec.split(FIELD_SEP).collect();
        if fields.len() < 5 {
            continue;
        }
        let full_name = fields[0].trim().to_string();
        if full_name.is_empty() || full_name.ends_with("/HEAD") || !full_name.contains('/') {
            continue;
        }
        let (remote, branch_name) = match full_name.split_once('/') {
            Some((r, b)) if !r.is_empty() && !b.is_empty() => (r.to_string(), b.to_string()),
            _ => continue,
        };
        let commit_sha = fields[1].trim().to_string();
        let short_sha = fields[2].trim().to_string();
        let subject = fields[3].trim().to_string();
        let committed_at = fields[4].trim().to_string();
        let is_device_branch = branch_name.starts_with("device/");

        out.push(RemoteBranchRef {
            remote,
            name: branch_name,
            full_name,
            commit_sha,
            short_sha,
            subject,
            committed_at,
            is_device_branch,
        });
    }
    out
}

pub fn parse_for_each_ref_checkpoints(stdout: &str) -> Vec<CheckpointRef> {
    let mut out = Vec::new();
    for rec in stdout.split(RECORD_SEP) {
        let rec = rec.trim_matches(|c| c == '\n' || c == '\r');
        if rec.is_empty() {
            continue;
        }
        let fields: Vec<&str> = rec.split(FIELD_SEP).collect();
        if fields.len() < 6 {
            continue;
        }
        let tag_name = fields[0].trim().to_string();
        if tag_name.is_empty() {
            continue;
        }
        let name = tag_name
            .strip_prefix("checkpoint/")
            .unwrap_or(&tag_name)
            .to_string();
        let peeled_sha = fields[1].trim();
        let raw_sha = fields[2].trim();
        let commit_sha = if !peeled_sha.is_empty() {
            peeled_sha.to_string()
        } else {
            raw_sha.to_string()
        };
        let short_sha = commit_sha.chars().take(7).collect();
        let subject = fields[4].trim().to_string();
        let created_at = fields[5].trim().to_string();

        out.push(CheckpointRef {
            name,
            tag_name,
            commit_sha,
            short_sha,
            subject,
            created_at,
        });
    }
    out
}

pub fn parse_commit_trailers(body: &str) -> HashMap<String, String> {
    let mut trailers = HashMap::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once(':') {
            let key_t = key.trim();
            let val_t = val.trim();
            if !key_t.is_empty()
                && !val_t.is_empty()
                && key_t.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && key_t
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
            {
                trailers.insert(key_t.to_string(), val_t.to_string());
            }
        }
    }
    trailers
}

fn normalize_numstat_path(raw: &str) -> String {
    let trimmed = raw.trim();
    // Handle rename syntax: `prefix/{old => new}/suffix` or `old => new`
    if let (Some(lbrace), Some(rbrace)) = (trimmed.find('{'), trimmed.find('}')) {
        if lbrace < rbrace {
            let inside = &trimmed[lbrace + 1..rbrace];
            if let Some((_, new_part)) = inside.split_once(" => ") {
                let prefix = &trimmed[..lbrace];
                let suffix = &trimmed[rbrace + 1..];
                return format!("{prefix}{new_part}{suffix}").replace("//", "/");
            }
        }
    }
    if let Some((_, new_path)) = trimmed.split_once(" => ") {
        return new_path.trim().to_string();
    }
    trimmed.to_string()
}

fn extract_touched_from_path(
    path: &str,
    projects: &mut BTreeSet<String>,
    sessions: &mut BTreeSet<String>,
) {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() >= 2 && parts[0] == "projects" && !parts[1].is_empty() {
        projects.insert(parts[1].to_string());
        if parts.len() >= 4 && parts[2] == "sessions" && !parts[3].is_empty() {
            sessions.insert(format!("{}/{}", parts[1], parts[3]));
        }
    }
}

fn parse_decorations(raw: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut refs = Vec::new();
    let mut branches = Vec::new();
    let mut checkpoints = Vec::new();

    for token in raw.split(',') {
        let t = token.trim();
        if t.is_empty() {
            continue;
        }
        refs.push(t.to_string());
        if let Some(after_arrow) = t.strip_prefix("HEAD -> ") {
            let b = after_arrow.trim();
            if !b.is_empty() {
                branches.push(b.to_string());
            }
        } else if let Some(tag) = t.strip_prefix("tag: ") {
            let tag_t = tag.trim();
            if let Some(cp) = tag_t.strip_prefix("checkpoint/") {
                checkpoints.push(cp.to_string());
            }
        } else if t != "HEAD" && !t.ends_with("/HEAD") {
            branches.push(t.to_string());
        }
    }

    (refs, branches, checkpoints)
}

/// Parses `git log --format=\x1e%H\x1f%h\x1f%P\x1f%D\x1f%an\x1f%ae\x1f%aI\x1f%s\x1f%b\x1f --numstat` output.
pub fn parse_git_log_output(stdout: &str) -> Vec<GitLogEntry> {
    let mut entries = Vec::new();
    for rec in stdout.split(RECORD_SEP) {
        if rec.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = rec.split(FIELD_SEP).collect();
        if fields.len() < 10 {
            continue;
        }
        let sha = fields[0].trim().to_string();
        if sha.is_empty() {
            continue;
        }
        let short_sha = fields[1].trim().to_string();
        let parents: Vec<String> = fields[2]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        let (refs, branches, checkpoints) = parse_decorations(fields[3]);
        let author_name = fields[4].trim().to_string();
        let author_email = fields[5].trim().to_string();
        let authored_at = fields[6].trim().to_string();
        let subject = fields[7].trim().to_string();
        let body = fields[8].trim().to_string();
        let trailers = parse_commit_trailers(&body);

        let numstat_section = fields[9];
        let mut projects_set = BTreeSet::new();
        let mut sessions_set = BTreeSet::new();
        let mut files_count: u64 = 0;
        let mut insertions: u64 = 0;
        let mut deletions: u64 = 0;

        for line in numstat_section.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let cols: Vec<&str> = trimmed.splitn(3, '\t').collect();
            if cols.len() != 3 {
                continue;
            }
            files_count += 1;
            if let Ok(ins) = cols[0].parse::<u64>() {
                insertions += ins;
            }
            if let Ok(del) = cols[1].parse::<u64>() {
                deletions += del;
            }
            let normalized = normalize_numstat_path(cols[2]);
            extract_touched_from_path(&normalized, &mut projects_set, &mut sessions_set);
        }

        entries.push(GitLogEntry {
            sha,
            short_sha,
            parents,
            refs,
            branches,
            checkpoints,
            author_name,
            author_email,
            authored_at,
            subject,
            body,
            trailers,
            projects_touched: projects_set.into_iter().collect(),
            sessions_touched: sessions_set.into_iter().collect(),
            files_count,
            insertions,
            deletions,
        });
    }
    entries
}

pub fn git_list_refs_sync(paths: &HumaPaths) -> IpcResult<GitRefsResponse> {
    ensure_repo_initialized(paths)?;
    let repo = &paths.repo_dir;

    let head_branch = run_git_sync(
        repo,
        &[
            "symbolic-ref".to_string(),
            "--short".to_string(),
            "HEAD".to_string(),
        ],
    )
    .ok()
    .filter(|o| o.exit_code == 0)
    .map(|o| o.stdout.trim().to_string())
    .filter(|s| !s.is_empty());

    let head_commit = run_git_sync(
        repo,
        &[
            "rev-parse".to_string(),
            "--verify".to_string(),
            "HEAD".to_string(),
        ],
    )
    .ok()
    .filter(|o| o.exit_code == 0)
    .map(|o| o.stdout.trim().to_string())
    .filter(|s| !s.is_empty());

    let is_clean = run_git_sync(
        repo,
        &[
            "status".to_string(),
            "--porcelain=v1".to_string(),
            "--untracked-files=all".to_string(),
        ],
    )
    .map(|o| o.exit_code == 0 && o.stdout.trim().is_empty())
    .unwrap_or(true);

    let local_fmt = format!(
        "--format={RECORD_SEP}%(HEAD){FIELD_SEP}%(refname:short){FIELD_SEP}%(objectname){FIELD_SEP}%(objectname:short){FIELD_SEP}%(contents:subject){FIELD_SEP}%(committerdate:iso-strict){FIELD_SEP}%(upstream:short){FIELD_SEP}%(upstream:track)"
    );
    let local_out = run_git_sync(
        repo,
        &[
            "for-each-ref".to_string(),
            "--sort=-committerdate".to_string(),
            local_fmt,
            "refs/heads".to_string(),
        ],
    )?;
    let local_branches = if local_out.exit_code == 0 {
        parse_for_each_ref_local(&local_out.stdout)
    } else {
        Vec::new()
    };

    let remote_fmt = format!(
        "--format={RECORD_SEP}%(refname:short){FIELD_SEP}%(objectname){FIELD_SEP}%(objectname:short){FIELD_SEP}%(contents:subject){FIELD_SEP}%(committerdate:iso-strict)"
    );
    let remote_out = run_git_sync(
        repo,
        &[
            "for-each-ref".to_string(),
            "--sort=-committerdate".to_string(),
            remote_fmt,
            "refs/remotes".to_string(),
        ],
    )?;
    let remote_branches = if remote_out.exit_code == 0 {
        parse_for_each_ref_remote(&remote_out.stdout)
    } else {
        Vec::new()
    };

    let cp_fmt = format!(
        "--format={RECORD_SEP}%(refname:short){FIELD_SEP}%(*objectname){FIELD_SEP}%(objectname){FIELD_SEP}%(objectname:short){FIELD_SEP}%(contents:subject){FIELD_SEP}%(creatordate:iso-strict)"
    );
    let cp_out = run_git_sync(
        repo,
        &[
            "for-each-ref".to_string(),
            "--sort=-creatordate".to_string(),
            cp_fmt,
            "refs/tags/checkpoint".to_string(),
        ],
    )?;
    let checkpoints = if cp_out.exit_code == 0 {
        parse_for_each_ref_checkpoints(&cp_out.stdout)
    } else {
        Vec::new()
    };

    Ok(GitRefsResponse {
        head_branch,
        head_commit,
        is_clean,
        local_branches,
        remote_branches,
        checkpoints,
    })
}

pub fn git_log_sync(
    paths: &HumaPaths,
    limit: usize,
    skip: usize,
    all: bool,
    ref_name: Option<&str>,
    project_fingerprint: Option<&str>,
    search: Option<&str>,
) -> IpcResult<GitLogResponse> {
    ensure_repo_initialized(paths)?;

    let effective_limit = limit.clamp(1, 500);
    let fetch_count = effective_limit + 1;
    let fmt = format!(
        "--format={RECORD_SEP}%H{FIELD_SEP}%h{FIELD_SEP}%P{FIELD_SEP}%D{FIELD_SEP}%an{FIELD_SEP}%ae{FIELD_SEP}%aI{FIELD_SEP}%s{FIELD_SEP}%b{FIELD_SEP}"
    );

    let mut args = vec![
        "log".to_string(),
        "--topo-order".to_string(),
        "--numstat".to_string(),
        "-n".to_string(),
        fetch_count.to_string(),
        format!("--skip={skip}"),
        fmt,
    ];

    if let Some(q) = search {
        let trimmed = q.trim();
        if !trimmed.is_empty() {
            args.push("--regexp-ignore-case".to_string());
            args.push("--fixed-strings".to_string());
            args.push(format!("--grep={trimmed}"));
        }
    }

    if let Some(r) = ref_name {
        let valid = validate_git_ref_arg(r, "refName")?;
        args.push(valid);
    } else if all {
        args.push("--all".to_string());
    }

    if let Some(fp) = project_fingerprint {
        let valid_fp = validate_safe_segment(fp, "projectFingerprint")?;
        args.push("--".to_string());
        args.push(format!("projects/{valid_fp}"));
    }

    let out = run_git_sync(&paths.repo_dir, &args)?;
    if out.exit_code != 0 {
        // Fresh repo with zero commits returns non-zero on `git log`
        let lower = out.stderr.to_ascii_lowercase();
        if lower.contains("does not have any commits yet")
            || lower.contains("bad default revision")
        {
            return Ok(GitLogResponse {
                entries: Vec::new(),
                has_more: false,
            });
        }
        return Err(IpcError::git("git log failed", out.stderr.trim()));
    }

    let mut entries = parse_git_log_output(&out.stdout);
    let has_more = entries.len() > effective_limit;
    if has_more {
        entries.truncate(effective_limit);
    }

    Ok(GitLogResponse { entries, has_more })
}

/// Fetches commits touching a specific session (`projects/<fp>/sessions/<slug>`).
pub fn git_session_commits_sync(
    repo_dir: &Path,
    project_fingerprint: &str,
    session_slug: &str,
    limit: usize,
) -> Vec<GitLogEntry> {
    let fmt = format!(
        "--format={RECORD_SEP}%H{FIELD_SEP}%h{FIELD_SEP}%P{FIELD_SEP}%D{FIELD_SEP}%an{FIELD_SEP}%ae{FIELD_SEP}%aI{FIELD_SEP}%s{FIELD_SEP}%b{FIELD_SEP}"
    );
    let path_spec = format!("projects/{project_fingerprint}/sessions/{session_slug}");
    let args = vec![
        "log".to_string(),
        "--topo-order".to_string(),
        "--numstat".to_string(),
        "-n".to_string(),
        limit.clamp(1, 200).to_string(),
        fmt,
        "--".to_string(),
        path_spec,
    ];
    match run_git_sync(repo_dir, &args) {
        Ok(out) if out.exit_code == 0 => parse_git_log_output(&out.stdout),
        _ => Vec::new(),
    }
}

fn parse_commit_file_stats(name_status_out: &str, numstat_out: &str) -> Vec<CommitFileStat> {
    let mut numstats: HashMap<String, (u64, u64, bool)> = HashMap::new();
    for line in numstat_out.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cols: Vec<&str> = trimmed.splitn(3, '\t').collect();
        if cols.len() != 3 {
            continue;
        }
        let binary = cols[0] == "-" || cols[1] == "-";
        let ins = cols[0].parse::<u64>().unwrap_or(0);
        let del = cols[1].parse::<u64>().unwrap_or(0);
        let norm_path = normalize_numstat_path(cols[2]);
        numstats.insert(norm_path, (ins, del, binary));
    }

    let mut files = Vec::new();
    for line in name_status_out.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        if cols.len() < 2 {
            continue;
        }
        let raw_status = cols[0].trim();
        let status_char = raw_status.chars().next().unwrap_or('M');
        let status = match status_char {
            'A' | 'M' | 'D' | 'R' | 'C' | 'T' | 'U' => status_char.to_string(),
            _ => "M".to_string(),
        };
        let (old_path, path) = if (status == "R" || status == "C") && cols.len() >= 3 {
            (Some(cols[1].to_string()), cols[2].to_string())
        } else {
            (None, cols[1].to_string())
        };
        let (insertions, deletions, binary) = numstats.get(&path).copied().unwrap_or((0, 0, false));
        files.push(CommitFileStat {
            status,
            path,
            old_path,
            insertions,
            deletions,
            binary,
        });
    }
    files
}

fn build_root_commit_semantic_diff(
    repo_dir: &Path,
    sha: &str,
    files: &[CommitFileStat],
    raw_diff: &str,
) -> Value {
    let mut projects_map: HashMap<String, Value> = HashMap::new();
    let mut other_files: Vec<Value> = Vec::new();

    for f in files {
        let parts: Vec<&str> = f.path.split('/').collect();
        if parts.len() >= 5 && parts[0] == "projects" && parts[2] == "sessions" {
            let fp = parts[1];
            let slug = parts[3];
            let section = parts[4];

            let proj_entry = projects_map.entry(fp.to_string()).or_insert_with(|| {
                json!({
                    "fingerprint": fp,
                    "kind": "added",
                    "metaBefore": null,
                    "metaAfter": null,
                    "sessions": []
                })
            });

            if let Some(sessions_arr) = proj_entry.get_mut("sessions").and_then(Value::as_array_mut) {
                let pos = sessions_arr
                    .iter()
                    .position(|s| s.get("sessionSlug").and_then(Value::as_str) == Some(slug));
                let idx = if let Some(i) = pos {
                    i
                } else {
                    sessions_arr.push(json!({
                        "projectFingerprint": fp,
                        "sessionSlug": slug,
                        "kind": "added",
                        "title": slug,
                        "metaBefore": null,
                        "metaAfter": null,
                        "metaChanges": [],
                        "turns": [],
                        "artifacts": [],
                        "contextChanged": false,
                        "contextDiff": null,
                        "mergesAdded": []
                    }));
                    sessions_arr.len() - 1
                };
                let sess = &mut sessions_arr[idx];

                if section == "meta.yaml" || section == "meta.json" {
                    if let Ok(text) = run_git_checked(
                        repo_dir,
                        &["show".to_string(), format!("{sha}:{}", f.path)],
                    ) {
                        if let Ok(meta) = serde_yaml::from_str::<Value>(&text) {
                            if let Some(title) = meta.get("title").and_then(Value::as_str) {
                                sess["title"] = Value::String(title.to_string());
                            }
                            sess["metaAfter"] = meta;
                        }
                    }
                } else if section == "turns" && parts.len() >= 6 {
                    let filename = parts[5];
                    let turn_val = run_git_checked(
                        repo_dir,
                        &["show".to_string(), format!("{sha}:{}", f.path)],
                    )
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok());
                    let preview = turn_val
                        .as_ref()
                        .and_then(|v| v.get("content"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .chars()
                        .take(120)
                        .collect::<String>();
                    if let Some(turns) = sess.get_mut("turns").and_then(Value::as_array_mut) {
                        turns.push(json!({
                            "kind": "added",
                            "projectFingerprint": fp,
                            "sessionSlug": slug,
                            "filename": filename,
                            "path": f.path,
                            "before": null,
                            "after": turn_val,
                            "contentPreview": preview
                        }));
                    }
                } else if section == "context.md" {
                    sess["contextChanged"] = Value::Bool(true);
                } else if section == "artifacts" && parts.len() >= 6 {
                    let art_name = parts[5..].join("/");
                    let is_ptr = art_name.ends_with(".huma-blob.json");
                    let clean_name = art_name
                        .strip_suffix(".huma-blob.json")
                        .unwrap_or(&art_name)
                        .to_string();
                    if let Some(arts) = sess.get_mut("artifacts").and_then(Value::as_array_mut) {
                        arts.push(json!({
                            "kind": "added",
                            "projectFingerprint": fp,
                            "sessionSlug": slug,
                            "artifactName": clean_name,
                            "path": f.path,
                            "isBlobPointer": is_ptr,
                            "beforeSizeBytes": null,
                            "afterSizeBytes": null
                        }));
                    }
                }
            }
        } else {
            other_files.push(json!({
                "status": f.status,
                "path": f.path,
                "oldPath": f.old_path
            }));
        }
    }

    let mut projects: Vec<Value> = projects_map.into_values().collect();
    projects.sort_by(|a, b| {
        a.get("fingerprint")
            .and_then(Value::as_str)
            .cmp(&b.get("fingerprint").and_then(Value::as_str))
    });

    json!({
        "refA": "",
        "refB": sha,
        "mergeBase": null,
        "hasChanges": !files.is_empty(),
        "totalFilesChanged": files.len(),
        "projects": projects,
        "otherFiles": other_files,
        "rawDiff": raw_diff
    })
}

pub async fn git_commit_detail(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    sha: String,
    include_semantic_diff: bool,
) -> IpcResult<GitCommitDetailResponse> {
    ensure_repo_initialized(paths)?;
    let valid_sha = validate_git_ref_arg(&sha, "sha")?;
    let repo_dir = paths.repo_dir.clone();

    let sha_for_git = valid_sha.clone();
    let (commit, files, raw_diff) = tokio::task::spawn_blocking(move || -> IpcResult<_> {
        let fmt = format!(
            "--format={RECORD_SEP}%H{FIELD_SEP}%h{FIELD_SEP}%P{FIELD_SEP}%D{FIELD_SEP}%an{FIELD_SEP}%ae{FIELD_SEP}%aI{FIELD_SEP}%s{FIELD_SEP}%b{FIELD_SEP}"
        );
        let log_out = run_git_checked(
            &repo_dir,
            &[
                "log".to_string(),
                "-n".to_string(),
                "1".to_string(),
                "--numstat".to_string(),
                fmt,
                sha_for_git.clone(),
            ],
        )?;
        let commit = parse_git_log_output(&log_out).into_iter().next().ok_or_else(|| {
            IpcError::not_found(format!("Commit \"{sha_for_git}\" not found"))
        })?;

        let name_status_out = run_git_checked(
            &repo_dir,
            &[
                "diff-tree".to_string(),
                "--no-commit-id".to_string(),
                "--root".to_string(),
                "-m".to_string(),
                "--first-parent".to_string(),
                "-r".to_string(),
                "--name-status".to_string(),
                commit.sha.clone(),
            ],
        )?;
        let numstat_out = run_git_checked(
            &repo_dir,
            &[
                "diff-tree".to_string(),
                "--no-commit-id".to_string(),
                "--root".to_string(),
                "-m".to_string(),
                "--first-parent".to_string(),
                "-r".to_string(),
                "--numstat".to_string(),
                commit.sha.clone(),
            ],
        )?;
        let files = parse_commit_file_stats(&name_status_out, &numstat_out);

        let mut raw_diff = run_git_checked(
            &repo_dir,
            &[
                "show".to_string(),
                "--root".to_string(),
                "-m".to_string(),
                "--first-parent".to_string(),
                "--format=".to_string(),
                "--patch".to_string(),
                "--no-color".to_string(),
                commit.sha.clone(),
            ],
        )
        .unwrap_or_default();

        if raw_diff.len() > MAX_RAW_DIFF_BYTES {
            let mut end = MAX_RAW_DIFF_BYTES;
            while !raw_diff.is_char_boundary(end) && end > 0 {
                end -= 1;
            }
            raw_diff.truncate(end);
            raw_diff.push_str("\n\n... [diff truncated for display] ...\n");
        }

        Ok((commit, files, raw_diff))
    })
    .await
    .map_err(|e| IpcError::internal(format!("Git detail task failed: {e}")))??;

    let semantic_diff = if include_semantic_diff {
        if let Some(first_parent) = commit.parents.first() {
            run_huma_json(
                paths.clone(),
                resource_dir,
                vec!["diff".to_string(), first_parent.clone(), commit.sha.clone()],
            )
            .await
            .ok()
        } else {
            let repo_dir_clone = paths.repo_dir.clone();
            let sha_clone = commit.sha.clone();
            let files_clone = files.clone();
            let raw_clone = raw_diff.clone();
            tokio::task::spawn_blocking(move || {
                build_root_commit_semantic_diff(&repo_dir_clone, &sha_clone, &files_clone, &raw_clone)
            })
            .await
            .ok()
        }
    } else {
        None
    };

    Ok(GitCommitDetailResponse {
        commit,
        files,
        raw_diff,
        semantic_diff,
    })
}

pub async fn git_diff(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    ref_a: Option<String>,
    ref_b: Option<String>,
    project_fingerprint: Option<String>,
    path_filter: Option<String>,
) -> IpcResult<Value> {
    ensure_repo_initialized(paths)?;
    let mut args = vec!["diff".to_string()];
    if let Some(a) = ref_a {
        args.push(validate_git_ref_arg(&a, "refA")?);
    }
    if let Some(b) = ref_b {
        args.push(validate_git_ref_arg(&b, "refB")?);
    }

    let mut result = run_huma_json(paths.clone(), resource_dir, args).await?;

    if let Some(fp) = project_fingerprint {
        let valid_fp = validate_safe_segment(&fp, "projectFingerprint")?;
        if let Some(projects) = result.get_mut("projects").and_then(Value::as_array_mut) {
            projects.retain(|p| p.get("fingerprint").and_then(Value::as_str) == Some(valid_fp.as_str()));
        }
    }
    if let Some(filter) = path_filter {
        let trimmed = filter.trim();
        if !trimmed.is_empty() {
            if let Some(other) = result.get_mut("otherFiles").and_then(Value::as_array_mut) {
                other.retain(|f| {
                    f.get("path")
                        .and_then(Value::as_str)
                        .is_some_and(|p| p.contains(trimmed))
                });
            }
        }
    }

    Ok(result)
}

pub async fn git_switch_branch(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    name: String,
) -> IpcResult<Value> {
    let valid = validate_git_ref_arg(&name, "name")?;
    let val = run_huma_json(
        paths.clone(),
        resource_dir,
        vec!["branch".to_string(), "--switch".to_string(), valid],
    )
    .await?;
    Ok(val.get("branch").cloned().unwrap_or(val))
}

pub async fn git_create_branch(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    name: String,
    from_ref: Option<String>,
    checkout: bool,
) -> IpcResult<Value> {
    let valid_name = validate_git_ref_arg(&name, "name")?;
    let mut args = vec!["branch".to_string(), valid_name];
    if let Some(from) = from_ref {
        args.push(validate_git_ref_arg(&from, "fromRef")?);
    }
    if checkout {
        args.push("--checkout".to_string());
    }
    let val = run_huma_json(paths.clone(), resource_dir, args).await?;
    Ok(val.get("branch").cloned().unwrap_or(val))
}

pub async fn git_delete_branch(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    name: String,
    force: bool,
) -> IpcResult<DeleteBranchResponse> {
    let valid_name = validate_git_ref_arg(&name, "name")?;
    let flag = if force { "-D" } else { "-d" };
    let _ = run_huma_json(
        paths.clone(),
        resource_dir,
        vec!["branch".to_string(), flag.to_string(), valid_name.clone()],
    )
    .await?;
    Ok(DeleteBranchResponse {
        deleted: valid_name,
    })
}

pub async fn git_create_checkpoint(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    name: Option<String>,
    message: Option<String>,
    project_fingerprint: Option<String>,
    session_slug: Option<String>,
) -> IpcResult<Value> {
    let mut args = vec!["checkpoint".to_string()];
    if let Some(n) = name {
        let trimmed = n.trim();
        if !trimmed.is_empty() {
            args.push(validate_git_ref_arg(trimmed, "name")?);
        }
    }
    if let Some(m) = message {
        let trimmed = m.trim();
        if !trimmed.is_empty() {
            args.push("-m".to_string());
            args.push(trimmed.to_string());
        }
    }
    if let Some(fp) = project_fingerprint {
        args.push("-p".to_string());
        args.push(validate_safe_segment(&fp, "projectFingerprint")?);
    }
    if let Some(slug) = session_slug {
        args.push("-s".to_string());
        args.push(validate_safe_segment(&slug, "sessionSlug")?);
    }
    run_huma_json(paths.clone(), resource_dir, args).await
}

pub async fn git_merge(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    ref_name: String,
    message: Option<String>,
    dry_run: bool,
) -> IpcResult<Value> {
    let valid = validate_git_ref_arg(&ref_name, "refName")?;
    let mut args = vec!["merge".to_string(), valid];
    if let Some(m) = message {
        let trimmed = m.trim();
        if !trimmed.is_empty() {
            args.push("-m".to_string());
            args.push(trimmed.to_string());
        }
    }
    if dry_run {
        args.push("--dry-run".to_string());
    }
    let (_code, val) = run_huma_json_allow_nonzero(paths.clone(), resource_dir, args).await?;
    Ok(val)
}

pub fn resolve_default_remote(paths: &HumaPaths) -> String {
    if let Ok(cfg) = load_config(paths) {
        if let Some(r) = cfg
            .get("defaultRemote")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(valid) = validate_remote_name(r) {
                return valid;
            }
        }
    }
    "origin".to_string()
}

pub fn build_git_pull_args(
    paths: &HumaPaths,
    remote_name: Option<&str>,
    branch: Option<&str>,
    auto_merge: Option<bool>,
) -> IpcResult<Vec<String>> {
    let mut args = vec!["pull".to_string()];
    let remote_clean = remote_name.map(str::trim).filter(|s| !s.is_empty());
    let branch_clean = branch.map(str::trim).filter(|s| !s.is_empty());

    match (remote_clean, branch_clean) {
        (Some(remote), Some(b)) => {
            args.push(validate_remote_name(remote)?);
            args.push(validate_git_ref_arg(b, "branch")?);
        }
        (Some(remote), None) => {
            args.push(validate_remote_name(remote)?);
        }
        (None, Some(b)) => {
            // CLI signature is `huma pull [remote] [branch]`: resolve default remote first
            // so `branch` is never bound to `[remote]`!
            args.push(resolve_default_remote(paths));
            args.push(validate_git_ref_arg(b, "branch")?);
        }
        (None, None) => {}
    }
    if auto_merge == Some(false) {
        args.push("--no-auto-merge".to_string());
    }
    Ok(args)
}

pub fn build_git_push_args(
    paths: &HumaPaths,
    remote_name: Option<&str>,
    branch: Option<&str>,
    force: bool,
    auto_fork_on_diverge: Option<bool>,
) -> IpcResult<Vec<String>> {
    let mut args = vec!["push".to_string()];
    let remote_clean = remote_name.map(str::trim).filter(|s| !s.is_empty());
    let branch_clean = branch.map(str::trim).filter(|s| !s.is_empty());

    match (remote_clean, branch_clean) {
        (Some(remote), Some(b)) => {
            args.push(validate_remote_name(remote)?);
            args.push(validate_git_ref_arg(b, "branch")?);
        }
        (Some(remote), None) => {
            args.push(validate_remote_name(remote)?);
        }
        (None, Some(b)) => {
            // CLI signature is `huma push [remote] [branch]`: resolve default remote first
            // so `branch` is never bound to `[remote]`!
            args.push(resolve_default_remote(paths));
            args.push(validate_git_ref_arg(b, "branch")?);
        }
        (None, None) => {}
    }
    if force {
        args.push("--force".to_string());
    }
    if auto_fork_on_diverge == Some(false) {
        args.push("--no-fork".to_string());
    }
    Ok(args)
}

pub async fn git_pull(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    remote_name: Option<String>,
    branch: Option<String>,
    auto_merge: Option<bool>,
) -> IpcResult<Value> {
    let args = build_git_pull_args(paths, remote_name.as_deref(), branch.as_deref(), auto_merge)?;
    run_huma_json(paths.clone(), resource_dir, args).await
}

pub async fn git_push(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    remote_name: Option<String>,
    branch: Option<String>,
    force: bool,
    auto_fork_on_diverge: Option<bool>,
) -> IpcResult<Value> {
    let args = build_git_push_args(
        paths,
        remote_name.as_deref(),
        branch.as_deref(),
        force,
        auto_fork_on_diverge,
    )?;
    run_huma_json(paths.clone(), resource_dir, args).await
}

pub async fn git_sync(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    remote_name: Option<String>,
    branch: Option<String>,
    commit_first: Option<bool>,
    auto_merge: Option<bool>,
    auto_fork_on_diverge: Option<bool>,
) -> IpcResult<Value> {
    let mut args = vec!["sync".to_string()];
    if let Some(remote) = remote_name {
        let trimmed = remote.trim();
        if !trimmed.is_empty() {
            args.push(validate_git_ref_arg(trimmed, "remoteName")?);
        }
    }
    if let Some(b) = branch {
        let trimmed = b.trim();
        if !trimmed.is_empty() {
            args.push("-b".to_string());
            args.push(validate_git_ref_arg(trimmed, "branch")?);
        }
    }
    if commit_first == Some(false) {
        args.push("--no-commit".to_string());
    }
    if auto_merge == Some(false) {
        args.push("--no-auto-merge".to_string());
    }
    if auto_fork_on_diverge == Some(false) {
        args.push("--no-fork".to_string());
    }
    run_huma_json(paths.clone(), resource_dir, args).await
}
