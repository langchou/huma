use crate::daemon::get_daemon_status_sync;
use crate::error::{IpcError, IpcResult};
use crate::paths::{user_home_dir, HumaPaths};
use crate::types::{
    UninstallExecuteResponse, UninstallOptions, UninstallPlanItem, UninstallPreviewResponse,
};
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

pub const UNIX_UNINSTALL_HELPER_SCRIPT: &str = r#"#!/bin/sh
set -u
trap '' HUP
PARENT_PID="$1"
SELF_SCRIPT="$2"
shift 2

if [ -n "$PARENT_PID" ] && [ "$PARENT_PID" != "0" ]; then
  i=0
  while [ "$i" -lt 150 ]; do
    if ! kill -0 "$PARENT_PID" 2>/dev/null; then
      break
    fi
    sleep 0.1
    i=$((i + 1))
  done
fi

LSREG="/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"

for TARGET in "$@"; do
  case "$TARGET" in
    ""|"/"|"/Applications"|"/Users"|"/Library"|"/System"|"/usr"|"/usr/local"|"/usr/local/bin"|"/bin"|"/sbin"|"/etc"|"/var"|"/opt"|"/tmp"|"/private"|"/home"|"/root")
      continue
      ;;
  esac
  if [ -n "${HOME:-}" ] && [ "$TARGET" = "$HOME" ]; then
    continue
  fi
  case "$TARGET" in
    *.app)
      if [ -x "$LSREG" ] && [ -e "$TARGET" ]; then
        "$LSREG" -u "$TARGET" >/dev/null 2>&1 || true
      fi
      ;;
  esac
  if [ -e "$TARGET" ] || [ -L "$TARGET" ]; then
    rm -rf -- "$TARGET" 2>/dev/null || true
  fi
done

if [ -n "$SELF_SCRIPT" ] && [ -f "$SELF_SCRIPT" ]; then
  rm -f -- "$SELF_SCRIPT" 2>/dev/null || true
fi
"#;

pub const WINDOWS_UNINSTALL_HELPER_SCRIPT: &str = r#"param(
  [int]$ParentPid,
  [string]$SelfScript,
  [Parameter(ValueFromRemainingArguments=$true)]
  [string[]]$Targets
)
$ErrorActionPreference = 'SilentlyContinue'
if ($ParentPid -gt 0) {
  for ($i = 0; $i -lt 150; $i++) {
    if (-not (Get-Process -Id $ParentPid -ErrorAction SilentlyContinue)) {
      break
    }
    Start-Sleep -Milliseconds 100
  }
}
$homeNorm = [System.IO.Path]::GetFullPath($env:USERPROFILE).TrimEnd('\')
foreach ($target in $Targets) {
  if ([string]::IsNullOrWhiteSpace($target)) { continue }
  $full = [System.IO.Path]::GetFullPath($target).TrimEnd('\')
  if ($full.Length -le 3 -or $full -ieq $homeNorm) { continue }
  if (Test-Path -LiteralPath $full) {
    Remove-Item -LiteralPath $full -Recurse -Force -ErrorAction SilentlyContinue
  }
}
if (-not [string]::IsNullOrWhiteSpace($SelfScript) -and (Test-Path -LiteralPath $SelfScript)) {
  Remove-Item -LiteralPath $SelfScript -Force -ErrorAction SilentlyContinue
}
"#;

pub fn unix_uninstall_helper_script() -> &'static str {
    UNIX_UNINSTALL_HELPER_SCRIPT
}

pub fn windows_uninstall_helper_script() -> &'static str {
    WINDOWS_UNINSTALL_HELPER_SCRIPT
}

/// Lexically normalizes `.` and `..` components without touching the filesystem (zero TCC syscalls).
pub fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir) | Some(Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn path_has_control_chars(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.is_empty() || s.contains('\0') || s.contains('\r') || s.contains('\n')
}

fn path_component_count(path: &Path) -> usize {
    path.components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count()
}

fn path_eq_case_aware(a: &Path, b: &Path) -> bool {
    let sa = a
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let sb = b
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    sa == sb
}

fn is_ancestor_or_same_case_aware(ancestor: &Path, descendant: &Path) -> bool {
    let anc = ancestor
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let desc = descendant
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if anc.is_empty() {
        return true;
    }
    desc == anc || desc.starts_with(&format!("{anc}/"))
}

/// Returns true if `target` is inside any macOS TCC-protected user folder
/// (`~/Desktop`, `~/Documents`, `~/Downloads`, `~/Library/Mobile Documents`).
pub fn is_tcc_protected_user_path(target: &Path, user_home: &Path) -> bool {
    let norm = normalize_lexical_path(target);
    let home = normalize_lexical_path(user_home);
    let protected = [
        home.join("Desktop"),
        home.join("Documents"),
        home.join("Downloads"),
        home.join("Library").join("Mobile Documents"),
    ];
    protected
        .iter()
        .any(|dir| is_ancestor_or_same_case_aware(dir, &norm))
}

/// Strictly refuses `/`, `$HOME`, ancestors of `$HOME`, system roots, `/Applications`,
/// standard container directories (`~/Library/Caches`, `~/.local/bin`, etc.), and TCC folders.
pub fn is_forbidden_uninstall_path(target: &Path, user_home: &Path) -> bool {
    if path_has_control_chars(target) || !target.is_absolute() {
        return true;
    }
    let norm = normalize_lexical_path(target);
    let home = normalize_lexical_path(user_home);

    if norm.parent().is_none() || path_component_count(&norm) == 0 {
        return true;
    }

    // Refuse $HOME itself or any ancestor of $HOME (e.g. /Users or /home)
    if path_eq_case_aware(&norm, &home) || is_ancestor_or_same_case_aware(&norm, &home) {
        return true;
    }

    // Refuse macOS TCC-protected folders completely
    if is_tcc_protected_user_path(&norm, &home) {
        return true;
    }

    let norm_slash = norm
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();

    const FORBIDDEN_EXACT: &[&str] = &[
        "",
        "/",
        "/applications",
        "/users",
        "/library",
        "/system",
        "/usr",
        "/usr/bin",
        "/usr/local",
        "/usr/local/bin",
        "/opt",
        "/opt/homebrew",
        "/opt/homebrew/bin",
        "/bin",
        "/sbin",
        "/etc",
        "/var",
        "/tmp",
        "/private",
        "/private/tmp",
        "/private/var",
        "/home",
        "/root",
        "/volumes",
        "c:",
        "c:/windows",
        "c:/users",
        "c:/program files",
        "c:/program files (x86)",
    ];
    if FORBIDDEN_EXACT.contains(&norm_slash.as_str()) {
        return true;
    }

    // Refuse critical user container directories (we only ever remove specific Huma sub-entries)
    let forbidden_user_containers = [
        home.join("Applications"),
        home.join("Library"),
        home.join("Library").join("Caches"),
        home.join("Library").join("WebKit"),
        home.join("Library").join("Application Support"),
        home.join("Library").join("Preferences"),
        home.join("Library").join("Saved Application State"),
        home.join("Library").join("LaunchAgents"),
        home.join(".local"),
        home.join(".local").join("bin"),
        home.join(".local").join("share"),
        home.join(".local").join("share").join("applications"),
        home.join(".config"),
        home.join(".config").join("autostart"),
        home.join(".config").join("systemd"),
        home.join(".config").join("systemd").join("user"),
        home.join(".cache"),
        home.join("AppData"),
        home.join("AppData").join("Local"),
        home.join("AppData").join("Roaming"),
    ];
    if forbidden_user_containers
        .iter()
        .any(|dir| path_eq_case_aware(&norm, dir))
    {
        return true;
    }

    false
}

/// Validates an application bundle / executable removal target.
pub fn validate_app_uninstall_target(target: &Path, user_home: &Path) -> IpcResult<PathBuf> {
    if is_forbidden_uninstall_path(target, user_home) {
        return Err(IpcError::invalid_input(format!(
            "Refusing unsafe app uninstall target: {}",
            target.display()
        )));
    }
    let norm = normalize_lexical_path(target);
    let norm_str = norm.to_string_lossy().replace('\\', "/");
    if norm_str.contains("/AppTranslocation/")
        || norm_str == "/Volumes"
        || norm_str.starts_with("/Volumes/")
    {
        return Err(IpcError::invalid_input(format!(
            "Refusing to uninstall mounted or translocated app path: {}",
            norm.display()
        )));
    }

    let file_name = norm
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // Require explicit Huma app bundle / package identity
    let is_macos_huma_app = file_name == "huma.app"
        || (file_name.starts_with("huma") && file_name.ends_with(".app"));
    let is_linux_appimage = file_name.starts_with("huma") && file_name.ends_with(".appimage");
    let is_windows_huma_dir = cfg!(windows) && file_name == "huma";

    if !(is_macos_huma_app || is_linux_appimage || is_windows_huma_dir) {
        return Err(IpcError::invalid_input(format!(
            "Refusing non-Huma application bundle path: {}",
            norm.display()
        )));
    }

    if let Ok(meta) = fs::symlink_metadata(&norm) {
        if meta.file_type().is_symlink() {
            return Err(IpcError::invalid_input(format!(
                "Refusing symlinked application target: {}",
                norm.display()
            )));
        }
    }

    Ok(norm)
}

/// Validates a CLI binary target: filename MUST strictly be `huma` or `huma.exe` inside an
/// allowlisted bin directory (never `bun`, `node`, directories, or arbitrary executables).
pub fn validate_cli_uninstall_target(
    target: &Path,
    huma_home: &Path,
    user_home: &Path,
) -> IpcResult<PathBuf> {
    if is_forbidden_uninstall_path(target, user_home) {
        return Err(IpcError::invalid_input(format!(
            "Refusing unsafe CLI target: {}",
            target.display()
        )));
    }
    let norm = normalize_lexical_path(target);
    let file_name = norm.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let is_huma_bin = file_name == "huma" || file_name.eq_ignore_ascii_case("huma.exe");
    if !is_huma_bin {
        return Err(IpcError::invalid_input(format!(
            "Refusing CLI target whose filename is not `huma` or `huma.exe`: {}",
            norm.display()
        )));
    }

    let parent = norm.parent().ok_or_else(|| {
        IpcError::invalid_input(format!("CLI target has no parent: {}", norm.display()))
    })?;
    let home = normalize_lexical_path(user_home);
    let hh = normalize_lexical_path(huma_home);
    let allowed_parents = [
        hh.join("bin"),
        home.join(".huma").join("bin"),
        home.join(".local").join("bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if !allowed_parents
        .iter()
        .any(|allowed| path_eq_case_aware(parent, allowed))
    {
        return Err(IpcError::invalid_input(format!(
            "Refusing CLI target outside allowlisted bin directories: {}",
            norm.display()
        )));
    }

    if let Ok(meta) = fs::symlink_metadata(&norm) {
        if meta.file_type().is_dir() {
            return Err(IpcError::invalid_input(format!(
                "Refusing directory at CLI binary path: {}",
                norm.display()
            )));
        }
    }

    Ok(norm)
}

/// Validates a cache, preferences, or autostart target (must explicitly name a Huma artifact).
pub fn validate_cache_or_autostart_target(target: &Path, user_home: &Path) -> IpcResult<PathBuf> {
    if is_forbidden_uninstall_path(target, user_home) {
        return Err(IpcError::invalid_input(format!(
            "Refusing unsafe cache/autostart target: {}",
            target.display()
        )));
    }
    let norm = normalize_lexical_path(target);
    let file_name = norm
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !file_name.contains("huma") {
        return Err(IpcError::invalid_input(format!(
            "Refusing non-Huma cache/autostart target: {}",
            norm.display()
        )));
    }
    Ok(norm)
}

/// Validates `~/.huma` (or custom `HUMA_HOME`) before allowing `--purge` deletion.
pub fn validate_huma_home_purge_target(huma_home: &Path, user_home: &Path) -> IpcResult<PathBuf> {
    if is_forbidden_uninstall_path(huma_home, user_home) {
        return Err(IpcError::invalid_input(format!(
            "Refusing unsafe HUMA_HOME purge target: {}",
            huma_home.display()
        )));
    }
    let norm = normalize_lexical_path(huma_home);
    if path_component_count(&norm) < 2 {
        return Err(IpcError::invalid_input(format!(
            "Refusing shallow HUMA_HOME purge target: {}",
            norm.display()
        )));
    }
    let file_name = norm
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !file_name.contains("huma") {
        return Err(IpcError::invalid_input(format!(
            "Refusing to purge directory not named for Huma: {}",
            norm.display()
        )));
    }
    if let Ok(meta) = fs::symlink_metadata(&norm) {
        if meta.file_type().is_symlink() {
            return Err(IpcError::invalid_input(format!(
                "Refusing to purge symlinked HUMA_HOME: {}",
                norm.display()
            )));
        }
    }
    Ok(norm)
}

/// Computes total regular-file bytes recursively inside `dir` without following symlinks.
pub fn dir_size_bytes_safe(dir: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.file_type().is_file() {
        return meta.len();
    }
    if !meta.file_type().is_dir() {
        return 0;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            total = total.saturating_add(dir_size_bytes_safe(&entry.path()));
        } else if ft.is_file() {
            if let Ok(m) = entry.metadata() {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

fn path_exists_no_follow(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn is_parent_writable(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let Ok(meta) = fs::metadata(parent) else {
        return false;
    };
    if !meta.is_dir() || meta.permissions().readonly() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let Ok(cpath) = CString::new(parent.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `cpath` is a NUL-terminated path string.
        unsafe { libc::access(cpath.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolves the macOS `.app` bundle containing `exe_path` if running inside `Huma.app/Contents/MacOS/Huma`.
pub fn resolve_macos_bundle_from_exe(exe_path: &Path, user_home: &Path) -> Option<PathBuf> {
    let macos_dir = exe_path.parent()?;
    let contents_dir = macos_dir
        .parent()
        .filter(|p| p.file_name().and_then(|s| s.to_str()) == Some("Contents"))?;
    let app_bundle = contents_dir
        .parent()
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("app"))?;
    validate_app_uninstall_target(app_bundle, user_home).ok()
}

fn resolve_app_bundle_candidates(
    current_exe: Option<&Path>,
    user_home: &Path,
    check_system_applications: bool,
) -> (Option<PathBuf>, Vec<PathBuf>) {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_unique = |p: PathBuf| {
        let key = p.to_string_lossy().to_ascii_lowercase();
        if seen.insert(key) {
            candidates.push(p);
        }
    };

    #[cfg(target_os = "macos")]
    {
        if let Some(exe) = current_exe {
            if let Some(bundle) = resolve_macos_bundle_from_exe(exe, user_home) {
                push_unique(bundle);
            }
        }
        if check_system_applications {
            let sys_app = PathBuf::from("/Applications/Huma.app");
            if path_exists_no_follow(&sys_app) {
                push_unique(sys_app);
            }
        }
        let user_app = user_home.join("Applications").join("Huma.app");
        if path_exists_no_follow(&user_app) {
            push_unique(user_app);
        }

        if candidates.is_empty() {
            let fallback = if check_system_applications {
                PathBuf::from("/Applications/Huma.app")
            } else {
                user_home.join("Applications").join("Huma.app")
            };
            candidates.push(fallback);
        }
        let existing_primary = candidates
            .iter()
            .find(|p| path_exists_no_follow(p))
            .cloned();
        (existing_primary, candidates)
    }

    #[cfg(target_os = "windows")]
    {
        let _ = check_system_applications;
        if let Some(exe) = current_exe {
            if let Some(dir) = exe.parent() {
                if let Ok(valid) = validate_app_uninstall_target(dir, user_home) {
                    push_unique(valid);
                }
            }
        }
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let base = PathBuf::from(local_app_data);
            for cand in [base.join("Huma"), base.join("Programs").join("Huma")] {
                if path_exists_no_follow(&cand) {
                    push_unique(cand);
                }
            }
        }
        let existing_primary = candidates
            .iter()
            .find(|p| path_exists_no_follow(p))
            .cloned();
        (existing_primary, candidates)
    }

    #[cfg(target_os = "linux")]
    {
        let _ = check_system_applications;
        if let Ok(appimage) = std::env::var("APPIMAGE") {
            let trimmed = appimage.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if let Ok(valid) = validate_app_uninstall_target(&p, user_home) {
                    push_unique(valid);
                }
            }
        }
        if let Some(exe) = current_exe {
            if let Ok(valid) = validate_app_uninstall_target(exe, user_home) {
                push_unique(valid);
            }
        }
        let existing_primary = candidates
            .iter()
            .find(|p| path_exists_no_follow(p))
            .cloned();
        (existing_primary, candidates)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = (current_exe, user_home, check_system_applications);
        (None, Vec::new())
    }
}

fn autostart_candidates(user_home: &Path) -> Vec<(&'static str, PathBuf)> {
    #[cfg(target_os = "macos")]
    {
        let agents = user_home.join("Library").join("LaunchAgents");
        let mut list = vec![
            ("Daemon LaunchAgent", agents.join("dev.huma.daemon.plist")),
            ("Desktop LaunchAgent", agents.join("dev.huma.menubar.plist")),
        ];
        let legacy = agents.join("Huma.plist");
        if path_exists_no_follow(&legacy) {
            list.push(("Legacy LaunchAgent", legacy));
        }
        list
    }
    #[cfg(target_os = "linux")]
    {
        let mut list = vec![(
            "Desktop Autostart Entry",
            user_home
                .join(".config")
                .join("autostart")
                .join("huma.desktop"),
        )];
        let systemd = user_home
            .join(".config")
            .join("systemd")
            .join("user")
            .join("huma-daemon.service");
        if path_exists_no_follow(&systemd) {
            list.push(("Daemon systemd Service", systemd));
        }
        list
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home.join("AppData").join("Roaming"));
        vec![(
            "Startup Shortcut",
            appdata
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Startup")
                .join("Huma.lnk"),
        )]
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = user_home;
        Vec::new()
    }
}

fn cache_candidates(user_home: &Path) -> Vec<(&'static str, PathBuf)> {
    #[cfg(target_os = "macos")]
    {
        let lib = user_home.join("Library");
        let mut list = vec![
            ("App Caches", lib.join("Caches").join("dev.huma.menubar")),
            ("WebKit Data", lib.join("WebKit").join("dev.huma.menubar")),
            (
                "Application Support",
                lib.join("Application Support").join("dev.huma.menubar"),
            ),
            (
                "App Preferences",
                lib.join("Preferences").join("dev.huma.menubar.plist"),
            ),
            (
                "Saved Application State",
                lib.join("Saved Application State")
                    .join("dev.huma.menubar.savedState"),
            ),
        ];
        // Legacy bundle identifier leftovers (only included if present)
        for (label, path) in [
            ("Legacy Caches", lib.join("Caches").join("io.huma.app")),
            ("Legacy WebKit Data", lib.join("WebKit").join("io.huma.app")),
            (
                "Legacy Application Support",
                lib.join("Application Support").join("io.huma.app"),
            ),
            (
                "Legacy Preferences",
                lib.join("Preferences").join("io.huma.app.plist"),
            ),
        ] {
            if path_exists_no_follow(&path) {
                list.push((label, path));
            }
        }
        list
    }
    #[cfg(target_os = "linux")]
    {
        vec![
            ("App Cache", user_home.join(".cache").join("dev.huma.menubar")),
            (
                "App Config",
                user_home.join(".config").join("dev.huma.menubar"),
            ),
            (
                "App Data",
                user_home
                    .join(".local")
                    .join("share")
                    .join("dev.huma.menubar"),
            ),
            (
                "Desktop Entry",
                user_home
                    .join(".local")
                    .join("share")
                    .join("applications")
                    .join("huma.desktop"),
            ),
        ]
    }
    #[cfg(target_os = "windows")]
    {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home.join("AppData").join("Local"));
        let roaming = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home.join("AppData").join("Roaming"));
        vec![
            ("Local App Data", local.join("dev.huma.menubar")),
            ("Roaming App Data", roaming.join("dev.huma.menubar")),
        ]
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = user_home;
        Vec::new()
    }
}

fn cli_binary_candidates(
    paths: &HumaPaths,
    user_home: &Path,
    include_system_usr_local: bool,
) -> Vec<(&'static str, PathBuf)> {
    #[cfg(windows)]
    let bin_name = "huma.exe";
    #[cfg(not(windows))]
    let bin_name = "huma";

    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    let mut push_unique = |label: &'static str, p: PathBuf| {
        let key = normalize_lexical_path(&p)
            .to_string_lossy()
            .to_ascii_lowercase();
        if seen.insert(key) {
            out.push((label, p));
        }
    };

    push_unique("Huma CLI (~/.huma/bin)", paths.home.join("bin").join(bin_name));
    push_unique(
        "Huma CLI (~/.local/bin)",
        user_home.join(".local").join("bin").join(bin_name),
    );
    let default_huma_bin = user_home.join(".huma").join("bin").join(bin_name);
    if path_exists_no_follow(&default_huma_bin) {
        push_unique("Huma CLI (~/.huma/bin)", default_huma_bin);
    }

    #[cfg(unix)]
    if include_system_usr_local {
        let usr_local = PathBuf::from("/usr/local/bin").join(bin_name);
        if path_exists_no_follow(&usr_local) && is_parent_writable(&usr_local) {
            push_unique("Huma CLI (/usr/local/bin)", usr_local);
        }
    }
    #[cfg(not(unix))]
    let _ = include_system_usr_local;

    out
}

/// Core testable preview implementation with explicit `user_home`, `current_exe`, and system-path probing flags.
pub fn preview_uninstall_with_context(
    paths: &HumaPaths,
    user_home: &Path,
    current_exe: Option<&Path>,
    check_system_paths: bool,
    options: &UninstallOptions,
) -> IpcResult<UninstallPreviewResponse> {
    let data_size_bytes = dir_size_bytes_safe(&paths.home);
    let daemon = get_daemon_status_sync(paths);

    let mut items: Vec<UninstallPlanItem> = Vec::new();

    // 1. Daemon
    items.push(UninstallPlanItem {
        kind: "daemon".to_string(),
        label: "Background sync daemon".to_string(),
        path: paths.daemon_pid_path.to_string_lossy().into_owned(),
        exists: daemon.running || path_exists_no_follow(&paths.daemon_pid_path),
    });

    // 2. Autostart entries
    for (label, path) in autostart_candidates(user_home) {
        if validate_cache_or_autostart_target(&path, user_home).is_ok() {
            items.push(UninstallPlanItem {
                kind: "autostart".to_string(),
                label: label.to_string(),
                path: path.to_string_lossy().into_owned(),
                exists: path_exists_no_follow(&path),
            });
        }
    }

    // 3. Desktop app bundle(s)
    let (primary_app, app_candidates) =
        resolve_app_bundle_candidates(current_exe, user_home, check_system_paths);
    for app_path in app_candidates {
        if validate_app_uninstall_target(&app_path, user_home).is_ok() {
            items.push(UninstallPlanItem {
                kind: "app".to_string(),
                label: "Huma Desktop App".to_string(),
                path: app_path.to_string_lossy().into_owned(),
                exists: path_exists_no_follow(&app_path),
            });
        }
    }

    // 4. App caches / preferences (dev.huma.menubar)
    for (label, path) in cache_candidates(user_home) {
        if validate_cache_or_autostart_target(&path, user_home).is_ok() {
            items.push(UninstallPlanItem {
                kind: "cache".to_string(),
                label: label.to_string(),
                path: path.to_string_lossy().into_owned(),
                exists: path_exists_no_follow(&path),
            });
        }
    }

    // 5. Optional CLI binaries
    if options.remove_cli {
        for (label, path) in cli_binary_candidates(paths, user_home, check_system_paths) {
            if validate_cli_uninstall_target(&path, &paths.home, user_home).is_ok() {
                items.push(UninstallPlanItem {
                    kind: "cli".to_string(),
                    label: label.to_string(),
                    path: path.to_string_lossy().into_owned(),
                    exists: path_exists_no_follow(&path),
                });
            }
        }
    }

    // 6. Optional local data & credentials directory (~/.huma)
    if options.purge_data {
        let valid_home = validate_huma_home_purge_target(&paths.home, user_home)?;
        items.push(UninstallPlanItem {
            kind: "data".to_string(),
            label: "Local Huma data & credentials".to_string(),
            path: valid_home.to_string_lossy().into_owned(),
            exists: path_exists_no_follow(&valid_home),
        });
    }

    Ok(UninstallPreviewResponse {
        items,
        app_bundle_path: primary_app.map(|p| p.to_string_lossy().into_owned()),
        huma_home: paths.home.to_string_lossy().into_owned(),
        data_size_bytes,
    })
}

/// Builds the allowlisted uninstall preview for the current user environment (ZERO TCC folders).
pub fn preview_uninstall_sync(
    paths: &HumaPaths,
    options: &UninstallOptions,
) -> IpcResult<UninstallPreviewResponse> {
    let user_home = user_home_dir();
    let current_exe = std::env::current_exe().ok();
    preview_uninstall_with_context(paths, &user_home, current_exe.as_deref(), true, options)
}

/// Builds the positional argv vector for the detached Unix cleanup helper:
/// `["/bin/sh", <script_path>, <parent_pid>, <script_path>, <validated_targets...>]`.
/// Paths are passed strictly as positional arguments (`"$@"`), never interpolated into script text.
pub fn build_unix_uninstall_helper_argv(
    parent_pid: u32,
    script_path: &Path,
    targets: &[PathBuf],
) -> Vec<String> {
    let mut argv = Vec::with_capacity(4 + targets.len());
    argv.push("/bin/sh".to_string());
    argv.push(script_path.to_string_lossy().into_owned());
    argv.push(parent_pid.to_string());
    argv.push(script_path.to_string_lossy().into_owned());
    for target in targets {
        argv.push(target.to_string_lossy().into_owned());
    }
    argv
}

/// Builds the positional argument list for the detached Windows PowerShell cleanup helper.
pub fn build_windows_uninstall_helper_args(
    parent_pid: u32,
    script_path: &Path,
    targets: &[PathBuf],
) -> Vec<String> {
    let mut args = Vec::with_capacity(9 + targets.len());
    args.extend([
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-WindowStyle".to_string(),
        "Hidden".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-File".to_string(),
        script_path.to_string_lossy().into_owned(),
        parent_pid.to_string(),
        script_path.to_string_lossy().into_owned(),
    ]);
    for target in targets {
        args.push(target.to_string_lossy().into_owned());
    }
    args
}

#[cfg(target_os = "macos")]
fn spawn_detached_unix_uninstall_helper(
    parent_pid: u32,
    script_path: &Path,
    targets: &[PathBuf],
) -> IpcResult<()> {
    use std::ffi::CString;

    const POSIX_SPAWN_CLOEXEC_DEFAULT: libc::c_short = 0x4000;
    const POSIX_SPAWN_SETSID: libc::c_short = 0x0400;

    let arg_strings = build_unix_uninstall_helper_argv(parent_pid, script_path, targets);
    let c_args: Vec<CString> = arg_strings
        .iter()
        .map(|s| CString::new(s.as_str()))
        .collect::<Result<_, _>>()
        .map_err(|_| {
            IpcError::new(
                "UNINSTALL_SPAWN_FAILED",
                "Uninstall helper argument contained NUL byte",
            )
        })?;
    let mut argv_ptrs: Vec<*mut libc::c_char> = c_args
        .iter()
        .map(|s| s.as_ptr() as *mut libc::c_char)
        .collect();
    argv_ptrs.push(std::ptr::null_mut());

    let env_strings: Vec<CString> = std::env::vars()
        .filter_map(|(k, v)| CString::new(format!("{k}={v}")).ok())
        .collect();
    let mut envp_ptrs: Vec<*mut libc::c_char> = env_strings
        .iter()
        .map(|s| s.as_ptr() as *mut libc::c_char)
        .collect();
    envp_ptrs.push(std::ptr::null_mut());

    let mut attr: libc::posix_spawnattr_t = std::ptr::null_mut();
    let mut file_actions: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
    let dev_null = CString::new("/dev/null").unwrap();
    let bin_sh = CString::new("/bin/sh").unwrap();
    let mut child_pid: libc::pid_t = 0;

    let spawn_rc = unsafe {
        if libc::posix_spawnattr_init(&mut attr) != 0 {
            return Err(IpcError::new(
                "UNINSTALL_SPAWN_FAILED",
                "posix_spawnattr_init failed",
            ));
        }
        let flags = POSIX_SPAWN_SETSID | POSIX_SPAWN_CLOEXEC_DEFAULT;
        if libc::posix_spawnattr_setflags(&mut attr, flags) != 0 {
            libc::posix_spawnattr_destroy(&mut attr);
            return Err(IpcError::new(
                "UNINSTALL_SPAWN_FAILED",
                "posix_spawnattr_setflags failed",
            ));
        }
        if libc::posix_spawn_file_actions_init(&mut file_actions) != 0 {
            libc::posix_spawnattr_destroy(&mut attr);
            return Err(IpcError::new(
                "UNINSTALL_SPAWN_FAILED",
                "posix_spawn_file_actions_init failed",
            ));
        }

        let _ = libc::posix_spawn_file_actions_addopen(
            &mut file_actions,
            libc::STDIN_FILENO,
            dev_null.as_ptr(),
            libc::O_RDONLY,
            0,
        );
        let _ = libc::posix_spawn_file_actions_addopen(
            &mut file_actions,
            libc::STDOUT_FILENO,
            dev_null.as_ptr(),
            libc::O_WRONLY,
            0,
        );
        let _ = libc::posix_spawn_file_actions_addopen(
            &mut file_actions,
            libc::STDERR_FILENO,
            dev_null.as_ptr(),
            libc::O_WRONLY,
            0,
        );

        let rc = libc::posix_spawn(
            &mut child_pid,
            bin_sh.as_ptr(),
            &file_actions,
            &attr,
            argv_ptrs.as_ptr(),
            envp_ptrs.as_ptr(),
        );
        libc::posix_spawn_file_actions_destroy(&mut file_actions);
        libc::posix_spawnattr_destroy(&mut attr);
        rc
    };

    if spawn_rc != 0 || child_pid <= 0 {
        return Err(IpcError::new(
            "UNINSTALL_SPAWN_FAILED",
            format!("posix_spawn(/bin/sh) failed with errno {spawn_rc}"),
        ));
    }

    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn spawn_detached_unix_uninstall_helper(
    parent_pid: u32,
    script_path: &Path,
    targets: &[PathBuf],
) -> IpcResult<()> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let argv = build_unix_uninstall_helper_argv(parent_pid, script_path, targets);
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: `setsid()` is async-signal-safe and detaches the helper into its own session.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().map_err(|e| {
        IpcError::with_detail(
            "UNINSTALL_SPAWN_FAILED",
            "Failed to spawn detached Linux uninstall helper",
            e.to_string(),
        )
    })?;
    Ok(())
}

#[cfg(windows)]
fn spawn_detached_windows_uninstall_helper(
    parent_pid: u32,
    script_path: &Path,
    targets: &[PathBuf],
) -> IpcResult<()> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    let args = build_windows_uninstall_helper_args(parent_pid, script_path, targets);
    std::process::Command::new("powershell.exe")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .spawn()
        .map_err(|e| {
            IpcError::with_detail(
                "UNINSTALL_SPAWN_FAILED",
                "Failed to spawn detached Windows uninstall helper",
                e.to_string(),
            )
        })?;
    Ok(())
}

fn write_and_spawn_detached_cleanup_helper(
    parent_pid: u32,
    targets: &[PathBuf],
) -> IpcResult<()> {
    if targets.is_empty() {
        return Ok(());
    }

    let temp_dir = std::env::temp_dir();
    let suffix = format!("{}-{}", parent_pid, Uuid::new_v4().simple());

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        use std::io::Write;

        let script_path = temp_dir.join(format!("huma-uninstall-{suffix}.sh"));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&script_path)
            .map_err(|e| {
                IpcError::io(
                    format!("Failed to create uninstall helper {}", script_path.display()),
                    e,
                )
            })?;
        file.write_all(UNIX_UNINSTALL_HELPER_SCRIPT.as_bytes())?;
        file.sync_all()?;
        drop(file);

        if let Err(err) = spawn_detached_unix_uninstall_helper(parent_pid, &script_path, targets) {
            let _ = fs::remove_file(&script_path);
            return Err(err);
        }
        Ok(())
    }

    #[cfg(windows)]
    {
        use std::io::Write;

        let script_path = temp_dir.join(format!("huma-uninstall-{suffix}.ps1"));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&script_path)
            .map_err(|e| {
                IpcError::io(
                    format!("Failed to create uninstall helper {}", script_path.display()),
                    e,
                )
            })?;
        file.write_all(WINDOWS_UNINSTALL_HELPER_SCRIPT.as_bytes())?;
        file.sync_all()?;
        drop(file);

        if let Err(err) =
            spawn_detached_windows_uninstall_helper(parent_pid, &script_path, targets)
        {
            let _ = fs::remove_file(&script_path);
            return Err(err);
        }
        Ok(())
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (parent_pid, temp_dir, suffix);
        Err(IpcError::new(
            "UNSUPPORTED",
            "Self-uninstall helper is not supported on this OS",
        ))
    }
}

/// Performs immediate removals (autostart files, allowlisted CLI binaries) and collects strictly
/// validated post-exit targets (app bundles, caches, and optional `paths.home`), then spawns the
/// detached OS cleanup helper when `spawn_helper == true`.
pub fn execute_uninstall_files_sync(
    paths: &HumaPaths,
    user_home: &Path,
    current_exe: Option<&Path>,
    check_system_paths: bool,
    options: &UninstallOptions,
    daemon_was_running: bool,
    spawn_helper: bool,
) -> IpcResult<UninstallExecuteResponse> {
    // Validate purge target upfront BEFORE making any destructive changes
    let validated_purge_home = if options.purge_data {
        Some(validate_huma_home_purge_target(&paths.home, user_home)?)
    } else {
        None
    };

    let mut removed_immediately: Vec<String> = Vec::new();
    let mut scheduled_paths: Vec<PathBuf> = Vec::new();
    let mut scheduled_seen: HashSet<String> = HashSet::new();

    if daemon_was_running {
        removed_immediately.push(paths.daemon_pid_path.to_string_lossy().into_owned());
    }

    // 1. Remove LaunchAgents / autostart files immediately
    for (_label, path) in autostart_candidates(user_home) {
        let Ok(valid) = validate_cache_or_autostart_target(&path, user_home) else {
            continue;
        };
        if !path_exists_no_follow(&valid) {
            continue;
        }
        #[cfg(target_os = "macos")]
        {
            // SAFETY: `getuid()` is always safe.
            let uid = unsafe { libc::getuid() };
            let domain = format!("gui/{uid}");
            let _ = std::process::Command::new("/bin/launchctl")
                .args(["bootout", &domain])
                .arg(&valid)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        if fs::remove_file(&valid).is_ok() {
            removed_immediately.push(valid.to_string_lossy().into_owned());
        }
    }

    // 2. Remove allowlisted CLI binaries immediately when requested
    if options.remove_cli {
        for (_label, path) in cli_binary_candidates(paths, user_home, check_system_paths) {
            let Ok(valid) = validate_cli_uninstall_target(&path, &paths.home, user_home) else {
                continue;
            };
            if !path_exists_no_follow(&valid) {
                continue;
            }
            if fs::remove_file(&valid).is_ok() {
                removed_immediately.push(valid.to_string_lossy().into_owned());
            }
        }
    }

    let mut push_scheduled = |p: PathBuf| {
        let key = normalize_lexical_path(&p)
            .to_string_lossy()
            .to_ascii_lowercase();
        if scheduled_seen.insert(key) {
            scheduled_paths.push(p);
        }
    };

    // 3. Schedule app bundle(s) for post-exit removal
    let (_primary, app_candidates) =
        resolve_app_bundle_candidates(current_exe, user_home, check_system_paths);
    for app_path in app_candidates {
        if let Ok(valid) = validate_app_uninstall_target(&app_path, user_home) {
            if path_exists_no_follow(&valid) {
                push_scheduled(valid);
            }
        }
    }

    // 4. Schedule app caches & preferences for post-exit removal
    for (_label, path) in cache_candidates(user_home) {
        if let Ok(valid) = validate_cache_or_autostart_target(&path, user_home) {
            if path_exists_no_follow(&valid) {
                push_scheduled(valid);
            }
        }
    }

    // 5. Schedule ~/.huma purge ONLY when explicitly opted in
    if let Some(purge_home) = validated_purge_home {
        if path_exists_no_follow(&purge_home) {
            push_scheduled(purge_home);
        }
    }

    if spawn_helper && !scheduled_paths.is_empty() {
        write_and_spawn_detached_cleanup_helper(std::process::id(), &scheduled_paths)?;
    }

    let scheduled_for_exit = scheduled_paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();

    Ok(UninstallExecuteResponse {
        started: true,
        removed_immediately,
        scheduled_for_exit,
    })
}
