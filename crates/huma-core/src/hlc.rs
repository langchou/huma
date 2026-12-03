use crate::error::{CoreError, CoreResult};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::fmt;
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Default maximum allowed clock drift when merging a remote HLC (±5 minutes = 300,000 ms).
pub const MAX_DRIFT_MS: u64 = 300_000;

/// Maximum 48-bit physical millisecond timestamp (`0xFFFF_FFFF_FFFF`, year 10889 UTC).
pub const MAX_PHYSICAL_MS: u64 = 0x0000_FFFF_FFFF_FFFF;

/// Fixed-width canonical string length of `"{physical_ms:012x}-{logical:04x}-{node_id_hex:016x}"`
/// (12 + 1 + 4 + 1 + 16 = 34 lowercase ASCII characters).
pub const HLC_ENCODED_LEN: usize = 34;

/// Hybrid Logical Clock timestamp (`PHASE1_SPEC.md` §2.2).
///
/// Field ordering matches the canonical lexicographic string encoding:
/// `"{physical_ms:012x}-{logical:04x}-{node_id_hex:016x}"`, so Rust `Ord` and SQLite `TEXT`
/// ordering are 100% identical.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hlc {
    /// UTC milliseconds timestamp (48-bit effective, good until year 10889).
    pub physical_ms: u64,
    /// Monotonic logical counter within the same millisecond (16-bit).
    pub logical: u16,
    /// Deterministic node identifier (first 8 bytes of `SHA256(device_id)`) for tie-breaking.
    pub node_id: [u8; 8],
}

impl Hlc {
    /// Creates an HLC timestamp after validating `physical_ms` fits within 48 bits.
    pub fn new(physical_ms: u64, logical: u16, node_id: [u8; 8]) -> CoreResult<Self> {
        if physical_ms > MAX_PHYSICAL_MS {
            return Err(CoreError::InvalidHlc(format!(
                "physical_ms {physical_ms} exceeds 48-bit maximum {MAX_PHYSICAL_MS}"
            )));
        }
        Ok(Self {
            physical_ms,
            logical,
            node_id,
        })
    }

    /// Returns the zero HLC for a given node.
    pub const fn zero(node_id: [u8; 8]) -> Self {
        Self {
            physical_ms: 0,
            logical: 0,
            node_id,
        }
    }

    /// Derives the deterministic 8-byte `node_id` from a device ID (`SHA-256(device_id)[..8]`).
    pub fn node_id_from_device(device_id: &str) -> [u8; 8] {
        let digest = Sha256::digest(device_id.as_bytes());
        let mut out = [0u8; 8];
        out.copy_from_slice(&digest[..8]);
        out
    }

    /// Formats the HLC into its fixed-width lowercase lexicographically sortable representation.
    pub fn encode(&self) -> String {
        format!(
            "{:012x}-{:04x}-{}",
            self.physical_ms & MAX_PHYSICAL_MS,
            self.logical,
            hex::encode(self.node_id)
        )
    }
}

impl fmt::Display for Hlc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:012x}-{:04x}-{}",
            self.physical_ms & MAX_PHYSICAL_MS,
            self.logical,
            hex::encode(self.node_id)
        )
    }
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl FromStr for Hlc {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() != HLC_ENCODED_LEN {
            return Err(CoreError::InvalidHlc(format!(
                "expected {HLC_ENCODED_LEN}-char HLC, got {} chars: '{s}'",
                s.len()
            )));
        }
        let bytes = s.as_bytes();
        if bytes[12] != b'-' || bytes[17] != b'-' {
            return Err(CoreError::InvalidHlc(format!(
                "invalid HLC delimiters in '{s}'"
            )));
        }

        let phys_str = &s[0..12];
        let log_str = &s[13..17];
        let node_str = &s[18..34];

        if !is_lower_hex(phys_str) || !is_lower_hex(log_str) || !is_lower_hex(node_str) {
            return Err(CoreError::InvalidHlc(format!(
                "HLC segments must be lowercase hex: '{s}'"
            )));
        }

        let physical_ms = u64::from_str_radix(phys_str, 16)
            .map_err(|e| CoreError::InvalidHlc(e.to_string()))?;
        let logical =
            u16::from_str_radix(log_str, 16).map_err(|e| CoreError::InvalidHlc(e.to_string()))?;
        let mut node_id = [0u8; 8];
        hex::decode_to_slice(node_str, &mut node_id)
            .map_err(|e| CoreError::InvalidHlc(e.to_string()))?;

        Self::new(physical_ms, logical, node_id)
    }
}

impl Serialize for Hlc {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.encode())
    }
}

impl<'de> Deserialize<'de> for Hlc {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

/// Diagnostic warning emitted when a remote HLC drifts beyond `±max_drift_ms` of local wall time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HlcDriftWarning {
    pub remote_physical_ms: u64,
    pub local_wall_ms: u64,
    pub clamped_physical_ms: u64,
    /// Signed difference `remote_physical_ms - local_wall_ms` (positive = remote ahead).
    pub drift_ms: i64,
    pub max_drift_ms: u64,
}

/// Outcome of merging a remote HLC into [`HlcClock`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlcReceiveOutcome {
    pub hlc: Hlc,
    pub drift_warning: Option<HlcDriftWarning>,
}

/// Thread-safe Hybrid Logical Clock generator with ±5-minute clock-skew guard.
#[derive(Debug)]
pub struct HlcClock {
    node_id: [u8; 8],
    max_drift_ms: u64,
    state: Mutex<Hlc>,
}

impl HlcClock {
    /// Creates a new clock for `device_id` using the default `MAX_DRIFT_MS` (5 minutes).
    pub fn for_device(device_id: &str) -> Self {
        Self::new(Hlc::node_id_from_device(device_id), MAX_DRIFT_MS)
    }

    /// Creates a clock with explicit `node_id` and `max_drift_ms`.
    pub fn new(node_id: [u8; 8], max_drift_ms: u64) -> Self {
        Self {
            node_id,
            max_drift_ms,
            state: Mutex::new(Hlc::zero(node_id)),
        }
    }

    /// Restores a clock seeded from a persisted maximum HLC (e.g. loaded from SQLite on startup).
    pub fn with_initial(node_id: [u8; 8], initial: Hlc, max_drift_ms: u64) -> Self {
        let seeded = Hlc {
            physical_ms: initial.physical_ms & MAX_PHYSICAL_MS,
            logical: initial.logical,
            node_id,
        };
        Self {
            node_id,
            max_drift_ms,
            state: Mutex::new(seeded),
        }
    }

    pub fn node_id(&self) -> [u8; 8] {
        self.node_id
    }

    pub fn max_drift_ms(&self) -> u64 {
        self.max_drift_ms
    }

    /// Returns the most recently generated HLC without advancing the clock.
    pub fn last(&self) -> Hlc {
        *self.state.lock().expect("HlcClock mutex poisoned")
    }

    /// Advances the clock using the current system wall-clock UTC time.
    pub fn tick(&self) -> Hlc {
        self.tick_at(current_wall_ms())
    }

    /// Deterministic testable `tick` with an explicit wall-clock millisecond timestamp.
    pub fn tick_at(&self, now_ms: u64) -> Hlc {
        let mut guard = self.state.lock().expect("HlcClock mutex poisoned");
        let pt = now_ms.min(MAX_PHYSICAL_MS);

        if pt > guard.physical_ms {
            guard.physical_ms = pt;
            guard.logical = 0;
        } else {
            increment_logical(&mut guard);
        }
        guard.node_id = self.node_id;
        *guard
    }

    /// Merges a `remote` HLC using the current system wall-clock time, enforcing the ±5-minute
    /// clock-skew guard (`PHASE1_SPEC.md` §2.2).
    pub fn receive(&self, remote: Hlc) -> HlcReceiveOutcome {
        self.receive_at(remote, current_wall_ms())
    }

    /// Deterministic testable `receive` with an explicit local wall-clock millisecond timestamp.
    ///
    /// If `remote.physical_ms > local_wall_ms + max_drift_ms`, the remote timestamp is rejected
    /// from advancing local physical time beyond `local_wall_ms + max_drift_ms` and a
    /// [`HlcDriftWarning`] is returned.
    /// If `local_wall_ms > remote.physical_ms + max_drift_ms`, normal HLC advancement uses
    /// `local_wall_ms` while also returning a negative-drift [`HlcDriftWarning`].
    pub fn receive_at(&self, remote: Hlc, now_ms: u64) -> HlcReceiveOutcome {
        let mut guard = self.state.lock().expect("HlcClock mutex poisoned");
        let local_wall = now_ms.min(MAX_PHYSICAL_MS);
        let max_allowed = local_wall.saturating_add(self.max_drift_ms).min(MAX_PHYSICAL_MS);

        if remote.physical_ms > max_allowed {
            // Remote clock is abnormally far in the future: clamp to local_wall + max_drift_ms
            let drift_ms = remote.physical_ms.saturating_sub(local_wall).min(i64::MAX as u64) as i64;
            let warning = HlcDriftWarning {
                remote_physical_ms: remote.physical_ms,
                local_wall_ms: local_wall,
                clamped_physical_ms: max_allowed,
                drift_ms,
                max_drift_ms: self.max_drift_ms,
            };

            if max_allowed > guard.physical_ms {
                guard.physical_ms = max_allowed;
                guard.logical = 0;
            } else {
                increment_logical(&mut guard);
            }
            guard.node_id = self.node_id;

            return HlcReceiveOutcome {
                hlc: *guard,
                drift_warning: Some(warning),
            };
        }

        let past_warning = if local_wall > remote.physical_ms.saturating_add(self.max_drift_ms) {
            let diff = local_wall.saturating_sub(remote.physical_ms).min(i64::MAX as u64) as i64;
            Some(HlcDriftWarning {
                remote_physical_ms: remote.physical_ms,
                local_wall_ms: local_wall,
                clamped_physical_ms: local_wall,
                drift_ms: -diff,
                max_drift_ms: self.max_drift_ms,
            })
        } else {
            None
        };

        let prev_phys = guard.physical_ms;
        let next_phys = local_wall.max(prev_phys).max(remote.physical_ms);

        if next_phys == prev_phys && next_phys == remote.physical_ms {
            let max_log = guard.logical.max(remote.logical);
            set_phys_and_inc_logical(&mut guard, next_phys, max_log);
        } else if next_phys == prev_phys {
            let cur_logical = guard.logical;
            set_phys_and_inc_logical(&mut guard, next_phys, cur_logical);
        } else if next_phys == remote.physical_ms {
            set_phys_and_inc_logical(&mut guard, next_phys, remote.logical);
        } else {
            guard.physical_ms = next_phys;
            guard.logical = 0;
        }
        guard.node_id = self.node_id;

        HlcReceiveOutcome {
            hlc: *guard,
            drift_warning: past_warning,
        }
    }
}

fn increment_logical(hlc: &mut Hlc) {
    if hlc.logical == u16::MAX {
        hlc.physical_ms = hlc.physical_ms.saturating_add(1).min(MAX_PHYSICAL_MS);
        hlc.logical = 0;
    } else {
        hlc.logical += 1;
    }
}

fn set_phys_and_inc_logical(hlc: &mut Hlc, phys: u64, base_logical: u16) {
    if base_logical == u16::MAX {
        hlc.physical_ms = phys.saturating_add(1).min(MAX_PHYSICAL_MS);
        hlc.logical = 0;
    } else {
        hlc.physical_ms = phys;
        hlc.logical = base_logical + 1;
    }
}

pub fn current_wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_millis() as u64).min(MAX_PHYSICAL_MS))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hlc_encoding_round_trips_and_preserves_lexicographic_order() {
        let node_a = [0xa1, 0xb2, 0xc3, 0xd4, 0xe5, 0xf6, 0x07, 0x08];
        let node_b = [0xb1, 0xb2, 0xc3, 0xd4, 0xe5, 0xf6, 0x07, 0x08];

        let h1 = Hlc::new(0x0193_8a7c_4f20, 1, node_a).unwrap();
        assert_eq!(h1.to_string(), "01938a7c4f20-0001-a1b2c3d4e5f60708");
        assert_eq!(h1.to_string().len(), HLC_ENCODED_LEN);

        let parsed: Hlc = h1.to_string().parse().unwrap();
        assert_eq!(parsed, h1);

        // JSON serde round-trip
        let json = serde_json::to_string(&h1).unwrap();
        assert_eq!(json, "\"01938a7c4f20-0001-a1b2c3d4e5f60708\"");
        let back: Hlc = serde_json::from_str(&json).unwrap();
        assert_eq!(back, h1);

        // Lexicographic ordering matches Ord across physical_ms, logical, and node_id
        let ordered = [
            Hlc::new(100, 0, node_a).unwrap(),
            Hlc::new(100, 0, node_b).unwrap(),
            Hlc::new(100, 1, node_a).unwrap(),
            Hlc::new(101, 0, node_a).unwrap(),
            Hlc::new(0x0193_8a7c_4f20, 0xffff, node_b).unwrap(),
        ];
        for pair in ordered.windows(2) {
            assert!(pair[0] < pair[1]);
            assert!(pair[0].encode() < pair[1].encode());
        }

        // Uppercase or malformed rejected
        assert!("01938A7C4F20-0001-a1b2c3d4e5f60708".parse::<Hlc>().is_err());
        assert!("too-short".parse::<Hlc>().is_err());
    }

    #[test]
    fn hlc_clock_ticks_monotonically_even_if_wall_clock_moves_backward() {
        let clock = HlcClock::for_device("mac-studio-4a1b");
        let t1 = clock.tick_at(1_700_000_000_000);
        let t2 = clock.tick_at(1_700_000_000_000);
        let t3 = clock.tick_at(1_699_999_990_000); // wall clock jumped backward
        let t4 = clock.tick_at(1_700_000_000_005);

        assert_eq!(t1.physical_ms, 1_700_000_000_000);
        assert_eq!(t1.logical, 0);
        assert_eq!(t2.logical, 1);
        assert_eq!(t3.physical_ms, 1_700_000_000_000);
        assert_eq!(t3.logical, 2);
        assert_eq!(t4.physical_ms, 1_700_000_000_005);
        assert_eq!(t4.logical, 0);
        assert!(t1 < t2 && t2 < t3 && t3 < t4);
    }

    #[test]
    fn hlc_clock_merges_remote_and_enforces_clock_skew_guard() {
        let local = HlcClock::for_device("pc-1");
        let remote_node = Hlc::node_id_from_device("pc-2");
        let base_ms = 1_700_000_000_000u64;

        // Within +5 min drift: accepted cleanly without warning
        let remote_ok = Hlc::new(base_ms + 60_000, 7, remote_node).unwrap();
        let out_ok = local.receive_at(remote_ok, base_ms);
        assert!(out_ok.drift_warning.is_none());
        assert_eq!(out_ok.hlc.physical_ms, base_ms + 60_000);
        assert_eq!(out_ok.hlc.logical, 8);
        assert_eq!(out_ok.hlc.node_id, local.node_id());
        assert!(out_ok.hlc > remote_ok);

        // Beyond +5 min drift (+1 hour in future): clamped and returns drift warning!
        let remote_future = Hlc::new(base_ms + 3_600_000, 42, remote_node).unwrap();
        let out_clamped = local.receive_at(remote_future, base_ms);
        let warn = out_clamped.drift_warning.expect("expected future drift warning");
        assert_eq!(warn.remote_physical_ms, base_ms + 3_600_000);
        assert_eq!(warn.local_wall_ms, base_ms);
        assert_eq!(warn.clamped_physical_ms, base_ms + MAX_DRIFT_MS);
        assert_eq!(warn.drift_ms, 3_600_000);
        assert_eq!(out_clamped.hlc.physical_ms, base_ms + MAX_DRIFT_MS);
        assert_eq!(out_clamped.hlc.logical, 0);

        // Beyond -5 min drift (remote 10 min behind): local wall clock wins + negative warning
        let local2 = HlcClock::for_device("pc-3");
        let remote_past = Hlc::new(base_ms - 600_000, 3, remote_node).unwrap();
        let out_past = local2.receive_at(remote_past, base_ms);
        let past_warn = out_past.drift_warning.expect("expected past drift warning");
        assert_eq!(past_warn.drift_ms, -600_000);
        assert_eq!(out_past.hlc.physical_ms, base_ms);
        assert_eq!(out_past.hlc.logical, 0);
    }

    #[test]
    fn hlc_logical_rollover_and_48bit_bounds() {
        let node = Hlc::node_id_from_device("rollover-node");
        assert!(Hlc::new(MAX_PHYSICAL_MS + 1, 0, node).is_err());

        let initial = Hlc::new(1_700_000_000_000, u16::MAX, node).unwrap();
        let clock = HlcClock::with_initial(node, initial, MAX_DRIFT_MS);
        let next = clock.tick_at(1_700_000_000_000);
        assert_eq!(next.physical_ms, 1_700_000_000_001);
        assert_eq!(next.logical, 0);
        assert!(next > initial);
    }
}
