use crate::config::{
    merge_update_config_fields, now_iso_string, read_update_config_value, resolve_effective_locale,
};
use crate::error::{IpcError, IpcResult};
#[cfg(target_os = "macos")]
use crate::paths::{is_executable_file, APP_BUNDLE_IDENTIFIER};
use crate::paths::{HumaPaths, DEFAULT_GITHUB_REPO};
use crate::sync_service::{stop_legacy_v1_daemon_if_present, SyncService};
use crate::types::{
    AggregatedChangelogItem, AggregatedChangelogSection, DesktopUpdateState, UpdatePhase,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, LOCATION, RANGE, USER_AGENT};
use reqwest::{Client, Proxy, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use url::Url;
use uuid::Uuid;

pub const UNIFIED_CHECKSUMS_FILENAME: &str = "SHA256SUMS";
pub const LEGACY_MACOS_CHECKSUMS_FILENAME: &str = "checksums-macos-app.txt";
pub const MAX_REDIRECTS: usize = 5;
pub const MAX_METADATA_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_CHECKSUMS_BYTES: usize = 1024 * 1024;
pub const IDLE_STALL_TIMEOUT_SECS: u64 = 30;
pub const MAX_DOWNLOAD_RETRIES: usize = 4;
#[cfg(target_os = "macos")]
pub const STAGING_DIR_NAME: &str = ".huma-update";
#[cfg(target_os = "macos")]
pub const STAGED_PAYLOAD_NAME: &str = "payload";
#[cfg(target_os = "macos")]
pub const MACOS_LSREGISTER_PATH: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

const CANONICAL_GITHUB_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
    "codeload.github.com",
    "raw.githubusercontent.com",
];

// ---------------------------------------------------------------------------
// SemVer Engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSemver {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Vec<String>,
}

pub fn parse_semver(raw: &str) -> Option<ParsedSemver> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let without_build = stripped.split('+').next()?;
    let (core, pre_opt) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };

    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let parse_num = |s: &str| -> Option<u64> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if s.len() > 1 && s.starts_with('0') {
            return None;
        }
        s.parse::<u64>().ok()
    };

    let major = parse_num(parts[0])?;
    let minor = parse_num(parts[1])?;
    let patch = parse_num(parts[2])?;

    let mut prerelease = Vec::new();
    if let Some(pre) = pre_opt {
        if pre.is_empty() {
            return None;
        }
        for id in pre.split('.') {
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return None;
            }
            prerelease.push(id.to_string());
        }
    }

    Some(ParsedSemver {
        major,
        minor,
        patch,
        prerelease,
    })
}

pub fn is_valid_semver(raw: &str) -> bool {
    parse_semver(raw).is_some()
}

pub fn normalize_semver(raw: &str) -> String {
    if let Some(p) = parse_semver(raw) {
        if p.prerelease.is_empty() {
            format!("{}.{}.{}", p.major, p.minor, p.patch)
        } else {
            format!(
                "{}.{}.{}-{}",
                p.major,
                p.minor,
                p.patch,
                p.prerelease.join(".")
            )
        }
    } else {
        raw.trim().trim_start_matches(['v', 'V']).to_string()
    }
}

pub fn compare_semver(a: &str, b: &str) -> Option<Ordering> {
    let pa = parse_semver(a)?;
    let pb = parse_semver(b)?;
    let core_ord = (pa.major, pa.minor, pa.patch).cmp(&(pb.major, pb.minor, pb.patch));
    if core_ord != Ordering::Equal {
        return Some(core_ord);
    }
    match (pa.prerelease.is_empty(), pb.prerelease.is_empty()) {
        (true, true) => Some(Ordering::Equal),
        (true, false) => Some(Ordering::Greater),
        (false, true) => Some(Ordering::Less),
        (false, false) => {
            for (ia, ib) in pa.prerelease.iter().zip(pb.prerelease.iter()) {
                let na = ia.parse::<u64>().ok();
                let nb = ib.parse::<u64>().ok();
                let ord = match (na, nb) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => ia.cmp(ib),
                };
                if ord != Ordering::Equal {
                    return Some(ord);
                }
            }
            Some(pa.prerelease.len().cmp(&pb.prerelease.len()))
        }
    }
}

pub fn is_version_newer(candidate: &str, current: &str) -> bool {
    compare_semver(candidate, current) == Some(Ordering::Greater)
}

// ---------------------------------------------------------------------------
// Security: URL, Canonical Host & Mirror Validation
// ---------------------------------------------------------------------------

pub fn is_loopback_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

pub fn is_canonical_github_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    CANONICAL_GITHUB_HOSTS.contains(&lower.as_str())
}

pub fn validate_updater_url(raw: &str, label: &str, allow_loopback: bool) -> IpcResult<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(IpcError::updater(
            "INSECURE_URL",
            format!("Invalid or empty {label} URL"),
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|_| {
        IpcError::updater("INSECURE_URL", format!("Malformed {label} URL: {trimmed}"))
    })?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(IpcError::updater(
            "INSECURE_URL",
            format!("Refusing {label} URL containing embedded credentials"),
        ));
    }

    let host = parsed.host_str().ok_or_else(|| {
        IpcError::updater("INSECURE_URL", format!("Missing host in {label} URL"))
    })?;

    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if allow_loopback && is_loopback_host(host) => Ok(parsed),
        scheme => Err(IpcError::updater(
            "INSECURE_URL",
            format!("Refusing non-HTTPS {label} URL scheme \"{scheme}\" for host \"{host}\""),
        )),
    }
}

/// Validates an asset or integrity URL from `latest.json`: MUST be canonical GitHub host
/// (or loopback in tests) and HTTPS.
pub fn validate_manifest_asset_url(
    raw: &str,
    asset_name: &str,
    allow_loopback: bool,
) -> IpcResult<Url> {
    let url = validate_updater_url(raw, asset_name, allow_loopback)?;
    let host = url.host_str().unwrap_or("");
    if is_canonical_github_host(host) || (allow_loopback && is_loopback_host(host)) {
        Ok(url)
    } else {
        Err(IpcError::updater(
            "UNTRUSTED_HOST",
            format!(
                "Refusing asset \"{asset_name}\" from non-canonical host \"{host}\" (must be official GitHub release host)"
            ),
        ))
    }
}

/// Applies an optional HTTPS mirror prefix ONLY to bulk binary/zip downloads.
/// Security invariant: NEVER call this for `latest.json` or `SHA256SUMS`!
pub fn apply_mirror_prefix(
    direct_url: &str,
    mirror: Option<&str>,
    allow_loopback: bool,
) -> Option<Url> {
    let raw_mirror = mirror?.trim();
    if raw_mirror.is_empty() {
        return None;
    }
    let validated_mirror = validate_updater_url(raw_mirror, "mirror", allow_loopback).ok()?;
    if validated_mirror.query().is_some() || validated_mirror.fragment().is_some() {
        return None;
    }
    let validated_direct = validate_updater_url(direct_url, "asset", allow_loopback).ok()?;
    let prefix = validated_mirror.as_str().trim_end_matches('/');
    let combined = format!("{prefix}/{}", validated_direct.as_str());
    validate_updater_url(&combined, "mirrored asset", allow_loopback).ok()
}

pub fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme())
        && a.host_str()
            .zip(b.host_str())
            .is_some_and(|(ha, hb)| ha.eq_ignore_ascii_case(hb))
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Strict RFC 9110 `Content-Range` parser for HTTP `206 Partial Content`.
/// Validates `bytes <start>-<end>/<total|*>` with ASCII digits only, `end >= start`, and `total > end`.
pub fn parse_content_range(header: Option<&str>) -> Option<(u64, u64, Option<u64>)> {
    let raw = header?.trim();
    let prefix = raw.get(0..6)?;
    if !prefix.eq_ignore_ascii_case("bytes ") {
        return None;
    }
    let body = raw[6..].trim();
    let (range_part, total_part) = body.split_once('/')?;
    let (start_str, end_str) = range_part.split_once('-')?;

    let is_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !is_digits(start_str) || !is_digits(end_str) {
        return None;
    }
    let start = start_str.parse::<u64>().ok()?;
    let end = end_str.parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    let total = if total_part == "*" {
        None
    } else {
        if !is_digits(total_part) {
            return None;
        }
        let t = total_part.parse::<u64>().ok()?;
        if t <= end {
            return None;
        }
        Some(t)
    };
    Some((start, end, total))
}

pub fn parse_sha256_sums(content: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let Some(hash_raw) = parts.next() else {
            continue;
        };
        let Some(rest) = parts.next() else {
            continue;
        };
        if hash_raw.len() != 64 || !hash_raw.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let name_part = rest.trim().trim_start_matches('*').trim_start_matches("./");
        let base_name = Path::new(name_part)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(name_part);
        if !base_name.is_empty() {
            map.insert(base_name.to_string(), hash_raw.to_ascii_lowercase());
        }
    }
    map
}

// ---------------------------------------------------------------------------
// Manifest Models & Multi-Version Changelog Aggregation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestAssetInfo {
    pub url: Option<String>,
    pub size: Option<u64>,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentReleaseEntry {
    pub version: String,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub notes_by_locale: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatestManifestPayload {
    pub schema_version: Option<u32>,
    pub version: Option<String>,
    pub tag: Option<String>,
    pub name: Option<String>,
    pub published_at: Option<String>,
    pub release_url: Option<String>,
    pub notes: Option<String>,
    pub notes_by_locale: Option<HashMap<String, String>>,
    pub checksums_file: Option<String>,
    pub assets: Option<HashMap<String, ManifestAssetInfo>>,
    #[serde(default)]
    pub recent_releases: Vec<RecentReleaseEntry>,
}

#[derive(Debug, Clone)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
    pub manifest_sha256: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub name: String,
    pub published_at: Option<String>,
    pub release_url: String,
    pub notes: String,
    pub notes_by_locale: HashMap<String, String>,
    pub checksums_file: String,
    pub assets: Vec<ReleaseAsset>,
    pub recent_releases: Vec<RecentReleaseEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggregatedChangelogResult {
    pub stacked_count: u32,
    pub first_new_version: Option<String>,
    pub latest_version: String,
    pub sections: Vec<AggregatedChangelogSection>,
    pub localized_notes: String,
}

fn trim_markdown_dividers(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let is_blank_or_rule = |line: &str| {
        let t = line.trim();
        t.is_empty()
            || (t.len() >= 3
                && (t.chars().all(|c| c == '-')
                    || t.chars().all(|c| c == '*')
                    || t.chars().all(|c| c == '_')))
    };
    let mut start = 0;
    let mut end = lines.len();
    while start < end && is_blank_or_rule(lines[start]) {
        start += 1;
    }
    while end > start && is_blank_or_rule(lines[end - 1]) {
        end -= 1;
    }
    lines[start..end].join("\n").trim().to_string()
}

/// Extracts localized notes (`en` or `zh-CN`) from raw bilingual markdown supporting:
/// 1) Paired `<!-- lang:en --> ... <!-- /lang:en -->` blocks
/// 2) Single unclosed `<!-- lang:zh -->` divider (Magpie convention)
/// 3) Bilingual headings / monolingual fallback
pub fn extract_localized_markdown(raw: &str, locale: &str) -> String {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let want_zh = locale.eq_ignore_ascii_case("zh-cn") || locale.eq_ignore_ascii_case("zh");

    // 1. Paired HTML comment blocks
    let mut en_blocks = Vec::new();
    let mut zh_blocks = Vec::new();
    let mut cursor = trimmed;
    let mut matched_paired = false;

    while let Some(open_idx) = cursor.find("<!--") {
        let after_open = &cursor[open_idx + 4..];
        let Some(close_open) = after_open.find("-->") else {
            break;
        };
        let tag_inner = after_open[..close_open].trim().to_ascii_lowercase();
        let rest_after_tag = &after_open[close_open + 3..];
        if let Some(lang_raw) = tag_inner.strip_prefix("lang:") {
            let lang_clean = lang_raw.trim();
            let is_zh_tag = lang_clean == "zh" || lang_clean.starts_with("zh-");
            let is_en_tag = lang_clean == "en" || lang_clean.starts_with("en-");
            if is_zh_tag || is_en_tag {
                // Find matching `<!-- /lang... -->`
                if let Some(end_rel) = find_closing_lang_comment(rest_after_tag) {
                    matched_paired = true;
                    let inner = trim_markdown_dividers(&rest_after_tag[..end_rel.0]);
                    if !inner.is_empty() {
                        if is_zh_tag {
                            zh_blocks.push(inner);
                        } else {
                            en_blocks.push(inner);
                        }
                    }
                    cursor = &rest_after_tag[end_rel.1..];
                    continue;
                }
            }
        }
        cursor = rest_after_tag;
    }

    if matched_paired {
        let en_joined = en_blocks.join("\n\n");
        let zh_joined = zh_blocks.join("\n\n");
        return if want_zh {
            if zh_joined.is_empty() {
                en_joined
            } else {
                zh_joined
            }
        } else if en_joined.is_empty() {
            zh_joined
        } else {
            en_joined
        };
    }

    // 2. Single unclosed `<!-- lang:zh -->` or `<!-- lang:zh-CN -->` divider (Magpie convention)
    for marker in [
        "<!-- lang:zh -->",
        "<!-- lang:zh-CN -->",
        "<!-- lang:zh-cn -->",
    ] {
        if let Some(idx) = trimmed.find(marker) {
            let before = trim_markdown_dividers(&trimmed[..idx]);
            let after = trim_markdown_dividers(&trimmed[idx + marker.len()..]);
            return if want_zh {
                if after.is_empty() {
                    before
                } else {
                    after
                }
            } else if before.is_empty() {
                after
            } else {
                before
            };
        }
    }

    trimmed.to_string()
}

fn find_closing_lang_comment(text: &str) -> Option<(usize, usize)> {
    let mut offset = 0;
    while let Some(rel) = text[offset..].find("<!--") {
        let start = offset + rel;
        let after = &text[start + 4..];
        let close = after.find("-->")?;
        let inner = after[..close].trim().to_ascii_lowercase();
        if inner.starts_with("/lang") || inner.starts_with("/ lang") {
            return Some((start, start + 4 + close + 3));
        }
        offset = start + 4 + close + 3;
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ChangelogCategory {
    Features,
    Improvements,
    BugFixes,
    Security,
}

impl ChangelogCategory {
    const ALL_ORDERED: [Self; 4] = [
        Self::Features,
        Self::Improvements,
        Self::BugFixes,
        Self::Security,
    ];

    fn localized_title(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Features, true) => "新功能",
            (Self::Features, false) => "Features",
            (Self::Improvements, true) => "改进与优化",
            (Self::Improvements, false) => "Improvements",
            (Self::BugFixes, true) => "问题修复",
            (Self::BugFixes, false) => "Bug Fixes",
            (Self::Security, true) => "安全增强",
            (Self::Security, false) => "Security",
        }
    }
}

fn classify_heading(heading: &str) -> Option<ChangelogCategory> {
    let h = heading.trim().to_ascii_lowercase();
    if h.contains("security") || h.contains("安全") || h.contains("加固") {
        return Some(ChangelogCategory::Security);
    }
    if h.contains("fix") || h.contains("bug") || h.contains("修复") || h.contains("故障") {
        return Some(ChangelogCategory::BugFixes);
    }
    if h.contains("improv")
        || h.contains("perf")
        || h.contains("optimi")
        || h.contains("polish")
        || h.contains("refactor")
        || h.contains("改进")
        || h.contains("优化")
        || h.contains("提升")
        || h.contains("增强")
    {
        return Some(ChangelogCategory::Improvements);
    }
    if h.contains("feat") || h.contains("added") || h.contains("新功能") || h.contains("新增") {
        return Some(ChangelogCategory::Features);
    }
    None
}

fn classify_bullet(text: &str, active_heading: Option<ChangelogCategory>) -> ChangelogCategory {
    if let Some(cat) = active_heading {
        return cat;
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("security")
        || lower.contains("sha-256")
        || lower.contains("sha256")
        || lower.contains("codesign")
        || lower.contains("quarantine")
        || lower.contains("provenance")
        || lower.contains("e2ee")
        || lower.contains("encrypt")
        || lower.contains("cve")
        || text.contains("安全")
        || text.contains("校验")
        || text.contains("签名")
        || text.contains("加密")
        || text.contains("防篡改")
    {
        return ChangelogCategory::Security;
    }
    if lower.starts_with("fix")
        || lower.contains("fixed ")
        || lower.contains("bugfix")
        || lower.contains("regression")
        || lower.contains("crash")
        || text.contains("修复")
        || text.contains("解决")
    {
        return ChangelogCategory::BugFixes;
    }
    if lower.starts_with("improv")
        || lower.starts_with("optim")
        || lower.starts_with("upgrad")
        || lower.starts_with("redesigned")
        || lower.contains("performance")
        || lower.contains("faster")
        || lower.contains("resilient")
        || text.contains("优化")
        || text.contains("改进")
        || text.contains("提速")
        || text.contains("升级")
        || text.contains("重构")
    {
        return ChangelogCategory::Improvements;
    }
    ChangelogCategory::Features
}

fn pick_entry_markdown(entry: &RecentReleaseEntry, locale: &str) -> String {
    let want_zh = locale.eq_ignore_ascii_case("zh-cn") || locale.eq_ignore_ascii_case("zh");
    if let Some(by_locale) = &entry.notes_by_locale {
        if want_zh {
            if let Some(zh) = by_locale
                .get("zh-CN")
                .or_else(|| by_locale.get("zh"))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                return zh.to_string();
            }
            if let Some(en) = by_locale
                .get("en")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                return en.to_string();
            }
        } else {
            if let Some(en) = by_locale
                .get("en")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                return en.to_string();
            }
            if let Some(zh) = by_locale
                .get("zh-CN")
                .or_else(|| by_locale.get("zh"))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                return zh.to_string();
            }
        }
    }
    if let Some(notes) = &entry.notes {
        return extract_localized_markdown(notes, locale);
    }
    String::new()
}

/// Aggregates all releases strictly between `current_version < rel.version <= latest_version`
/// into canonical localized categories (`Features`/`新功能`, `Improvements`/`改进与优化`,
/// `Bug Fixes`/`问题修复`, `Security`/`安全增强`), tagging every bullet with its originating `vX.Y.Z`!
pub fn aggregate_multi_version_changelog(
    recent_releases: &[RecentReleaseEntry],
    fallback_latest: Option<(&str, &str, &HashMap<String, String>)>,
    current_version: &str,
    latest_version: &str,
    locale: &str,
) -> AggregatedChangelogResult {
    let is_zh = locale.eq_ignore_ascii_case("zh-cn") || locale.eq_ignore_ascii_case("zh");
    let current_norm = normalize_semver(current_version);
    let latest_norm = normalize_semver(latest_version);

    let mut matched: Vec<RecentReleaseEntry> = recent_releases
        .iter()
        .filter(|rel| {
            let v = normalize_semver(&rel.version);
            is_valid_semver(&v)
                && compare_semver(&v, &current_norm) == Some(Ordering::Greater)
                && compare_semver(&v, &latest_norm) != Some(Ordering::Greater)
        })
        .cloned()
        .collect();

    // Sort newest first, deduplicating by normalized version
    matched.sort_by(|a, b| {
        compare_semver(&b.version, &a.version).unwrap_or(Ordering::Equal)
    });
    matched.dedup_by(|a, b| normalize_semver(&a.version) == normalize_semver(&b.version));

    // If recentReleases didn't contain anything in range (e.g. legacy release without recentReleases),
    // synthesize a single entry from the latest release itself when latest > current.
    if matched.is_empty() && is_version_newer(&latest_norm, &current_norm) {
        if let Some((tag, raw_notes, by_locale)) = fallback_latest {
            matched.push(RecentReleaseEntry {
                version: latest_norm.clone(),
                tag: Some(tag.to_string()),
                date: None,
                notes: Some(raw_notes.to_string()),
                notes_by_locale: if by_locale.is_empty() {
                    None
                } else {
                    Some(by_locale.clone())
                },
            });
        }
    }

    let stacked_count = matched.len() as u32;
    let first_new_version = matched
        .last()
        .map(|r| format!("v{}", normalize_semver(&r.version)));

    let mut buckets: HashMap<ChangelogCategory, Vec<AggregatedChangelogItem>> = HashMap::new();
    let mut rendered_blocks: Vec<String> = Vec::new();

    for rel in &matched {
        let norm_v = normalize_semver(&rel.version);
        let version_tag = rel
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|t| {
                if t.starts_with('v') || t.starts_with('V') {
                    format!("v{}", normalize_semver(t))
                } else {
                    format!("v{norm_v}")
                }
            })
            .unwrap_or_else(|| format!("v{norm_v}"));

        let md = pick_entry_markdown(rel, locale);
        if md.trim().is_empty() {
            continue;
        }
        rendered_blocks.push(format!("### {version_tag}\n{md}"));

        let mut active_heading: Option<ChangelogCategory> = None;
        let mut in_code_fence = false;
        let mut extracted_any_bullet = false;

        for line in md.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("```") {
                in_code_fence = !in_code_fence;
                continue;
            }
            if in_code_fence || trimmed.is_empty() {
                continue;
            }
            if let Some(heading_text) = trimmed
                .strip_prefix("### ")
                .or_else(|| trimmed.strip_prefix("## "))
                .or_else(|| trimmed.strip_prefix("#### "))
            {
                active_heading = classify_heading(heading_text);
                continue;
            }
            if let Some(bullet_body) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
                .or_else(|| trimmed.strip_prefix("• "))
            {
                let cleaned = bullet_body.trim();
                if cleaned.is_empty() {
                    continue;
                }
                extracted_any_bullet = true;
                let cat = classify_bullet(cleaned, active_heading);
                buckets
                    .entry(cat)
                    .or_default()
                    .push(AggregatedChangelogItem {
                        text: cleaned.to_string(),
                        version: version_tag.clone(),
                    });
            }
        }

        // If a release had prose without markdown bullets, include the first paragraph cleanly
        if !extracted_any_bullet {
            let prose: Vec<&str> = md
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .collect();
            if !prose.is_empty() {
                let text = prose.join(" ");
                let cat = classify_bullet(&text, active_heading);
                buckets
                    .entry(cat)
                    .or_default()
                    .push(AggregatedChangelogItem {
                        text,
                        version: version_tag,
                    });
            }
        }
    }

    let mut sections = Vec::new();
    for cat in ChangelogCategory::ALL_ORDERED {
        if let Some(items) = buckets.remove(&cat) {
            if !items.is_empty() {
                sections.push(AggregatedChangelogSection {
                    title: cat.localized_title(is_zh).to_string(),
                    items,
                });
            }
        }
    }

    let localized_notes = if !rendered_blocks.is_empty() {
        rendered_blocks.join("\n\n")
    } else if let Some((_, raw_notes, by_locale)) = fallback_latest {
        let entry = RecentReleaseEntry {
            version: latest_norm.clone(),
            tag: None,
            date: None,
            notes: Some(raw_notes.to_string()),
            notes_by_locale: if by_locale.is_empty() {
                None
            } else {
                Some(by_locale.clone())
            },
        };
        pick_entry_markdown(&entry, locale)
    } else {
        String::new()
    };

    AggregatedChangelogResult {
        stacked_count,
        first_new_version,
        latest_version: latest_norm,
        sections,
        localized_notes,
    }
}

/// Parses schema v1 `latest.json` with strict canonical host validation.
pub fn parse_latest_manifest_json(
    data: &[u8],
    repo: &str,
    manifest_source_url: &Url,
    allow_loopback: bool,
) -> IpcResult<ReleaseInfo> {
    let payload: LatestManifestPayload = serde_json::from_slice(data).map_err(|e| {
        IpcError::with_detail("INVALID_METADATA", "Malformed latest.json", e.to_string())
    })?;

    if let Some(sv) = payload.schema_version {
        if sv != 1 {
            return Err(IpcError::updater(
                "INVALID_METADATA",
                format!("Unsupported latest.json schemaVersion {sv}"),
            ));
        }
    }

    let raw_version = payload.version.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let raw_tag = payload.tag.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if raw_version.is_none() && raw_tag.is_none() {
        return Err(IpcError::updater(
            "INVALID_METADATA",
            "latest.json missing version/tag",
        ));
    }
    if let Some(v) = raw_version {
        if !is_valid_semver(v) {
            return Err(IpcError::updater(
                "INVALID_METADATA",
                format!("Invalid latest.json version \"{v}\""),
            ));
        }
    }
    if let Some(t) = raw_tag {
        if !is_valid_semver(t) {
            return Err(IpcError::updater(
                "INVALID_METADATA",
                format!("Invalid latest.json tag \"{t}\""),
            ));
        }
    }

    let version = normalize_semver(raw_version.or(raw_tag).unwrap());
    if let Some(t) = raw_tag {
        if normalize_semver(t) != version {
            return Err(IpcError::updater(
                "INVALID_METADATA",
                format!("Mismatched latest.json version \"{version}\" and tag \"{t}\""),
            ));
        }
    }
    let tag = raw_tag
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("v{version}"));
    let name = payload
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("Huma {tag}"));

    let fallback_release_url = format!("https://github.com/{repo}/releases/tag/{tag}");
    let release_url = payload
        .release_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && validate_updater_url(s, "releaseUrl", allow_loopback).is_ok())
        .map(ToString::to_string)
        .unwrap_or(fallback_release_url);

    let mut assets = Vec::new();
    let mut sample_parent_base: Option<String> = None;

    if let Some(asset_map) = payload.assets {
        let mut keys: Vec<String> = asset_map.keys().cloned().collect();
        keys.sort();
        for asset_name in keys {
            let trimmed_name = asset_name.trim();
            if trimmed_name.is_empty()
                || trimmed_name.contains('/')
                || trimmed_name.contains('\\')
                || trimmed_name == "."
                || trimmed_name == ".."
            {
                continue;
            }
            let Some(info) = asset_map.get(&asset_name) else {
                continue;
            };
            let Some(raw_url) = info.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let validated = validate_manifest_asset_url(raw_url, trimmed_name, allow_loopback)?;
            if sample_parent_base.is_none() {
                let s = validated.as_str();
                if let Some(pos) = s.rfind('/') {
                    sample_parent_base = Some(s[..pos].to_string());
                }
            }
            let manifest_sha = info
                .sha256
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));

            assets.push(ReleaseAsset {
                name: trimmed_name.to_string(),
                download_url: validated.to_string(),
                size: info.size.unwrap_or(0),
                manifest_sha256: manifest_sha,
            });
        }
    }

    let raw_checksum_file = payload
        .checksums_file
        .as_deref()
        .map(str::trim)
        .unwrap_or("");
    let checksums_file = if !raw_checksum_file.is_empty()
        && raw_checksum_file != "."
        && raw_checksum_file != ".."
        && raw_checksum_file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
    {
        raw_checksum_file.to_string()
    } else {
        UNIFIED_CHECKSUMS_FILENAME.to_string()
    };

    // Ensure checksums manifest URL is registered and strictly canonical
    if !assets.iter().any(|a| a.name == checksums_file) {
        let base = sample_parent_base.unwrap_or_else(|| {
            let host = manifest_source_url
                .host_str()
                .unwrap_or("")
                .to_ascii_lowercase();
            if host.ends_with(".githubusercontent.com") || host == "github.com" {
                format!("https://github.com/{repo}/releases/download/{tag}")
            } else {
                let s = manifest_source_url.as_str();
                s.rfind('/').map(|i| s[..i].to_string()).unwrap_or_else(|| {
                    format!("https://github.com/{repo}/releases/download/{tag}")
                })
            }
        });
        let checksum_url = format!("{}/{}", base.trim_end_matches('/'), checksums_file);
        let validated = validate_manifest_asset_url(&checksum_url, &checksums_file, allow_loopback)?;
        assets.push(ReleaseAsset {
            name: checksums_file.clone(),
            download_url: validated.to_string(),
            size: 0,
            manifest_sha256: None,
        });
    }

    Ok(ReleaseInfo {
        version,
        tag,
        name,
        published_at: payload.published_at,
        release_url,
        notes: payload.notes.unwrap_or_default(),
        notes_by_locale: payload.notes_by_locale.unwrap_or_default(),
        checksums_file,
        assets,
        recent_releases: payload.recent_releases,
    })
}

// ---------------------------------------------------------------------------
// Rolling 3-second Speed Tracker
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct RollingSpeedTracker {
    samples: VecDeque<(Instant, u64)>,
    window: Duration,
}

impl RollingSpeedTracker {
    pub fn new(window_secs: u64) -> Self {
        Self {
            samples: VecDeque::new(),
            window: Duration::from_secs(window_secs.max(1)),
        }
    }

    pub fn reset(&mut self) {
        self.samples.clear();
    }

    pub fn record(&mut self, now: Instant, total_bytes: u64) -> f64 {
        self.samples.push_back((now, total_bytes));
        while let Some((oldest_t, _)) = self.samples.front() {
            if now.duration_since(*oldest_t) > self.window && self.samples.len() > 2 {
                self.samples.pop_front();
            } else {
                break;
            }
        }
        if let (Some((t0, b0)), Some((t1, b1))) = (self.samples.front(), self.samples.back()) {
            let dt = t1.duration_since(*t0).as_secs_f64();
            if dt > 0.05 && *b1 >= *b0 {
                return (*b1 - *b0) as f64 / dt;
            }
        }
        0.0
    }
}

// ---------------------------------------------------------------------------
// Proxy Resolution (config.update.proxy > ENV > macOS scutil --proxy)
// ---------------------------------------------------------------------------

/// Validates and sanitizes a proxy URL for both Reqwest HTTP clients and child process env vars.
///
/// Rejects NUL bytes, CR/LF, ASCII control characters, whitespace, non-URL syntax, missing hosts,
/// and schemes outside the allowlist (`http`, `https`, `socks5`, `socks5h`, `socks4`, `socks4a`).
pub fn sanitize_proxy_url(raw: &str) -> Option<String> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(
        scheme.as_str(),
        "http" | "https" | "socks5" | "socks5h" | "socks4" | "socks4a"
    ) {
        return None;
    }
    let host = parsed.host_str()?;
    if host.is_empty() {
        return None;
    }
    Some(trimmed.to_string())
}

/// Parses `scutil --proxy` stdout and returns the highest-priority enabled proxy URL
/// (`HTTPSProxy` -> `HTTPProxy` -> `SOCKSProxy`).
pub fn parse_macos_scutil_proxy(text: &str) -> Option<String> {
    let mut kv: HashMap<String, String> = HashMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            kv.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let build = |scheme: &str, enable_key: &str, host_key: &str, port_key: &str| -> Option<String> {
        if kv.get(enable_key).map(String::as_str) != Some("1") {
            return None;
        }
        let host = kv.get(host_key)?.trim();
        let port: u16 = kv.get(port_key)?.trim().parse().ok()?;
        if host.is_empty() || port == 0 {
            return None;
        }
        let candidate = if host.contains("://") {
            host.to_string()
        } else if host.contains(':') && !(host.starts_with('[') && host.ends_with(']')) {
            format!("{scheme}://[{host}]:{port}")
        } else {
            format!("{scheme}://{host}:{port}")
        };
        sanitize_proxy_url(&candidate)
    };
    build("http", "HTTPSEnable", "HTTPSProxy", "HTTPSPort")
        .or_else(|| build("http", "HTTPEnable", "HTTPProxy", "HTTPPort"))
        .or_else(|| build("socks5h", "SOCKSEnable", "SOCKSProxy", "SOCKSPort"))
}

#[cfg(target_os = "macos")]
const MACOS_PROXY_CACHE_TTL: Duration = Duration::from_secs(30);

#[cfg(target_os = "macos")]
struct CachedMacosProxy {
    fetched_at: Instant,
    proxy: Option<String>,
}

#[cfg(target_os = "macos")]
static MACOS_SCUTIL_PROXY_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CachedMacosProxy>>> =
    std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
pub fn discover_macos_system_proxy() -> Option<String> {
    let cache = MACOS_SCUTIL_PROXY_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some(ref entry) = *guard {
            if entry.fetched_at.elapsed() < MACOS_PROXY_CACHE_TTL {
                return entry.proxy.clone();
            }
        }
    }

    let discovered = std::process::Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| parse_macos_scutil_proxy(&String::from_utf8_lossy(&out.stdout)));

    if let Ok(mut guard) = cache.lock() {
        *guard = Some(CachedMacosProxy {
            fetched_at: Instant::now(),
            proxy: discovered.clone(),
        });
    }
    discovered
}

pub fn resolve_effective_proxy(config_proxy: Option<&str>) -> Option<String> {
    if let Some(p) = config_proxy.and_then(sanitize_proxy_url) {
        return Some(p);
    }
    for var in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"] {
        if let Ok(val) = std::env::var(var) {
            if let Some(sanitized) = sanitize_proxy_url(&val) {
                return Some(sanitized);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        discover_macos_system_proxy()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Builds a reqwest client with redirect disabled (we enforce strict manual redirect validation!)
/// and honors explicit/env/system HTTP, HTTPS, and SOCKS5 proxies.
pub fn build_updater_http_client(config_proxy: Option<&str>) -> IpcResult<Client> {
    let mut builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .no_proxy();

    if let Some(proxy_str) = resolve_effective_proxy(config_proxy) {
        if let Ok(mut proxy) = Proxy::all(&proxy_str) {
            if let Ok(no_proxy) = std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")) {
                if !no_proxy.trim().is_empty() {
                    proxy = proxy.no_proxy(reqwest::NoProxy::from_string(&no_proxy));
                }
            }
            builder = builder.proxy(proxy);
        }
    }

    builder.build().map_err(|e| {
        IpcError::with_detail("HTTP_CLIENT_ERROR", "Failed to build HTTP client", e.to_string())
    })
}

fn validate_canonical_github_host(url: &Url, label: &str, allow_loopback: bool) -> IpcResult<()> {
    let host = url.host_str().unwrap_or("");
    if is_canonical_github_host(host) || (allow_loopback && is_loopback_host(host)) {
        Ok(())
    } else {
        Err(IpcError::updater(
            "UNTRUSTED_HOST",
            format!(
                "Refusing {label} host \"{host}\" (must be an official GitHub host)"
            ),
        ))
    }
}

/// Executes a GET request with manual redirect validation:
/// - Max 5 redirects
/// - Rejects HTTPS -> HTTP protocol downgrades
/// - Validates every redirect target URL (and enforces canonical GitHub hosts when requested)
/// - Strips `Authorization` & `Proxy-Authorization` across origins
pub(crate) async fn send_safe_get(
    client: &Client,
    initial_url: Url,
    base_headers: &HeaderMap,
    label: &str,
    allow_loopback: bool,
    require_canonical_github: bool,
) -> IpcResult<(reqwest::Response, Url)> {
    let mut current_url = initial_url.clone();
    let mut current_headers = base_headers.clone();

    if require_canonical_github {
        validate_canonical_github_host(&current_url, label, allow_loopback)?;
    }

    for redirect_step in 0..=MAX_REDIRECTS {
        let resp = client
            .get(current_url.clone())
            .headers(current_headers.clone())
            .send()
            .await
            .map_err(|e| {
                IpcError::with_detail("NETWORK_ERROR", format!("Failed fetching {label}"), e.to_string())
            })?;

        if resp.status().is_redirection() {
            if redirect_step == MAX_REDIRECTS {
                return Err(IpcError::updater(
                    "TOO_MANY_REDIRECTS",
                    format!("Exceeded maximum of {MAX_REDIRECTS} redirects for {label}"),
                ));
            }
            let loc = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    IpcError::updater("NETWORK_ERROR", format!("Redirect missing Location header for {label}"))
                })?;
            let next_url = current_url.join(loc).map_err(|_| {
                IpcError::updater("INSECURE_URL", format!("Malformed redirect target \"{loc}\""))
            })?;
            validate_updater_url(next_url.as_str(), label, allow_loopback)?;
            if require_canonical_github {
                validate_canonical_github_host(&next_url, label, allow_loopback)?;
            }

            if current_url.scheme() == "https" && next_url.scheme() != "https" {
                return Err(IpcError::updater(
                    "PROTOCOL_DOWNGRADE",
                    format!(
                        "Refusing HTTPS->HTTP redirect downgrade: {} -> {}",
                        current_url, next_url
                    ),
                ));
            }

            if !same_origin(&current_url, &next_url) {
                current_headers.remove(AUTHORIZATION);
                current_headers.remove(HeaderName::from_static("proxy-authorization"));
            }
            current_url = next_url;
            continue;
        }

        return Ok((resp, current_url));
    }

    Err(IpcError::updater(
        "TOO_MANY_REDIRECTS",
        format!("Too many redirects for {label}"),
    ))
}

async fn fetch_bounded_bytes(
    client: &Client,
    url: Url,
    headers: &HeaderMap,
    label: &str,
    max_bytes: usize,
    allow_loopback: bool,
    require_canonical_github: bool,
) -> IpcResult<(Vec<u8>, StatusCode, Url)> {
    let (resp, final_url) = send_safe_get(
        client,
        url,
        headers,
        label,
        allow_loopback,
        require_canonical_github,
    )
    .await?;
    let status = resp.status();
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::new();
    while let Some(chunk_res) =
        tokio::time::timeout(Duration::from_secs(IDLE_STALL_TIMEOUT_SECS), stream.next())
            .await
            .map_err(|_| IpcError::updater("NETWORK_TIMEOUT", format!("Timed out reading {label}")))?
    {
        let chunk = chunk_res.map_err(|e| {
            IpcError::with_detail("NETWORK_ERROR", format!("Stream error reading {label}"), e.to_string())
        })?;
        if buf.len() + chunk.len() > max_bytes {
            return Err(IpcError::updater(
                "INVALID_METADATA",
                format!("{label} exceeded maximum size limit ({max_bytes} bytes)"),
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((buf, status, final_url))
}

// ---------------------------------------------------------------------------
// Platform Asset Selection & Rosetta Auto-Heal
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
pub fn is_running_under_rosetta() -> bool {
    let mut translated: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let name = std::ffi::CString::new("sysctl.proc_translated").unwrap();
    // SAFETY: `sysctlbyname` reads a single `c_int` into `translated`.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut translated as *mut libc::c_int).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    rc == 0 && translated == 1
}

#[cfg(not(target_os = "macos"))]
pub fn is_running_under_rosetta() -> bool {
    false
}

pub fn resolve_platform_asset_name() -> String {
    #[cfg(target_os = "macos")]
    {
        if cfg!(target_arch = "aarch64") || is_running_under_rosetta() {
            "Huma-darwin-arm64.zip".to_string()
        } else {
            "Huma-darwin-x64.zip".to_string()
        }
    }
    #[cfg(target_os = "windows")]
    {
        "Huma-windows-x64-setup.exe".to_string()
    }
    #[cfg(target_os = "linux")]
    {
        "Huma-linux-x64.AppImage".to_string()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        "Huma-linux-x64.AppImage".to_string()
    }
}

/// Evaluates whether the running installation can be updated in place.
pub fn check_self_update_capability() -> (bool, Option<String>) {
    #[cfg(target_os = "macos")]
    {
        match resolve_current_macos_app_bundle() {
            Ok(_) => (true, None),
            Err(reason) => (false, Some(reason)),
        }
    }
    #[cfg(target_os = "windows")]
    {
        (true, None)
    }
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        match std::env::var("APPIMAGE") {
            Ok(p) if !p.trim().is_empty() => {
                let path = PathBuf::from(p.trim());
                let is_regular = fs::symlink_metadata(&path)
                    .map(|meta| meta.file_type().is_file() && !meta.file_type().is_symlink())
                    .unwrap_or(false);
                let parent_writable = path
                    .parent()
                    .and_then(|parent| CString::new(parent.as_os_str().as_bytes()).ok())
                    .map(|c_parent| unsafe { libc::access(c_parent.as_ptr(), libc::W_OK) == 0 })
                    .unwrap_or(false);
                if is_regular && parent_writable {
                    return (true, None);
                }
                (
                    false,
                    Some("AppImage path or its parent directory is not writable; download manually from GitHub Releases.".to_string()),
                )
            }
            _ => (
                false,
                Some("Running outside AppImage (e.g. .deb or dev build). Open GitHub Releases to download the latest package.".to_string()),
            ),
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        (false, Some("In-app self-update is not supported on this platform.".to_string()))
    }
}

#[cfg(target_os = "macos")]
pub fn resolve_current_macos_app_bundle() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Cannot resolve current_exe: {e}"))?;
    // Expected: <path>/Huma.app/Contents/MacOS/Huma
    let macos_dir = exe.parent().ok_or_else(|| "Not inside .app bundle".to_string())?;
    let contents_dir = macos_dir
        .parent()
        .filter(|p| p.file_name().and_then(|s| s.to_str()) == Some("Contents"))
        .ok_or_else(|| "Not running from a standard .app bundle".to_string())?;
    let app_bundle = contents_dir
        .parent()
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("app"))
        .ok_or_else(|| "Not running from a standard .app bundle".to_string())?
        .to_path_buf();

    let meta = fs::symlink_metadata(&app_bundle)
        .map_err(|e| format!("Cannot inspect app bundle: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "Refusing to update symlinked application path: {}",
            app_bundle.display()
        ));
    }
    if !meta.file_type().is_dir() {
        return Err("Target app path is not a directory".to_string());
    }

    let resolved = fs::canonicalize(&app_bundle).unwrap_or_else(|_| app_bundle.clone());
    let resolved_str = resolved.to_string_lossy();
    if resolved_str.contains("/AppTranslocation/") {
        return Err("Huma is running from macOS App Translocation. Move Huma.app to /Applications and relaunch.".to_string());
    }
    if resolved_str == "/Volumes" || resolved_str.starts_with("/Volumes/") {
        return Err("Huma is running from a mounted disk image (/Volumes). Drag Huma.app to /Applications first.".to_string());
    }

    let parent = app_bundle
        .parent()
        .ok_or_else(|| "App bundle has no parent directory".to_string())?;
    if !is_dir_writable(parent) || !is_dir_writable(&app_bundle) {
        return Err(format!(
            "Application directory is not writable ({}). Move Huma.app to a writable Applications folder.",
            parent.display()
        ));
    }

    Ok(app_bundle)
}

#[cfg(target_os = "macos")]
fn is_dir_writable(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `access(..., W_OK)` is safe for a NUL-terminated path.
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 }
}

// ---------------------------------------------------------------------------
// macOS Bundle Validation, Retire Cleanup & Detached Atomic Swap Helper
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
pub fn cleanup_retired_bundles_on_boot() -> usize {
    let Ok(bundle_path) = resolve_current_macos_app_bundle() else {
        return 0;
    };
    let Some(parent) = bundle_path.parent() else {
        return 0;
    };
    let update_root = parent.join(STAGING_DIR_NAME);
    let Ok(root_meta) = fs::symlink_metadata(&update_root) else {
        return 0;
    };
    if !root_meta.file_type().is_dir() || root_meta.file_type().is_symlink() {
        return 0;
    }

    let mut removed = 0;
    let stale_cutoff = std::time::SystemTime::now()
        .checked_sub(Duration::from_secs(3600))
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);

    if let Ok(entries) = fs::read_dir(&update_root) {
        for entry in entries.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("retired-") {
                if fs::remove_dir_all(&p).is_ok() || fs::remove_file(&p).is_ok() {
                    removed += 1;
                }
            } else if name.starts_with("stage-")
                && meta.modified().map(|m| m < stale_cutoff).unwrap_or(false)
                && (fs::remove_dir_all(&p).is_ok() || fs::remove_file(&p).is_ok())
            {
                removed += 1;
            }
        }
    }

    if fs::read_dir(&update_root)
        .map(|mut rd| rd.next().is_none())
        .unwrap_or(false)
    {
        let _ = fs::remove_dir(&update_root);
    }
    if removed > 0 {
        // Also refresh LaunchServices registration on first boot after an in-app swap
        // (Dock cache bust + one-time Dock restart is handled right after by
        // `ensure_macos_bundle_icon_cache_fresh` when the icon fingerprint changes).
        refresh_macos_bundle_icon_cache_with_options(
            &bundle_path,
            Path::new(MACOS_LSREGISTER_PATH),
            None,
            false,
        );
    }
    removed
}

/// Resolves the current user's macOS Dock icon cache file path
/// (`$(getconf DARWIN_USER_CACHE_DIR)/com.apple.dock.iconcache`) safely without invoking a shell.
#[cfg(target_os = "macos")]
pub fn resolve_macos_dock_icon_cache_path() -> Option<PathBuf> {
    let output = std::process::Command::new("/usr/bin/getconf")
        .arg("DARWIN_USER_CACHE_DIR")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let cache_dir = PathBuf::from(raw);
    if !cache_dir.is_absolute() {
        return None;
    }
    Some(cache_dir.join("com.apple.dock.iconcache"))
}

/// Best-effort, non-fatal macOS icon cache refresh for a `.app` bundle after in-app updates
/// or manual DMG upgrades: updates mtimes on the `.app` bundle, `Contents/Info.plist`, and
/// `Contents/Resources/icon.icns` via `/usr/bin/touch`, re-registers the bundle with
/// LaunchServices (`lsregister -f`), deletes stale `com.apple.dock.iconcache`, and restarts Dock
/// so Dock / Finder / Spotlight pick up updated `.icns` artwork permanently.
#[cfg(target_os = "macos")]
pub fn refresh_macos_bundle_icon_cache(app_bundle: &Path) {
    let dock_cache = resolve_macos_dock_icon_cache_path();
    refresh_macos_bundle_icon_cache_with_options(
        app_bundle,
        Path::new(MACOS_LSREGISTER_PATH),
        dock_cache.as_deref(),
        true,
    );
}

#[cfg(target_os = "macos")]
fn touch_non_symlink_path(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    let _ = std::process::Command::new("/usr/bin/touch")
        .arg("--")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(target_os = "macos")]
pub fn refresh_macos_bundle_icon_cache_with_lsregister(app_bundle: &Path, lsregister_path: &Path) {
    refresh_macos_bundle_icon_cache_with_options(app_bundle, lsregister_path, None, false);
}

#[cfg(target_os = "macos")]
pub fn refresh_macos_bundle_icon_cache_with_options(
    app_bundle: &Path,
    lsregister_path: &Path,
    dock_cache_path: Option<&Path>,
    restart_dock: bool,
) {
    let Ok(meta) = fs::symlink_metadata(app_bundle) else {
        return;
    };
    if !meta.file_type().is_dir() || meta.file_type().is_symlink() {
        return;
    }

    touch_non_symlink_path(&app_bundle.join("Contents").join("Resources").join("icon.icns"));
    touch_non_symlink_path(&app_bundle.join("Contents").join("Info.plist"));
    touch_non_symlink_path(app_bundle);

    if is_executable_file(lsregister_path) {
        let _ = std::process::Command::new(lsregister_path)
            .arg("-f")
            .arg(app_bundle)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    if let Some(cache_path) = dock_cache_path {
        if let Ok(cache_meta) = fs::symlink_metadata(cache_path) {
            if cache_meta.file_type().is_file() && !cache_meta.file_type().is_symlink() {
                let _ = fs::remove_file(cache_path);
            }
        }
    }

    if restart_dock {
        let _ = std::process::Command::new("/usr/bin/killall")
            .arg("Dock")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Checks whether the running macOS `.app` bundle's `icon.icns` fingerprint has changed since
/// the last LaunchServices + Dock cache refresh (covering both DMG drag-replace installs and
/// in-app updates from older releases that shipped a dark-background icon). Runs at most once
/// per `v2:` icon fingerprint change.
#[cfg(target_os = "macos")]
pub fn ensure_macos_bundle_icon_cache_fresh(paths: &HumaPaths) -> bool {
    let Ok(bundle_path) = resolve_current_macos_app_bundle() else {
        return false;
    };
    let marker_path = paths.home.join(".macos-icon-fingerprint");
    let dock_cache = resolve_macos_dock_icon_cache_path();
    ensure_macos_bundle_icon_cache_fresh_for_bundle_with_options(
        &bundle_path,
        &marker_path,
        Path::new(MACOS_LSREGISTER_PATH),
        dock_cache.as_deref(),
        true,
    )
}

#[cfg(target_os = "macos")]
pub fn ensure_macos_bundle_icon_cache_fresh_for_bundle(
    app_bundle: &Path,
    marker_path: &Path,
    lsregister_path: &Path,
) -> bool {
    ensure_macos_bundle_icon_cache_fresh_for_bundle_with_options(
        app_bundle,
        marker_path,
        lsregister_path,
        None,
        false,
    )
}

#[cfg(target_os = "macos")]
pub fn ensure_macos_bundle_icon_cache_fresh_for_bundle_with_options(
    app_bundle: &Path,
    marker_path: &Path,
    lsregister_path: &Path,
    dock_cache_path: Option<&Path>,
    restart_dock: bool,
) -> bool {
    let icon_path = app_bundle.join("Contents").join("Resources").join("icon.icns");
    let Ok(meta) = fs::symlink_metadata(&icon_path) else {
        return false;
    };
    if !meta.file_type().is_file() || meta.file_type().is_symlink() {
        return false;
    }
    let Ok(bytes) = fs::read(&icon_path) else {
        return false;
    };
    let digest = hex::encode(Sha256::digest(&bytes));
    let fingerprint = format!("v2:{}:{digest}", app_bundle.display());

    if let Ok(existing) = fs::read_to_string(marker_path) {
        if existing.trim() == fingerprint {
            return false;
        }
    }

    refresh_macos_bundle_icon_cache_with_options(
        app_bundle,
        lsregister_path,
        dock_cache_path,
        restart_dock,
    );
    if marker_path.parent().is_some_and(Path::is_dir) {
        let _ = fs::write(marker_path, format!("{fingerprint}\n"));
    }
    true
}

#[cfg(not(target_os = "macos"))]
pub fn ensure_macos_bundle_icon_cache_fresh(_paths: &HumaPaths) -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
pub fn cleanup_retired_bundles_on_boot() -> usize {
    0
}

#[cfg(target_os = "macos")]
fn assert_real_dir(path: &Path, label: &str) -> IpcResult<()> {
    let meta = fs::symlink_metadata(path).map_err(|_| {
        IpcError::updater("INVALID_STAGED_BUNDLE", format!("{label} is missing"))
    })?;
    if !meta.file_type().is_dir() || meta.file_type().is_symlink() {
        return Err(IpcError::updater(
            "INVALID_STAGED_BUNDLE",
            format!("{label} must be a real directory (not a symlink)"),
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn assert_real_regular_file(path: &Path, label: &str) -> IpcResult<()> {
    let meta = fs::symlink_metadata(path).map_err(|_| {
        IpcError::updater("INVALID_STAGED_BUNDLE", format!("{label} is missing"))
    })?;
    if !meta.file_type().is_file() || meta.file_type().is_symlink() {
        return Err(IpcError::updater(
            "INVALID_STAGED_BUNDLE",
            format!("{label} must be a real regular file (not a symlink)"),
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn validate_staged_macos_bundle(
    staged_app_path: &Path,
    expected_version: &str,
    verify_codesign: bool,
) -> IpcResult<()> {
    assert_real_dir(staged_app_path, "Huma.app")?;
    let contents = staged_app_path.join("Contents");
    assert_real_dir(&contents, "Contents")?;
    let info_plist = contents.join("Info.plist");
    assert_real_regular_file(&info_plist, "Contents/Info.plist")?;

    let macos_dir = contents.join("MacOS");
    assert_real_dir(&macos_dir, "Contents/MacOS")?;
    let main_exec = macos_dir.join("Huma");
    assert_real_regular_file(&main_exec, "Contents/MacOS/Huma")?;
    if !is_executable_file(&main_exec) {
        return Err(IpcError::updater(
            "INVALID_STAGED_BUNDLE",
            "Contents/MacOS/Huma is not executable",
        ));
    }

    let resources = contents.join("Resources");
    assert_real_dir(&resources, "Contents/Resources")?;
    let resources_bin = resources.join("bin");
    if resources_bin.exists() {
        assert_real_dir(&resources_bin, "Contents/Resources/bin")?;
        let bundled_cli = resources_bin.join("huma");
        if bundled_cli.exists() {
            assert_real_regular_file(&bundled_cli, "Contents/Resources/bin/huma")?;
            if !is_executable_file(&bundled_cli) {
                return Err(IpcError::updater(
                    "INVALID_STAGED_BUNDLE",
                    "Contents/Resources/bin/huma is not executable",
                ));
            }
        }
    }

    let plist_val = plist::Value::from_file(&info_plist).map_err(|e| {
        IpcError::with_detail(
            "INVALID_STAGED_BUNDLE",
            "Unable to parse Info.plist",
            e.to_string(),
        )
    })?;
    let dict = plist_val.as_dictionary().ok_or_else(|| {
        IpcError::updater("INVALID_STAGED_BUNDLE", "Info.plist is not a dictionary")
    })?;

    let bundle_id = dict
        .get("CFBundleIdentifier")
        .and_then(|v| v.as_string())
        .unwrap_or("");
    if bundle_id != APP_BUNDLE_IDENTIFIER {
        return Err(IpcError::updater(
            "INVALID_STAGED_BUNDLE",
            format!(
                "Unexpected CFBundleIdentifier \"{bundle_id}\" (expected \"{APP_BUNDLE_IDENTIFIER}\")"
            ),
        ));
    }

    let bundle_exec = dict
        .get("CFBundleExecutable")
        .and_then(|v| v.as_string())
        .unwrap_or("");
    if bundle_exec != "Huma" {
        return Err(IpcError::updater(
            "INVALID_STAGED_BUNDLE",
            format!("Unexpected CFBundleExecutable \"{bundle_exec}\" (expected \"Huma\")"),
        ));
    }

    let short_ver = dict
        .get("CFBundleShortVersionString")
        .and_then(|v| v.as_string())
        .unwrap_or("");
    if !is_valid_semver(short_ver)
        || normalize_semver(short_ver) != normalize_semver(expected_version)
    {
        return Err(IpcError::updater(
            "INVALID_STAGED_BUNDLE",
            format!(
                "Info.plist version mismatch: got \"{short_ver}\", expected \"{expected_version}\""
            ),
        ));
    }

    if verify_codesign {
        let out = std::process::Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(staged_app_path)
            .output()
            .map_err(|e| {
                IpcError::with_detail(
                    "SIGNATURE_FAILED",
                    "Failed to run codesign",
                    e.to_string(),
                )
            })?;
        if !out.status.success() {
            let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(IpcError::with_detail(
                "SIGNATURE_FAILED",
                "Downloaded app bundle failed code signature verification",
                detail,
            ));
        }
    }

    Ok(())
}

#[cfg(target_os = "macos")]
const MACOS_SWAP_HELPER_SCRIPT: &str = r#"set -u
trap '' HUP
PID="$1"
TARGET="${2%/}"
STAGED="${3%/}"
STAGING_ROOT="${4%/}"
LOG_FILE="${5:-}"
NO_RELAUNCH="${6:-}"

log_line() {
  if [ -n "$LOG_FILE" ]; then
    LOG_DIR="$(dirname "$LOG_FILE")"
    mkdir -p -- "$LOG_DIR" 2>/dev/null || true
    printf '%s [swap-helper pid=%s] %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo now)" "$$" "$1" >> "$LOG_FILE" 2>/dev/null || true
  fi
}

# Signal parent that detached helper is alive in its own session before parent exits
printf 'READY\n' >&3 2>/dev/null || true
exec 3>&- 2>/dev/null || true

log_line "started target=$TARGET staged=$STAGED pid=$PID no_relaunch=$NO_RELAUNCH"

if [ -n "$PID" ] && [ "$PID" != "0" ]; then
  i=0
  while [ "$i" -lt 150 ]; do
    if ! kill -0 "$PID" 2>/dev/null; then
      break
    fi
    sleep 0.1
    i=$((i + 1))
  done
  if kill -0 "$PID" 2>/dev/null; then
    log_line "abort: parent pid=$PID still alive after 15s timeout"
    exit 1
  fi
fi

if [ ! -d "$TARGET" ] || [ -L "$TARGET" ]; then
  log_line "abort: target is not a real directory"
  exit 1
fi
if [ ! -d "$STAGED" ] || [ -L "$STAGED" ]; then
  log_line "abort: staged payload is not a real directory"
  exit 1
fi

PARENT_DIR="$(dirname "$TARGET")"
RETIRE_ROOT="${PARENT_DIR}/.huma-update"
mkdir -p -- "$RETIRE_ROOT" 2>/dev/null || true
chmod 700 -- "$RETIRE_ROOT" 2>/dev/null || true
BACKUP="${RETIRE_ROOT}/retired-$$"

rm -rf -- "$BACKUP" 2>/dev/null || true
if [ -e "$BACKUP" ] || [ -L "$BACKUP" ]; then
  log_line "abort: retire destination still exists ($BACKUP)"
  if [ "$NO_RELAUNCH" != "--no-relaunch" ]; then
    /usr/bin/open -n "$TARGET" >/dev/null 2>&1 || true
  fi
  exit 1
fi

if mv -- "$TARGET" "$BACKUP"; then
  if mv -- "$STAGED" "$TARGET"; then
    log_line "swap succeeded; old bundle retired to $BACKUP"
    /usr/bin/touch -- "${TARGET}/Contents/Resources/icon.icns" >/dev/null 2>&1 || true
    /usr/bin/touch -- "${TARGET}/Contents/Info.plist" >/dev/null 2>&1 || true
    /usr/bin/touch -- "$TARGET" >/dev/null 2>&1 || true
    LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"
    if [ -x "$LSREGISTER" ]; then
      "$LSREGISTER" -f "$TARGET" >/dev/null 2>&1 || true
    fi
  else
    log_line "swap move staged->target failed; rolling back from $BACKUP"
    rm -rf -- "$TARGET" 2>/dev/null || true
    mv -- "$BACKUP" "$TARGET" 2>/dev/null || true
  fi
else
  log_line "swap move target->retired failed"
fi

if [ -n "$STAGING_ROOT" ] && [ "$STAGING_ROOT" != "$RETIRE_ROOT" ]; then
  rm -rf -- "$STAGING_ROOT" 2>/dev/null || true
fi

if [ "$NO_RELAUNCH" != "--no-relaunch" ]; then
  LAUNCHED=0
  for delay in 0.5 1 1 2 2 3 4; do
    if /usr/bin/open -n "$TARGET" >/dev/null 2>&1; then
      LAUNCHED=1
      log_line "relaunched via open -n"
      break
    fi
    sleep "$delay"
  done
  if [ "$LAUNCHED" -ne 1 ]; then
    EXEC_BIN="${TARGET}/Contents/MacOS/Huma"
    if [ -x "$EXEC_BIN" ]; then
      exec "$EXEC_BIN"
    fi
  fi
fi
"#;

#[cfg(target_os = "macos")]
pub fn macos_swap_helper_script() -> &'static str {
    MACOS_SWAP_HELPER_SCRIPT
}

/// Spawns the detached `/bin/sh` macOS atomic swap helper using `posix_spawn` with
/// `POSIX_SPAWN_SETSID | POSIX_SPAWN_CLOEXEC_DEFAULT` and a synchronous fd-3 `READY` pipe handshake.
#[cfg(target_os = "macos")]
pub fn spawn_macos_atomic_swap_helper(
    current_pid: u32,
    target_app_path: &Path,
    staged_payload_path: &Path,
    staging_root_path: &Path,
    log_path: &Path,
    relaunch: bool,
) -> IpcResult<i32> {
    use std::ffi::CString;

    // macOS POSIX_SPAWN constants from <spawn.h>
    const POSIX_SPAWN_CLOEXEC_DEFAULT: libc::c_short = 0x4000;
    const POSIX_SPAWN_SETSID: libc::c_short = 0x0400;

    let mut arg_strings = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        MACOS_SWAP_HELPER_SCRIPT.to_string(),
        "huma-self-update".to_string(),
        current_pid.to_string(),
        target_app_path.to_string_lossy().into_owned(),
        staged_payload_path.to_string_lossy().into_owned(),
        staging_root_path.to_string_lossy().into_owned(),
        log_path.to_string_lossy().into_owned(),
    ];
    if !relaunch {
        arg_strings.push("--no-relaunch".to_string());
    }

    let c_args: Vec<CString> = arg_strings
        .iter()
        .map(|s| CString::new(s.as_str()))
        .collect::<Result<_, _>>()
        .map_err(|_| IpcError::updater("SWAP_LAUNCH_FAILED", "Argument contained NUL byte"))?;
    let mut argv_ptrs: Vec<*mut libc::c_char> =
        c_args.iter().map(|s| s.as_ptr() as *mut libc::c_char).collect();
    argv_ptrs.push(std::ptr::null_mut());

    let env_strings: Vec<CString> = std::env::vars()
        .filter_map(|(k, v)| CString::new(format!("{k}={v}")).ok())
        .collect();
    let mut envp_ptrs: Vec<*mut libc::c_char> = env_strings
        .iter()
        .map(|s| s.as_ptr() as *mut libc::c_char)
        .collect();
    envp_ptrs.push(std::ptr::null_mut());

    let mut pipe_fds: [libc::c_int; 2] = [-1, -1];
    // SAFETY: Standard POSIX `pipe()`.
    if unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } != 0 {
        return Err(IpcError::updater("SWAP_LAUNCH_FAILED", "pipe() failed"));
    }
    let read_fd = pipe_fds[0];
    let mut write_fd = pipe_fds[1];

    let cleanup_fds = |r: libc::c_int, w: libc::c_int| {
        unsafe {
            if r >= 0 {
                libc::close(r);
            }
            if w >= 0 {
                libc::close(w);
            }
        }
    };

    unsafe {
        if libc::fcntl(read_fd, libc::F_SETFD, libc::FD_CLOEXEC) != 0
            || libc::fcntl(write_fd, libc::F_SETFD, libc::FD_CLOEXEC) != 0
        {
            cleanup_fds(read_fd, write_fd);
            return Err(IpcError::updater(
                "SWAP_LAUNCH_FAILED",
                "fcntl(FD_CLOEXEC) failed",
            ));
        }
        if write_fd <= 3 {
            let moved = libc::fcntl(write_fd, libc::F_DUPFD_CLOEXEC, 4);
            libc::close(write_fd);
            if moved < 4 {
                libc::close(read_fd);
                return Err(IpcError::updater(
                    "SWAP_LAUNCH_FAILED",
                    "fcntl(F_DUPFD_CLOEXEC) failed",
                ));
            }
            write_fd = moved;
        }
    }

    let mut attr: libc::posix_spawnattr_t = std::ptr::null_mut();
    let mut file_actions: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
    let dev_null = CString::new("/dev/null").unwrap();
    let bin_sh = CString::new("/bin/sh").unwrap();
    let mut child_pid: libc::pid_t = 0;

    let spawn_rc = unsafe {
        if libc::posix_spawnattr_init(&mut attr) != 0 {
            cleanup_fds(read_fd, write_fd);
            return Err(IpcError::updater(
                "SWAP_LAUNCH_FAILED",
                "posix_spawnattr_init failed",
            ));
        }
        let flags = POSIX_SPAWN_SETSID | POSIX_SPAWN_CLOEXEC_DEFAULT;
        if libc::posix_spawnattr_setflags(&mut attr, flags) != 0 {
            libc::posix_spawnattr_destroy(&mut attr);
            cleanup_fds(read_fd, write_fd);
            return Err(IpcError::updater(
                "SWAP_LAUNCH_FAILED",
                "posix_spawnattr_setflags failed",
            ));
        }
        if libc::posix_spawn_file_actions_init(&mut file_actions) != 0 {
            libc::posix_spawnattr_destroy(&mut attr);
            cleanup_fds(read_fd, write_fd);
            return Err(IpcError::updater(
                "SWAP_LAUNCH_FAILED",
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
        let _ = libc::posix_spawn_file_actions_adddup2(&mut file_actions, write_fd, 3);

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
        libc::close(write_fd);
        rc
    };

    if spawn_rc != 0 || child_pid <= 0 {
        unsafe {
            libc::close(read_fd);
        }
        return Err(IpcError::updater(
            "SWAP_LAUNCH_FAILED",
            format!("posix_spawn(/bin/sh) failed with errno {spawn_rc}"),
        ));
    }

    // Wait up to 3s for "READY\n" handshake over fd 3
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut ready_buf = Vec::new();
    let mut pfd = libc::pollfd {
        fd: read_fd,
        events: libc::POLLIN,
        revents: 0,
    };

    while Instant::now() < deadline {
        let remaining_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .max(1) as libc::c_int;
        let rc = unsafe { libc::poll(&mut pfd, 1, remaining_ms) };
        if rc < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if rc == 0 {
            break;
        }
        let mut chunk = [0u8; 64];
        let n = unsafe { libc::read(read_fd, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n > 0 {
            ready_buf.extend_from_slice(&chunk[..n as usize]);
            if String::from_utf8_lossy(&ready_buf).contains("READY") {
                unsafe {
                    libc::close(read_fd);
                }
                return Ok(child_pid);
            }
        } else {
            break;
        }
    }

    unsafe {
        libc::close(read_fd);
        libc::kill(child_pid, libc::SIGKILL);
        let mut status: libc::c_int = 0;
        libc::waitpid(child_pid, &mut status, 0);
    }

    Err(IpcError::updater(
        "SWAP_LAUNCH_FAILED",
        format!("Detached swap helper (pid {child_pid}) failed fd-3 READY handshake"),
    ))
}

// ---------------------------------------------------------------------------
// Streaming SHA-256 Helper
// ---------------------------------------------------------------------------

pub fn compute_file_sha256(path: &Path) -> IpcResult<String> {
    let mut file = File::open(path)
        .map_err(|e| IpcError::io(format!("Failed to open {} for SHA-256", path.display()), e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

// ---------------------------------------------------------------------------
// Staged Update Payload & Updater Manager
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum StagedUpdatePayload {
    #[cfg(target_os = "macos")]
    MacosBundle {
        target_app_path: PathBuf,
        staged_payload_path: PathBuf,
        staging_root_path: PathBuf,
    },
    #[cfg(target_os = "windows")]
    WindowsInstaller {
        installer_path: PathBuf,
    },
    #[cfg(target_os = "linux")]
    LinuxAppImage {
        target_appimage: PathBuf,
        staged_appimage: PathBuf,
    },
    #[allow(dead_code)]
    Unsupported,
}

#[derive(Debug, Clone)]
pub struct StagedUpdate {
    pub version: String,
    pub sha256: String,
    pub payload: StagedUpdatePayload,
}

#[derive(Debug, Clone)]
pub struct UpdatePreferences {
    pub auto_check: bool,
    pub check_interval_hours: u64,
    pub auto_download: bool,
    pub mirror: Option<String>,
    pub proxy: Option<String>,
    pub snoozed_until: Option<String>,
    pub skipped_version: Option<String>,
}

impl Default for UpdatePreferences {
    fn default() -> Self {
        Self {
            auto_check: true,
            check_interval_hours: 6,
            auto_download: true,
            mirror: None,
            proxy: None,
            snoozed_until: None,
            skipped_version: None,
        }
    }
}

impl UpdatePreferences {
    pub fn load(paths: &HumaPaths) -> Self {
        let val = read_update_config_value(paths);
        let mut prefs = Self::default();
        if let Some(obj) = val.as_object() {
            if let Some(v) = obj.get("autoCheck").and_then(Value::as_bool) {
                prefs.auto_check = v;
            }
            if let Some(h) = obj.get("checkIntervalHours").and_then(Value::as_u64) {
                if matches!(h, 1 | 6 | 24) {
                    prefs.check_interval_hours = h;
                }
            }
            if let Some(v) = obj.get("autoDownload").and_then(Value::as_bool) {
                prefs.auto_download = v;
            }
            prefs.mirror = obj
                .get("mirror")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            prefs.proxy = obj
                .get("proxy")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            prefs.snoozed_until = obj
                .get("snoozedUntil")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            prefs.skipped_version = obj
                .get("skippedVersion")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }
        prefs
    }

    pub fn is_snoozed(&self) -> bool {
        self.snoozed_until
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|dt| dt.with_timezone(&Utc) > Utc::now())
    }

    pub fn is_version_skipped(&self, version: &str) -> bool {
        self.skipped_version
            .as_deref()
            .filter(|s| is_valid_semver(s) && is_valid_semver(version))
            .is_some_and(|s| normalize_semver(s) == normalize_semver(version))
    }
}

struct UpdaterInner {
    state: DesktopUpdateState,
    latest_release: Option<ReleaseInfo>,
    staged: Option<StagedUpdate>,
    cancel_flag: Arc<AtomicBool>,
}

pub struct UpdaterManager {
    paths: HumaPaths,
    #[allow(dead_code)]
    resource_dir: Option<PathBuf>,
    current_version: String,
    repo: String,
    sync_service: Option<Arc<SyncService>>,
    inner: Mutex<UpdaterInner>,
}

impl UpdaterManager {
    pub fn new(paths: HumaPaths, resource_dir: Option<PathBuf>, current_version: String) -> Self {
        let prefs = UpdatePreferences::load(&paths);
        let (can_self_update, stuck_reason) = check_self_update_capability();
        let repo = std::env::var("HUMA_UPDATE_REPO")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s.contains('/'))
            .unwrap_or_else(|| DEFAULT_GITHUB_REPO.to_string());

        let state = DesktopUpdateState {
            phase: UpdatePhase::Idle,
            current_version: normalize_semver(&current_version),
            latest_version: None,
            tag_name: None,
            release_url: None,
            published_at: None,
            localized_notes: None,
            asset_size_bytes: None,
            bytes_downloaded: None,
            total_bytes: None,
            bytes_per_second: None,
            last_checked_at: None,
            snoozed_until: prefs.snoozed_until,
            skipped_version: prefs.skipped_version,
            can_self_update,
            stuck_reason,
            error: None,
            stacked_count: 0,
            first_new_version: None,
            aggregated_sections: Vec::new(),
        };

        Self {
            paths,
            resource_dir,
            current_version: normalize_semver(&current_version),
            repo,
            sync_service: None,
            inner: Mutex::new(UpdaterInner {
                state,
                latest_release: None,
                staged: None,
                cancel_flag: Arc::new(AtomicBool::new(false)),
            }),
        }
    }

    pub fn with_sync_service(mut self, sync_service: Arc<SyncService>) -> Self {
        self.sync_service = Some(sync_service);
        self
    }

    pub async fn get_state(&self) -> DesktopUpdateState {
        let prefs = UpdatePreferences::load(&self.paths);
        let mut guard = self.inner.lock().await;
        guard.state.snoozed_until = prefs.snoozed_until;
        guard.state.skipped_version = prefs.skipped_version;
        guard.state.clone()
    }

    #[cfg(test)]
    pub async fn force_can_self_update_for_test(&self) {
        let mut guard = self.inner.lock().await;
        guard.state.can_self_update = true;
        guard.state.stuck_reason = None;
    }

    pub async fn has_staged_update(&self) -> bool {
        let guard = self.inner.lock().await;
        guard.staged.is_some() && guard.state.phase == UpdatePhase::ReadyToRestart
    }

    pub async fn snooze(&self, days: u64) -> IpcResult<DesktopUpdateState> {
        let clamped_days = days.clamp(1, 30) as i64;
        let until = (Utc::now() + ChronoDuration::days(clamped_days))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let mut updates = Map::new();
        updates.insert("snoozedUntil".to_string(), Value::String(until.clone()));
        merge_update_config_fields(&self.paths, updates)?;

        let mut guard = self.inner.lock().await;
        guard.state.snoozed_until = Some(until);
        Ok(guard.state.clone())
    }

    pub async fn skip_version(&self, version: Option<String>) -> IpcResult<DesktopUpdateState> {
        let normalized = version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|v| {
                if !is_valid_semver(v) {
                    return Err(IpcError::invalid_input(format!(
                        "Invalid version to skip: \"{v}\""
                    )));
                }
                Ok(normalize_semver(v))
            })
            .transpose()?;

        let mut updates = Map::new();
        updates.insert(
            "skippedVersion".to_string(),
            normalized
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        merge_update_config_fields(&self.paths, updates)?;

        let mut guard = self.inner.lock().await;
        guard.state.skipped_version = normalized;
        Ok(guard.state.clone())
    }

    pub async fn cancel_download(&self) -> DesktopUpdateState {
        let mut guard = self.inner.lock().await;
        guard.cancel_flag.store(true, AtomicOrdering::SeqCst);
        if matches!(
            guard.state.phase,
            UpdatePhase::Downloading
                | UpdatePhase::Reconnecting
                | UpdatePhase::Verifying
                | UpdatePhase::Unpacking
        ) {
            guard.state.phase = if guard.latest_release.is_some() {
                UpdatePhase::Available
            } else {
                UpdatePhase::Idle
            };
            guard.state.bytes_downloaded = None;
            guard.state.bytes_per_second = None;
            guard.state.error = None;
        }
        guard.state.clone()
    }

    /// Checks for updates from canonical GitHub `latest.json` (fallback to GitHub Releases API)
    /// and aggregates multi-version changelog bullets across all intermediate versions.
    pub async fn check_for_updates<F>(
        &self,
        _manual: bool,
        emit: F,
    ) -> IpcResult<DesktopUpdateState>
    where
        F: Fn(&DesktopUpdateState) + Send + Sync,
    {
        let prefs = UpdatePreferences::load(&self.paths);
        let (locale, _) = resolve_effective_locale(&self.paths);

        {
            let mut guard = self.inner.lock().await;
            if matches!(
                guard.state.phase,
                UpdatePhase::Downloading
                    | UpdatePhase::Reconnecting
                    | UpdatePhase::Verifying
                    | UpdatePhase::Unpacking
                    | UpdatePhase::ReadyToRestart
            ) {
                return Ok(guard.state.clone());
            }
            guard.state.phase = UpdatePhase::Checking;
            guard.state.error = None;
            guard.state.snoozed_until = prefs.snoozed_until.clone();
            guard.state.skipped_version = prefs.skipped_version.clone();
            emit(&guard.state);
        }

        let allow_loopback = std::env::var("HUMA_UPDATE_ALLOW_LOOPBACK").is_ok();
        let client = match build_updater_http_client(prefs.proxy.as_deref()) {
            Ok(c) => c,
            Err(err) => {
                let mut guard = self.inner.lock().await;
                guard.state.phase = UpdatePhase::Error;
                guard.state.error = Some(err.message.clone());
                emit(&guard.state);
                return Err(err);
            }
        };

        let fetch_result = self
            .fetch_release_dual_feed(&client, allow_loopback)
            .await;

        let mut release = match fetch_result {
            Ok(r) => r,
            Err(err) => {
                let mut guard = self.inner.lock().await;
                guard.state.phase = UpdatePhase::Error;
                guard.state.last_checked_at = Some(now_iso_string());
                guard.state.error = Some(err.message.clone());
                emit(&guard.state);
                return Ok(guard.state.clone());
            }
        };

        let has_update = is_version_newer(&release.version, &self.current_version);

        // If `recentReleases` is absent from `latest.json` and an update is available,
        // dynamically fetch GitHub `/releases?per_page=30` to populate multi-version notes!
        if has_update && release.recent_releases.is_empty() {
            if let Ok(fetched_recent) = self
                .fetch_recent_releases_from_github_api(&client, allow_loopback)
                .await
            {
                release.recent_releases = fetched_recent;
            }
        }

        let aggregated = aggregate_multi_version_changelog(
            &release.recent_releases,
            Some((&release.tag, &release.notes, &release.notes_by_locale)),
            &self.current_version,
            &release.version,
            &locale,
        );

        let target_asset_name = resolve_platform_asset_name();
        let asset_size = release
            .assets
            .iter()
            .find(|a| a.name == target_asset_name)
            .map(|a| a.size)
            .filter(|&s| s > 0);

        let mut guard = self.inner.lock().await;
        guard.state.last_checked_at = Some(now_iso_string());
        guard.state.latest_version = Some(release.version.clone());
        guard.state.tag_name = Some(release.tag.clone());
        guard.state.release_url = Some(release.release_url.clone());
        guard.state.published_at = release.published_at.clone();
        guard.state.localized_notes = Some(aggregated.localized_notes);
        guard.state.asset_size_bytes = asset_size;
        guard.state.stacked_count = aggregated.stacked_count;
        guard.state.first_new_version = aggregated.first_new_version;
        guard.state.aggregated_sections = aggregated.sections;
        guard.state.error = None;

        if has_update {
            // Preserve ReadyToRestart if this exact version is already staged
            let already_staged_same = guard
                .staged
                .as_ref()
                .is_some_and(|s| normalize_semver(&s.version) == normalize_semver(&release.version));
            guard.state.phase = if already_staged_same {
                UpdatePhase::ReadyToRestart
            } else {
                UpdatePhase::Available
            };
            guard.latest_release = Some(release);
        } else {
            guard.state.phase = UpdatePhase::UpToDate;
            guard.latest_release = Some(release);
        }

        emit(&guard.state);
        Ok(guard.state.clone())
    }

    async fn fetch_release_dual_feed(
        &self,
        client: &Client,
        allow_loopback: bool,
    ) -> IpcResult<ReleaseInfo> {
        let mut headers = HeaderMap::new();
        headers.insert(
            USER_AGENT,
            HeaderValue::from_str(&format!("Huma/{}", self.current_version))
                .unwrap_or_else(|_| HeaderValue::from_static("Huma/0.3.0")),
        );
        headers.insert("Accept", HeaderValue::from_static("application/json"));

        // 1. Canonical GitHub latest.json (NEVER through mirror!)
        let manifest_url_str = std::env::var("HUMA_UPDATE_MANIFEST_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                format!(
                    "https://github.com/{}/releases/latest/download/latest.json",
                    self.repo
                )
            });

        if let Ok(manifest_url) = validate_updater_url(&manifest_url_str, "latest.json", allow_loopback)
        {
            if let Ok((bytes, status, final_url)) = fetch_bounded_bytes(
                client,
                manifest_url,
                &headers,
                "latest.json",
                MAX_METADATA_BYTES,
                allow_loopback,
                true,
            )
            .await
            {
                if status.is_success() {
                    if let Ok(parsed) = parse_latest_manifest_json(
                        &bytes,
                        &self.repo,
                        &final_url,
                        allow_loopback,
                    ) {
                        return Ok(parsed);
                    }
                }
            }
        }

        // 2. Fallback to canonical GitHub Releases API
        let api_base = std::env::var("HUMA_UPDATE_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "https://api.github.com".to_string());
        let api_url_str = format!(
            "{}/repos/{}/releases/latest",
            api_base.trim_end_matches('/'),
            self.repo
        );
        let api_url = validate_updater_url(&api_url_str, "GitHub Releases API", allow_loopback)?;

        let mut api_headers = headers.clone();
        api_headers.insert(
            "Accept",
            HeaderValue::from_static("application/vnd.github+json"),
        );
        if let Ok(token) = std::env::var("HUMA_GITHUB_TOKEN").or_else(|_| std::env::var("GITHUB_TOKEN"))
        {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {trimmed}")) {
                    api_headers.insert(AUTHORIZATION, hv);
                }
            }
        }

        let (bytes, status, _) = fetch_bounded_bytes(
            client,
            api_url,
            &api_headers,
            "GitHub Releases API",
            MAX_METADATA_BYTES,
            allow_loopback,
            true,
        )
        .await?;

        if !status.is_success() {
            return Err(IpcError::updater(
                "HTTP_ERROR",
                format!("GitHub Releases API returned HTTP {}", status.as_u16()),
            ));
        }

        let payload: Value = serde_json::from_slice(&bytes)?;
        let tag = payload
            .get("tag_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| is_valid_semver(s))
            .ok_or_else(|| IpcError::updater("INVALID_METADATA", "GitHub release missing valid tag_name"))?
            .to_string();
        let version = normalize_semver(&tag);
        let name = payload
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&tag)
            .to_string();
        let body = payload
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let published_at = payload
            .get("published_at")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let release_url = payload
            .get("html_url")
            .and_then(Value::as_str)
            .filter(|s| validate_updater_url(s, "releaseUrl", allow_loopback).is_ok())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("https://github.com/{}/releases/tag/{tag}", self.repo));

        let mut assets = Vec::new();
        if let Some(arr) = payload.get("assets").and_then(Value::as_array) {
            for item in arr {
                let Some(a_name) = item.get("name").and_then(Value::as_str).map(str::trim) else {
                    continue;
                };
                let Some(a_url) = item
                    .get("browser_download_url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                else {
                    continue;
                };
                if validate_manifest_asset_url(a_url, a_name, allow_loopback).is_err() {
                    continue;
                }
                assets.push(ReleaseAsset {
                    name: a_name.to_string(),
                    download_url: a_url.to_string(),
                    size: item.get("size").and_then(Value::as_u64).unwrap_or(0),
                    manifest_sha256: None,
                });
            }
        }

        Ok(ReleaseInfo {
            version,
            tag,
            name,
            published_at,
            release_url,
            notes: body,
            notes_by_locale: HashMap::new(),
            checksums_file: UNIFIED_CHECKSUMS_FILENAME.to_string(),
            assets,
            recent_releases: Vec::new(),
        })
    }

    async fn fetch_recent_releases_from_github_api(
        &self,
        client: &Client,
        allow_loopback: bool,
    ) -> IpcResult<Vec<RecentReleaseEntry>> {
        let api_base = std::env::var("HUMA_UPDATE_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "https://api.github.com".to_string());
        let url_str = format!(
            "{}/repos/{}/releases?per_page=30",
            api_base.trim_end_matches('/'),
            self.repo
        );
        let url = validate_updater_url(&url_str, "GitHub Releases list", allow_loopback)?;
        let mut headers = HeaderMap::new();
        headers.insert(
            USER_AGENT,
            HeaderValue::from_str(&format!("Huma/{}", self.current_version))
                .unwrap_or_else(|_| HeaderValue::from_static("Huma/0.3.0")),
        );
        headers.insert(
            "Accept",
            HeaderValue::from_static("application/vnd.github+json"),
        );

        let (bytes, status, _) = fetch_bounded_bytes(
            client,
            url,
            &headers,
            "GitHub Releases list",
            MAX_METADATA_BYTES,
            allow_loopback,
            true,
        )
        .await?;
        if !status.is_success() {
            return Ok(Vec::new());
        }
        let arr: Vec<Value> = serde_json::from_slice(&bytes).unwrap_or_default();
        let mut out = Vec::new();
        for item in arr {
            if item.get("draft").and_then(Value::as_bool) == Some(true)
                || item.get("prerelease").and_then(Value::as_bool) == Some(true)
            {
                continue;
            }
            let Some(tag) = item
                .get("tag_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| is_valid_semver(s))
            else {
                continue;
            };
            let body = item
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let date = item
                .get("published_at")
                .and_then(Value::as_str)
                .map(|s| s.chars().take(10).collect());
            out.push(RecentReleaseEntry {
                version: normalize_semver(tag),
                tag: Some(tag.to_string()),
                date,
                notes: Some(body),
                notes_by_locale: None,
            });
        }
        Ok(out)
    }

    async fn fetch_expected_sha256_canonical(
        &self,
        client: &Client,
        release: &ReleaseInfo,
        target_asset_name: &str,
        allow_loopback: bool,
    ) -> IpcResult<String> {
        // Security invariant: NEVER route SHA256SUMS through third-party mirrors!
        let mut candidates: Vec<&ReleaseAsset> = Vec::new();
        for name in [
            release.checksums_file.as_str(),
            UNIFIED_CHECKSUMS_FILENAME,
            LEGACY_MACOS_CHECKSUMS_FILENAME,
        ] {
            if let Some(a) = release.assets.iter().find(|a| a.name == name) {
                if !candidates.iter().any(|c| c.name == a.name) {
                    candidates.push(a);
                }
            }
        }

        if candidates.is_empty() {
            return Err(IpcError::updater(
                "MISSING_CHECKSUMS",
                "Release is missing canonical SHA256SUMS manifest; update aborted for safety.",
            ));
        }

        let mut headers = HeaderMap::new();
        headers.insert(
            USER_AGENT,
            HeaderValue::from_str(&format!("Huma/{}", self.current_version))
                .unwrap_or_else(|_| HeaderValue::from_static("Huma/0.3.0")),
        );

        let mut last_err: Option<IpcError> = None;
        for cand in candidates {
            let direct_url =
                validate_manifest_asset_url(&cand.download_url, &cand.name, allow_loopback)?;
            match fetch_bounded_bytes(
                client,
                direct_url,
                &headers,
                &cand.name,
                MAX_CHECKSUMS_BYTES,
                allow_loopback,
                true,
            )
            .await
            {
                Ok((bytes, status, _)) if status.is_success() => {
                    let text = String::from_utf8_lossy(&bytes);
                    let sums = parse_sha256_sums(&text);
                    if let Some(expected) = sums.get(target_asset_name) {
                        // Defense-in-depth: if latest.json also carried sha256, both must agree
                        if let Some(asset) = release.assets.iter().find(|a| a.name == target_asset_name) {
                            if let Some(ref m_sha) = asset.manifest_sha256 {
                                if m_sha != expected {
                                    return Err(IpcError::updater(
                                        "CHECKSUM_MISMATCH",
                                        "Mismatch between latest.json sha256 and canonical SHA256SUMS; update aborted.",
                                    ));
                                }
                            }
                        }
                        return Ok(expected.clone());
                    }
                    last_err = Some(IpcError::updater(
                        "MISSING_CHECKSUM_ENTRY",
                        format!("SHA256SUMS does not contain an entry for \"{target_asset_name}\"."),
                    ));
                }
                Ok((_, status, _)) => {
                    last_err = Some(IpcError::updater(
                        "HTTP_ERROR",
                        format!("Fetching {} returned HTTP {}", cand.name, status.as_u16()),
                    ));
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| {
            IpcError::updater(
                "MISSING_CHECKSUM_ENTRY",
                format!("No SHA-256 checksum found for \"{target_asset_name}\"."),
            )
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_with_resilient_resume<F>(
        &self,
        client: &Client,
        candidate_urls: &[(Url, bool)],
        dest_path: &Path,
        expected_total_hint: Option<u64>,
        cancel_flag: &Arc<AtomicBool>,
        allow_loopback: bool,
        emit_progress: &F,
    ) -> IpcResult<usize>
    where
        F: Fn(UpdatePhase, u64, Option<u64>, f64) + Send + Sync,
    {
        let part_path = dest_path.with_extension("part");
        let backoffs = [1u64, 2, 4, 8];
        let mut speed_tracker = RollingSpeedTracker::new(3);
        let mut last_err = IpcError::updater("DOWNLOAD_FAILED", "Download failed");

        let mut base_headers = HeaderMap::new();
        base_headers.insert(
            USER_AGENT,
            HeaderValue::from_str(&format!("Huma/{}", self.current_version))
                .unwrap_or_else(|_| HeaderValue::from_static("Huma/0.3.0")),
        );

        for (cand_idx, (cand_url, require_canonical_github)) in candidate_urls.iter().enumerate() {
            if cand_idx > 0 {
                let _ = fs::remove_file(&part_path);
                speed_tracker.reset();
            }

            let mut attempt = 0usize;
            let mut range_reset_used = false;
            while attempt <= MAX_DOWNLOAD_RETRIES {
                if cancel_flag.load(AtomicOrdering::SeqCst) {
                    let _ = fs::remove_file(&part_path);
                    return Err(IpcError::updater("CANCELLED", "Update download cancelled."));
                }

                let mut offset = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
                let mut req_headers = base_headers.clone();
                if offset > 0 {
                    if let Ok(hv) = HeaderValue::from_str(&format!("bytes={offset}-")) {
                        req_headers.insert(RANGE, hv);
                    }
                }

                let resp_res = send_safe_get(
                    client,
                    cand_url.clone(),
                    &req_headers,
                    "update package",
                    allow_loopback,
                    *require_canonical_github,
                )
                .await;

                let (resp, _) = match resp_res {
                    Ok(ok) => ok,
                    Err(e) => {
                        last_err = e;
                        if attempt < MAX_DOWNLOAD_RETRIES {
                            emit_progress(
                                UpdatePhase::Reconnecting,
                                offset,
                                expected_total_hint,
                                0.0,
                            );
                            let delay = backoffs[attempt.min(backoffs.len() - 1)];
                            tokio::time::sleep(Duration::from_secs(delay)).await;
                            attempt += 1;
                            continue;
                        }
                        break;
                    }
                };

                let status = resp.status();
                if status == StatusCode::RANGE_NOT_SATISFIABLE {
                    let _ = fs::remove_file(&part_path);
                    speed_tracker.reset();
                    if !range_reset_used {
                        range_reset_used = true;
                        continue;
                    }
                    last_err = IpcError::updater(
                        "RANGE_ERROR",
                        "Server returned HTTP 416 Range Not Satisfiable.",
                    );
                    break;
                }

                let (mut file, total_bytes) = if status == StatusCode::PARTIAL_CONTENT {
                    let cr_header = resp
                        .headers()
                        .get("content-range")
                        .and_then(|v| v.to_str().ok());
                    let Some((start, _end, total)) = parse_content_range(cr_header) else {
                        let _ = fs::remove_file(&part_path);
                        speed_tracker.reset();
                        if !range_reset_used {
                            range_reset_used = true;
                            continue;
                        }
                        last_err = IpcError::updater(
                            "RANGE_ERROR",
                            "Server returned invalid 206 Content-Range header.",
                        );
                        break;
                    };
                    if start != offset {
                        let _ = fs::remove_file(&part_path);
                        speed_tracker.reset();
                        if !range_reset_used {
                            range_reset_used = true;
                            continue;
                        }
                        last_err = IpcError::updater(
                            "RANGE_ERROR",
                            format!(
                                "Server 206 Content-Range start ({start}) did not match requested offset ({offset})."
                            ),
                        );
                        break;
                    }
                    let mut f = OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(false)
                        .open(&part_path)?;
                    f.seek(SeekFrom::Start(offset))?;
                    (f, total.or(expected_total_hint))
                } else if status.is_success() {
                    // Server ignored Range or fresh start -> write from byte 0
                    offset = 0;
                    speed_tracker.reset();
                    let content_len = resp.content_length();
                    let f = OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .open(&part_path)?;
                    (f, content_len.or(expected_total_hint))
                } else {
                    last_err = IpcError::updater(
                        "HTTP_ERROR",
                        format!("Download server returned HTTP {}", status.as_u16()),
                    );
                    if (status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS)
                        && attempt < MAX_DOWNLOAD_RETRIES
                    {
                        emit_progress(UpdatePhase::Reconnecting, offset, expected_total_hint, 0.0);
                        let delay = backoffs[attempt.min(backoffs.len() - 1)];
                        tokio::time::sleep(Duration::from_secs(delay)).await;
                        attempt += 1;
                        continue;
                    }
                    break;
                };

                let mut stream = resp.bytes_stream();
                let mut downloaded = offset;
                let mut last_emit = Instant::now()
                    .checked_sub(Duration::from_millis(200))
                    .unwrap_or_else(Instant::now);
                let mut stream_err: Option<IpcError> = None;

                loop {
                    if cancel_flag.load(AtomicOrdering::SeqCst) {
                        let _ = fs::remove_file(&part_path);
                        return Err(IpcError::updater("CANCELLED", "Update download cancelled."));
                    }

                    let next_item = tokio::time::timeout(
                        Duration::from_secs(IDLE_STALL_TIMEOUT_SECS),
                        stream.next(),
                    )
                    .await;

                    match next_item {
                        Err(_) => {
                            stream_err = Some(IpcError::updater(
                                "DOWNLOAD_STALLED",
                                format!(
                                    "Download stalled for {IDLE_STALL_TIMEOUT_SECS}s without receiving data."
                                ),
                            ));
                            break;
                        }
                        Ok(None) => break,
                        Ok(Some(Err(e))) => {
                            stream_err = Some(IpcError::with_detail(
                                "NETWORK_ERROR",
                                "Download stream interrupted",
                                e.to_string(),
                            ));
                            break;
                        }
                        Ok(Some(Ok(chunk))) => {
                            file.write_all(&chunk)?;
                            downloaded += chunk.len() as u64;
                            let now = Instant::now();
                            let bps = speed_tracker.record(now, downloaded);
                            // Throttle UI events to ~10 Hz
                            if now.duration_since(last_emit) >= Duration::from_millis(100) {
                                last_emit = now;
                                emit_progress(UpdatePhase::Downloading, downloaded, total_bytes, bps);
                            }
                        }
                    }
                }

                let _ = file.flush();
                drop(file);

                if let Some(err) = stream_err {
                    last_err = err;
                    if attempt < MAX_DOWNLOAD_RETRIES {
                        emit_progress(UpdatePhase::Reconnecting, downloaded, total_bytes, 0.0);
                        let delay = backoffs[attempt.min(backoffs.len() - 1)];
                        tokio::time::sleep(Duration::from_secs(delay)).await;
                        attempt += 1;
                        continue;
                    }
                    break;
                }

                if downloaded == 0 {
                    let _ = fs::remove_file(&part_path);
                    last_err = IpcError::updater("EMPTY_DOWNLOAD", "Downloaded update file is empty.");
                    break;
                }

                emit_progress(UpdatePhase::Downloading, downloaded, total_bytes, 0.0);
                if dest_path.exists() {
                    let _ = fs::remove_file(dest_path);
                }
                fs::rename(&part_path, dest_path)?;
                return Ok(cand_idx);
            }
        }

        let _ = fs::remove_file(&part_path);
        Err(last_err)
    }

    /// Downloads, verifies SHA-256 fail-closed (with mirror -> direct GitHub failover),
    /// and stages the update package cleanly for atomic installation.
    pub async fn download_and_stage<F>(&self, emit: F) -> IpcResult<DesktopUpdateState>
    where
        F: Fn(&DesktopUpdateState) + Send + Sync + Clone + 'static,
    {
        let prefs = UpdatePreferences::load(&self.paths);
        let allow_loopback = std::env::var("HUMA_UPDATE_ALLOW_LOOPBACK").is_ok();

        let (release, cancel_flag) = {
            let mut guard = self.inner.lock().await;
            if guard.state.phase == UpdatePhase::ReadyToRestart && guard.staged.is_some() {
                return Ok(guard.state.clone());
            }
            if !guard.state.can_self_update {
                let reason = guard
                    .state
                    .stuck_reason
                    .clone()
                    .unwrap_or_else(|| "In-app self-update is unavailable in this install mode.".to_string());
                return Err(IpcError::updater("NOT_UPDATABLE_IN_PLACE", reason));
            }
            let Some(rel) = guard.latest_release.clone() else {
                return Err(IpcError::updater(
                    "NO_UPDATE",
                    "No update available. Run check for updates first.",
                ));
            };
            if !is_version_newer(&rel.version, &self.current_version) {
                return Err(IpcError::updater(
                    "UP_TO_DATE",
                    format!("Already on latest version v{}.", self.current_version),
                ));
            }
            let flag = Arc::new(AtomicBool::new(false));
            guard.cancel_flag = flag.clone();
            guard.state.phase = UpdatePhase::Downloading;
            guard.state.bytes_downloaded = Some(0);
            guard.state.total_bytes = guard.state.asset_size_bytes;
            guard.state.bytes_per_second = Some(0.0);
            guard.state.error = None;
            emit(&guard.state);
            (rel, flag)
        };

        // Funnel ALL post-Downloading errors (except explicit user CANCELLED) through
        // `set_error_state` so the updater state machine can NEVER wedge in Downloading/Verifying.
        match self
            .download_and_stage_inner(&release, &prefs, allow_loopback, &cancel_flag, &emit)
            .await
        {
            Ok(state) => Ok(state),
            Err(err) => {
                if err.code != "CANCELLED" {
                    self.set_error_state(&err.message, &emit).await;
                }
                Err(err)
            }
        }
    }

    async fn download_and_stage_inner<F>(
        &self,
        release: &ReleaseInfo,
        prefs: &UpdatePreferences,
        allow_loopback: bool,
        cancel_flag: &Arc<AtomicBool>,
        emit: &F,
    ) -> IpcResult<DesktopUpdateState>
    where
        F: Fn(&DesktopUpdateState) + Send + Sync,
    {
        struct WorkDirCleanup(Option<PathBuf>);
        impl WorkDirCleanup {
            fn new(dir: PathBuf) -> Self {
                Self(Some(dir))
            }
            fn disarm(&mut self) {
                self.0 = None;
            }
        }
        impl Drop for WorkDirCleanup {
            fn drop(&mut self) {
                if let Some(dir) = self.0.take() {
                    let _ = fs::remove_dir_all(&dir);
                }
            }
        }

        let target_asset_name = resolve_platform_asset_name();
        let asset = release
            .assets
            .iter()
            .find(|a| a.name == target_asset_name)
            .cloned()
            .ok_or_else(|| {
                IpcError::updater(
                    "MISSING_ARCH_ASSET",
                    format!(
                        "Release {} does not include asset \"{target_asset_name}\".",
                        release.tag
                    ),
                )
            })?;

        let client = build_updater_http_client(prefs.proxy.as_deref())?;

        // 1. Fetch canonical SHA256SUMS directly from GitHub (NEVER via mirror!)
        let expected_sha256 = self
            .fetch_expected_sha256_canonical(&client, release, &target_asset_name, allow_loopback)
            .await?;

        // 2. Build candidate download URLs: optional mirror FIRST, canonical direct GitHub failover SECOND
        let direct_url =
            validate_manifest_asset_url(&asset.download_url, &asset.name, allow_loopback)?;
        let mut candidates: Vec<(Url, bool)> = Vec::new();
        if let Some(mirrored) =
            apply_mirror_prefix(direct_url.as_str(), prefs.mirror.as_deref(), allow_loopback)
        {
            candidates.push((mirrored, false));
        }
        candidates.push((direct_url.clone(), true));

        // 3. Prepare staging work directory (auto-cleaned on ANY early error via RAII guard!)
        let work_dir = self.create_work_dir()?;
        let mut work_dir_guard = WorkDirCleanup::new(work_dir.clone());
        let downloaded_path = work_dir.join(&target_asset_name);
        let expected_size = (asset.size > 0).then_some(asset.size);

        // Progress reporter callback using try_lock to keep stream hot path non-blocking
        let emit_progress = |phase: UpdatePhase, downloaded: u64, total: Option<u64>, bps: f64| {
            if let Ok(mut guard) = self.inner.try_lock() {
                guard.state.phase = phase;
                guard.state.bytes_downloaded = Some(downloaded);
                if total.is_some() {
                    guard.state.total_bytes = total;
                }
                guard.state.bytes_per_second = Some(bps);
                emit(&guard.state);
            }
        };

        let winning_idx = self
            .download_with_resilient_resume(
                &client,
                &candidates,
                &downloaded_path,
                expected_size,
                cancel_flag,
                allow_loopback,
                &emit_progress,
            )
            .await?;

        // 4. Fail-closed streaming SHA-256 verification (auto failover to direct GitHub if mirror mismatched!)
        {
            let mut guard = self.inner.lock().await;
            guard.state.phase = UpdatePhase::Verifying;
            guard.state.bytes_per_second = Some(0.0);
            emit(&guard.state);
        }

        let path_for_hash = downloaded_path.clone();
        let mut actual_sha = tokio::task::spawn_blocking(move || compute_file_sha256(&path_for_hash))
            .await
            .map_err(|e| IpcError::internal(format!("Hash task failed: {e}")))??;

        if actual_sha != expected_sha256 && winning_idx < candidates.len() - 1 {
            // Mirror served corrupt bytes -> retry cleanly from canonical direct GitHub!
            let _ = fs::remove_file(&downloaded_path);
            let _ = self
                .download_with_resilient_resume(
                    &client,
                    &[(direct_url, true)],
                    &downloaded_path,
                    expected_size,
                    cancel_flag,
                    allow_loopback,
                    &emit_progress,
                )
                .await?;

            let path_for_rehash = downloaded_path.clone();
            actual_sha =
                tokio::task::spawn_blocking(move || compute_file_sha256(&path_for_rehash))
                    .await
                    .map_err(|e| IpcError::internal(format!("Hash task failed: {e}")))??;
        }

        if actual_sha != expected_sha256 {
            return Err(IpcError::updater(
                "CHECKSUM_MISMATCH",
                format!(
                    "SHA-256 verification failed (expected {}…, got {}…). Update aborted.",
                    &expected_sha256[..12],
                    &actual_sha[..12]
                ),
            ));
        }

        // 5. Platform-specific unpacking & staging
        {
            let mut guard = self.inner.lock().await;
            guard.state.phase = UpdatePhase::Unpacking;
            emit(&guard.state);
        }

        let staged = self
            .stage_verified_artifact(&downloaded_path, &work_dir, &release.version, &actual_sha)
            .await?;

        // Disarm RAII cleanup only after staging has taken ownership of or cleaned work_dir
        work_dir_guard.disarm();

        let mut guard = self.inner.lock().await;
        guard.staged = Some(staged);
        guard.state.phase = UpdatePhase::ReadyToRestart;
        guard.state.error = None;
        guard.state.bytes_per_second = None;
        emit(&guard.state);
        Ok(guard.state.clone())
    }

    async fn set_error_state<F>(&self, message: &str, emit: &F)
    where
        F: Fn(&DesktopUpdateState),
    {
        let mut guard = self.inner.lock().await;
        guard.state.phase = UpdatePhase::Error;
        guard.state.error = Some(message.to_string());
        guard.state.bytes_per_second = None;
        emit(&guard.state);
    }

    fn create_work_dir(&self) -> IpcResult<PathBuf> {
        #[cfg(target_os = "macos")]
        let base = {
            let target_app = resolve_current_macos_app_bundle()
                .map_err(|reason| IpcError::updater("NOT_UPDATABLE_IN_PLACE", reason))?;
            let parent = target_app
                .parent()
                .ok_or_else(|| IpcError::updater("STAGING_ERROR", "Missing app parent dir"))?;
            let root = parent.join(STAGING_DIR_NAME);
            fs::create_dir_all(&root)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&root, fs::Permissions::from_mode(0o700));
            }
            root
        };
        #[cfg(not(target_os = "macos"))]
        let base = std::env::temp_dir().join("huma-desktop-update");

        let work = base.join(format!(
            "stage-{}-{}",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&work)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&work, fs::Permissions::from_mode(0o700));
        }
        Ok(work)
    }

    async fn stage_verified_artifact(
        &self,
        downloaded_path: &Path,
        work_dir: &Path,
        expected_version: &str,
        sha256: &str,
    ) -> IpcResult<StagedUpdate> {
        let dl = downloaded_path.to_path_buf();
        let wd = work_dir.to_path_buf();
        let ver = expected_version.to_string();
        let sha = sha256.to_string();

        tokio::task::spawn_blocking(move || -> IpcResult<StagedUpdate> {
            #[cfg(target_os = "macos")]
            {
                let target_app = resolve_current_macos_app_bundle()
                    .map_err(|reason| IpcError::updater("NOT_UPDATABLE_IN_PLACE", reason))?;
                let update_root = target_app
                    .parent()
                    .ok_or_else(|| IpcError::updater("STAGING_ERROR", "Missing parent dir"))?
                    .join(STAGING_DIR_NAME);
                let extract_dir = wd.join("extracted");
                fs::create_dir_all(&extract_dir)?;

                let ditto = std::process::Command::new("/usr/bin/ditto")
                    .arg("-xk")
                    .arg(&dl)
                    .arg(&extract_dir)
                    .output()
                    .map_err(|e| {
                        IpcError::with_detail("EXTRACTION_FAILED", "Failed to run ditto", e.to_string())
                    })?;
                if !ditto.status.success() {
                    let _ = fs::remove_dir_all(&wd);
                    return Err(IpcError::with_detail(
                        "EXTRACTION_FAILED",
                        "Failed to unpack macOS update zip",
                        String::from_utf8_lossy(&ditto.stderr).trim(),
                    ));
                }

                let extracted_app = extract_dir.join("Huma.app");
                validate_staged_macos_bundle(&extracted_app, &ver, true)?;

                // Strip quarantine attribute best-effort
                if Path::new("/usr/bin/xattr").is_file() {
                    let _ = std::process::Command::new("/usr/bin/xattr")
                        .args(["-dr", "com.apple.quarantine"])
                        .arg(&extracted_app)
                        .output();
                }

                // Stage to non-.app `<parent>/.huma-update/payload` & unregister from LaunchServices
                let payload_path = update_root.join(STAGED_PAYLOAD_NAME);
                if payload_path.exists() {
                    let _ = fs::remove_dir_all(&payload_path);
                }
                fs::rename(&extracted_app, &payload_path)?;
                let _ = fs::remove_dir_all(&wd);

                let lsregister = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";
                if Path::new(lsregister).is_file() {
                    let _ = std::process::Command::new(lsregister)
                        .arg("-u")
                        .arg(&update_root)
                        .output();
                }

                Ok(StagedUpdate {
                    version: ver,
                    sha256: sha,
                    payload: StagedUpdatePayload::MacosBundle {
                        target_app_path: target_app,
                        staged_payload_path: payload_path,
                        staging_root_path: update_root,
                    },
                })
            }

            #[cfg(target_os = "windows")]
            {
                let _ = wd;
                Ok(StagedUpdate {
                    version: ver,
                    sha256: sha,
                    payload: StagedUpdatePayload::WindowsInstaller {
                        installer_path: dl,
                    },
                })
            }

            #[cfg(target_os = "linux")]
            {
                use std::os::unix::fs::PermissionsExt;
                let target_raw = std::env::var("APPIMAGE").map_err(|_| {
                    IpcError::updater(
                        "NOT_UPDATABLE_IN_PLACE",
                        "APPIMAGE environment variable is not set.",
                    )
                })?;
                let target_appimage = PathBuf::from(target_raw.trim());
                let parent = target_appimage
                    .parent()
                    .ok_or_else(|| IpcError::updater("STAGING_ERROR", "Missing AppImage parent"))?;
                let staged_appimage = parent.join(format!(
                    ".huma-update-{}.AppImage",
                    Uuid::new_v4().simple()
                ));
                fs::copy(&dl, &staged_appimage)?;
                fs::set_permissions(&staged_appimage, fs::Permissions::from_mode(0o755))?;
                let _ = fs::remove_dir_all(&wd);
                Ok(StagedUpdate {
                    version: ver,
                    sha256: sha,
                    payload: StagedUpdatePayload::LinuxAppImage {
                        target_appimage,
                        staged_appimage,
                    },
                })
            }

            #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
            {
                let _ = (dl, wd, ver, sha);
                Err(IpcError::updater(
                    "UNSUPPORTED_PLATFORM",
                    "Self-update is not supported on this platform.",
                ))
            }
        })
        .await
        .map_err(|e| IpcError::internal(format!("Staging task failed: {e}")))?
    }

    /// Installs the staged update. When `relaunch` is true, restarts Huma after swap;
    /// when `relaunch` is false (explicit `Quit Huma`), swaps silently on exit.
    pub async fn apply_staged_update(&self, relaunch: bool) -> IpcResult<bool> {
        let staged = {
            let guard = self.inner.lock().await;
            guard.staged.clone()
        };
        let Some(staged) = staged else {
            return Ok(false);
        };

        match staged.payload {
            #[cfg(target_os = "macos")]
            StagedUpdatePayload::MacosBundle {
                target_app_path,
                staged_payload_path,
                staging_root_path,
            } => {
                // 1. Cleanly stop & flush in-process Tokio SyncService (without marking daemonUserStopped!)
                let was_daemon_running = if let Some(ref svc) = self.sync_service {
                    svc.stop(false)
                        .await
                        .map(|r| r.was_running)
                        .unwrap_or(false)
                } else {
                    stop_legacy_v1_daemon_if_present(&self.paths)
                };

                // 2. Spawn detached swap helper with setsid + fd-3 READY handshake
                let log_path = self.paths.home.join("self-update.log");
                let spawn_res = spawn_macos_atomic_swap_helper(
                    std::process::id(),
                    &target_app_path,
                    &staged_payload_path,
                    &staging_root_path,
                    &log_path,
                    relaunch,
                );

                if let Err(err) = spawn_res {
                    // Restart in-process SyncService best-effort so it doesn't remain stopped on spawn failure!
                    if was_daemon_running {
                        if let Some(ref svc) = self.sync_service {
                            let _ = svc.start(None, None, None, None).await;
                        }
                    }
                    return Err(err);
                }

                Ok(true)
            }

            #[cfg(target_os = "windows")]
            StagedUpdatePayload::WindowsInstaller { installer_path } => {
                if let Some(ref svc) = self.sync_service {
                    let _ = svc.stop(false).await;
                } else {
                    stop_legacy_v1_daemon_if_present(&self.paths);
                }
                let mut cmd = std::process::Command::new(&installer_path);
                if !relaunch {
                    // Silent NSIS install when applying on explicit Quit
                    cmd.arg("/S");
                }
                cmd.spawn().map_err(|e| {
                    IpcError::with_detail(
                        "SWAP_LAUNCH_FAILED",
                        "Failed to launch Windows installer",
                        e.to_string(),
                    )
                })?;
                Ok(true)
            }

            #[cfg(target_os = "linux")]
            StagedUpdatePayload::LinuxAppImage {
                target_appimage,
                staged_appimage,
            } => {
                if let Some(ref svc) = self.sync_service {
                    let _ = svc.stop(false).await;
                } else {
                    stop_legacy_v1_daemon_if_present(&self.paths);
                }
                fs::rename(&staged_appimage, &target_appimage)?;
                if relaunch {
                    spawn_linux_appimage_relaunch(std::process::id(), &target_appimage)?;
                }
                Ok(true)
            }

            StagedUpdatePayload::Unsupported => Ok(false),
        }
    }
}

/// Shell script used on Linux to wait for the exiting Huma process PID to terminate
/// before relaunching the replaced AppImage (avoiding single-instance collision).
pub fn build_linux_appimage_relaunch_script() -> &'static str {
    "pid=\"$1\"; app=\"$2\"; i=0; while kill -0 \"$pid\" 2>/dev/null; do i=$((i + 1)); if [ \"$i\" -gt 300 ]; then break; fi; sleep 0.1; done; exec \"$app\""
}

#[cfg(target_os = "linux")]
fn spawn_linux_appimage_relaunch(current_pid: u32, target_appimage: &Path) -> IpcResult<()> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(build_linux_appimage_relaunch_script())
        .arg("_")
        .arg(current_pid.to_string())
        .arg(target_appimage)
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
            "RELAUNCH_FAILED",
            "Failed to spawn detached Linux AppImage relaunch helper",
            e.to_string(),
        )
    })?;
    Ok(())
}
