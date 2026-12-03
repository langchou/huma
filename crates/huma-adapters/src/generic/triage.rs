use crate::types::{AdapterEnv, ExportOptions, ExportedArtifact};
use std::path::Path;

/// Default maximum size for a single non-essential artifact (10 MiB).
pub const DEFAULT_MAX_ARTIFACT_BYTES: u64 = 10 * 1024 * 1024;

/// Default threshold for `.huma-native/<harness>/transcript_full.jsonl` (512 KiB).
pub const DEFAULT_MAX_FULL_TRANSCRIPT_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactTriageCategory {
    Essential,
    User,
    Redundant,
    Junk,
    MediaOrArchive,
    Oversized,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TriagePolicy {
    pub include_full_transcript: Option<bool>,
    pub max_full_transcript_bytes: Option<u64>,
    pub include_large_artifacts: Option<bool>,
    pub max_artifact_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTriagePolicy {
    pub include_full_transcript: bool,
    pub max_full_transcript_bytes: u64,
    pub include_large_artifacts: bool,
    pub max_artifact_bytes: u64,
}

impl Default for ResolvedTriagePolicy {
    fn default() -> Self {
        Self {
            include_full_transcript: false,
            max_full_transcript_bytes: DEFAULT_MAX_FULL_TRANSCRIPT_BYTES,
            include_large_artifacts: false,
            max_artifact_bytes: DEFAULT_MAX_ARTIFACT_BYTES,
        }
    }
}

impl ResolvedTriagePolicy {
    pub fn resolve(policy: Option<&TriagePolicy>, env: &AdapterEnv) -> Self {
        let include_full_transcript = policy
            .and_then(|p| p.include_full_transcript)
            .unwrap_or_else(|| parse_truthy_env(env.env_var("HUMA_SYNC_FULL_TRANSCRIPT").as_deref()));

        let max_full_transcript_bytes = policy
            .and_then(|p| p.max_full_transcript_bytes)
            .unwrap_or(DEFAULT_MAX_FULL_TRANSCRIPT_BYTES);

        let include_large_artifacts = policy
            .and_then(|p| p.include_large_artifacts)
            .unwrap_or(false);

        let max_artifact_bytes = policy
            .and_then(|p| p.max_artifact_bytes)
            .filter(|&v| v > 0)
            .or_else(|| parse_positive_u64_env(env.env_var("HUMA_MAX_ARTIFACT_BYTES").as_deref()))
            .unwrap_or(DEFAULT_MAX_ARTIFACT_BYTES);

        Self {
            include_full_transcript,
            max_full_transcript_bytes,
            include_large_artifacts,
            max_artifact_bytes,
        }
    }

    pub fn from_export_options(opts: &ExportOptions, env: &AdapterEnv) -> Self {
        let policy = TriagePolicy {
            include_full_transcript: if opts.include_full_transcript {
                Some(true)
            } else {
                None
            },
            ..Default::default()
        };
        Self::resolve(Some(&policy), env)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactClassification {
    pub relative_path: String,
    pub category: ArtifactTriageCategory,
    pub include: bool,
    pub reason: String,
}

pub const ESSENTIAL_NATIVE_FILENAMES: &[&str] = &[
    "conversation.db",
    "conversation.pb",
    "summary.json",
    "raw_summary.pb",
    "annotations.pbtxt",
    "transcript.jsonl",
];

pub const JUNK_DIRECTORY_NAMES: &[&str] = &[
    "__pycache__",
    "node_modules",
    "dist",
    "build",
    ".cache",
    "tmp",
    "temp",
    "downloads",
    "uploads",
    "recordings",
    "videos",
    "browser_sandbox",
    "browser_evidence",
    "scratch",
];

pub const JUNK_FILENAMES: &[&str] = &[".ds_store", "thumbs.db"];

pub const JUNK_EXTENSIONS: &[&str] = &[".tmp", ".temp", ".bak", ".swp", ".log", ".pyc"];

pub const MEDIA_AND_ARCHIVE_EXTENSIONS: &[&str] = &[
    ".mp4", ".mov", ".webm", ".mkv", ".avi", ".zip", ".tar", ".tgz", ".gz", ".7z", ".rar", ".dmg",
    ".iso", ".exe", ".dll", ".dylib", ".so",
];

fn parse_truthy_env(raw: Option<&str>) -> bool {
    let Some(s) = raw else {
        return false;
    };
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn parse_positive_u64_env(raw: Option<&str>) -> Option<u64> {
    let s = raw?.trim();
    let parsed = s.parse::<u64>().ok()?;
    (parsed > 0).then_some(parsed)
}

fn normalize_relative_path(raw: &str) -> String {
    let mut s = raw.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    let trimmed = s.trim_start_matches('/');
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_slash = false;
    for ch in trimmed.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
                prev_slash = true;
            }
        } else {
            out.push(ch);
            prev_slash = false;
        }
    }
    out
}

/// Returns `true` if `dir_name` is a known junk/cache/build/capture directory (`^task-\d+$` included).
pub fn is_junk_directory_name(dir_name: &str) -> bool {
    let lower = dir_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if JUNK_DIRECTORY_NAMES.contains(&lower.as_str()) {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("task-") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    false
}

fn lowercase_dot_extension(filename: &str) -> Option<String> {
    let ext = Path::new(filename).extension()?.to_str()?;
    Some(format!(".{}", ext.to_ascii_lowercase()))
}

/// Classifies a session artifact relative path and optional size according to v1 `triage.ts` rules.
pub fn classify_artifact(
    relative_path: &str,
    size_bytes: Option<u64>,
    policy: &ResolvedTriagePolicy,
) -> ArtifactClassification {
    let normalized = normalize_relative_path(relative_path);
    let segments: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    let filename = segments.last().copied().unwrap_or("");
    let lower_filename = filename.to_ascii_lowercase();
    let ext = lowercase_dot_extension(&lower_filename);

    // 1. Essential native harness mirror files: `.huma-native/<harness>/<file>`
    if segments.len() == 3 && segments[0] == ".huma-native" {
        if ESSENTIAL_NATIVE_FILENAMES.contains(&lower_filename.as_str()) {
            let reason = format!("essential native session mirror ({filename})");
            return ArtifactClassification {
                relative_path: normalized,
                category: ArtifactTriageCategory::Essential,
                include: true,
                reason,
            };
        }

        if lower_filename == "transcript_full.jsonl" {
            if policy.include_full_transcript {
                return ArtifactClassification {
                    relative_path: normalized,
                    category: ArtifactTriageCategory::Redundant,
                    include: true,
                    reason:
                        "full transcript explicitly enabled via include_full_transcript / HUMA_SYNC_FULL_TRANSCRIPT"
                            .to_string(),
                };
            }
            if let Some(sz) = size_bytes {
                if sz <= policy.max_full_transcript_bytes {
                    return ArtifactClassification {
                        relative_path: normalized,
                        category: ArtifactTriageCategory::Redundant,
                        include: true,
                        reason: format!(
                            "compact transcript_full.jsonl ({sz} B <= {} B threshold)",
                            policy.max_full_transcript_bytes
                        ),
                    };
                }
                return ArtifactClassification {
                    relative_path: normalized,
                    category: ArtifactTriageCategory::Redundant,
                    include: false,
                    reason: format!(
                        "bloated transcript_full.jsonl ({sz} B > {} B); set HUMA_SYNC_FULL_TRANSCRIPT=1 to include",
                        policy.max_full_transcript_bytes
                    ),
                };
            }
            return ArtifactClassification {
                relative_path: normalized,
                category: ArtifactTriageCategory::Redundant,
                include: false,
                reason: "redundant transcript_full.jsonl skipped by default".to_string(),
            };
        }
    }

    // 2. Junk / cache / build / capture directories (plus dotfiles directories outside `.huma-native`)
    for &dir_seg in segments.iter().take(segments.len().saturating_sub(1)) {
        if dir_seg.starts_with('.') || is_junk_directory_name(dir_seg) {
            let reason = format!("inside excluded junk/cache/build directory \"{dir_seg}/\"");
            return ArtifactClassification {
                relative_path: normalized,
                category: ArtifactTriageCategory::Junk,
                include: false,
                reason,
            };
        }
    }

    // 3. Junk OS / metadata / temp / swap / log / bytecode files
    if JUNK_FILENAMES.contains(&lower_filename.as_str())
        || lower_filename.ends_with(".metadata.json")
    {
        let reason = format!("OS or sidecar metadata junk file \"{filename}\"");
        return ArtifactClassification {
            relative_path: normalized,
            category: ArtifactTriageCategory::Junk,
            include: false,
            reason,
        };
    }

    if let Some(ref e) = ext {
        if JUNK_EXTENSIONS.contains(&e.as_str()) {
            return ArtifactClassification {
                relative_path: normalized,
                category: ArtifactTriageCategory::Junk,
                include: false,
                reason: format!("temporary/cache/log file extension \"{e}\""),
            };
        }
        // 4. Non-essential media / archives / disk images / compiled binaries
        if MEDIA_AND_ARCHIVE_EXTENSIONS.contains(&e.as_str()) {
            return ArtifactClassification {
                relative_path: normalized,
                category: ArtifactTriageCategory::MediaOrArchive,
                include: false,
                reason: format!("non-essential media, archive, or binary extension \"{e}\""),
            };
        }
    }

    // 5. Non-essential artifact size cap (default 10 MiB)
    if let Some(sz) = size_bytes {
        if sz > policy.max_artifact_bytes && !policy.include_large_artifacts {
            return ArtifactClassification {
                relative_path: normalized,
                category: ArtifactTriageCategory::Oversized,
                include: false,
                reason: format!(
                    "non-essential artifact ({sz} B) exceeds max size cap ({} B)",
                    policy.max_artifact_bytes
                ),
            };
        }
    }

    ArtifactClassification {
        relative_path: normalized,
        category: ArtifactTriageCategory::User,
        include: true,
        reason: "user session artifact".to_string(),
    }
}

pub fn should_include_artifact(
    relative_path: &str,
    size_bytes: Option<u64>,
    policy: &ResolvedTriagePolicy,
) -> bool {
    classify_artifact(relative_path, size_bytes, policy).include
}

#[derive(Debug, Clone)]
pub struct TriagedArtifactResult {
    pub included: Vec<ExportedArtifact>,
    pub skipped: Vec<(ExportedArtifact, ArtifactClassification)>,
}

pub fn filter_triaged_artifacts(
    artifacts: Vec<ExportedArtifact>,
    policy: &ResolvedTriagePolicy,
) -> TriagedArtifactResult {
    let mut included = Vec::new();
    let mut skipped = Vec::new();

    for artifact in artifacts {
        let classification = classify_artifact(
            &artifact.relative_path,
            Some(artifact.bytes.len() as u64),
            policy,
        );
        if classification.include {
            included.push(artifact);
        } else {
            skipped.push((artifact, classification));
        }
    }

    TriagedArtifactResult { included, skipped }
}

/// Infers a common MIME type from a filename's extension.
pub fn infer_mime_type(filename: &str) -> Option<String> {
    let ext = lowercase_dot_extension(filename)?;
    let mime = match ext.as_str() {
        ".md" => "text/markdown",
        ".txt" => "text/plain",
        ".json" => "application/json",
        ".jsonl" | ".ndjson" => "application/x-ndjson",
        ".yaml" | ".yml" => "application/yaml",
        ".html" | ".htm" => "text/html",
        ".css" => "text/css",
        ".js" => "application/javascript",
        ".ts" => "text/typescript",
        ".rs" => "text/x-rust",
        ".py" => "text/x-python",
        ".svg" => "image/svg+xml",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".webp" => "image/webp",
        ".gif" => "image/gif",
        ".pdf" => "application/pdf",
        ".mp4" => "video/mp4",
        ".wav" => "audio/wav",
        ".db" | ".sqlite" | ".sqlite3" => "application/vnd.sqlite3",
        ".pb" => "application/x-protobuf",
        _ => return None,
    };
    Some(mime.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triage_rules_match_v1_parity() {
        let policy = ResolvedTriagePolicy::default();

        // Essential native mirrors are kept regardless of size (e.g., 50 MiB .db)
        let db = classify_artifact(
            ".huma-native/antigravity/conversation.db",
            Some(50 * 1024 * 1024),
            &policy,
        );
        assert!(db.include);
        assert_eq!(db.category, ArtifactTriageCategory::Essential);

        // transcript_full.jsonl <= 512 KiB kept, > 512 KiB skipped by default
        let small_full = classify_artifact(
            ".huma-native/antigravity/transcript_full.jsonl",
            Some(512 * 1024),
            &policy,
        );
        assert!(small_full.include);
        let large_full = classify_artifact(
            ".huma-native/antigravity/transcript_full.jsonl",
            Some(512 * 1024 + 1),
            &policy,
        );
        assert!(!large_full.include);

        // Junk dirs & task-N dirs excluded
        assert!(!should_include_artifact("node_modules/a.js", Some(100), &policy));
        assert!(!should_include_artifact("task-42/notes.md", Some(100), &policy));
        assert!(!should_include_artifact("browser_evidence/shot.png", Some(100), &policy));
        assert!(!should_include_artifact(".DS_Store", Some(100), &policy));
        assert!(!should_include_artifact("plan.md.metadata.json", Some(100), &policy));
        assert!(!should_include_artifact("demo.mp4", Some(100), &policy));
        assert!(!should_include_artifact("huge.bin", Some(11 * 1024 * 1024), &policy));

        // Normal user artifacts kept
        let plan = classify_artifact("plan.md", Some(4096), &policy);
        assert!(plan.include);
        assert_eq!(plan.category, ArtifactTriageCategory::User);
    }
}
