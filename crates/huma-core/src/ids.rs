use crate::error::{CoreError, CoreResult};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::fmt;
use std::str::FromStr;
use uuid::Uuid;

/// Default organization identifier in personal / zero-server Mode A.
pub const LOCAL_ORG_ID: &str = "local";

/// Project identifier for sessions without a specific repository or project directory.
pub const GLOBAL_PROJECT_ID: &str = "_global";

/// Domain separation prefix for deterministic UUIDv7 session ID derivation (`PHASE1_SPEC.md` §2.1).
pub const SESSION_ID_DOMAIN: &[u8] = b"huma:session-id:v2\0";

/// Domain separation prefix for idempotent v1 -> v2 session migration (`PHASE1_SPEC.md` §8.1).
pub const V1_MIGRATION_SESSION_ID_DOMAIN: &[u8] = b"huma:session-id:v1-migrate:v2\0";

/// Fixed RFC 4122 UUIDv5 namespace for collision-free multi-head restore conversation IDs.
/// Derived once as UUIDv5(NAMESPACE_URL, "https://huma.dev/v2/fork-conversation").
pub const FORK_CONVERSATION_UUID_NAMESPACE: Uuid = Uuid::from_bytes([
    0x6a, 0x3b, 0x9c, 0x41, 0x7e, 0x2d, 0x5f, 0x84, 0x91, 0x0c, 0x4b, 0x62, 0xd8, 0x55, 0x3a, 0x71,
]);

/// Maximum 48-bit Unix millisecond timestamp representable in UUIDv7.
const UUID_V7_MAX_TS_MS: u64 = 0x0000_FFFF_FFFF_FFFF;

// ---------------------------------------------------------------------------
// OrgId
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct OrgId(String);

impl OrgId {
    pub fn local() -> Self {
        Self(LOCAL_ORG_ID.to_string())
    }

    pub fn new(value: impl Into<String>) -> CoreResult<Self> {
        let s = value.into();
        let trimmed = s.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(CoreError::InvalidIdentifier {
                kind: "OrgId",
                value: s,
                reason: "must be non-empty without whitespace, control chars, or path separators"
                    .to_string(),
            });
        }
        Ok(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_local(&self) -> bool {
        self.0 == LOCAL_ORG_ID
    }
}

impl Default for OrgId {
    fn default() -> Self {
        Self::local()
    }
}

impl AsRef<str> for OrgId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for OrgId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for OrgId {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl<'de> Deserialize<'de> for OrgId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

// ---------------------------------------------------------------------------
// ProjectId
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ProjectId(String);

impl ProjectId {
    pub fn global() -> Self {
        Self(GLOBAL_PROJECT_ID.to_string())
    }

    pub fn new(value: impl Into<String>) -> CoreResult<Self> {
        let s = value.into();
        let trimmed = s.trim();
        if trimmed.is_empty()
            || trimmed == "."
            || trimmed == ".."
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(CoreError::InvalidIdentifier {
                kind: "ProjectId",
                value: s,
                reason: "must be a safe non-empty project identifier".to_string(),
            });
        }
        Ok(Self(trimmed.to_string()))
    }

    pub(crate) fn new_unchecked(value: String) -> Self {
        Self(value)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_global(&self) -> bool {
        self.0 == GLOBAL_PROJECT_ID
    }
}

impl AsRef<str> for ProjectId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for ProjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ProjectId {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl<'de> Deserialize<'de> for ProjectId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

// ---------------------------------------------------------------------------
// SessionId (RFC 9562 UUIDv7)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(Uuid);

impl SessionId {
    /// Generates a fresh random RFC 9562 UUIDv7 using the current wall-clock timestamp.
    pub fn new_random_v7() -> Self {
        Self(Uuid::now_v7())
    }

    /// Deterministically derives an RFC 9562 UUIDv7 for a native session so two offline devices
    /// cold-importing the same native conversation converge onto the exact same `SessionId`
    /// (`PHASE1_SPEC.md` §2.1).
    ///
    /// Layout (128 bits):
    /// - Bits `0..48`: big-endian `created_at_ms` (48-bit Unix ms)
    /// - Bits `48..52`: version `0b0111` (7)
    /// - Bits `52..64`: first 12 bits of `rand_a` from SHA-256 digest
    /// - Bits `64..66`: RFC 9562 variant `0b10`
    /// - Bits `66..128`: next 62 bits of `rand_b` from SHA-256 digest (74 deterministic bits total)
    pub fn deterministic_v7(
        created_at_ms: u64,
        project_id: impl AsRef<str>,
        origin_harness: impl AsRef<str>,
        origin_conversation_id: impl AsRef<str>,
    ) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(SESSION_ID_DOMAIN);
        hasher.update(project_id.as_ref().as_bytes());
        hasher.update(b"\0");
        hasher.update(origin_harness.as_ref().as_bytes());
        hasher.update(b"\0");
        hasher.update(origin_conversation_id.as_ref().as_bytes());
        let digest = hasher.finalize();

        Self::assemble_v7(created_at_ms, &digest)
    }

    /// Deterministically derives a UUIDv7 when migrating a v1 session into v2 (`PHASE1_SPEC.md` §8.1),
    /// ensuring migration reruns are 100% idempotent.
    pub fn deterministic_v1_migration(created_at_ms: u64, v1_session_id: impl AsRef<str>) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(V1_MIGRATION_SESSION_ID_DOMAIN);
        hasher.update(v1_session_id.as_ref().as_bytes());
        let digest = hasher.finalize();

        Self::assemble_v7(created_at_ms, &digest)
    }

    fn assemble_v7(created_at_ms: u64, digest: &[u8]) -> Self {
        let ts = created_at_ms & UUID_V7_MAX_TS_MS;
        let mut bytes = [0u8; 16];
        bytes[0] = ((ts >> 40) & 0xFF) as u8;
        bytes[1] = ((ts >> 32) & 0xFF) as u8;
        bytes[2] = ((ts >> 24) & 0xFF) as u8;
        bytes[3] = ((ts >> 16) & 0xFF) as u8;
        bytes[4] = ((ts >> 8) & 0xFF) as u8;
        bytes[5] = (ts & 0xFF) as u8;

        // Version 7 (0111) + upper 4 bits of 12-bit rand_a
        bytes[6] = 0x70 | (digest[0] & 0x0F);
        // Lower 8 bits of 12-bit rand_a
        bytes[7] = digest[1];
        // RFC 9562 variant (10xx) + upper 6 bits of 62-bit rand_b
        bytes[8] = 0x80 | (digest[2] & 0x3F);
        // Remaining 56 bits of 62-bit rand_b
        bytes[9..16].copy_from_slice(&digest[3..10]);

        Self(Uuid::from_bytes(bytes))
    }

    pub fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }

    pub fn as_uuid(&self) -> Uuid {
        self.0
    }

    /// Extracts the 48-bit Unix millisecond timestamp from a UUIDv7 `SessionId`.
    pub fn timestamp_ms(&self) -> u64 {
        let b = self.0.as_bytes();
        ((b[0] as u64) << 40)
            | ((b[1] as u64) << 32)
            | ((b[2] as u64) << 24)
            | ((b[3] as u64) << 16)
            | ((b[4] as u64) << 8)
            | (b[5] as u64)
    }

    /// Returns the first 8 lowercase hex characters (without hyphens), used for export folder names.
    pub fn short_id8(&self) -> String {
        let mut buf = [0u8; 32];
        let simple = self.0.simple().encode_lower(&mut buf);
        simple[..8].to_string()
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.hyphenated())
    }
}

impl FromStr for SessionId {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        let uuid = Uuid::parse_str(trimmed).map_err(|e| CoreError::InvalidIdentifier {
            kind: "SessionId",
            value: s.to_string(),
            reason: e.to_string(),
        })?;
        Ok(Self(uuid))
    }
}

impl Serialize for SessionId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for SessionId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

// ---------------------------------------------------------------------------
// HeadId
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct HeadId(String);

impl HeadId {
    /// Constructs a canonical head identifier: `<sanitized_device_id>:<harness>:<branch_or_nonce>`.
    pub fn new(device_id: &str, harness: HarnessId, branch_or_nonce: &str) -> Self {
        let safe_device = sanitize_device_id(device_id);
        let safe_branch = sanitize_branch_or_nonce(branch_or_nonce);
        Self(format!("{safe_device}:{}:{safe_branch}", harness.as_str()))
    }

    pub fn parse(raw: impl Into<String>) -> CoreResult<Self> {
        let s = raw.into();
        let trimmed = s.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(CoreError::InvalidIdentifier {
                kind: "HeadId",
                value: s,
                reason: "must be non-empty without whitespace, control chars, or path separators"
                    .to_string(),
            });
        }
        Ok(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Splits a canonical `<device>:<harness>:<branch>` head ID into its 3 components.
    pub fn parts(&self) -> Option<(&str, &str, &str)> {
        let mut iter = self.0.splitn(3, ':');
        let device = iter.next()?;
        let harness = iter.next()?;
        let branch = iter.next()?;
        if device.is_empty() || harness.is_empty() || branch.is_empty() {
            return None;
        }
        Some((device, harness, branch))
    }
}

impl AsRef<str> for HeadId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for HeadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for HeadId {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl<'de> Deserialize<'de> for HeadId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

// ---------------------------------------------------------------------------
// ContentHash (lowercase 64-hex SHA-256)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ContentHash(String);

impl ContentHash {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(hex::encode(bytes))
    }

    pub fn parse(raw: impl AsRef<str>) -> CoreResult<Self> {
        let s = raw.as_ref();
        if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(CoreError::InvalidHash(format!(
                "expected 64 lowercase hex characters, got '{s}'"
            )));
        }
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// First 2 lowercase hex characters used for sharded object storage paths (`<p>/<hash>`).
    pub fn prefix2(&self) -> &str {
        &self.0[..2]
    }

    /// First 8 lowercase hex characters for compact display and redaction placeholders.
    pub fn short8(&self) -> &str {
        &self.0[..8]
    }

    /// Decodes the 64-char hex digest back into its raw 32-byte array.
    pub fn to_bytes(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        // Safe because ContentHash always validates 64 lowercase hex chars on construction.
        hex::decode_to_slice(&self.0, &mut out).expect("validated ContentHash is 64 hex chars");
        out
    }
}

impl AsRef<str> for ContentHash {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ContentHash {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl<'de> Deserialize<'de> for ContentHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

// ---------------------------------------------------------------------------
// HarnessId (34 agents + manual = 35 variants)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessId {
    Antigravity,
    AgyCli,
    ClaudeCode,
    ClaudeDesktop,
    Codex,
    GeminiCli,
    Kimi,
    Zcode,
    Pi,
    PiDesktop,
    Omp,
    Stepcode,
    Raft,
    Cindy,
    Workbuddy,
    WorkbuddyAi,
    Codebuddy,
    Opencode,
    Cursor,
    Cline,
    Droid,
    Grok,
    Qoder,
    QoderCn,
    Dsh,
    Hermes,
    Devin,
    MinimaxCode,
    Dim,
    Liveagent,
    Alma,
    Openmausbot,
    Catpaw,
    T3code,
    Manual,
}

impl HarnessId {
    /// Complete ordered roster of all 35 canonical Huma harness identifiers (34 agents + `manual`).
    pub const ALL: [HarnessId; 35] = [
        Self::Antigravity,
        Self::AgyCli,
        Self::ClaudeCode,
        Self::ClaudeDesktop,
        Self::Codex,
        Self::GeminiCli,
        Self::Kimi,
        Self::Zcode,
        Self::Pi,
        Self::PiDesktop,
        Self::Omp,
        Self::Stepcode,
        Self::Raft,
        Self::Cindy,
        Self::Workbuddy,
        Self::WorkbuddyAi,
        Self::Codebuddy,
        Self::Opencode,
        Self::Cursor,
        Self::Cline,
        Self::Droid,
        Self::Grok,
        Self::Qoder,
        Self::QoderCn,
        Self::Dsh,
        Self::Hermes,
        Self::Devin,
        Self::MinimaxCode,
        Self::Dim,
        Self::Liveagent,
        Self::Alma,
        Self::Openmausbot,
        Self::Catpaw,
        Self::T3code,
        Self::Manual,
    ];

    /// The 10 Tier 1 flagship harnesses implemented natively in Phase 1 (`PHASE1_SPEC.md` §7.2).
    pub const TIER1: [HarnessId; 10] = [
        Self::Antigravity,
        Self::AgyCli,
        Self::ClaudeCode,
        Self::Codex,
        Self::GeminiCli,
        Self::Opencode,
        Self::Cursor,
        Self::Pi,
        Self::PiDesktop,
        Self::Kimi,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::AgyCli => "agy-cli",
            Self::ClaudeCode => "claude-code",
            Self::ClaudeDesktop => "claude-desktop",
            Self::Codex => "codex",
            Self::GeminiCli => "gemini-cli",
            Self::Kimi => "kimi",
            Self::Zcode => "zcode",
            Self::Pi => "pi",
            Self::PiDesktop => "pi-desktop",
            Self::Omp => "omp",
            Self::Stepcode => "stepcode",
            Self::Raft => "raft",
            Self::Cindy => "cindy",
            Self::Workbuddy => "workbuddy",
            Self::WorkbuddyAi => "workbuddy-ai",
            Self::Codebuddy => "codebuddy",
            Self::Opencode => "opencode",
            Self::Cursor => "cursor",
            Self::Cline => "cline",
            Self::Droid => "droid",
            Self::Grok => "grok",
            Self::Qoder => "qoder",
            Self::QoderCn => "qoder-cn",
            Self::Dsh => "dsh",
            Self::Hermes => "hermes",
            Self::Devin => "devin",
            Self::MinimaxCode => "minimax-code",
            Self::Dim => "dim",
            Self::Liveagent => "liveagent",
            Self::Alma => "alma",
            Self::Openmausbot => "openmausbot",
            Self::Catpaw => "catpaw",
            Self::T3code => "t3code",
            Self::Manual => "manual",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Antigravity => "Antigravity",
            Self::AgyCli => "Antigravity CLI",
            Self::ClaudeCode => "Claude Code",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::Codex => "Codex",
            Self::GeminiCli => "Gemini CLI",
            Self::Kimi => "Kimi",
            Self::Zcode => "ZCode",
            Self::Pi => "Pi",
            Self::PiDesktop => "Pi Desktop",
            Self::Omp => "OMP",
            Self::Stepcode => "StepCode",
            Self::Raft => "Raft",
            Self::Cindy => "Cindy",
            Self::Workbuddy => "WorkBuddy",
            Self::WorkbuddyAi => "WorkBuddy AI",
            Self::Codebuddy => "CodeBuddy",
            Self::Opencode => "OpenCode",
            Self::Cursor => "Cursor",
            Self::Cline => "Cline",
            Self::Droid => "Droid",
            Self::Grok => "Grok",
            Self::Qoder => "Qoder",
            Self::QoderCn => "Qoder CN",
            Self::Dsh => "DSH",
            Self::Hermes => "Hermes",
            Self::Devin => "Devin",
            Self::MinimaxCode => "MiniMax Code",
            Self::Dim => "Dim",
            Self::Liveagent => "LiveAgent",
            Self::Alma => "Alma",
            Self::Openmausbot => "OpenMausBot",
            Self::Catpaw => "CatPaw",
            Self::T3code => "T3 Code",
            Self::Manual => "Manual",
        }
    }

    pub const fn is_tier1(self) -> bool {
        matches!(
            self,
            Self::Antigravity
                | Self::AgyCli
                | Self::ClaudeCode
                | Self::Codex
                | Self::GeminiCli
                | Self::Opencode
                | Self::Cursor
                | Self::Pi
                | Self::PiDesktop
                | Self::Kimi
        )
    }
}

impl AsRef<str> for HarnessId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for HarnessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HarnessId {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "antigravity" => Ok(Self::Antigravity),
            "agy-cli" => Ok(Self::AgyCli),
            "claude-code" => Ok(Self::ClaudeCode),
            "claude-desktop" => Ok(Self::ClaudeDesktop),
            "codex" => Ok(Self::Codex),
            "gemini-cli" => Ok(Self::GeminiCli),
            "kimi" => Ok(Self::Kimi),
            "zcode" => Ok(Self::Zcode),
            "pi" => Ok(Self::Pi),
            "pi-desktop" => Ok(Self::PiDesktop),
            "omp" => Ok(Self::Omp),
            "stepcode" => Ok(Self::Stepcode),
            "raft" => Ok(Self::Raft),
            "cindy" => Ok(Self::Cindy),
            "workbuddy" => Ok(Self::Workbuddy),
            "workbuddy-ai" => Ok(Self::WorkbuddyAi),
            "codebuddy" => Ok(Self::Codebuddy),
            "opencode" => Ok(Self::Opencode),
            "cursor" => Ok(Self::Cursor),
            "cline" => Ok(Self::Cline),
            "droid" => Ok(Self::Droid),
            "grok" => Ok(Self::Grok),
            "qoder" => Ok(Self::Qoder),
            "qoder-cn" => Ok(Self::QoderCn),
            "dsh" => Ok(Self::Dsh),
            "hermes" => Ok(Self::Hermes),
            "devin" => Ok(Self::Devin),
            "minimax-code" => Ok(Self::MinimaxCode),
            "dim" => Ok(Self::Dim),
            "liveagent" => Ok(Self::Liveagent),
            "alma" => Ok(Self::Alma),
            "openmausbot" => Ok(Self::Openmausbot),
            "catpaw" => Ok(Self::Catpaw),
            "t3code" => Ok(Self::T3code),
            "manual" => Ok(Self::Manual),
            other => Err(CoreError::InvalidHarness(other.to_string())),
        }
    }
}

// ---------------------------------------------------------------------------
// Sanitization, Slugification & Multi-Head Fork UUID Derivation
// ---------------------------------------------------------------------------

/// Sanitizes a hostname / device identifier to match v1 (`packages/core/src/utils/hash.ts`):
/// lowercase, strip trailing `.local`, collapse non-`[a-z0-9-]` runs to `-`, trim edges,
/// clamp to 24 chars, fallback to `"device"`.
pub fn sanitize_device_id(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let stripped = lower.strip_suffix(".local").unwrap_or(&lower);
    let mut out = String::with_capacity(stripped.len().min(24));
    let mut prev_dash = false;

    for ch in stripped.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
            prev_dash = false;
        } else if ch == '-' {
            if !out.is_empty() && !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }

    let trimmed = out.trim_matches('-');
    let clamped = if trimmed.len() > 24 {
        trimmed[..24].trim_end_matches('-')
    } else {
        trimmed
    };

    if clamped.is_empty() {
        "device".to_string()
    } else {
        clamped.to_string()
    }
}

fn sanitize_branch_or_nonce(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(lower.len().min(32));
    let mut prev_dash = false;

    for ch in lower.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '.' {
            out.push(ch);
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }

    let trimmed = out.trim_matches('-');
    let clamped = if trimmed.len() > 32 {
        trimmed[..32].trim_end_matches('-')
    } else {
        trimmed
    };

    if clamped.is_empty() {
        "main".to_string()
    } else {
        clamped.to_string()
    }
}

/// Generates a human-friendly ASCII display slug (non-unique display alias in v2).
/// Matches v1 `slugify()` semantics: folds common Latin diacritics, lowercases ASCII,
/// collapses non-alphanumeric runs to `-`, clamps to `max_len`, falls back to `fallback`.
pub fn display_slugify(input: &str, fallback: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(input.len().min(max_len));
    let mut prev_dash = false;

    for ch in input.chars() {
        let folded = fold_latin_char(ch);
        if folded.is_ascii_alphanumeric() {
            out.push(folded.to_ascii_lowercase());
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }

    let trimmed = out.trim_matches('-');
    let clamped = if trimmed.len() > max_len {
        trimmed[..max_len].trim_end_matches('-')
    } else {
        trimmed
    };

    if clamped.is_empty() {
        fallback.to_string()
    } else {
        clamped.to_string()
    }
}

fn fold_latin_char(ch: char) -> char {
    match ch {
        'À'..='Å' | 'à'..='å' => 'a',
        'Ç' | 'ç' => 'c',
        'È'..='Ë' | 'è'..='ë' => 'e',
        'Ì'..='Ï' | 'ì'..='ï' => 'i',
        'Ñ' | 'ñ' => 'n',
        'Ò'..='Ö' | 'Ø' | 'ò'..='ö' | 'ø' => 'o',
        'Ù'..='Ü' | 'ù'..='ü' => 'u',
        'Ý' | 'ý' | 'ÿ' => 'y',
        other => other,
    }
}

/// Derives a deterministic UUIDv5 conversation identifier for a `HeadId` so multiple heads of
/// the same logical `Session` can be restored side-by-side into single-head local harnesses
/// with zero overwrites (`PHASE1_SPEC.md` §6).
pub fn derive_fork_conversation_uuid(head_id: impl AsRef<str>) -> Uuid {
    Uuid::new_v5(&FORK_CONVERSATION_UUID_NAMESPACE, head_id.as_ref().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::{Variant, Version};

    #[test]
    fn deterministic_v7_converges_and_sets_rfc9562_bits() {
        let ts_ms = 1_733_162_400_123u64;
        let a = SessionId::deterministic_v7(ts_ms, "git-0123456789abcdef", HarnessId::Antigravity, "conv-123");
        let b = SessionId::deterministic_v7(ts_ms, "git-0123456789abcdef", "antigravity", "conv-123");
        let different_conv = SessionId::deterministic_v7(ts_ms, "git-0123456789abcdef", HarnessId::Antigravity, "conv-456");
        let different_project = SessionId::deterministic_v7(ts_ms, "git-fedcba9876543210", HarnessId::Antigravity, "conv-123");
        let later_ts = SessionId::deterministic_v7(ts_ms + 5000, "git-0123456789abcdef", HarnessId::Antigravity, "conv-123");

        assert_eq!(a, b);
        assert_ne!(a, different_conv);
        assert_ne!(a, different_project);
        assert!(a < later_ts);
        assert_eq!(a.timestamp_ms(), ts_ms);
        assert_eq!(a.as_uuid().get_version(), Some(Version::SortRand));
        assert_eq!(a.as_uuid().get_variant(), Variant::RFC4122);
        assert_eq!(a.to_string().len(), 36);
        assert_eq!(a.to_string().to_ascii_lowercase(), a.to_string());

        let parsed: SessionId = a.to_string().parse().unwrap();
        assert_eq!(parsed, a);
    }

    #[test]
    fn random_v7_is_unique_and_rfc9562_v7() {
        let a = SessionId::new_random_v7();
        let b = SessionId::new_random_v7();
        assert_ne!(a, b);
        assert_eq!(a.as_uuid().get_version(), Some(Version::SortRand));
        assert_eq!(a.as_uuid().get_variant(), Variant::RFC4122);
        assert!(a.timestamp_ms() > 1_700_000_000_000);
    }

    #[test]
    fn all_35_harness_ids_round_trip_serde_and_from_str() {
        assert_eq!(HarnessId::ALL.len(), 35);
        assert_eq!(HarnessId::TIER1.len(), 10);

        let mut seen = std::collections::BTreeSet::new();
        for harness in HarnessId::ALL {
            let s = harness.as_str();
            assert!(seen.insert(s), "duplicate harness str: {s}");
            assert_eq!(harness.to_string(), s);
            assert_eq!(HarnessId::from_str(s).unwrap(), harness);

            let json = serde_json::to_string(&harness).unwrap();
            assert_eq!(json, format!("\"{s}\""));
            let back: HarnessId = serde_json::from_str(&json).unwrap();
            assert_eq!(back, harness);
        }

        assert!(HarnessId::from_str("unknown-agent").is_err());
    }

    #[test]
    fn head_id_sanitization_and_fork_uuid_derivation() {
        let head = HeadId::new("Mac-Studio.local", HarnessId::ClaudeCode, "main");
        assert_eq!(head.as_str(), "mac-studio:claude-code:main");
        assert_eq!(head.parts(), Some(("mac-studio", "claude-code", "main")));

        let head2 = HeadId::new("PC 2 / Office!!!", HarnessId::Antigravity, "fork 9a2b");
        assert_eq!(head2.as_str(), "pc-2-office:antigravity:fork-9a2b");

        let u1 = derive_fork_conversation_uuid(&head);
        let u1_again = derive_fork_conversation_uuid(head.as_str());
        let u2 = derive_fork_conversation_uuid(&head2);
        assert_eq!(u1, u1_again);
        assert_ne!(u1, u2);
        assert_eq!(u1.get_version(), Some(Version::Sha1));
        assert_eq!(u1.get_variant(), Variant::RFC4122);
    }

    #[test]
    fn sanitize_device_id_and_display_slugify_match_v1() {
        assert_eq!(sanitize_device_id("Jontys-MacBook-Pro.local"), "jontys-macbook-pro");
        assert_eq!(sanitize_device_id("!!!"), "device");
        assert_eq!(
            sanitize_device_id("a-very-long-device-hostname-exceeding-limit"),
            "a-very-long-device-hostn"
        );

        assert_eq!(display_slugify("Fix Auth Timeout!", "session", 48), "fix-auth-timeout");
        assert_eq!(display_slugify("Café résumé", "session", 48), "cafe-resume");
        assert_eq!(display_slugify("帮我重构支付", "session", 48), "session");
    }

    #[test]
    fn content_hash_and_identifiers_validate_strictly() {
        let raw = [0xab_u8; 32];
        let hash = ContentHash::from_bytes(raw);
        assert_eq!(hash.as_str().len(), 64);
        assert_eq!(hash.prefix2(), "ab");
        assert_eq!(hash.short8(), "abababab");
        assert_eq!(hash.to_bytes(), raw);
        assert_eq!(ContentHash::parse(hash.as_str()).unwrap(), hash);

        // Reject uppercase, short, or non-hex hashes
        assert!(ContentHash::parse("AB".repeat(32)).is_err());
        assert!(ContentHash::parse("abcd").is_err());
        assert!(ContentHash::parse("g".repeat(64)).is_err());

        // Reject unsafe path segments in OrgId / ProjectId / HeadId
        assert!(OrgId::new("../escape").is_err());
        assert!(ProjectId::new("foo/bar").is_err());
        assert!(HeadId::parse("bad head").is_err());

        // Deterministic v1 migration SessionId is idempotent
        let m1 = SessionId::deterministic_v1_migration(1_733_162_400_000, "v1-sess-42");
        let m2 = SessionId::deterministic_v1_migration(1_733_162_400_000, "v1-sess-42");
        assert_eq!(m1, m2);
        assert_eq!(m1.as_uuid().get_version(), Some(Version::SortRand));
    }
}
