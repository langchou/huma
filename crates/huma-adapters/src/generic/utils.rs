use crate::error::{AdapterError, AdapterResult};
use crate::types::{AdapterEnv, ExportedTurn};
use chrono::{DateTime, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use huma_core::ids::HarnessId;
use huma_core::model::{TokenUsage, TurnRole};
use huma_core::tcc::{is_tcc_protected_or_symlink_for, normalize_mac_lexical_path};
use serde_json::Value;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Path Resolution & macOS TCC-Safe Canonicalization
// ---------------------------------------------------------------------------

/// Resolves a path lexically without touching the filesystem (expanding `~` against `env.home_dir`).
pub fn resolve_path_lexical(env: &AdapterEnv, input: impl AsRef<Path>) -> PathBuf {
    let raw = input.as_ref().to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return env.home_dir.clone();
    }

    let expanded = if trimmed == "~" {
        env.home_dir.clone()
    } else if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        env.home_dir.join(rest)
    } else {
        let p = Path::new(trimmed);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| env.home_dir.clone())
                .join(p)
        }
    };

    normalize_lexical_components(&expanded)
}

fn normalize_lexical_components(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// TCC-safe canonicalization: NEVER calls `realpath`/`canonicalize`/`stat`/`exists` if the
/// target path (or any symlink prefix on macOS) is inside a macOS TCC-protected user directory.
pub fn canonicalize_path(env: &AdapterEnv, path: impl AsRef<Path>) -> PathBuf {
    let raw_ref = path.as_ref();
    if env.is_tcc_protected(raw_ref) {
        return resolve_path_lexical(env, raw_ref);
    }

    let abs = resolve_path_lexical(env, raw_ref);
    if env.is_tcc_protected(&abs) {
        return abs;
    }

    if env.is_macos {
        let home_str = env.home_dir.to_string_lossy();
        if is_tcc_protected_or_symlink_for(&abs, &home_str, true) {
            return abs;
        }
    }

    fs::canonicalize(&abs).unwrap_or(abs)
}

/// String convenience wrapper around [`canonicalize_path`].
pub fn canonicalize_path_str(env: &AdapterEnv, path: &str) -> String {
    canonicalize_path(env, path).to_string_lossy().into_owned()
}

fn normalize_comparable_path(env: &AdapterEnv, path: &str) -> String {
    let canon = if env.is_macos && env.is_tcc_protected(path) {
        normalize_mac_lexical_path(path, &env.home_dir.to_string_lossy())
    } else {
        canonicalize_path(env, path).to_string_lossy().into_owned()
    };
    let slash_norm = canon.replace('\\', "/");
    let trimmed = if slash_norm.len() > 1 {
        slash_norm.trim_end_matches('/').to_string()
    } else {
        slash_norm
    };
    if env.is_windows {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed
    }
}

/// Returns `true` if `candidate` matches `target` or either path is an ancestor of the other.
/// 100% TCC-safe via [`canonicalize_path`].
pub fn paths_match_project(env: &AdapterEnv, candidate: &str, target: &str) -> bool {
    if candidate.trim().is_empty() || target.trim().is_empty() {
        return false;
    }
    let c = normalize_comparable_path(env, candidate);
    let t = normalize_comparable_path(env, target);
    if c == t {
        return true;
    }
    if c == "/" {
        return t.starts_with('/');
    }
    if t == "/" {
        return c.starts_with('/');
    }
    t.starts_with(&format!("{c}/")) || c.starts_with(&format!("{t}/"))
}

/// Returns `true` if any workspace path in `candidates` matches `target`.
pub fn any_path_matches_project(env: &AdapterEnv, candidates: &[String], target: &str) -> bool {
    candidates.iter().any(|c| paths_match_project(env, c, target))
}

/// Converts a filesystem path into a canonical `file://` URI string.
pub fn path_to_file_url(path: &Path) -> String {
    if let Ok(u) = Url::from_file_path(path) {
        return u.to_string();
    }
    let norm = path.to_string_lossy().replace('\\', "/");
    if norm.starts_with('/') {
        format!("file://{norm}")
    } else {
        format!("file:///{norm}")
    }
}

/// Converts a `file://` URI string into a local filesystem path string, falling back cleanly.
pub fn file_url_to_path(uri: &str) -> String {
    let trimmed = uri.trim();
    if !trimmed.starts_with("file://") {
        return trimmed.to_string();
    }
    if let Ok(parsed) = Url::parse(trimmed) {
        if let Ok(path_buf) = parsed.to_file_path() {
            return path_buf.to_string_lossy().into_owned();
        }
    }
    percent_decode_utf8(trimmed.trim_start_matches("file://"))
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Cross-Platform Env, XDG & Binary Discovery (Strictly Hermetic)
// ---------------------------------------------------------------------------

pub fn resolve_xdg_data_home(env: &AdapterEnv) -> PathBuf {
    env.env_var("XDG_DATA_HOME")
        .map(|s| resolve_path_lexical(env, s))
        .unwrap_or_else(|| env.home_dir.join(".local").join("share"))
}

pub fn resolve_xdg_config_home(env: &AdapterEnv) -> PathBuf {
    env.env_var("XDG_CONFIG_HOME")
        .map(|s| resolve_path_lexical(env, s))
        .unwrap_or_else(|| env.home_dir.join(".config"))
}

pub fn resolve_app_data_dirs(env: &AdapterEnv, app_names: &[&str]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |p: PathBuf| {
        let norm = normalize_lexical_components(&p);
        if !dirs.contains(&norm) {
            dirs.push(norm);
        }
    };

    for name in app_names {
        if env.is_macos {
            push_unique(
                env.home_dir
                    .join("Library")
                    .join("Application Support")
                    .join(name),
            );
            push_unique(resolve_xdg_config_home(env).join(name));
        } else if env.is_windows {
            let app_data = env
                .env_var("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| env.home_dir.join("AppData").join("Roaming"));
            let local_app_data = env
                .env_var("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| env.home_dir.join("AppData").join("Local"));
            push_unique(app_data.join(name));
            push_unique(local_app_data.join(name));
        } else {
            push_unique(resolve_xdg_config_home(env).join(name));
            push_unique(resolve_xdg_data_home(env).join(name));
            push_unique(
                env.home_dir
                    .join("Library")
                    .join("Application Support")
                    .join(name),
            );
        }
    }

    dirs
}

fn is_executable_file(path: &Path, is_windows: bool) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if is_windows {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Hermetically probes `PATH` and user bin dirs for `bin_name`.
/// When `env.is_isolated_home == true`, NEVER probes host PATH, `/opt/homebrew/bin`,
/// `/usr/local/bin`, or `~/.bun/bin`.
pub fn find_binary(bin_name: &str, env: &AdapterEnv) -> Option<PathBuf> {
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !search_dirs.contains(&p) {
            search_dirs.push(p);
        }
    };

    if let Some(raw_path) = env.env_var("PATH").or_else(|| env.env_var("Path")) {
        let sep = if env.is_windows { ';' } else { ':' };
        for part in raw_path.split(sep) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                push_unique(PathBuf::from(trimmed));
            }
        }
    }

    push_unique(env.home_dir.join(".local").join("bin"));

    if !env.is_isolated_home {
        push_unique(env.home_dir.join(".bun").join("bin"));
        push_unique(env.home_dir.join(".npm-global").join("bin"));
        push_unique(env.home_dir.join(".volta").join("bin"));
        push_unique(PathBuf::from("/opt/homebrew/bin"));
        push_unique(PathBuf::from("/usr/local/bin"));
    }

    let exts: &[&str] = if env.is_windows {
        &[".exe", ".cmd", ".bat", ""]
    } else {
        &[""]
    };

    for dir in search_dirs {
        if env.is_tcc_protected(&dir) {
            continue;
        }
        for ext in exts {
            let candidate = dir.join(format!("{bin_name}{ext}"));
            if is_executable_file(&candidate, env.is_windows) {
                return Some(candidate);
            }
        }
    }

    None
}

/// Checks whether any macOS `.app` bundle exists under `env.applications_dirs`.
pub fn find_mac_app(app_bundle_names: &[&str], env: &AdapterEnv) -> Option<PathBuf> {
    for app_dir in &env.applications_dirs {
        if env.is_tcc_protected(app_dir) {
            continue;
        }
        for app_name in app_bundle_names {
            let candidate = app_dir.join(app_name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Timestamp Normalization
// ---------------------------------------------------------------------------

/// Returns current UTC timestamp in canonical RFC 3339 millisecond format (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Normalizes a finite positive numeric timestamp (seconds, ms, µs, or ns) into RFC 3339 UTC.
pub fn normalize_timestamp_num(raw: f64) -> Option<String> {
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let ms = if raw > 1e16 {
        (raw / 1e6).floor()
    } else if raw > 1e13 {
        (raw / 1e3).floor()
    } else if raw < 1e11 {
        (raw * 1000.0).floor()
    } else {
        raw.floor()
    };
    if !ms.is_finite() || ms < 0.0 || ms > (i64::MAX as f64) {
        return None;
    }
    let dt = Utc.timestamp_millis_opt(ms as i64).single()?;
    Some(dt.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// Normalizes numeric strings, SQLite `YYYY-MM-DD HH:MM:SS[...]` strings, and ISO-8601 strings
/// into canonical RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
pub fn normalize_timestamp_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Pure positive numeric string (integer or float)
    if is_pure_unsigned_decimal(trimmed) {
        if let Ok(num) = trimmed.parse::<f64>() {
            return normalize_timestamp_num(num);
        }
    }

    let iso_candidate = if trimmed.contains(' ') && !trimmed.contains('T') {
        trimmed.replacen(' ', "T", 1)
    } else {
        trimmed.to_string()
    };

    if let Ok(dt) = DateTime::parse_from_rfc3339(&iso_candidate) {
        return Some(
            dt.with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Millis, true),
        );
    }

    // Handle SQLite offsets like `+00:00` with space or fractional seconds without TZ
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M:%S%:z",
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M:%S%z",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(&iso_candidate, fmt) {
            return Some(
                dt.with_timezone(&Utc)
                    .to_rfc3339_opts(SecondsFormat::Millis, true),
            );
        }
    }

    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(&iso_candidate, fmt) {
            return Some(
                Utc.from_utc_datetime(&naive)
                    .to_rfc3339_opts(SecondsFormat::Millis, true),
            );
        }
    }

    if let Ok(date) = chrono::NaiveDate::parse_from_str(&iso_candidate, "%Y-%m-%d") {
        if let Some(naive) = date.and_hms_opt(0, 0, 0) {
            return Some(
                Utc.from_utc_datetime(&naive)
                    .to_rfc3339_opts(SecondsFormat::Millis, true),
            );
        }
    }

    None
}

fn is_pure_unsigned_decimal(s: &str) -> bool {
    let mut saw_digit = false;
    let mut saw_dot = false;
    for b in s.bytes() {
        if b.is_ascii_digit() {
            saw_digit = true;
        } else if b == b'.' && !saw_dot && saw_digit {
            saw_dot = true;
        } else {
            return false;
        }
    }
    saw_digit && !s.ends_with('.')
}

/// Normalizes any JSON timestamp value (number or string) into canonical RFC 3339 UTC.
pub fn normalize_timestamp(raw: &Value) -> Option<String> {
    match raw {
        Value::Number(n) => n.as_f64().and_then(normalize_timestamp_num),
        Value::String(s) => normalize_timestamp_str(s),
        _ => None,
    }
}

/// Parses an ISO-8601 / SQLite timestamp string into Unix milliseconds.
pub fn parse_timestamp_ms(raw: &str) -> Option<i64> {
    let norm = normalize_timestamp_str(raw)?;
    DateTime::parse_from_rfc3339(&norm)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// Formats an ISO-8601 string into SQLite Antigravity datetime (`"YYYY-MM-DD HH:MM:SS.mmm+00:00"`).
pub fn format_sqlite_timestamp(iso: &str) -> String {
    let canonical = normalize_timestamp_str(iso).unwrap_or_else(now_iso);
    canonical.replacen('T', " ", 1).replace('Z', "+00:00")
}

/// Safely reads a file's mtime in Unix milliseconds.
pub fn safe_stat_mtime_ms(path: &Path) -> Option<i64> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    system_time_to_ms(modified)
}

/// Safely reads a file's mtime as RFC 3339 UTC, falling back to `now_iso()`.
pub fn safe_stat_mtime_iso(path: &Path) -> String {
    safe_stat_mtime_ms(path)
        .and_then(|ms| Utc.timestamp_millis_opt(ms).single())
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_else(now_iso)
}

pub fn system_time_to_ms(t: SystemTime) -> Option<i64> {
    match t.duration_since(UNIX_EPOCH) {
        Ok(dur) => i64::try_from(dur.as_millis()).ok(),
        Err(_) => Some(0),
    }
}

// ---------------------------------------------------------------------------
// Title Derivation & Char-Safe Truncation
// ---------------------------------------------------------------------------

/// Truncates `s` to at most `max_chars` Unicode scalar values; if truncated, keeps
/// `max_chars - 1` chars and appends `"…"`. 100% safe for CJK and emoji.
pub fn truncate_with_ellipsis(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let char_count = s.chars().count();
    if char_count <= max_chars {
        return s.to_string();
    }
    let prefix: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

/// Derives a concise session title from ordered candidates (first non-empty first line,
/// char-safely truncated to 72 chars with `…`), falling back to `"{prefix} Session {id[..8]}"`.
pub fn derive_session_title(
    candidates: &[Option<&str>],
    fallback_prefix: &str,
    session_id: &str,
) -> String {
    for cand in candidates.iter().flatten() {
        let first_line = cand
            .split('\n')
            .next()
            .unwrap_or("")
            .trim_end_matches('\r')
            .trim();
        if !first_line.is_empty() {
            return truncate_with_ellipsis(first_line, 72);
        }
    }
    let short: String = session_id.chars().take(8).collect();
    format!("{fallback_prefix} Session {short}")
}

fn is_iso_calendar_date(token: &str) -> bool {
    let b = token.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn is_hex_id_token(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    if is_valid_uuid(token) {
        return true;
    }
    if is_iso_calendar_date(token)
        || token.starts_with('-')
        || token.ends_with('-')
        || token.contains("--")
    {
        return false;
    }
    let mut hex_count = 0usize;
    let mut has_digit = false;
    for b in token.bytes() {
        if b.is_ascii_hexdigit() {
            hex_count += 1;
            if b.is_ascii_digit() {
                has_digit = true;
            }
        } else if b != b'-' {
            return false;
        }
    }
    hex_count >= 8 || (hex_count >= 6 && has_digit)
}

fn is_harness_label_token(token: &str) -> bool {
    !token.is_empty()
        && token.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/' | b'+' | b'(' | b')')
        })
}

fn strip_trailing_ellipsis(s: &str) -> &str {
    let mut cur = s.trim();
    loop {
        if let Some(rest) = cur.strip_suffix('…') {
            cur = rest.trim_end();
        } else if let Some(rest) = cur.strip_suffix("...") {
            cur = rest.trim_end();
        } else {
            break;
        }
    }
    cur
}

/// Returns `true` when `title` is empty/whitespace, a raw UUID/hex identifier, or a synthetic
/// fallback label of the form `<Any Harness Label> Session <hex-id>` (case-insensitive).
pub fn is_generic_placeholder_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return true;
    }
    if is_valid_uuid(trimmed) {
        return true;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() == 1 {
        return is_hex_id_token(tokens[0]);
    }
    if tokens.len() >= 2
        && tokens[tokens.len() - 2].eq_ignore_ascii_case("session")
        && is_hex_id_token(tokens[tokens.len() - 1])
    {
        let prefix = &tokens[..tokens.len() - 2];
        return prefix.len() <= 4 && prefix.iter().all(|tok| is_harness_label_token(tok));
    }
    false
}

/// Normalizes whitespace and trims trailing `...`/`…` on `title`; returns `true` when the
/// non-empty normalized `title` is a case-insensitive exact match or prefix of the normalized
/// `first_user_message` (length >= 8 chars or exact match).
pub fn is_redundant_prefix_title(title: &str, first_user_message: &str) -> bool {
    let norm_title_raw = collapse_whitespace(title);
    let norm_user = collapse_whitespace(first_user_message);
    if norm_title_raw.is_empty() || norm_user.is_empty() {
        return false;
    }

    let norm_user_lower = norm_user.to_lowercase();
    let norm_title_raw_lower = norm_title_raw.to_lowercase();
    if norm_title_raw_lower == norm_user_lower {
        return true;
    }

    let stripped = strip_trailing_ellipsis(&norm_title_raw);
    if stripped.is_empty() {
        return false;
    }
    let stripped_lower = stripped.to_lowercase();
    if stripped_lower == norm_user_lower {
        return true;
    }

    stripped.chars().count() >= 8 && norm_user_lower.starts_with(&stripped_lower)
}

/// Char-safe truncation of a string to `max_chars` characters with `"…[+N chars]"` suffix.
pub fn truncate_with_char_count_suffix(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_string();
    }
    let prefix: String = s.chars().take(max_chars).collect();
    let remaining = total - max_chars;
    format!("{prefix}…[+{remaining} chars]")
}

// ---------------------------------------------------------------------------
// ID Sanitization & Safe Child Path Resolution
// ---------------------------------------------------------------------------

/// Validates a strict identifier safe for filesystem paths AND unquoted shell flags/arguments:
/// matches `^[A-Za-z0-9][A-Za-z0-9._-]*$` and rejects `..`, `/`, `\`, `\0`, and shell metacharacters.
pub fn is_safe_id(raw_id: &str) -> bool {
    let trimmed = raw_id.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return false;
    }
    let mut bytes = trimmed.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validates and returns the trimmed safe ID, or an error rejecting traversal / shell metacharacters.
pub fn sanitize_safe_id(raw_id: &str) -> AdapterResult<String> {
    let trimmed = raw_id.trim();
    if !is_safe_id(trimmed) {
        return Err(AdapterError::Other(format!(
            "invalid unsafe conversation or session ID: \"{raw_id}\""
        )));
    }
    Ok(trimmed.to_string())
}

/// Looser path-segment guard (allows arbitrary single-segment filenames without `/`, `\`, `..`, `\0`).
pub fn is_safe_path_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment.contains('/')
        && !segment.contains('\\')
        && !segment.contains("..")
        && !segment.contains('\0')
}

/// Normalizes a relative POSIX artifact path and rejects empty, root-escaping (`..`), or NUL paths.
pub fn normalize_safe_relative_path(raw: &str) -> Option<String> {
    if raw.contains('\0') {
        return None;
    }
    let replaced = raw.replace('\\', "/");
    let trimmed = replaced.trim_start_matches('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => return None,
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Resolves a relative path safely under `root`, guaranteeing the target cannot escape `root`.
pub fn resolve_safe_child_path(root: &Path, relative: &str) -> Option<PathBuf> {
    let safe_rel = normalize_safe_relative_path(relative)?;
    let mut out = root.to_path_buf();
    for seg in safe_rel.split('/') {
        out.push(seg);
    }
    Some(out)
}

/// Returns `true` if `s` is a valid hyphenated UUID string.
pub fn is_valid_uuid(s: &str) -> bool {
    Uuid::parse_str(s.trim()).is_ok()
}

/// JSON-style double-quoted string safe for embedding paths in shell command instructions
/// (matches v1 `JSON.stringify(path)`).
pub fn shell_quote_double(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{}\"", s.replace('"', "\\\"")))
}

// ---------------------------------------------------------------------------
// Atomic File Writes & Backups
// ---------------------------------------------------------------------------

/// Atomically writes `bytes` to `target_path` using a sibling temp file + `rename`,
/// cleaning up the temp file on any error.
pub fn atomic_write_file(target_path: &Path, bytes: &[u8]) -> AdapterResult<()> {
    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let file_name = target_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let pid = std::process::id();
    let ts = Utc::now().timestamp_millis();
    let nonce = &Uuid::new_v4().simple().to_string()[..8];
    let tmp_name = format!("{file_name}.huma-tmp-{pid}-{ts}-{nonce}");
    let tmp_path = target_path
        .parent()
        .map(|p| p.join(&tmp_name))
        .unwrap_or_else(|| PathBuf::from(&tmp_name));

    if let Err(err) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AdapterError::Io(err));
    }

    if let Err(err) = fs::rename(&tmp_path, target_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AdapterError::Io(err));
    }

    Ok(())
}

/// Backs up an existing file (and its SQLite `-wal` and `-shm` sidecars if present) into
/// `<base_dir>/.huma-backups/<backup_stem>.<iso-stamp><extension>`.
pub fn backup_existing_file(
    base_dir: &Path,
    file_path: &Path,
    backup_stem: &str,
    extension: &str,
) -> AdapterResult<Option<PathBuf>> {
    let Ok(meta) = fs::metadata(file_path) else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Ok(None);
    }

    let backups_dir = base_dir.join(".huma-backups");
    fs::create_dir_all(&backups_dir)?;

    let stamp = now_iso().replace([':', '.'], "-");
    let mut backup_path = backups_dir.join(format!("{backup_stem}.{stamp}{extension}"));
    if backup_path.exists() {
        let nonce = &Uuid::new_v4().simple().to_string()[..8];
        backup_path = backups_dir.join(format!("{backup_stem}.{stamp}-{nonce}{extension}"));
    }

    fs::copy(file_path, &backup_path)?;

    for suffix in ["-wal", "-shm"] {
        let sidecar = append_path_suffix(file_path, suffix);
        if sidecar.is_file() {
            let dst_sidecar = append_path_suffix(&backup_path, suffix);
            let _ = fs::copy(&sidecar, &dst_sidecar);
        }
    }

    Ok(Some(backup_path))
}

/// Appends a literal string suffix (such as `"-wal"` or `"-shm"`) to a path without altering its extension.
pub fn append_path_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

// ---------------------------------------------------------------------------
// Pure-Rust RFC 1321 MD5 (Zero External Deps — Reusable by Wave 3 `kimi`)
// ---------------------------------------------------------------------------

/// Computes the lowercase 32-character RFC 1321 MD5 hex digest of `bytes`.
/// Pure Rust with zero additional Cargo dependencies (used by Wave 3 `kimi` workdir hashing).
pub fn md5_hex(bytes: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((bytes.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(bytes);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in padded.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            let base = i * 4;
            *word = u32::from_le_bytes([
                chunk[base],
                chunk[base + 1],
                chunk[base + 2],
                chunk[base + 3],
            ]);
        }

        let mut a = a0;
        let mut b = b0;
        let mut c = c0;
        let mut d = d0;

        for i in 0..64 {
            let (f, g) = if i < 16 {
                ((b & c) | ((!b) & d), i)
            } else if i < 32 {
                ((d & b) | ((!d) & c), (5 * i + 1) % 16)
            } else if i < 48 {
                (b ^ c ^ d, (3 * i + 5) % 16)
            } else {
                (c ^ (b | (!d)), (7 * i) % 16)
            };

            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }

        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    hex::encode(digest)
}

// ---------------------------------------------------------------------------
// Directory Walking & JSON / Usage / Context Helpers
// ---------------------------------------------------------------------------

/// Recursively collects files under `root_dir` up to `max_depth` matching `predicate`.
pub fn walk_files<F>(root_dir: &Path, max_depth: usize, mut predicate: F) -> Vec<PathBuf>
where
    F: FnMut(&Path, &str) -> bool,
{
    if !root_dir.exists() {
        return Vec::new();
    }
    let mut results = Vec::new();
    walk_files_inner(root_dir, 0, max_depth, &mut predicate, &mut results);
    results.sort();
    results
}

fn walk_files_inner<F>(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    predicate: &mut F,
    results: &mut Vec<PathBuf>,
) where
    F: FnMut(&Path, &str) -> bool,
{
    if depth > max_depth {
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if ft.is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if predicate(&path, &name) {
                results.push(path);
            }
        } else if ft.is_dir() {
            walk_files_inner(&path, depth + 1, max_depth, predicate, results);
        }
    }
}

/// Extracts text from heterogeneous JSON strings, arrays, or content objects.
pub fn extract_text_from_json(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                let s = match item {
                    Value::String(s) => s.clone(),
                    Value::Object(map) => {
                        if let Some(t) = map.get("text").and_then(Value::as_str) {
                            t.to_string()
                        } else if let Some(c) = map.get("content").and_then(Value::as_str) {
                            c.to_string()
                        } else if let Some(v) = map.get("value").and_then(Value::as_str) {
                            v.to_string()
                        } else if let Some(parts) = map.get("parts") {
                            extract_text_from_json(parts)
                        } else {
                            String::new()
                        }
                    }
                    _ => String::new(),
                };
                if s.trim().is_empty() {
                    None
                } else {
                    Some(s)
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        Value::Object(map) => {
            if let Some(t) = map.get("text").and_then(Value::as_str) {
                t.to_string()
            } else if let Some(c) = map.get("content").and_then(Value::as_str) {
                c.to_string()
            } else if let Some(c) = map.get("content").filter(|v| v.is_array()) {
                extract_text_from_json(c)
            } else if let Some(parts) = map.get("parts").filter(|v| v.is_array()) {
                extract_text_from_json(parts)
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

/// Normalizes heterogeneous token usage objects (`inputTokens`, `prompt_tokens`, `cacheRead`, etc.).
pub fn normalize_usage(raw: &Value) -> Option<TokenUsage> {
    let map = raw.as_object()?;
    let num = |keys: &[&str]| -> Option<u64> {
        for key in keys {
            if let Some(v) = map.get(*key) {
                if let Some(u) = v.as_u64() {
                    return Some(u);
                }
                if let Some(f) = v.as_f64() {
                    if f.is_finite() && f >= 0.0 {
                        return Some(f.floor() as u64);
                    }
                }
            }
        }
        None
    };

    let input_tokens = num(&[
        "inputTokens",
        "input_tokens",
        "promptTokens",
        "prompt_tokens",
        "promptTokenCount",
        "input",
    ]);
    let output_tokens = num(&[
        "outputTokens",
        "output_tokens",
        "completionTokens",
        "completion_tokens",
        "candidatesTokenCount",
        "output",
    ]);
    let mut cache_read_tokens = num(&[
        "cacheReadTokens",
        "cache_read_tokens",
        "cache_read_input_tokens",
        "cachedContentTokenCount",
        "cacheRead",
        "cached",
    ]);
    if cache_read_tokens.is_none() {
        if let Some(cache) = map.get("cache").and_then(Value::as_object) {
            if let Some(read_val) = cache.get("read") {
                if let Some(u) = read_val.as_u64() {
                    cache_read_tokens = Some(u);
                } else if let Some(f) = read_val.as_f64() {
                    if f.is_finite() && f >= 0.0 {
                        cache_read_tokens = Some(f.floor() as u64);
                    }
                }
            }
        }
    }
    let total_tokens = num(&["totalTokens", "total_tokens", "totalTokenCount", "total"]).or_else(
        || {
            if input_tokens.is_some() || output_tokens.is_some() {
                Some(input_tokens.unwrap_or(0) + output_tokens.unwrap_or(0))
            } else {
                None
            }
        },
    );

    if input_tokens.is_none()
        && output_tokens.is_none()
        && cache_read_tokens.is_none()
        && total_tokens.is_none()
    {
        return None;
    }

    Some(TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        total_tokens,
    })
}

/// Filters exported turns when incremental `since_step_index` is requested.
pub fn filter_turns_since_step(
    turns: Vec<ExportedTurn>,
    since_step_index: Option<u64>,
) -> Vec<ExportedTurn> {
    let Some(cutoff) = since_step_index else {
        return turns;
    };
    turns
        .into_iter()
        .enumerate()
        .filter(|(idx, turn)| {
            let effective_step = turn.step_index.unwrap_or((*idx as u64) + 1);
            effective_step > cutoff
        })
        .map(|(_, turn)| turn)
        .collect()
}

/// Synthesizes a clean Markdown context summary matching v1 `synthesizeMarkdownContext`.
pub fn synthesize_markdown_context(
    harness: HarnessId,
    title: &str,
    session_id: &str,
    project_path: Option<&str>,
    models_used: &[String],
    turns: &[ExportedTurn],
) -> String {
    let mut lines = vec![
        format!("# {title}"),
        String::new(),
        format!("- **Source Harness**: `{}`", harness.as_str()),
        format!("- **Session ID**: `{session_id}`"),
    ];
    if let Some(pp) = project_path {
        lines.push(format!("- **Workspace**: `{pp}`"));
    }
    if !models_used.is_empty() {
        let formatted: Vec<String> = models_used.iter().map(|m| format!("`{m}`")).collect();
        lines.push(format!("- **Models**: {}", formatted.join(", ")));
    }
    lines.push(format!("- **Captured Turns**: {}", turns.len()));

    let user_turns: Vec<(usize, &ExportedTurn)> = turns
        .iter()
        .enumerate()
        .filter(|(_, t)| t.role == TurnRole::User && !t.content.trim().is_empty())
        .collect();
    if !user_turns.is_empty() {
        lines.push(String::new());
        lines.push("## User Requests".to_string());
        let start = user_turns.len().saturating_sub(10);
        for (idx, u) in &user_turns[start..] {
            let compact = collapse_whitespace(&u.content);
            let preview: String = compact.chars().take(240).collect();
            let seq = u.step_index.unwrap_or((*idx as u64) + 1);
            lines.push(format!("- [#{seq:04}] {preview}"));
        }
    }
    lines.push(String::new());
    lines.join("\n")
}

/// Collapses internal whitespace runs into single spaces and trims ends.
pub fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
        assert_eq!(
            md5_hex(b"/Users/jonty/code/huma"),
            "b2aadde015215a736b6cdd2f1eceae6c"
        );
    }

    #[test]
    fn normalize_timestamp_handles_all_units_and_formats() {
        // Seconds
        assert_eq!(
            normalize_timestamp_num(1_700_000_000.0).as_deref(),
            Some("2023-11-14T22:13:20.000Z")
        );
        // Milliseconds
        assert_eq!(
            normalize_timestamp_num(1_700_000_000_123.0).as_deref(),
            Some("2023-11-14T22:13:20.123Z")
        );
        // Microseconds
        assert_eq!(
            normalize_timestamp_num(1_700_000_000_123_456.0).as_deref(),
            Some("2023-11-14T22:13:20.123Z")
        );
        // Nanoseconds
        assert_eq!(
            normalize_timestamp_num(1_700_000_000_123_456_789.0).as_deref(),
            Some("2023-11-14T22:13:20.123Z")
        );
        // Numeric string
        assert_eq!(
            normalize_timestamp_str("1700000000").as_deref(),
            Some("2023-11-14T22:13:20.000Z")
        );
        // SQLite space-separated UTC
        assert_eq!(
            normalize_timestamp_str("2026-12-01 03:01:08.859539+00:00").as_deref(),
            Some("2026-12-01T03:01:08.859Z")
        );
        // SQLite without TZ
        assert_eq!(
            normalize_timestamp_str("2026-12-01 03:01:08").as_deref(),
            Some("2026-12-01T03:01:08.000Z")
        );
    }

    #[test]
    fn derive_session_title_is_utf8_char_safe_for_cjk_and_emoji() {
        let long_cjk = "帮我重构支付模块并解决高并发场景下的死锁问题确保事务一致性以及跨机同步零冲突支持多设备并发续写测试长标题截断效果并且覆盖更多中英文混合字符🚀🔥✨🎉💡🛠️";
        assert!(long_cjk.chars().count() > 72);
        let title = derive_session_title(&[Some(long_cjk)], "Codex", "abcdef123456");
        assert_eq!(title.chars().count(), 72);
        assert!(title.ends_with('…'));

        let fallback = derive_session_title(&[None, Some("   \n  ")], "Claude Code", "1234567890");
        assert_eq!(fallback, "Claude Code Session 12345678");
    }

    #[test]
    fn placeholder_and_redundant_prefix_title_helpers_classify_accurately() {
        // Generic placeholder titles -> true
        assert!(is_generic_placeholder_title(""));
        assert!(is_generic_placeholder_title("   \t\n  "));
        assert!(is_generic_placeholder_title(
            "c28ef28c-1234-5678-9abc-def012345678"
        ));
        assert!(is_generic_placeholder_title("c28ef28c"));
        assert!(is_generic_placeholder_title("deadbeef"));
        assert!(is_generic_placeholder_title("a1b2c3"));
        assert!(is_generic_placeholder_title("Antigravity Session c28ef28c"));
        assert!(is_generic_placeholder_title(
            "antigravity cli session 0cb668c4"
        ));
        assert!(is_generic_placeholder_title(
            "Antigravity CLI Session 0cb668c4"
        ));
        assert!(is_generic_placeholder_title("Claude Code Session deadbeef"));
        assert!(is_generic_placeholder_title("Session a1b2c3d4"));
        assert!(is_generic_placeholder_title("Codex Session 1234abcd"));
        assert!(is_generic_placeholder_title("Pi Desktop Session 863d58a8"));
        assert!(is_generic_placeholder_title(
            "OpenCode Session c28ef28c-1234-5678-9abc-def012345678"
        ));

        // Real titles -> false
        assert!(!is_generic_placeholder_title("Fix Antigravity Session Sync"));
        assert!(!is_generic_placeholder_title(
            "Initialize Sgit Project Phase 1"
        ));
        assert!(!is_generic_placeholder_title(
            "[huma] Initialize Sgit Project Phase 1"
        ));
        assert!(!is_generic_placeholder_title("facade"));
        assert!(!is_generic_placeholder_title("decade"));
        assert!(!is_generic_placeholder_title("Session 2026-12-05"));
        assert!(!is_generic_placeholder_title("Antigravity Session 1"));

        // Redundant prefix titles
        assert!(is_redundant_prefix_title("Hello", "  hello  "));
        assert!(is_redundant_prefix_title("wait...", "wait..."));
        assert!(is_redundant_prefix_title(
            "Refactor auth middleware to use PKCE…",
            "refactor   auth\nmiddleware to use PKCE and add tests"
        ));
        assert!(is_redundant_prefix_title(
            "Refactor auth middleware...",
            "Refactor auth middleware across all routes"
        ));
        assert!(is_redundant_prefix_title(
            "帮我重构支付模块并解决死锁…",
            "帮我重构支付模块并解决死锁问题并补充单测"
        ));

        // Non-redundant titles
        assert!(!is_redundant_prefix_title("", "hello world"));
        assert!(!is_redundant_prefix_title("...", "hello world"));
        assert!(!is_redundant_prefix_title("Fix", "Fix the lock ordering"));
        assert!(!is_redundant_prefix_title("hello...", "hello world today"));
        assert!(!is_redundant_prefix_title(
            "Auth PKCE Design",
            "Please inspect login.rs and help me add PKCE"
        ));
    }

    #[test]
    fn sanitize_safe_id_rejects_traversal_and_shell_metacharacters() {
        assert!(sanitize_safe_id("conv-123_abc.v2").is_ok());
        assert!(sanitize_safe_id("../escape").is_err());
        assert!(sanitize_safe_id("a/b").is_err());
        assert!(sanitize_safe_id("a\\b").is_err());
        assert!(sanitize_safe_id("foo;touch_pwn").is_err());
        assert!(sanitize_safe_id("$(id)").is_err());
        assert!(sanitize_safe_id("--dangerously-skip-permissions").is_err());
        assert!(sanitize_safe_id("id\0null").is_err());
    }

    #[test]
    fn normalize_lexical_components_clamps_parent_dir_at_root() {
        assert_eq!(
            normalize_lexical_components(Path::new("/..")),
            PathBuf::from("/")
        );
        assert_eq!(
            normalize_lexical_components(Path::new("/a/../..")),
            PathBuf::from("/")
        );
        assert_eq!(
            normalize_lexical_components(Path::new("/../../../etc/hosts")),
            PathBuf::from("/etc/hosts")
        );
        assert_eq!(
            normalize_lexical_components(Path::new("/a/b/../c")),
            PathBuf::from("/a/c")
        );
        assert_eq!(
            normalize_lexical_components(Path::new("a/../..")),
            PathBuf::from("..")
        );
        assert_eq!(
            normalize_lexical_components(Path::new("../..")),
            PathBuf::from("../..")
        );
        assert_eq!(
            normalize_lexical_components(Path::new("a/..")),
            PathBuf::from(".")
        );
    }
}
