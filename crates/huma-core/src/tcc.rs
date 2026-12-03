use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// macOS TCC-protected user directories relative to `$HOME`.
///
/// Probing these folders via `stat`, `exists`, `canonicalize`, `read_dir`, or `git -C` triggers
/// macOS TCC consent popups (e.g. `"Huma.app wants to access files in your Documents folder"`).
pub const MACOS_TCC_PROTECTED_SUBDIRS: [&str; 4] = [
    "Desktop",
    "Documents",
    "Downloads",
    "Library/Mobile Documents",
];

const MACOS_DATA_VOLUME_PREFIX: &str = "/system/volumes/data";
const MAX_SYMLINK_HOPS: usize = 16;

/// Returns the user's home directory purely from environment variables / `dirs` without
/// performing any filesystem probe on TCC folders.
pub fn default_home_dir_lexical() -> Option<String> {
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    dirs::home_dir().map(|p| p.to_string_lossy().into_owned())
}

/// Pure-lexical POSIX path normalization (ZERO filesystem syscalls).
/// Collapses duplicate `/`, resolves `.` and `..`, preserves leading `/`.
fn posix_normalize_lexical(raw: &str) -> String {
    let is_abs = raw.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();

    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(&last) = stack.last() {
                    if last != ".." {
                        stack.pop();
                    } else if !is_abs {
                        stack.push("..");
                    }
                } else if !is_abs {
                    stack.push("..");
                }
            }
            other => stack.push(other),
        }
    }

    if is_abs {
        if stack.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", stack.join("/"))
        }
    } else if stack.is_empty() {
        ".".to_string()
    } else {
        stack.join("/")
    }
}

fn strip_macos_data_volume_prefix(normalized: &str) -> String {
    let lower = normalized.to_ascii_lowercase();
    if lower == MACOS_DATA_VOLUME_PREFIX {
        "/".to_string()
    } else if lower.starts_with("/system/volumes/data/") {
        normalized[MACOS_DATA_VOLUME_PREFIX.len()..].to_string()
    } else {
        normalized.to_string()
    }
}

fn normalize_home_lexical(raw_home: &str) -> String {
    let trimmed = raw_home.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return String::new();
    }
    let with_root = if trimmed.starts_with('/') {
        trimmed
    } else {
        format!("/{trimmed}")
    };
    let norm = strip_macos_data_volume_prefix(&posix_normalize_lexical(&with_root));
    if norm.len() > 1 {
        norm.trim_end_matches('/').to_string()
    } else {
        norm
    }
}

/// Pure-lexical macOS path normalizer matching v1 `normalizeMacLexicalPath` (`packages/core/src/fingerprint/index.ts`).
///
/// Expands `~`, normalizes `\` to `/`, collapses `.` and `..`, strips the macOS APFS firmlink
/// prefix `/System/Volumes/Data`, and removes trailing slashes — performing **ZERO** filesystem
/// syscalls on `input`.
pub fn normalize_mac_lexical_path_with_cwd(
    input: &str,
    home_dir: &str,
    cwd: Option<&str>,
) -> String {
    let trimmed = input.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return String::new();
    }
    let norm_home = normalize_home_lexical(home_dir);

    let expanded = if trimmed == "~" {
        norm_home.clone()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        if norm_home == "/" {
            format!("/{rest}")
        } else {
            format!("{norm_home}/{rest}")
        }
    } else {
        trimmed
    };

    let abs = if expanded.starts_with('/') {
        expanded
    } else {
        let base = cwd
            .map(|c| c.replace('\\', "/"))
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
            })
            .unwrap_or_else(|| "/".to_string());
        let abs_base = if base.starts_with('/') {
            base
        } else {
            format!("/{base}")
        };
        format!("{abs_base}/{expanded}")
    };

    let norm = strip_macos_data_volume_prefix(&posix_normalize_lexical(&abs));
    if norm.len() > 1 {
        norm.trim_end_matches('/').to_string()
    } else {
        norm
    }
}

/// Convenience wrapper around [`normalize_mac_lexical_path_with_cwd`] using ambient cwd only if
/// `input` is a relative path.
pub fn normalize_mac_lexical_path(input: &str, home_dir: &str) -> String {
    normalize_mac_lexical_path_with_cwd(input, home_dir, None)
}

/// Pure-lexical, ZERO-syscall check determining whether `target_path` lies inside a macOS
/// TCC-protected user folder (`~/Desktop`, `~/Documents`, `~/Downloads`, or
/// `~/Library/Mobile Documents`), with explicit `home_dir` and `is_macos` parameters for
/// deterministic cross-platform testing.
///
/// Exact parity with v1 `isMacOsTccProtectedPath` (`packages/core/src/fingerprint/index.ts`).
pub fn is_macos_tcc_protected_path_for(
    target_path: &str,
    home_dir: Option<&str>,
    is_macos: bool,
) -> bool {
    if !is_macos || target_path.trim().is_empty() {
        return false;
    }

    let resolved_home = match home_dir {
        Some(h) if !h.trim().is_empty() => h.to_string(),
        _ => match default_home_dir_lexical() {
            Some(h) => h,
            None => return false,
        },
    };

    let norm_home = normalize_home_lexical(&resolved_home);
    if norm_home.is_empty() {
        return false;
    }

    let norm_target = normalize_mac_lexical_path(target_path, &norm_home);
    if norm_target.is_empty() {
        return false;
    }

    let lower_target = norm_target.to_ascii_lowercase();
    let lower_home = norm_home.to_ascii_lowercase();

    for subdir in MACOS_TCC_PROTECTED_SUBDIRS {
        let lower_protected = if lower_home == "/" {
            format!("/{}", subdir.to_ascii_lowercase())
        } else {
            format!("{lower_home}/{}", subdir.to_ascii_lowercase())
        };
        if lower_target == lower_protected || lower_target.starts_with(&format!("{lower_protected}/"))
        {
            return true;
        }
    }

    false
}

/// Pure-lexical, ZERO-syscall check determining whether `path` is inside a macOS TCC-protected
/// user folder on the current host OS (`cfg!(target_os = "macos")`).
pub fn is_macos_tcc_protected_path(path: impl AsRef<Path>) -> bool {
    let raw = path.as_ref().to_string_lossy();
    is_macos_tcc_protected_path_for(&raw, None, cfg!(target_os = "macos"))
}

/// Stricter pure-lexical check that returns `true` if EITHER the normalized path OR any raw
/// intermediate prefix (such as `~/Documents/../code`) traverses a macOS TCC-protected folder.
/// Useful before passing un-normalized paths to external APIs or OS calls.
pub fn is_macos_tcc_protected_raw_or_normalized_for(
    target_path: &str,
    home_dir: Option<&str>,
    is_macos: bool,
) -> bool {
    if !is_macos || target_path.trim().is_empty() {
        return false;
    }
    if is_macos_tcc_protected_path_for(target_path, home_dir, is_macos) {
        return true;
    }

    let resolved_home = match home_dir {
        Some(h) if !h.trim().is_empty() => h.to_string(),
        _ => match default_home_dir_lexical() {
            Some(h) => h,
            None => return false,
        },
    };
    let norm_home = normalize_home_lexical(&resolved_home);
    if norm_home.is_empty() {
        return false;
    }

    let replaced = target_path.trim().replace('\\', "/");
    let expanded = if replaced == "~" {
        norm_home.clone()
    } else if let Some(rest) = replaced.strip_prefix("~/") {
        format!("{norm_home}/{rest}")
    } else {
        replaced
    };
    let stripped = strip_macos_data_volume_prefix(&expanded);
    let lower_raw = stripped.to_ascii_lowercase();
    let lower_home = norm_home.to_ascii_lowercase();

    for subdir in MACOS_TCC_PROTECTED_SUBDIRS {
        let lower_protected = format!("{lower_home}/{}", subdir.to_ascii_lowercase());
        if lower_raw == lower_protected || lower_raw.starts_with(&format!("{lower_protected}/")) {
            return true;
        }
    }

    false
}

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

/// Incrementally walks `path` component-by-component using `symlink_metadata` + `read_link`
/// (with a strict hop limit) to detect whether a non-TCC path traverses a symlink pointing into
/// a macOS TCC-protected folder — WITHOUT ever calling `stat`/`read_dir`/`canonicalize` inside
/// a protected folder.
///
/// Fails closed (`true`) on symlink loops or hop-limit overflow.
pub fn is_tcc_protected_or_symlink_for(path: &Path, home_dir: &str, is_macos: bool) -> bool {
    if !is_macos {
        return false;
    }
    let raw = path.to_string_lossy();
    if is_macos_tcc_protected_path_for(&raw, Some(home_dir), true) {
        return true;
    }

    let normalized = normalize_mac_lexical_path(&raw, home_dir);
    if normalized.is_empty() {
        return false;
    }

    let mut current = PathBuf::new();
    let mut remaining: VecDeque<OwnedComponent> =
        owned_components(Path::new(&normalized)).into();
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
                if is_macos_tcc_protected_path_for(&current.to_string_lossy(), Some(home_dir), true)
                {
                    return true;
                }
                continue;
            }
            OwnedComponent::Normal(seg) => {
                current.push(seg);
            }
        }

        if is_macos_tcc_protected_path_for(&current.to_string_lossy(), Some(home_dir), true) {
            return true;
        }

        let Ok(meta) = std::fs::symlink_metadata(&current) else {
            // Component does not exist on disk yet — safe to stop probing
            break;
        };

        if meta.file_type().is_symlink() {
            hops += 1;
            if hops > MAX_SYMLINK_HOPS {
                // Fail closed on symlink loops / excessive chains
                return true;
            }
            let Ok(target) = std::fs::read_link(&current) else {
                return true;
            };
            let resolved_target = if target.is_absolute() {
                target
            } else {
                current
                    .parent()
                    .unwrap_or_else(|| Path::new("/"))
                    .join(target)
            };

            let norm_target =
                normalize_mac_lexical_path(&resolved_target.to_string_lossy(), home_dir);
            if is_macos_tcc_protected_path_for(&norm_target, Some(home_dir), true) {
                return true;
            }

            // Re-queue remaining path segments after the resolved symlink target
            let mut next_queue: VecDeque<OwnedComponent> =
                owned_components(Path::new(&norm_target)).into();
            next_queue.append(&mut remaining);
            remaining = next_queue;
            current.clear();
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcc_lexical_guard_matches_v1_exact_rules() {
        let home = "/Users/jonty";

        // Protected paths on macOS (including case-insensitive, ~, .., APFS firmlink)
        assert!(is_macos_tcc_protected_path_for("/Users/jonty/Documents", Some(home), true));
        assert!(is_macos_tcc_protected_path_for(
            "/Users/jonty/Documents/Codex/app",
            Some(home),
            true
        ));
        assert!(is_macos_tcc_protected_path_for(
            "/Users/jonty/documents/codex/app",
            Some(home),
            true
        ));
        assert!(is_macos_tcc_protected_path_for("/Users/jonty/Desktop/demo", Some(home), true));
        assert!(is_macos_tcc_protected_path_for(
            "/Users/jonty/Downloads/archive",
            Some(home),
            true
        ));
        assert!(is_macos_tcc_protected_path_for(
            "/Users/jonty/Library/Mobile Documents/com~apple~CloudDocs/proj",
            Some(home),
            true
        ));
        assert!(is_macos_tcc_protected_path_for(
            "~/Documents/Codex/session",
            Some(home),
            true
        ));
        assert!(is_macos_tcc_protected_path_for(
            "~/Library/Mobile Documents",
            Some(home),
            true
        ));
        assert!(is_macos_tcc_protected_path_for(
            "/Users/jonty/code/../Documents/Codex",
            Some(home),
            true
        ));
        assert!(is_macos_tcc_protected_path_for(
            "/System/Volumes/Data/Users/jonty/Documents/Codex",
            Some(home),
            true
        ));
        assert!(is_macos_tcc_protected_path_for(
            "/system/volumes/data/Users/jonty/DESKTOP",
            Some("/System/Volumes/Data/Users/jonty"),
            true
        ));

        // Non-protected paths on macOS (must NOT false-positive)
        assert!(!is_macos_tcc_protected_path_for("/Users/jonty/code/huma", Some(home), true));
        assert!(!is_macos_tcc_protected_path_for("/Users/jonty/Documents2/app", Some(home), true));
        assert!(!is_macos_tcc_protected_path_for(
            "/Users/jonty/Documents/../code/app",
            Some(home),
            true
        ));
        assert!(!is_macos_tcc_protected_path_for("/Users/jonty/.huma/repo", Some(home), true));
        assert!(!is_macos_tcc_protected_path_for("/Users/other/Documents/app", Some(home), true));
        assert!(!is_macos_tcc_protected_path_for("", Some(home), true));

        // Strict raw-or-normalized check DOES flag Documents/../code
        assert!(is_macos_tcc_protected_raw_or_normalized_for(
            "/Users/jonty/Documents/../code/app",
            Some(home),
            true
        ));

        // Non-macOS platforms never trigger macOS TCC guard
        assert!(!is_macos_tcc_protected_path_for(
            "/Users/jonty/Documents/Codex",
            Some(home),
            false
        ));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_pointing_into_tcc_folder_is_detected_safely() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path().join("home");
        let safe_dir = tmp.path().join("safe");
        let docs_dir = fake_home.join("Documents").join("secret");
        std::fs::create_dir_all(&safe_dir).unwrap();
        std::fs::create_dir_all(&docs_dir).unwrap();

        let link_to_docs = safe_dir.join("link-to-docs");
        std::os::unix::fs::symlink(&docs_dir, &link_to_docs).unwrap();

        assert!(is_tcc_protected_or_symlink_for(
            &link_to_docs.join("nested"),
            &fake_home.to_string_lossy(),
            true
        ));
        assert!(!is_tcc_protected_or_symlink_for(
            &safe_dir.join("normal"),
            &fake_home.to_string_lossy(),
            true
        ));
        assert!(!is_tcc_protected_or_symlink_for(
            &link_to_docs,
            &fake_home.to_string_lossy(),
            false
        ));
    }
}
