use crate::config::{
    dir_contains_only_ignored_files, find_gemini_cli_chats_root, load_desktop_prefs,
    CustomDetectKind, HARNESS_DETECTORS,
};
use crate::paths::{harness_home_dir, user_home_dir, HumaPaths};
use crate::types::{
    DesktopPrefs, DirectoryAccessEntry, OpenPermissionSettingsResponse, PermissionGrantState,
    PermissionPane, PermissionsStatusReport,
};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// Returns `true` ONLY when onboarding has been completed, Huma is initialized, and the user
/// has not explicitly stopped/opted out of the background daemon.
pub fn should_auto_start_daemon(prefs: &DesktopPrefs, initialized: bool) -> bool {
    prefs.onboarding_completed && initialized && !prefs.daemon_user_stopped
}

/// Returns the ordered list of silent macOS Full Disk Access probe files.
///
/// CRITICAL COMPLIANCE INVARIANT:
/// Opening these TCC/Safari metadata databases read-only fails with `PermissionDenied` when
/// Full Disk Access is NOT granted and succeeds when it IS granted, and **NEVER** triggers
/// any macOS TCC consent popup. None of these paths ever touch `~/Desktop`, `~/Documents`,
/// `~/Downloads`, or `~/Library/Mobile Documents`.
pub fn macos_fda_probe_paths(home: &Path) -> Vec<PathBuf> {
    vec![
        PathBuf::from("/Library/Application Support/com.apple.TCC/TCC.db"),
        home.join("Library")
            .join("Application Support")
            .join("com.apple.TCC")
            .join("TCC.db"),
        home.join("Library").join("Safari").join("CloudTabs.db"),
    ]
}

/// Probes candidate FDA-gated files read-only without triggering any system prompts.
///
/// - If any candidate opens read-only (`Ok`): returns `PermissionGrantState::Granted`.
/// - If a candidate returns `PermissionDenied`: returns `PermissionGrantState::NotGranted`.
/// - If a candidate returns `NotFound` (or other non-permission error): tries the next candidate.
/// - If none exist: safely returns `PermissionGrantState::NotGranted`.
pub fn probe_fda_paths(candidates: &[PathBuf]) -> PermissionGrantState {
    for path in candidates {
        match File::open(path) {
            Ok(_) => return PermissionGrantState::Granted,
            Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                return PermissionGrantState::NotGranted;
            }
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => {
                #[cfg(unix)]
                if matches!(err.raw_os_error(), Some(libc::EACCES | libc::EPERM)) {
                    return PermissionGrantState::NotGranted;
                }
                #[cfg(not(unix))]
                let _ = err;
                continue;
            }
        }
    }
    PermissionGrantState::NotGranted
}

/// Silently detects macOS Full Disk Access state without triggering any system dialog.
/// Returns `NotApplicable` on Windows and Linux.
pub fn detect_full_disk_access() -> PermissionGrantState {
    #[cfg(target_os = "macos")]
    {
        let candidates = macos_fda_probe_paths(&user_home_dir());
        probe_fda_paths(&candidates)
    }
    #[cfg(not(target_os = "macos"))]
    {
        PermissionGrantState::NotApplicable
    }
}

/// Lexically resolves `.` and `..` path components purely in memory without any filesystem I/O.
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if out.as_os_str().is_empty() {
                    out.push(comp.as_os_str());
                }
            }
            _ => out.push(comp.as_os_str()),
        }
    }
    out
}

fn path_components_ci(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            Component::RootDir => Some("/".to_string()),
            Component::Prefix(p) => Some(p.as_os_str().to_string_lossy().to_ascii_lowercase()),
            Component::CurDir => None,
            Component::ParentDir => Some("..".to_string()),
        })
        .collect()
}

fn relative_components_ci(path: &Path, base: &Path) -> Option<Vec<String>> {
    let path_comps = path_components_ci(path);
    let base_comps = path_components_ci(base);
    if base_comps.is_empty() || path_comps.len() < base_comps.len() {
        return None;
    }
    if path_comps[..base_comps.len()] != base_comps[..] {
        return None;
    }
    Some(path_comps[base_comps.len()..].to_vec())
}

fn starts_with_protected_macos_folder(rel: &[String]) -> bool {
    match rel.first().map(String::as_str) {
        Some("desktop" | "documents" | "downloads") => true,
        Some("library") => matches!(rel.get(1).map(String::as_str), Some("mobile documents")),
        _ => false,
    }
}

/// Pure lexical check (zero filesystem calls) returning `true` if `path` is equal to or inside
/// macOS TCC-prompting user folders (`~/Desktop`, `~/Documents`, `~/Downloads`,
/// `~/Library/Mobile Documents`) — checking both raw traversal components and lexically
/// normalized components so paths like `~/Documents/../.huma` and `~/.huma/../Desktop` are
/// both strictly rejected.
pub fn is_protected_macos_folder(path: &Path, user_home: &Path) -> bool {
    if let Some(rel_raw) = relative_components_ci(path, user_home) {
        if starts_with_protected_macos_folder(&rel_raw) {
            return true;
        }
    }
    let norm_path = normalize_lexical(path);
    let norm_home = normalize_lexical(user_home);
    if let Some(rel_norm) = relative_components_ci(&norm_path, &norm_home) {
        if starts_with_protected_macos_folder(&rel_norm) {
            return true;
        }
    }
    false
}

const MAX_SYMLINK_HOPS: usize = 16;

#[derive(Debug, Clone)]
enum OwnedComponent {
    Prefix(OsString),
    RootDir,
    CurDir,
    ParentDir,
    Normal(OsString),
}

fn owned_components(path: &Path) -> Vec<OwnedComponent> {
    path.components()
        .map(|c| match c {
            Component::Prefix(p) => OwnedComponent::Prefix(p.as_os_str().to_os_string()),
            Component::RootDir => OwnedComponent::RootDir,
            Component::CurDir => OwnedComponent::CurDir,
            Component::ParentDir => OwnedComponent::ParentDir,
            Component::Normal(s) => OwnedComponent::Normal(s.to_os_string()),
        })
        .collect()
}

fn join_remaining(base: &Path, remaining: &VecDeque<OwnedComponent>) -> PathBuf {
    let mut out = base.to_path_buf();
    for comp in remaining {
        match comp {
            OwnedComponent::Prefix(p) => out.push(p),
            OwnedComponent::RootDir => out.push(Component::RootDir.as_os_str()),
            OwnedComponent::CurDir => {}
            OwnedComponent::ParentDir => out.push(".."),
            OwnedComponent::Normal(s) => out.push(s),
        }
    }
    out
}

fn is_protected_against_homes(path: &Path, user_home: &Path, canonical_home: Option<&Path>) -> bool {
    if is_protected_macos_folder(path, user_home) {
        return true;
    }
    if let Some(canon) = canonical_home {
        if is_protected_macos_folder(path, canon) {
            return true;
        }
    }
    false
}

/// Returns `true` if `path` is lexically inside a protected macOS TCC folder OR traverses any
/// ancestor or multi-hop symlink chain resolving into one (inspected incrementally via
/// `symlink_metadata` + `read_link` with a strict hop bound, NEVER opening protected targets).
/// Fails closed (`true`) on symlink loops, hop-limit overflow, or `read_link` errors.
pub fn is_protected_or_symlink_to_protected(path: &Path, user_home: &Path) -> bool {
    let canonical_home = fs::canonicalize(user_home).ok();
    if is_protected_against_homes(path, user_home, canonical_home.as_deref()) {
        return true;
    }

    let mut current = PathBuf::new();
    let mut remaining: VecDeque<OwnedComponent> = owned_components(path).into();
    let mut hops: usize = 0;

    while let Some(comp) = remaining.pop_front() {
        match comp {
            OwnedComponent::Prefix(p) => {
                current.push(p);
                continue;
            }
            OwnedComponent::RootDir => {
                current.push(Component::RootDir.as_os_str());
                continue;
            }
            OwnedComponent::CurDir => continue,
            OwnedComponent::ParentDir => {
                current.push("..");
                if is_protected_against_homes(&current, user_home, canonical_home.as_deref()) {
                    return true;
                }
                current = normalize_lexical(&current);
                if is_protected_against_homes(&current, user_home, canonical_home.as_deref()) {
                    return true;
                }
                continue;
            }
            OwnedComponent::Normal(seg) => {
                current.push(&seg);
            }
        }

        if is_protected_against_homes(&current, user_home, canonical_home.as_deref()) {
            return true;
        }

        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    return true;
                }
                let Ok(target) = fs::read_link(&current) else {
                    return true;
                };

                let resolved_target = if target.is_absolute() {
                    target.clone()
                } else {
                    current
                        .parent()
                        .map(|parent| parent.join(&target))
                        .unwrap_or_else(|| target.clone())
                };
                if is_protected_against_homes(
                    &resolved_target,
                    user_home,
                    canonical_home.as_deref(),
                ) {
                    return true;
                }
                let full_next = join_remaining(&resolved_target, &remaining);
                if is_protected_against_homes(&full_next, user_home, canonical_home.as_deref()) {
                    return true;
                }

                if target.is_absolute() {
                    current.clear();
                } else {
                    current.pop();
                }

                let target_comps = owned_components(&target);
                for tc in target_comps.into_iter().rev() {
                    remaining.push_front(tc);
                }
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let tail = join_remaining(&current, &remaining);
                return is_protected_against_homes(&tail, user_home, canonical_home.as_deref());
            }
            Err(err) => {
                #[cfg(unix)]
                if matches!(err.raw_os_error(), Some(libc::ENOTDIR)) {
                    let tail = join_remaining(&current, &remaining);
                    return is_protected_against_homes(
                        &tail,
                        user_home,
                        canonical_home.as_deref(),
                    );
                }
                #[cfg(not(unix))]
                let _ = err;
                // Fail-closed on permission denied / ELOOP / unexpected metadata errors
                return true;
            }
        }
    }

    is_protected_against_homes(&current, user_home, canonical_home.as_deref())
}

fn probe_directory_readability(path: &Path) -> &'static str {
    match fs::read_dir(path) {
        Ok(_) => "readable",
        Err(err) => {
            if err.kind() == ErrorKind::PermissionDenied {
                return "permission_denied";
            }
            #[cfg(unix)]
            if matches!(err.raw_os_error(), Some(libc::EACCES | libc::EPERM)) {
                return "permission_denied";
            }
            "not_found"
        }
    }
}

/// Audits an explicit list of candidate directories via `fs::read_dir`, strictly skipping any
/// path under `Desktop`, `Documents`, `Downloads`, or `Library/Mobile Documents` (and symlinks
/// pointing into them) so permission checks NEVER trigger unwanted macOS TCC popups.
pub fn audit_directories_safe(
    candidates: &[(&str, &str, PathBuf)],
    user_home: &Path,
) -> Vec<DirectoryAccessEntry> {
    let mut entries = Vec::with_capacity(candidates.len());
    for (id, label, path) in candidates {
        if is_protected_or_symlink_to_protected(path, user_home) {
            continue;
        }
        let status = probe_directory_readability(path);
        entries.push(DirectoryAccessEntry {
            id: (*id).to_string(),
            label: (*label).to_string(),
            path: path.to_string_lossy().into_owned(),
            status: status.to_string(),
        });
    }
    entries
}

/// Safe per-Agent directory readability audit across Huma Home and ALL 33 Magpie session-backed
/// agents directly inside `base_home`.
///
/// Compliance invariants:
/// - Strictly skips any path under `Desktop`, `Documents`, `Downloads`, or `Library/Mobile Documents`
///   (and any multi-hop symlink chain resolving into them) BEFORE opening them, so permission checks
///   NEVER trigger unwanted macOS TCC consent popups.
/// - Always includes `huma` (unless protected) and ONLY reports existing (`readable`) or blocked
///   (`permission_denied`) agent directories so the audit list stays clean and relevant.
pub fn audit_agent_directories_in_home(
    paths: &HumaPaths,
    base_home: &Path,
    user_home: &Path,
) -> Vec<DirectoryAccessEntry> {
    let mut entries = Vec::new();

    // 1. Always audit Huma Home (unless protected under a TCC-prompting folder)
    if !is_protected_or_symlink_to_protected(&paths.home, user_home) {
        let status = probe_directory_readability(&paths.home);
        entries.push(DirectoryAccessEntry {
            id: "huma".to_string(),
            label: "Huma Home".to_string(),
            path: paths.home.to_string_lossy().into_owned(),
            status: status.to_string(),
        });
    }

    // 2. Audit all 33 Magpie session-backed agents — only reporting existing/detected or denied dirs
    for spec in HARNESS_DETECTORS {
        if spec.custom == CustomDetectKind::GeminiCli {
            let tmp_dir = base_home.join(".gemini").join("tmp");
            if is_protected_or_symlink_to_protected(&tmp_dir, user_home) {
                continue;
            }
            let status = probe_directory_readability(&tmp_dir);
            let should_report = match status {
                "permission_denied" => true,
                "readable" => find_gemini_cli_chats_root(base_home).is_some(),
                _ => false,
            };
            if should_report {
                entries.push(DirectoryAccessEntry {
                    id: spec.id.to_string(),
                    label: spec.display_name.to_string(),
                    path: tmp_dir.to_string_lossy().into_owned(),
                    status: status.to_string(),
                });
            }
            continue;
        }

        for rel in spec.audit_rel_dirs {
            let candidate = base_home.join(rel);
            if is_protected_or_symlink_to_protected(&candidate, user_home) {
                continue;
            }
            let status = probe_directory_readability(&candidate);
            match status {
                "readable" => {
                    if dir_contains_only_ignored_files(&candidate, spec.ignore_only_files) {
                        continue;
                    }
                    entries.push(DirectoryAccessEntry {
                        id: spec.id.to_string(),
                        label: spec.display_name.to_string(),
                        path: candidate.to_string_lossy().into_owned(),
                        status: status.to_string(),
                    });
                    break;
                }
                "permission_denied" => {
                    entries.push(DirectoryAccessEntry {
                        id: spec.id.to_string(),
                        label: spec.display_name.to_string(),
                        path: candidate.to_string_lossy().into_owned(),
                        status: status.to_string(),
                    });
                    break;
                }
                _ => {}
            }
        }
    }

    entries
}

/// Audits standard `$HOME` dot-directories used by Huma and supported AI Agents without touching
/// any macOS TCC-prompting folders.
pub fn audit_agent_directories(paths: &HumaPaths) -> Vec<DirectoryAccessEntry> {
    audit_agent_directories_in_home(paths, &harness_home_dir(), &user_home_dir())
}

/// Builds the full `PermissionsStatusReport` for the current platform and user home.
pub fn build_permissions_status_report(
    paths: &HumaPaths,
    platform: &str,
    login_item_enabled: bool,
) -> PermissionsStatusReport {
    let prefs = load_desktop_prefs(paths);
    let full_disk_access = detect_full_disk_access().as_str().to_string();
    let directories = audit_agent_directories(paths);
    let any_directory_denied = directories.iter().any(|d| d.status == "permission_denied");

    PermissionsStatusReport {
        platform: platform.to_string(),
        onboarding_completed: prefs.onboarding_completed,
        full_disk_access,
        login_item_enabled,
        any_directory_denied,
        directories,
        // Huma explicitly requests ZERO auxiliary macOS permissions
        // (no Accessibility, Screen Recording, Input Monitoring, or AppleScript Automation).
        requested_auxiliary_permissions: Vec::new(),
    }
}

/// Opens an allowlisted macOS System Settings privacy/login-items pane via `/usr/bin/open`.
/// ZERO arbitrary URLs are accepted — `PermissionPane` statically maps to 3 fixed Apple URLs.
/// On non-macOS platforms, cleanly returns `{ opened: false, pane, message: Some(...) }`.
pub fn open_permission_settings(pane: PermissionPane) -> OpenPermissionSettingsResponse {
    #[cfg(target_os = "macos")]
    {
        let url = pane.macos_settings_url();
        match std::process::Command::new("/usr/bin/open").arg(url).status() {
            Ok(status) if status.success() => OpenPermissionSettingsResponse {
                opened: true,
                pane: pane.as_str().to_string(),
                message: None,
            },
            Ok(status) => OpenPermissionSettingsResponse {
                opened: false,
                pane: pane.as_str().to_string(),
                message: Some(format!(
                    "System Settings could not be opened (exit status: {status})."
                )),
            },
            Err(err) => OpenPermissionSettingsResponse {
                opened: false,
                pane: pane.as_str().to_string(),
                message: Some(format!("Failed to launch System Settings: {err}")),
            },
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        OpenPermissionSettingsResponse {
            opened: false,
            pane: pane.as_str().to_string(),
            message: Some(
                "System Settings permission deep links are only supported on macOS.".to_string(),
            ),
        }
    }
}
