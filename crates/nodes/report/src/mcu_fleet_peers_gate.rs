//! `gaia.report.mcu-fleet-peers-gate` & `gaia.check.mcu-fleet-peers-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe Multi-MCU Fleet Peer Health,
//! Coordinator & RTT Readiness Gate (schemas `gaia.mcu-fleet-peers-gate` v1 /
//! `gaia.mcu-fleet-peers-gate-verify` v1).
//!
//! Aligns directly with Daedalus's `#![no_std]` `McuFleetPeerTable` and
//! `write_fleet_peers_json` output: per-target `online_peers`, `degraded_peers`,
//! `stale_evicted`, `coordinator_id`, monotonic `rtt_us: {avg, p50, p90, p99, max}`,
//! monotonic signed `temp_c_x10: {avg, p50, p90, p99, max}`, and per-peer records
//! (`peer_id`, `name_tag` / `name`, `ipv4`, `transport`, `role`, `alert_bitmask`,
//! `highest_severity`, `temp_c_x10`, `fps_x10`, `rtt_us`, optional `stale`).
//!
//! Fails closed when any fleet snapshot violates:
//! - non-monotonic `rtt_us` or signed `temp_c_x10` windows
//! - `online_peers` / `degraded_peers` / `coordinator_id` mismatch against `peers`
//! - invalid IPv4, duplicate `peer_id`, invalid `transport`, `role`, or severity
//! - `required_online_peers > 0 && online_peers < required_online_peers`
//! - `degraded_peers > max_degraded_peers`
//! - `require_coordinator && coordinator_id.is_none()`
//! - `max_rtt_p99_us > 0 && rtt_us.p99 > max_rtt_p99_us`
//! - `max_rtt_max_us > 0 && (rtt_us.max > max_rtt_max_us || peer.rtt_us > max_rtt_max_us)`
//! - `max_temp_c_x10 > 0 && (temp_c_x10.max > max_temp_c_x10 || peer.temp_c_x10 > max_temp_c_x10)`
//! - any forbidden `min` / `min_*` / `*_min` key anywhere in the JSON input or receipt
//!
//! Emits deterministic, host-path-free, zero-timestamp `fleet-peers-gate.json`
//! and `fleet-peers-gate.md`, reproducible byte-for-byte across fresh stores
//! under `PATH=""`.

use crate::mcu_alert_gate::{AlertSeverityLevel, fmt_alert_mask_hex};
use crate::mcu_latency_gate::reject_forbidden_min_keys;
use crate::mcu_link_health_gate::{LinkTransport, fmt_rtt_compact};
use crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const REPORT_NAME: &str = "gaia.report.mcu-fleet-peers-gate";
const CHECK_NAME: &str = "gaia.check.mcu-fleet-peers-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "fleet-peers-gate.json";
const SUMMARY_FILE: &str = "fleet-peers-gate.md";
const VERIFY_FILE: &str = "fleet-peers-gate-verify.json";

/// Schema identifier of [`McuFleetPeersGateReport`].
pub const MCU_FLEET_PEERS_GATE_FORMAT: &str = "gaia.mcu-fleet-peers-gate";
/// Schema version of [`McuFleetPeersGateReport`].
pub const MCU_FLEET_PEERS_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuFleetPeersGateVerifyReport`].
pub const MCU_FLEET_PEERS_GATE_VERIFY_FORMAT: &str = "gaia.mcu-fleet-peers-gate-verify";
/// Schema version of [`McuFleetPeersGateVerifyReport`].
pub const MCU_FLEET_PEERS_GATE_VERIFY_VERSION: u32 = 1;

/// Peer role advertised inside a multi-MCU fleet, matching Daedalus `FleetPeerRole`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetPeerRole {
    Coordinator,
    Follower,
    Candidate,
}

impl FleetPeerRole {
    /// Parses a fleet peer role (`coordinator`, `follower`, or `candidate`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "coordinator" => Ok(Self::Coordinator),
            "follower" => Ok(Self::Follower),
            "candidate" => Ok(Self::Candidate),
            other => Err(format!(
                "unsupported fleet peer `role` `{other}` (expected `coordinator`, `follower`, or `candidate`)"
            )),
        }
    }

    /// Canonical lowercase role label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coordinator => "coordinator",
            Self::Follower => "follower",
            Self::Candidate => "candidate",
        }
    }
}

/// Fleet-wide RTT quantiles in microseconds (`AVG / P50 / P90 / P99 / MAX` only — never `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetPeersRttWindowUs {
    pub avg: u64,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
}

/// Fleet-wide signed temperature quantiles in tenths of °C (`AVG / P50 / P90 / P99 / MAX` only — never `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetPeersTempWindowCx10 {
    pub avg: i64,
    pub p50: i64,
    pub p90: i64,
    pub p99: i64,
    pub max: i64,
}

/// Hard multi-MCU fleet peer readiness policy enforced by [`evaluate_mcu_fleet_peers_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetPeersCeilings {
    /// Required floor of online non-stale peers per fleet snapshot (`0` disables).
    pub required_online_peers: u64,
    /// Hard ceiling on degraded online peers (`0` enforces zero degraded peers).
    pub max_degraded_peers: u64,
    /// When `true`, every fleet snapshot must have an active online `coordinator`.
    pub require_coordinator: bool,
    /// Hard ceiling on `rtt_us.p99` in microseconds (`0` disables).
    pub max_rtt_p99_us: u64,
    /// Hard ceiling on `rtt_us.max` and per-peer `rtt_us` in microseconds (`0` disables).
    pub max_rtt_max_us: u64,
    /// Hard ceiling on `temp_c_x10.max` and per-peer `temp_c_x10` in tenths of °C (`0` disables).
    pub max_temp_c_x10: i64,
}

/// One normalized fleet peer entry, canonically sorted by `peer_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetPeerEntry {
    pub peer_id: u64,
    pub name_tag: String,
    pub ipv4: String,
    pub transport: LinkTransport,
    pub role: FleetPeerRole,
    pub alert_bitmask: u64,
    pub highest_severity: AlertSeverityLevel,
    pub degraded: bool,
    pub temp_c_x10: i64,
    pub fps_x10: u64,
    pub rtt_us: u64,
    pub stale: bool,
}

/// One evaluated fleet peer snapshot target, canonically sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetPeersRow {
    pub label: String,
    pub online_peers: u64,
    pub degraded_peers: u64,
    pub stale_evicted: u64,
    pub coordinator_id: Option<u64>,
    pub rtt_us: FleetPeersRttWindowUs,
    pub temp_c_x10: FleetPeersTempWindowCx10,
    pub peer_count: usize,
    pub stale_peer_count: usize,
    pub peers: Vec<McuFleetPeerEntry>,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic Multi-MCU Fleet Peer Health, Coordinator & RTT Gate report (`fleet-peers-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetPeersGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub ceilings: McuFleetPeersCeilings,
    pub floor_online_peers: u64,
    pub total_online_peers: u64,
    pub total_degraded_peers: u64,
    pub total_stale_evicted: u64,
    pub coordinators_present: usize,
    pub worst_rtt_p99_us: u64,
    pub worst_rtt_max_us: u64,
    pub worst_temp_max_c_x10: i64,
    pub targets: Vec<McuFleetPeersRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`fleet-peers-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetPeersGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub floor_online_peers: u64,
    pub total_online_peers: u64,
    pub total_degraded_peers: u64,
    pub total_stale_evicted: u64,
    pub coordinators_present: usize,
    pub worst_rtt_p99_us: u64,
    pub worst_rtt_max_us: u64,
    pub worst_temp_max_c_x10: i64,
    pub ceilings: McuFleetPeersCeilings,
    pub receipt_sha256: String,
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn resolve_artifact_file(path: &Path) -> Result<PathBuf, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("stat artifact `{}`: {e}", path.display()))?;
    if meta.is_file() {
        return Ok(path.to_path_buf());
    }
    if !meta.is_dir() {
        return Err(format!(
            "artifact `{}` is not a file or directory",
            path.display()
        ));
    }
    let mut files = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries = std::fs::read_dir(&dir)
            .map_err(|e| format!("reading dir `{}`: {e}", dir.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("reading dir entry `{}`: {e}", dir.display()))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let ft = entry
                .file_type()
                .map_err(|e| format!("file_type `{}`: {e}", p.display()))?;
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() {
                files.push(p);
            }
        }
    }
    if files.len() == 1 {
        Ok(files.remove(0))
    } else {
        Err(format!(
            "expected exactly 1 file inside artifact tree `{}`, found {}",
            path.display(),
            files.len()
        ))
    }
}

/// Recursively rejects any forbidden `min` / `min_*` / `*_min` key anywhere in JSON.
pub fn reject_fleet_peers_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)?;
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if lower == "min" || lower.starts_with("min_") || lower.ends_with("_min") {
                    let loc = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    return Err(format!(
                        "forbidden `min` fleet-peers metric key `{loc}`: only AVG/P50/P90/P99/MAX and `required_*`/`floor_*` are permitted"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_fleet_peers_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let child = format!("{path}[{i}]");
                reject_fleet_peers_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Formats tenths of FPS with 1 decimal place (e.g. `300` -> `"30.0"`).
pub fn fmt_fps_x10_1dp(fps_x10: u64) -> String {
    format!("{}.{}", fps_x10 / 10, fps_x10 % 10)
}

fn parse_u64_or_hex(val: &Value, ctx: &str) -> Result<u64, String> {
    if let Some(n) = val.as_u64() {
        return Ok(n);
    }
    if let Some(s) = val.as_str() {
        let t = s.trim();
        let hex = t
            .strip_prefix("0x")
            .or_else(|| t.strip_prefix("0X"))
            .ok_or_else(|| format!("{ctx} string `{t}` must be 0x-prefixed hex"))?;
        return u64::from_str_radix(hex, 16).map_err(|e| format!("{ctx} invalid hex `{t}`: {e}"));
    }
    Err(format!(
        "{ctx} must be a non-negative integer or 0x hex string"
    ))
}

fn parse_severity_level(val: &Value, ctx: &str) -> Result<AlertSeverityLevel, String> {
    if let Some(s) = val.as_str() {
        return AlertSeverityLevel::parse(s).map_err(|e| format!("{ctx}: {e}"));
    }
    if let Some(n) = val.as_u64() {
        return match n {
            0 => Ok(AlertSeverityLevel::None),
            1 => Ok(AlertSeverityLevel::Info),
            2 => Ok(AlertSeverityLevel::Warning),
            3 => Ok(AlertSeverityLevel::Critical),
            4 => Ok(AlertSeverityLevel::Fatal),
            other => Err(format!(
                "{ctx} integer severity `{other}` out of range (expected 0..=4)"
            )),
        };
    }
    Err(format!("{ctx} must be a severity string or integer 0..=4"))
}

fn require_u64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    obj.get(key)
        .ok_or_else(|| format!("{ctx} missing required integer field `{key}`"))?
        .as_u64()
        .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer"))
}

fn require_i64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<i64, String> {
    obj.get(key)
        .ok_or_else(|| format!("{ctx} missing required signed integer field `{key}`"))?
        .as_i64()
        .ok_or_else(|| format!("{ctx}.{key} must be a signed integer"))
}

fn parse_rtt_window(val: &Value, ctx: &str) -> Result<FleetPeersRttWindowUs, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object with avg/p50/p90/p99/max"))?;
    let pick = |short: &str, long: &str| -> Result<u64, String> {
        let raw = obj
            .get(short)
            .or_else(|| obj.get(long))
            .ok_or_else(|| format!("{ctx} missing required field `{short}` (or `{long}`)"))?;
        raw.as_u64()
            .ok_or_else(|| format!("{ctx}.{short} must be a non-negative integer"))
    };
    let w = FleetPeersRttWindowUs {
        avg: pick("avg", "avg_us")?,
        p50: pick("p50", "p50_us")?,
        p90: pick("p90", "p90_us")?,
        p99: pick("p99", "p99_us")?,
        max: pick("max", "max_us")?,
    };
    validate_rtt_window(w, ctx)?;
    Ok(w)
}

fn validate_rtt_window(w: FleetPeersRttWindowUs, ctx: &str) -> Result<(), String> {
    if !(w.p50 <= w.p90 && w.p90 <= w.p99 && w.p99 <= w.max) {
        return Err(format!(
            "{ctx} quantiles are not monotonic: p50={} p90={} p99={} max={}",
            w.p50, w.p90, w.p99, w.max
        ));
    }
    if w.avg > w.max {
        return Err(format!("{ctx} avg ({}) exceeds max ({})", w.avg, w.max));
    }
    Ok(())
}

fn parse_temp_window(val: &Value, ctx: &str) -> Result<FleetPeersTempWindowCx10, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object with avg/p50/p90/p99/max"))?;
    let pick = |short: &str, long: &str| -> Result<i64, String> {
        let raw = obj
            .get(short)
            .or_else(|| obj.get(long))
            .ok_or_else(|| format!("{ctx} missing required field `{short}` (or `{long}`)"))?;
        raw.as_i64()
            .ok_or_else(|| format!("{ctx}.{short} must be a signed integer"))
    };
    let w = FleetPeersTempWindowCx10 {
        avg: pick("avg", "avg_c_x10")?,
        p50: pick("p50", "p50_c_x10")?,
        p90: pick("p90", "p90_c_x10")?,
        p99: pick("p99", "p99_c_x10")?,
        max: pick("max", "max_c_x10")?,
    };
    validate_temp_window(w, ctx)?;
    Ok(w)
}

fn validate_temp_window(w: FleetPeersTempWindowCx10, ctx: &str) -> Result<(), String> {
    if !(w.p50 <= w.p90 && w.p90 <= w.p99 && w.p99 <= w.max) {
        return Err(format!(
            "{ctx} quantiles are not monotonic: p50={} p90={} p99={} max={}",
            w.p50, w.p90, w.p99, w.max
        ));
    }
    if w.avg > w.max {
        return Err(format!("{ctx} avg ({}) exceeds max ({})", w.avg, w.max));
    }
    Ok(())
}

fn validate_ipv4(raw: &str, ctx: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let parsed: Ipv4Addr = trimmed
        .parse()
        .map_err(|_| format!("{ctx} invalid IPv4 address `{trimmed}`"))?;
    Ok(parsed.to_string())
}

fn validate_peer_invariants(peer: &McuFleetPeerEntry, ctx: &str) -> Result<(), String> {
    if peer.name_tag.trim().is_empty() {
        return Err(format!("{ctx}.name_tag must be non-empty"));
    }
    let _ = validate_ipv4(&peer.ipv4, &format!("{ctx}.ipv4"))?;
    if peer.alert_bitmask > u64::from(u32::MAX) {
        return Err(format!(
            "{ctx}.alert_bitmask (0x{:x}) exceeds 32-bit ceiling (0xffffffff)",
            peer.alert_bitmask
        ));
    }
    let expected_degraded =
        peer.alert_bitmask != 0 || peer.highest_severity != AlertSeverityLevel::None;
    if peer.degraded != expected_degraded {
        return Err(format!(
            "{ctx}.degraded ({}) does not match alert_bitmask/highest_severity ({expected_degraded})",
            peer.degraded
        ));
    }
    Ok(())
}

fn validate_row_invariants(row: &McuFleetPeersRow, ctx: &str) -> Result<(), String> {
    if row.label.trim().is_empty() {
        return Err(format!("{ctx} `label` must be non-empty"));
    }
    validate_rtt_window(row.rtt_us, &format!("{ctx}.rtt_us"))?;
    validate_temp_window(row.temp_c_x10, &format!("{ctx}.temp_c_x10"))?;

    let mut seen_ids = BTreeSet::new();
    let mut calc_online = 0u64;
    let mut calc_degraded = 0u64;
    let mut calc_stale = 0usize;
    for (pidx, peer) in row.peers.iter().enumerate() {
        let pctx = format!("{ctx}.peers[{pidx}]");
        if !seen_ids.insert(peer.peer_id) {
            return Err(format!("{ctx} duplicate peer_id {}", peer.peer_id));
        }
        validate_peer_invariants(peer, &pctx)?;
        if peer.stale {
            calc_stale += 1;
        } else {
            calc_online += 1;
            if peer.degraded {
                calc_degraded += 1;
            }
        }
    }
    if row.peer_count != row.peers.len() {
        return Err(format!(
            "{ctx}.peer_count ({}) does not match peers.len() ({})",
            row.peer_count,
            row.peers.len()
        ));
    }
    if row.stale_peer_count != calc_stale {
        return Err(format!(
            "{ctx}.stale_peer_count ({}) does not match computed ({calc_stale})",
            row.stale_peer_count
        ));
    }
    if row.online_peers != calc_online {
        return Err(format!(
            "{ctx}.online_peers ({}) does not match non-stale peer count ({calc_online})",
            row.online_peers
        ));
    }
    if row.degraded_peers != calc_degraded {
        return Err(format!(
            "{ctx}.degraded_peers ({}) does not match degraded online peer count ({calc_degraded})",
            row.degraded_peers
        ));
    }
    if let Some(cid) = row.coordinator_id {
        let coord_ok = row
            .peers
            .iter()
            .any(|p| p.peer_id == cid && !p.stale && p.role == FleetPeerRole::Coordinator);
        if !coord_ok {
            return Err(format!(
                "{ctx}.coordinator_id ({cid}) does not match an online non-stale `coordinator` peer"
            ));
        }
    }
    Ok(())
}

fn evaluate_row_violations(row: &McuFleetPeersRow, ceilings: McuFleetPeersCeilings) -> Vec<String> {
    let mut v = Vec::new();
    if ceilings.required_online_peers > 0 && row.online_peers < ceilings.required_online_peers {
        v.push(format!(
            "target `{}` online_peers ({}) below required_online_peers ({})",
            row.label, row.online_peers, ceilings.required_online_peers
        ));
    }
    if row.degraded_peers > ceilings.max_degraded_peers {
        v.push(format!(
            "target `{}` degraded_peers ({}) exceeds max_degraded_peers ({})",
            row.label, row.degraded_peers, ceilings.max_degraded_peers
        ));
    }
    if ceilings.require_coordinator && row.coordinator_id.is_none() {
        v.push(format!(
            "target `{}` has no active fleet coordinator (coordinator_id=null)",
            row.label
        ));
    }
    if ceilings.max_rtt_p99_us > 0 && row.rtt_us.p99 > ceilings.max_rtt_p99_us {
        v.push(format!(
            "target `{}` rtt_us.p99 ({} us) exceeds max_rtt_p99_us ({} us)",
            row.label, row.rtt_us.p99, ceilings.max_rtt_p99_us
        ));
    }
    if ceilings.max_rtt_max_us > 0 && row.rtt_us.max > ceilings.max_rtt_max_us {
        v.push(format!(
            "target `{}` rtt_us.max ({} us) exceeds max_rtt_max_us ({} us)",
            row.label, row.rtt_us.max, ceilings.max_rtt_max_us
        ));
    }
    if ceilings.max_temp_c_x10 > 0 && row.temp_c_x10.max > ceilings.max_temp_c_x10 {
        v.push(format!(
            "target `{}` temp_c_x10.max ({}) exceeds max_temp_c_x10 ({})",
            row.label,
            fmt_temp_c_x10_1dp(row.temp_c_x10.max),
            fmt_temp_c_x10_1dp(ceilings.max_temp_c_x10)
        ));
    }
    for peer in &row.peers {
        if peer.stale {
            continue;
        }
        if ceilings.max_rtt_max_us > 0 && peer.rtt_us > ceilings.max_rtt_max_us {
            v.push(format!(
                "target `{}` peer #{} (`{}`) rtt_us ({} us) exceeds max_rtt_max_us ({} us)",
                row.label, peer.peer_id, peer.name_tag, peer.rtt_us, ceilings.max_rtt_max_us
            ));
        }
        if ceilings.max_temp_c_x10 > 0 && peer.temp_c_x10 > ceilings.max_temp_c_x10 {
            v.push(format!(
                "target `{}` peer #{} (`{}`) temp_c_x10 ({}) exceeds max_temp_c_x10 ({})",
                row.label,
                peer.peer_id,
                peer.name_tag,
                fmt_temp_c_x10_1dp(peer.temp_c_x10),
                fmt_temp_c_x10_1dp(ceilings.max_temp_c_x10)
            ));
        }
    }
    v
}

/// Evaluates raw multi-MCU fleet peer telemetry JSON (accepting both multi-target
/// summaries and verbatim Daedalus `write_fleet_peers_json` output) into a
/// deterministic [`McuFleetPeersGateReport`] and Markdown summary.
pub fn evaluate_mcu_fleet_peers_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuFleetPeersCeilings,
) -> Result<(McuFleetPeersGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }

    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing fleet-peers input JSON: {e}"))?;
    reject_fleet_peers_forbidden_min_keys(&val, "")?;

    let (raw_targets, single_top_level): (Vec<&Value>, bool) = if let Some(arr) =
        val.get("targets").and_then(Value::as_array)
    {
        (arr.iter().collect(), false)
    } else if let Some(arr) = val.as_array() {
        (arr.iter().collect(), false)
    } else if val.is_object() {
        (vec![&val], true)
    } else {
        return Err(
                "fleet-peers JSON must be an object with `targets`, a Daedalus fleet-peers object, or an array of targets"
                    .into(),
            );
    };
    if raw_targets.is_empty() {
        return Err("fleet-peers JSON must contain at least one target".into());
    }

    let mut seen_labels = BTreeSet::new();
    let mut rows = Vec::with_capacity(raw_targets.len());

    for (idx, item) in raw_targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        let obj = item
            .as_object()
            .ok_or_else(|| format!("{ctx} must be a JSON object"))?;

        let label = match obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => s.to_string(),
            None if single_top_level => "fleet".to_string(),
            None => {
                return Err(format!("{ctx} missing required non-empty string `label`"));
            }
        };
        if !seen_labels.insert(label.clone()) {
            return Err(format!("duplicate target label `{label}`"));
        }

        let online_peers = require_u64(obj, "online_peers", &ctx)?;
        let degraded_peers = require_u64(obj, "degraded_peers", &ctx)?;
        let stale_evicted = require_u64(obj, "stale_evicted", &ctx)?;
        let coordinator_id = match obj.get("coordinator_id") {
            None | Some(Value::Null) => None,
            Some(v) => Some(parse_u64_or_hex(v, &format!("{ctx}.coordinator_id"))?),
        };
        let rtt_us = parse_rtt_window(
            obj.get("rtt_us")
                .ok_or_else(|| format!("{ctx} missing required object `rtt_us`"))?,
            &format!("{ctx}.rtt_us"),
        )?;
        let temp_c_x10 = parse_temp_window(
            obj.get("temp_c_x10")
                .ok_or_else(|| format!("{ctx} missing required object `temp_c_x10`"))?,
            &format!("{ctx}.temp_c_x10"),
        )?;

        let raw_peers = obj
            .get("peers")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{ctx} missing required array `peers`"))?;

        let mut peers = Vec::with_capacity(raw_peers.len());
        for (pidx, pval) in raw_peers.iter().enumerate() {
            let pctx = format!("{ctx}.peers[{pidx}]");
            let pobj = pval
                .as_object()
                .ok_or_else(|| format!("{pctx} must be a JSON object"))?;
            let peer_id = parse_u64_or_hex(
                pobj.get("peer_id")
                    .ok_or_else(|| format!("{pctx} missing required field `peer_id`"))?,
                &format!("{pctx}.peer_id"),
            )?;
            let name_tag = pobj
                .get("name_tag")
                .or_else(|| pobj.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!("{pctx} missing required non-empty string `name_tag` (or `name`)")
                })?
                .to_string();
            let ipv4_raw = pobj
                .get("ipv4")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{pctx} missing required string `ipv4`"))?;
            let ipv4 = validate_ipv4(ipv4_raw, &format!("{pctx}.ipv4"))?;
            let transport_raw = pobj
                .get("transport")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{pctx} missing required string `transport`"))?;
            let transport = LinkTransport::parse(transport_raw)?;
            let role_raw = pobj
                .get("role")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{pctx} missing required string `role`"))?;
            let role = FleetPeerRole::parse(role_raw)?;
            let alert_bitmask = parse_u64_or_hex(
                pobj.get("alert_bitmask")
                    .ok_or_else(|| format!("{pctx} missing required field `alert_bitmask`"))?,
                &format!("{pctx}.alert_bitmask"),
            )?;
            let highest_severity = parse_severity_level(
                pobj.get("highest_severity")
                    .ok_or_else(|| format!("{pctx} missing required field `highest_severity`"))?,
                &format!("{pctx}.highest_severity"),
            )?;
            let temp = require_i64(pobj, "temp_c_x10", &pctx)?;
            let fps_x10 = require_u64(pobj, "fps_x10", &pctx)?;
            let rtt = require_u64(pobj, "rtt_us", &pctx)?;
            let stale = match pobj.get("stale") {
                None => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| format!("{pctx}.stale must be a boolean"))?,
            };
            let degraded = alert_bitmask != 0 || highest_severity != AlertSeverityLevel::None;

            let entry = McuFleetPeerEntry {
                peer_id,
                name_tag,
                ipv4,
                transport,
                role,
                alert_bitmask,
                highest_severity,
                degraded,
                temp_c_x10: temp,
                fps_x10,
                rtt_us: rtt,
                stale,
            };
            validate_peer_invariants(&entry, &pctx)?;
            peers.push(entry);
        }

        peers.sort_by_key(|p| p.peer_id);
        let stale_peer_count = peers.iter().filter(|p| p.stale).count();

        let mut row = McuFleetPeersRow {
            label,
            online_peers,
            degraded_peers,
            stale_evicted,
            coordinator_id,
            rtt_us,
            temp_c_x10,
            peer_count: peers.len(),
            stale_peer_count,
            peers,
            passed: true,
            violations: Vec::new(),
        };
        validate_row_invariants(&row, &ctx)?;
        let viols = evaluate_row_violations(&row, ceilings);
        row.passed = viols.is_empty();
        row.violations = viols;
        rows.push(row);
    }

    rows.sort_by(|a, b| a.label.cmp(&b.label));

    let mut floor_online_peers = u64::MAX;
    let mut total_online_peers = 0u64;
    let mut total_degraded_peers = 0u64;
    let mut total_stale_evicted = 0u64;
    let mut coordinators_present = 0usize;
    let mut worst_rtt_p99_us = 0u64;
    let mut worst_rtt_max_us = 0u64;
    let mut worst_temp_max_c_x10 = i64::MIN;
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut all_violations = Vec::new();

    for row in &rows {
        floor_online_peers = floor_online_peers.min(row.online_peers);
        total_online_peers = total_online_peers.saturating_add(row.online_peers);
        total_degraded_peers = total_degraded_peers.saturating_add(row.degraded_peers);
        total_stale_evicted = total_stale_evicted.saturating_add(row.stale_evicted);
        if row.coordinator_id.is_some() {
            coordinators_present += 1;
        }
        worst_rtt_p99_us = worst_rtt_p99_us.max(row.rtt_us.p99);
        worst_rtt_max_us = worst_rtt_max_us.max(row.rtt_us.max);
        worst_temp_max_c_x10 = worst_temp_max_c_x10.max(row.temp_c_x10.max);
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            all_violations.extend(row.violations.iter().cloned());
        }
    }
    if floor_online_peers == u64::MAX {
        floor_online_peers = 0;
    }
    if worst_temp_max_c_x10 == i64::MIN {
        worst_temp_max_c_x10 = 0;
    }

    let pass = all_violations.is_empty();
    let report = McuFleetPeersGateReport {
        format: MCU_FLEET_PEERS_GATE_FORMAT.to_string(),
        version: MCU_FLEET_PEERS_GATE_VERSION,
        product: product.to_string(),
        pass,
        passed: pass,
        verified: pass,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        ceilings,
        floor_online_peers,
        total_online_peers,
        total_degraded_peers,
        total_stale_evicted,
        coordinators_present,
        worst_rtt_p99_us,
        worst_rtt_max_us,
        worst_temp_max_c_x10,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_fleet_peers_gate_markdown(&report);
    Ok((report, md))
}

/// Renders [`McuFleetPeersGateReport`] as deterministic, zero-`min` Markdown.
pub fn render_mcu_fleet_peers_gate_markdown(report: &McuFleetPeersGateReport) -> String {
    let mut out = String::new();
    let badge = if report.pass { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# Multi-MCU Fleet Peer Health, Coordinator & RTT Gate: `{}`",
        report.product
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- **Verdict:** `{badge}` ({}/{} fleet snapshots passed, floor {} online, {} degraded, {} evicted, coord {}/{})",
        report.passed_targets,
        report.target_count,
        report.floor_online_peers,
        report.total_degraded_peers,
        report.total_stale_evicted,
        report.coordinators_present,
        report.target_count
    );
    let _ = writeln!(
        out,
        "- **Fleet Worst:** RTT p99 `{}` (max `{}`), temp max `{}`",
        fmt_rtt_compact(report.worst_rtt_p99_us),
        fmt_rtt_compact(report.worst_rtt_max_us),
        fmt_temp_c_x10_1dp(report.worst_temp_max_c_x10)
    );
    let _ = writeln!(
        out,
        "- **Policy:** required_online_peers=`{}`, max_degraded_peers=`{}`, require_coordinator=`{}`, max_rtt_p99_us=`{}`, max_rtt_max_us=`{}`, max_temp=`{}`",
        report.ceilings.required_online_peers,
        report.ceilings.max_degraded_peers,
        report.ceilings.require_coordinator,
        report.ceilings.max_rtt_p99_us,
        report.ceilings.max_rtt_max_us,
        fmt_temp_c_x10_1dp(report.ceilings.max_temp_c_x10)
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Fleet | Online | Degraded | Evicted | Coord | RTT P50 / P99 / MAX (us) | Temp P50 / MAX | Status |"
    );
    let _ = writeln!(
        out,
        "| --- | ---: | ---: | ---: | --- | ---: | ---: | --- |"
    );
    for row in &report.targets {
        let coord = row
            .coordinator_id
            .map_or_else(|| "none".to_string(), |id| format!("#{id}"));
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} | `{}` | {} / {} / {} | {} / {} | {} |",
            row.label,
            row.online_peers,
            row.degraded_peers,
            row.stale_evicted,
            coord,
            row.rtt_us.p50,
            row.rtt_us.p99,
            row.rtt_us.max,
            fmt_temp_c_x10_1dp(row.temp_c_x10.p50),
            fmt_temp_c_x10_1dp(row.temp_c_x10.max),
            if row.passed { "PASS" } else { "FAIL" }
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Fleet | Peer ID | Tag | IPv4 | Transport | Role | Alerts | Temp | FPS | RTT (us) | Stale |"
    );
    let _ = writeln!(
        out,
        "| --- | ---: | --- | --- | --- | --- | --- | ---: | ---: | ---: | --- |"
    );
    for row in &report.targets {
        for peer in &row.peers {
            let mask_u32 = u32::try_from(peer.alert_bitmask).unwrap_or(u32::MAX);
            let _ = writeln!(
                out,
                "| `{}` | {} | `{}` | `{}` | `{}` | `{}` | `{}` ({}) | {} | {} | {} | {} |",
                row.label,
                peer.peer_id,
                peer.name_tag,
                peer.ipv4,
                peer.transport.as_str(),
                peer.role.as_str(),
                fmt_alert_mask_hex(mask_u32),
                peer.highest_severity.as_str(),
                fmt_temp_c_x10_1dp(peer.temp_c_x10),
                fmt_fps_x10_1dp(peer.fps_x10),
                peer.rtt_us,
                peer.stale
            );
        }
    }
    if !report.violations.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Violations");
        for v in &report.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

/// Independently verifies a serialized `fleet-peers-gate.json` receipt fail-closed
/// against `ceilings`, rejecting any `min` key, tampered count/aggregate, invalid
/// peer record, non-monotonic window, or policy violation.
pub fn verify_mcu_fleet_peers_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuFleetPeersCeilings,
) -> Result<McuFleetPeersGateVerifyReport, String> {
    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing fleet-peers-gate receipt JSON: {e}"))?;
    reject_fleet_peers_forbidden_min_keys(&raw_val, "")?;

    let report: McuFleetPeersGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("decoding McuFleetPeersGateReport: {e}"))?;

    if report.format != MCU_FLEET_PEERS_GATE_FORMAT {
        return Err(format!(
            "unexpected format `{}` (expected `{MCU_FLEET_PEERS_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_FLEET_PEERS_GATE_VERSION {
        return Err(format!(
            "unsupported version {} (expected {MCU_FLEET_PEERS_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("receipt `product` must be non-empty".into());
    }
    if report.targets.is_empty() {
        return Err("receipt `targets` must not be empty".into());
    }
    if report.target_count != report.targets.len() {
        return Err(format!(
            "target_count mismatch: header={} actual={}",
            report.target_count,
            report.targets.len()
        ));
    }
    if !report.pass || !report.passed || !report.verified || report.failed_targets != 0 {
        return Err(format!(
            "receipt is not passing (pass={}, passed={}, verified={}, failed_targets={})",
            report.pass, report.passed, report.verified, report.failed_targets
        ));
    }

    let mut seen_labels = BTreeSet::new();
    let mut prev_label: Option<&str> = None;
    let mut calc_floor_online = u64::MAX;
    let mut calc_total_online = 0u64;
    let mut calc_total_degraded = 0u64;
    let mut calc_total_evicted = 0u64;
    let mut calc_coordinators = 0usize;
    let mut calc_worst_rtt_p99 = 0u64;
    let mut calc_worst_rtt_max = 0u64;
    let mut calc_worst_temp_max = i64::MIN;

    for (idx, row) in report.targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        if !seen_labels.insert(row.label.clone()) {
            return Err(format!("duplicate target label `{}` in receipt", row.label));
        }
        if let Some(prev) = prev_label
            && row.label.as_str() < prev
        {
            return Err(format!(
                "receipt targets are not canonically sorted (`{}` after `{prev}`)",
                row.label
            ));
        }
        prev_label = Some(&row.label);
        validate_row_invariants(row, &ctx)?;

        let mut prev_pid: Option<u64> = None;
        for peer in &row.peers {
            if let Some(pp) = prev_pid
                && peer.peer_id < pp
            {
                return Err(format!(
                    "{ctx} peers are not canonically sorted ({} after {pp})",
                    peer.peer_id
                ));
            }
            prev_pid = Some(peer.peer_id);
        }

        let viols = evaluate_row_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "fleet-peers verifier policy violation: {}",
                viols.join("; ")
            ));
        }
        if !row.passed || !row.violations.is_empty() {
            return Err(format!(
                "{ctx} (`{}`) is marked failed or has violations",
                row.label
            ));
        }

        calc_floor_online = calc_floor_online.min(row.online_peers);
        calc_total_online = calc_total_online.saturating_add(row.online_peers);
        calc_total_degraded = calc_total_degraded.saturating_add(row.degraded_peers);
        calc_total_evicted = calc_total_evicted.saturating_add(row.stale_evicted);
        if row.coordinator_id.is_some() {
            calc_coordinators += 1;
        }
        calc_worst_rtt_p99 = calc_worst_rtt_p99.max(row.rtt_us.p99);
        calc_worst_rtt_max = calc_worst_rtt_max.max(row.rtt_us.max);
        calc_worst_temp_max = calc_worst_temp_max.max(row.temp_c_x10.max);
    }

    if report.passed_targets != report.target_count {
        return Err(format!(
            "passed_targets ({}) != target_count ({})",
            report.passed_targets, report.target_count
        ));
    }
    if report.floor_online_peers != calc_floor_online {
        return Err(format!(
            "floor_online_peers ({}) != computed ({calc_floor_online})",
            report.floor_online_peers
        ));
    }
    if report.total_online_peers != calc_total_online {
        return Err(format!(
            "total_online_peers ({}) != computed ({calc_total_online})",
            report.total_online_peers
        ));
    }
    if report.total_degraded_peers != calc_total_degraded {
        return Err(format!(
            "total_degraded_peers ({}) != computed ({calc_total_degraded})",
            report.total_degraded_peers
        ));
    }
    if report.total_stale_evicted != calc_total_evicted {
        return Err(format!(
            "total_stale_evicted ({}) != computed ({calc_total_evicted})",
            report.total_stale_evicted
        ));
    }
    if report.coordinators_present != calc_coordinators {
        return Err(format!(
            "coordinators_present ({}) != computed ({calc_coordinators})",
            report.coordinators_present
        ));
    }
    if report.worst_rtt_p99_us != calc_worst_rtt_p99 {
        return Err(format!(
            "worst_rtt_p99_us ({}) != computed ({calc_worst_rtt_p99})",
            report.worst_rtt_p99_us
        ));
    }
    if report.worst_rtt_max_us != calc_worst_rtt_max {
        return Err(format!(
            "worst_rtt_max_us ({}) != computed ({calc_worst_rtt_max})",
            report.worst_rtt_max_us
        ));
    }
    if report.worst_temp_max_c_x10 != calc_worst_temp_max {
        return Err(format!(
            "worst_temp_max_c_x10 ({}) != computed ({calc_worst_temp_max})",
            report.worst_temp_max_c_x10
        ));
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuFleetPeersGateVerifyReport {
        format: MCU_FLEET_PEERS_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_FLEET_PEERS_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: report.product,
        target_count: report.target_count,
        floor_online_peers: report.floor_online_peers,
        total_online_peers: report.total_online_peers,
        total_degraded_peers: report.total_degraded_peers,
        total_stale_evicted: report.total_stale_evicted,
        coordinators_present: report.coordinators_present,
        worst_rtt_p99_us: report.worst_rtt_p99_us,
        worst_rtt_max_us: report.worst_rtt_max_us,
        worst_temp_max_c_x10: report.worst_temp_max_c_x10,
        ceilings,
        receipt_sha256,
    })
}

/// Evaluates multi-MCU fleet peer telemetry JSON and emits deterministic
/// `fleet-peers-gate.json` (`gaia.mcu-fleet-peers-gate` v1) and `fleet-peers-gate.md`.
#[node(
    id = "gaia.report.mcu-fleet-peers-gate",
    inputs(
        store,
        fleet_peers_json,
        product,
        required_online_peers,
        max_degraded_peers,
        require_coordinator,
        max_rtt_p99_us,
        max_rtt_max_us,
        max_temp_c_x10,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_fleet_peers_gate(
    store: &str,
    fleet_peers_json: Artifact,
    product: &str,
    required_online_peers: i64,
    max_degraded_peers: i64,
    require_coordinator: bool,
    max_rtt_p99_us: i64,
    max_rtt_max_us: i64,
    max_temp_c_x10: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    if required_online_peers < 0 {
        return Err(fail("`required_online_peers` must be >= 0".into()));
    }
    if max_degraded_peers < 0 {
        return Err(fail("`max_degraded_peers` must be >= 0".into()));
    }
    if max_rtt_p99_us < 0 {
        return Err(fail("`max_rtt_p99_us` must be >= 0".into()));
    }
    if max_rtt_max_us < 0 {
        return Err(fail("`max_rtt_max_us` must be >= 0".into()));
    }
    let ceilings = McuFleetPeersCeilings {
        required_online_peers: required_online_peers as u64,
        max_degraded_peers: max_degraded_peers as u64,
        require_coordinator,
        max_rtt_p99_us: max_rtt_p99_us as u64,
        max_rtt_max_us: max_rtt_max_us as u64,
        max_temp_c_x10,
    };

    let in_obj = fleet_peers_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`fleet_peers_json` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("fleet_peers_json", in_obj.digest)
        .config("product", product.trim())
        .config(
            "required_online_peers",
            ceilings.required_online_peers.to_string(),
        )
        .config(
            "max_degraded_peers",
            ceilings.max_degraded_peers.to_string(),
        )
        .config("require_coordinator", require_coordinator.to_string())
        .config("max_rtt_p99_us", ceilings.max_rtt_p99_us.to_string())
        .config("max_rtt_max_us", ceilings.max_rtt_max_us.to_string())
        .config("max_temp_c_x10", ceilings.max_temp_c_x10.to_string())
        .config("fail_on_violation", fail_on_violation.to_string())
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let in_file = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let raw = std::fs::read(&in_file)
                .map_err(|e| fail(format!("reading fleet-peers telemetry JSON: {e}")))?;
            let (report, md) =
                evaluate_mcu_fleet_peers_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "MCU fleet-peers gate failed for `{}`: {}",
                    report.product,
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            write_file_0644(&work.dir().join(REPORT_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), md.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["report"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("markdown"),
            object: made.outputs["summary"].into(),
        },
    ))
}

/// Fail-closed offline verifier for `fleet-peers-gate.json` (`gaia.mcu-fleet-peers-gate` v1).
#[node(
    id = "gaia.check.mcu-fleet-peers-gate",
    inputs(
        store,
        receipt,
        required_online_peers,
        max_degraded_peers,
        require_coordinator,
        max_rtt_p99_us,
        max_rtt_max_us,
        max_temp_c_x10
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_fleet_peers_gate(
    store: &str,
    receipt: Artifact,
    required_online_peers: i64,
    max_degraded_peers: i64,
    require_coordinator: bool,
    max_rtt_p99_us: i64,
    max_rtt_max_us: i64,
    max_temp_c_x10: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    if required_online_peers < 0 {
        return Err(fail("`required_online_peers` must be >= 0".into()));
    }
    if max_degraded_peers < 0 {
        return Err(fail("`max_degraded_peers` must be >= 0".into()));
    }
    if max_rtt_p99_us < 0 {
        return Err(fail("`max_rtt_p99_us` must be >= 0".into()));
    }
    if max_rtt_max_us < 0 {
        return Err(fail("`max_rtt_max_us` must be >= 0".into()));
    }
    let ceilings = McuFleetPeersCeilings {
        required_online_peers: required_online_peers as u64,
        max_degraded_peers: max_degraded_peers as u64,
        require_coordinator,
        max_rtt_p99_us: max_rtt_p99_us as u64,
        max_rtt_max_us: max_rtt_max_us as u64,
        max_temp_c_x10,
    };

    let in_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", in_obj.digest)
        .config(
            "required_online_peers",
            ceilings.required_online_peers.to_string(),
        )
        .config(
            "max_degraded_peers",
            ceilings.max_degraded_peers.to_string(),
        )
        .config("require_coordinator", require_coordinator.to_string())
        .config("max_rtt_p99_us", ceilings.max_rtt_p99_us.to_string())
        .config("max_rtt_max_us", ceilings.max_rtt_max_us.to_string())
        .config("max_temp_c_x10", ceilings.max_temp_c_x10.to_string())
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let in_file = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let bytes = std::fs::read(&in_file)
                .map_err(|e| fail(format!("reading fleet-peers receipt: {e}")))?;
            let verify = verify_mcu_fleet_peers_gate_bytes(&bytes, ceilings).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&verify)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            write_file_0644(&work.dir().join(VERIFY_FILE), &json).map_err(fail)
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("report"),
        object: made.outputs["report"].into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn default_ceilings() -> McuFleetPeersCeilings {
        McuFleetPeersCeilings {
            required_online_peers: 2,
            max_degraded_peers: 0,
            require_coordinator: true,
            max_rtt_p99_us: 15_000,
            max_rtt_max_us: 25_000,
            max_temp_c_x10: 780,
        }
    }

    fn clean_daedalus_payload() -> Value {
        json!({
            "capacity": 8,
            "online_peers": 3,
            "degraded_peers": 0,
            "degraded_mask": 0,
            "stale_evicted": 0,
            "dropped_full": 0,
            "coordinator_id": 1,
            "rtt_us": { "samples": 3, "avg": 2400, "p50": 2200, "p90": 3100, "p99": 3400, "max": 3600 },
            "temp_c_x10": { "samples": 3, "avg": 555, "p50": 550, "p90": 585, "p99": 595, "max": 595 },
            "peers": [
                {
                    "slot": 2,
                    "peer_id": 3,
                    "name": "cam-rear",
                    "ipv4": "10.0.0.13",
                    "transport": "usb_ncm",
                    "role": "follower",
                    "degraded": false,
                    "alert_bitmask": 0,
                    "highest_severity": 0,
                    "temp_c_x10": 595,
                    "fps_x10": 403,
                    "rtt_us": 3600,
                    "last_seen_ms": 12000,
                    "updates": 42
                },
                {
                    "slot": 0,
                    "peer_id": 1,
                    "name": "cam-lead",
                    "ipv4": "10.0.0.11",
                    "transport": "ethernet",
                    "role": "coordinator",
                    "degraded": false,
                    "alert_bitmask": 0,
                    "highest_severity": 0,
                    "temp_c_x10": 520,
                    "fps_x10": 412,
                    "rtt_us": 1400,
                    "last_seen_ms": 12000,
                    "updates": 45
                },
                {
                    "slot": 1,
                    "peer_id": 2,
                    "name_tag": "cam-side",
                    "ipv4": "10.0.0.12",
                    "transport": "ethernet",
                    "role": "follower",
                    "alert_bitmask": "0x00000000",
                    "highest_severity": "none",
                    "temp_c_x10": 550,
                    "fps_x10": 408,
                    "rtt_us": 2200,
                    "stale": false
                }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_daedalus_fleet_peers_json_reproducibly() {
        let bytes = serde_json::to_vec(&clean_daedalus_payload()).expect("json");
        let (rep_a, md_a) =
            evaluate_mcu_fleet_peers_gate("demo-product", &bytes, default_ceilings())
                .expect("eval a");
        let (rep_b, md_b) =
            evaluate_mcu_fleet_peers_gate("demo-product", &bytes, default_ceilings())
                .expect("eval b");
        assert_eq!(rep_a, rep_b);
        assert_eq!(md_a, md_b);
        assert!(rep_a.pass && rep_a.passed && rep_a.verified);
        assert_eq!(rep_a.target_count, 1);
        assert_eq!(rep_a.floor_online_peers, 3);
        assert_eq!(rep_a.total_degraded_peers, 0);
        assert_eq!(rep_a.coordinators_present, 1);
        assert_eq!(rep_a.worst_rtt_p99_us, 3400);
        assert_eq!(rep_a.worst_rtt_max_us, 3600);
        assert_eq!(rep_a.worst_temp_max_c_x10, 595);
        // Peers canonically sorted by peer_id:
        assert_eq!(rep_a.targets[0].peers[0].peer_id, 1);
        assert_eq!(rep_a.targets[0].peers[1].peer_id, 2);
        assert_eq!(rep_a.targets[0].peers[2].peer_id, 3);

        let receipt = serde_json::to_vec_pretty(&rep_a).expect("receipt");
        let receipt_val: Value = serde_json::from_slice(&receipt).expect("val");
        reject_fleet_peers_forbidden_min_keys(&receipt_val, "")
            .expect("emitted receipt must contain zero min keys");
        let ver = verify_mcu_fleet_peers_gate_bytes(&receipt, default_ceilings()).expect("verify");
        assert!(ver.pass && ver.verified);
        assert_eq!(ver.floor_online_peers, 3);
        assert_eq!(ver.worst_rtt_p99_us, 3400);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_fleet_policy_violations() {
        // 1. Forbidden `min` key
        let mut bad_min = clean_daedalus_payload();
        bad_min["min_online_peers"] = json!(2);
        let err = evaluate_mcu_fleet_peers_gate(
            "demo",
            &serde_json::to_vec(&bad_min).expect("j"),
            default_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Non-monotonic RTT window
        let mut bad_rtt = clean_daedalus_payload();
        bad_rtt["rtt_us"]["p90"] = json!(4000);
        let err = evaluate_mcu_fleet_peers_gate(
            "demo",
            &serde_json::to_vec(&bad_rtt).expect("j"),
            default_ceilings(),
        )
        .expect_err("non-monotonic rtt must fail");
        assert!(err.contains("not monotonic"), "{err}");

        // 3. online_peers mismatch
        let mut bad_cnt = clean_daedalus_payload();
        bad_cnt["online_peers"] = json!(5);
        let err = evaluate_mcu_fleet_peers_gate(
            "demo",
            &serde_json::to_vec(&bad_cnt).expect("j"),
            default_ceilings(),
        )
        .expect_err("online_peers mismatch must fail");
        assert!(err.contains("does not match non-stale peer count"), "{err}");

        // 4. Policy violations: low online, degraded, missing coordinator, high RTT, high temp
        let mut bad_pol = clean_daedalus_payload();
        bad_pol["online_peers"] = json!(1);
        bad_pol["degraded_peers"] = json!(1);
        bad_pol["coordinator_id"] = Value::Null;
        bad_pol["rtt_us"] =
            json!({ "avg": 18000, "p50": 17000, "p90": 19000, "p99": 22000, "max": 29000 });
        bad_pol["temp_c_x10"] =
            json!({ "avg": 790, "p50": 790, "p90": 800, "p99": 810, "max": 825 });
        bad_pol["peers"] = json!([{
            "peer_id": 7,
            "name_tag": "cam-hot",
            "ipv4": "10.0.0.17",
            "transport": "wifi",
            "role": "follower",
            "alert_bitmask": 4,
            "highest_severity": 3,
            "temp_c_x10": 825,
            "fps_x10": 240,
            "rtt_us": 29000,
            "stale": false
        }]);
        let (rep, _) = evaluate_mcu_fleet_peers_gate(
            "demo",
            &serde_json::to_vec(&bad_pol).expect("j"),
            default_ceilings(),
        )
        .expect("eval returns failing report");
        assert!(!rep.pass);
        let joined = rep.violations.join(" | ");
        assert!(joined.contains("below required_online_peers"), "{joined}");
        assert!(joined.contains("exceeds max_degraded_peers"), "{joined}");
        assert!(joined.contains("no active fleet coordinator"), "{joined}");
        assert!(joined.contains("exceeds max_rtt_p99_us"), "{joined}");
        assert!(joined.contains("exceeds max_rtt_max_us"), "{joined}");
        assert!(joined.contains("exceeds max_temp_c_x10"), "{joined}");

        // 5. Verifier rejects tampered receipt
        let (good, _) = evaluate_mcu_fleet_peers_gate(
            "demo",
            &serde_json::to_vec(&clean_daedalus_payload()).expect("j"),
            default_ceilings(),
        )
        .expect("good");
        let mut tampered = good;
        tampered.worst_rtt_p99_us = 100;
        let err = verify_mcu_fleet_peers_gate_bytes(
            &serde_json::to_vec(&tampered).expect("j"),
            default_ceilings(),
        )
        .expect_err("tampered aggregate must fail");
        assert!(err.contains("worst_rtt_p99_us"), "{err}");
    }
}
