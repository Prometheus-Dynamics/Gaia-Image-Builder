//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU Multi-Sink Relay Link Health Gate
//! (`gaia.report.mcu-relay-link-gate` + `gaia.check.mcu-relay-link-gate`).
//!
//! Ingests Daedalus `/v1/relay/health` telemetry (`McuRelayLinkMonitor` /
//! `write_relay_link_health_json`) verbatim as a single object, `{ "targets": [...] }`,
//! or `[...]` array. Validates monotonic `AVG/P50/P90/P99/MAX` + `lifetime_max` TX
//! latency invariants, per-sink/aggregate/lifetime count & permille rate parity, sink
//! staleness consistency, and unconditional verdict invariants, enforces configurable
//! policy ceilings with strictly zero `min_` keys, and fails closed on any `min` /
//! `min_*` / `*_min` key anywhere in the payload.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const REPORT_NAME: &str = "gaia.report.mcu-relay-link-gate";
const CHECK_NAME: &str = "gaia.check.mcu-relay-link-gate";
const RECIPE_VERSION: u32 = 1;

pub const MCU_RELAY_LINK_GATE_FORMAT: &str = "gaia.mcu-relay-link-gate";
pub const MCU_RELAY_LINK_GATE_VERIFY_FORMAT: &str = "gaia.mcu-relay-link-gate-verify";
pub const MCU_RELAY_LINK_GATE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-relay-link-gate.json";
const SUMMARY_FILE: &str = "mcu-relay-link-gate.md";
const VERIFY_FILE: &str = "mcu-relay-link-gate-verify.json";

const VALID_VERDICTS: [&str; 3] = ["healthy", "lossy", "stalled"];

/// Policy ceilings for the MCU Relay Link Health Gate (strictly zero `min_` names).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuRelayLinkPolicy {
    pub max_crc_err_rate_permille: u16,
    pub max_drop_rate_permille: u16,
    pub max_stale_sinks: u64,
    pub max_tx_p99_us: u64,
    pub require_healthy_or_lossy: bool,
}

impl Default for McuRelayLinkPolicy {
    fn default() -> Self {
        Self {
            max_crc_err_rate_permille: 0,
            max_drop_rate_permille: 0,
            max_stale_sinks: 0,
            max_tx_p99_us: 5_000,
            require_healthy_or_lossy: true,
        }
    }
}

/// Lifetime aggregate counters & permille rates from `/v1/relay/health`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayLinkLifetimeCounts {
    pub total_frames: u32,
    pub total_acked: u32,
    pub total_crc_errors: u32,
    pub total_drops: u32,
    pub total_bytes_sent: u32,
    pub crc_err_rate_permille: u16,
    pub drop_rate_permille: u16,
}

/// Monotonic encode/TX latency distribution (`AVG/P50/P90/P99/MAX` + `lifetime_max`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayLinkLatencyStats {
    pub samples: u32,
    pub avg: u32,
    pub p50: u32,
    pub p90: u32,
    pub p99: u32,
    pub max: u32,
    pub lifetime_max: u32,
}

/// Per-sink snapshot row from `/v1/relay/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayLinkSinkRow {
    pub index: u8,
    pub tag: String,
    pub frames_sent: u32,
    pub frames_acked: u32,
    pub crc_err_count: u32,
    pub drop_count: u32,
    pub bytes_sent: u32,
    pub crc_err_rate_permille: u16,
    pub drop_rate_permille: u16,
    pub last_seen_ms: u32,
    pub stale: bool,
}

/// Per-target evaluated relay link health report row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuRelayLinkTargetReport {
    pub target: String,
    pub verdict: String,
    pub window_samples: u32,
    pub windows_completed: u32,
    pub now_ms: u32,
    pub stale_timeout_ms: u32,
    pub enabled_sinks: u8,
    pub stale_sinks: u8,
    pub total_frames: u32,
    pub total_acked: u32,
    pub total_crc_errors: u32,
    pub total_drops: u32,
    pub total_bytes_sent: u32,
    pub crc_err_rate_permille: u16,
    pub drop_rate_permille: u16,
    pub tx_throughput_kbps: u32,
    pub lifetime: RelayLinkLifetimeCounts,
    pub latency_us: RelayLinkLatencyStats,
    pub sinks: Vec<RelayLinkSinkRow>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Full structured report emitted by `gaia.report.mcu-relay-link-gate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuRelayLinkGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub telemetry_sha256: String,
    pub policy: McuRelayLinkPolicy,
    pub passed: bool,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_verdict: String,
    pub total_enabled_sinks: u64,
    pub total_stale_sinks: u64,
    pub worst_stale_sinks: u8,
    pub worst_crc_err_rate_permille: u16,
    pub worst_drop_rate_permille: u16,
    pub worst_tx_p99_us: u32,
    pub worst_tx_max_us: u32,
    pub worst_tx_lifetime_max_us: u32,
    pub total_tx_throughput_kbps: u64,
    pub total_window_frames: u64,
    pub total_lifetime_frames: u64,
    pub targets: Vec<McuRelayLinkTargetReport>,
    pub violations: Vec<String>,
}

/// Fail-closed verification receipt emitted by `gaia.check.mcu-relay-link-gate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuRelayLinkGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub product: String,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub policy: McuRelayLinkPolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_verdict: String,
    pub total_enabled_sinks: u64,
    pub total_stale_sinks: u64,
    pub worst_stale_sinks: u8,
    pub worst_crc_err_rate_permille: u16,
    pub worst_drop_rate_permille: u16,
    pub worst_tx_p99_us: u32,
    pub worst_tx_max_us: u32,
    pub worst_tx_lifetime_max_us: u32,
    pub total_tx_throughput_kbps: u64,
    pub violations: Vec<String>,
}

/// Recursively rejects any JSON object key matching `min`, `min_*`, or `*_min` (case-insensitive).
pub fn reject_relay_link_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` metric key `{loc}` found in relay link payload"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_relay_link_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child = format!("{path}[{idx}]");
                reject_relay_link_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Mirrors Daedalus `permille_u32` identically so permille checks match bit-for-bit.
const fn permille_u32(num: u32, den: u32) -> u16 {
    if den == 0 {
        return 0;
    }
    if num >= den {
        return 1_000;
    }
    let pm = if num <= (u32::MAX / 1_000) {
        (num * 1_000) / den
    } else {
        match ((num >> 10) * 1_000).checked_div(den >> 10) {
            Some(v) => v,
            None => 0,
        }
    };
    if pm > 1_000 { 1_000 } else { pm as u16 }
}

/// Mirrors Daedalus `elapsed_ms_since` identically for wrap-safe stale checks.
const fn elapsed_ms_since(now_ms: u32, then_ms: u32) -> u32 {
    let d = now_ms.wrapping_sub(then_ms);
    if d < 0x8000_0000 { d } else { 0 }
}

fn verdict_rank(verdict: &str) -> Option<u8> {
    match verdict {
        "healthy" => Some(0),
        "lossy" => Some(1),
        "stalled" => Some(2),
        _ => None,
    }
}

fn worse_verdict<'a>(a: &'a str, b: &'a str) -> &'a str {
    let ra = verdict_rank(a).unwrap_or(2);
    let rb = verdict_rank(b).unwrap_or(2);
    if rb > ra { b } else { a }
}

fn parse_policy(
    max_crc_err_rate_permille: u64,
    max_drop_rate_permille: u64,
    max_stale_sinks: u64,
    max_tx_p99_us: u64,
    require_healthy_or_lossy: bool,
) -> Result<McuRelayLinkPolicy, String> {
    if max_crc_err_rate_permille > 1_000 {
        return Err(format!(
            "`max_crc_err_rate_permille` ({max_crc_err_rate_permille}) must be in 0..=1000"
        ));
    }
    if max_drop_rate_permille > 1_000 {
        return Err(format!(
            "`max_drop_rate_permille` ({max_drop_rate_permille}) must be in 0..=1000"
        ));
    }
    Ok(McuRelayLinkPolicy {
        max_crc_err_rate_permille: max_crc_err_rate_permille as u16,
        max_drop_rate_permille: max_drop_rate_permille as u16,
        max_stale_sinks,
        max_tx_p99_us,
        require_healthy_or_lossy,
    })
}

fn req_obj<'a>(
    obj: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a serde_json::Map<String, Value>, String> {
    obj.get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{ctx}: missing or non-object `{key}`"))
}

fn req_arr<'a>(
    obj: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a Vec<Value>, String> {
    obj.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{ctx}: missing or non-array `{key}`"))
}

fn req_str<'a>(
    obj: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a str, String> {
    obj.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}: missing or non-string `{key}`"))
}

fn req_bool(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<bool, String> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{ctx}: missing or non-bool `{key}`"))
}

fn req_u32(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u32, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u32 `{key}`"))?;
    u32::try_from(raw).map_err(|_| format!("{ctx}: `{key}` ({raw}) exceeds u32::MAX"))
}

fn req_u8(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u8, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u8 `{key}`"))?;
    u8::try_from(raw).map_err(|_| format!("{ctx}: `{key}` ({raw}) exceeds u8::MAX"))
}

fn req_permille(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u16, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u16 `{key}`"))?;
    if raw > 1_000 {
        return Err(format!("{ctx}: `{key}` ({raw}) exceeds 1000 permille"));
    }
    Ok(raw as u16)
}

fn parse_lifetime(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<RelayLinkLifetimeCounts, String> {
    let lt = RelayLinkLifetimeCounts {
        total_frames: req_u32(obj, "total_frames", ctx)?,
        total_acked: req_u32(obj, "total_acked", ctx)?,
        total_crc_errors: req_u32(obj, "total_crc_errors", ctx)?,
        total_drops: req_u32(obj, "total_drops", ctx)?,
        total_bytes_sent: req_u32(obj, "total_bytes_sent", ctx)?,
        crc_err_rate_permille: req_permille(obj, "crc_err_rate_permille", ctx)?,
        drop_rate_permille: req_permille(obj, "drop_rate_permille", ctx)?,
    };
    validate_lifetime(&lt, ctx)?;
    Ok(lt)
}

fn validate_lifetime(lt: &RelayLinkLifetimeCounts, ctx: &str) -> Result<(), String> {
    if lt.total_acked > lt.total_frames {
        return Err(format!(
            "{ctx}: total_acked ({}) exceeds total_frames ({})",
            lt.total_acked, lt.total_frames
        ));
    }
    if lt.total_crc_errors > lt.total_frames {
        return Err(format!(
            "{ctx}: total_crc_errors ({}) exceeds total_frames ({})",
            lt.total_crc_errors, lt.total_frames
        ));
    }
    if lt.total_drops > lt.total_frames {
        return Err(format!(
            "{ctx}: total_drops ({}) exceeds total_frames ({})",
            lt.total_drops, lt.total_frames
        ));
    }
    let exp_crc = permille_u32(lt.total_crc_errors, lt.total_frames);
    if lt.crc_err_rate_permille != exp_crc {
        return Err(format!(
            "{ctx}: crc_err_rate_permille ({}) != expected {exp_crc} ({}/{})",
            lt.crc_err_rate_permille, lt.total_crc_errors, lt.total_frames
        ));
    }
    let exp_drop = permille_u32(lt.total_drops, lt.total_frames);
    if lt.drop_rate_permille != exp_drop {
        return Err(format!(
            "{ctx}: drop_rate_permille ({}) != expected {exp_drop} ({}/{})",
            lt.drop_rate_permille, lt.total_drops, lt.total_frames
        ));
    }
    Ok(())
}

fn parse_latency(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<RelayLinkLatencyStats, String> {
    let lat = RelayLinkLatencyStats {
        samples: req_u32(obj, "samples", ctx)?,
        avg: req_u32(obj, "avg", ctx)?,
        p50: req_u32(obj, "p50", ctx)?,
        p90: req_u32(obj, "p90", ctx)?,
        p99: req_u32(obj, "p99", ctx)?,
        max: req_u32(obj, "max", ctx)?,
        lifetime_max: req_u32(obj, "lifetime_max", ctx)?,
    };
    validate_latency(&lat, ctx)?;
    Ok(lat)
}

fn validate_latency(lat: &RelayLinkLatencyStats, ctx: &str) -> Result<(), String> {
    if lat.samples == 0 {
        if lat.avg != 0 || lat.p50 != 0 || lat.p90 != 0 || lat.p99 != 0 || lat.max != 0 {
            return Err(format!(
                "{ctx}: latency_us has samples=0 but non-zero distribution stats (avg={}, p50={}, p90={}, p99={}, max={})",
                lat.avg, lat.p50, lat.p90, lat.p99, lat.max
            ));
        }
        return Ok(());
    }
    if !(lat.p50 <= lat.p90
        && lat.p90 <= lat.p99
        && lat.p99 <= lat.max
        && lat.max <= lat.lifetime_max)
    {
        return Err(format!(
            "{ctx}: latency_us non-monotonic percentiles/max (p50={}, p90={}, p99={}, max={}, lifetime_max={})",
            lat.p50, lat.p90, lat.p99, lat.max, lat.lifetime_max
        ));
    }
    if lat.avg > lat.max {
        return Err(format!(
            "{ctx}: latency_us avg ({}) exceeds max ({})",
            lat.avg, lat.max
        ));
    }
    Ok(())
}

fn parse_sink(val: &Value, ctx: &str) -> Result<RelayLinkSinkRow, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx}: sink entry must be a JSON object"))?;
    let index = req_u8(obj, "index", ctx)?;
    let tag = req_str(obj, "tag", ctx)?.trim().to_string();
    if tag.is_empty() {
        return Err(format!("{ctx}: sink tag must be non-empty"));
    }
    Ok(RelayLinkSinkRow {
        index,
        tag,
        frames_sent: req_u32(obj, "frames_sent", ctx)?,
        frames_acked: req_u32(obj, "frames_acked", ctx)?,
        crc_err_count: req_u32(obj, "crc_err_count", ctx)?,
        drop_count: req_u32(obj, "drop_count", ctx)?,
        bytes_sent: req_u32(obj, "bytes_sent", ctx)?,
        crc_err_rate_permille: req_permille(obj, "crc_err_rate_permille", ctx)?,
        drop_rate_permille: req_permille(obj, "drop_rate_permille", ctx)?,
        last_seen_ms: req_u32(obj, "last_seen_ms", ctx)?,
        stale: req_bool(obj, "stale", ctx)?,
    })
}

fn validate_target_invariants(t: &McuRelayLinkTargetReport) -> Result<(), String> {
    let ctx = format!("target `{}`", t.target);
    if t.target.trim().is_empty() {
        return Err("relay link target name must be non-empty".into());
    }
    if !VALID_VERDICTS.contains(&t.verdict.as_str()) {
        return Err(format!(
            "{ctx}: invalid verdict `{}` (expected healthy|lossy|stalled)",
            t.verdict
        ));
    }
    if t.window_samples == 0 {
        return Err(format!("{ctx}: window_samples must be >= 1"));
    }
    if t.stale_timeout_ms == 0 {
        return Err(format!("{ctx}: stale_timeout_ms must be >= 1"));
    }
    if t.stale_sinks > t.enabled_sinks {
        return Err(format!(
            "{ctx}: stale_sinks ({}) exceeds enabled_sinks ({})",
            t.stale_sinks, t.enabled_sinks
        ));
    }

    // Aggregate count bounds & permille parity.
    if t.total_acked > t.total_frames {
        return Err(format!(
            "{ctx}: total_acked ({}) exceeds total_frames ({})",
            t.total_acked, t.total_frames
        ));
    }
    if t.total_crc_errors > t.total_frames {
        return Err(format!(
            "{ctx}: total_crc_errors ({}) exceeds total_frames ({})",
            t.total_crc_errors, t.total_frames
        ));
    }
    if t.total_drops > t.total_frames {
        return Err(format!(
            "{ctx}: total_drops ({}) exceeds total_frames ({})",
            t.total_drops, t.total_frames
        ));
    }
    let exp_crc_pm = permille_u32(t.total_crc_errors, t.total_frames);
    if t.crc_err_rate_permille != exp_crc_pm {
        return Err(format!(
            "{ctx}: crc_err_rate_permille ({}) != expected {exp_crc_pm} ({}/{})",
            t.crc_err_rate_permille, t.total_crc_errors, t.total_frames
        ));
    }
    let exp_drop_pm = permille_u32(t.total_drops, t.total_frames);
    if t.drop_rate_permille != exp_drop_pm {
        return Err(format!(
            "{ctx}: drop_rate_permille ({}) != expected {exp_drop_pm} ({}/{})",
            t.drop_rate_permille, t.total_drops, t.total_frames
        ));
    }
    if t.total_bytes_sent == 0 && t.tx_throughput_kbps != 0 {
        return Err(format!(
            "{ctx}: total_bytes_sent=0 requires tx_throughput_kbps=0 (got {})",
            t.tx_throughput_kbps
        ));
    }

    // Window vs window_samples / windows_completed invariants.
    if t.windows_completed > 0 {
        if t.total_frames != t.window_samples {
            return Err(format!(
                "{ctx}: windows_completed={} requires total_frames ({}) == window_samples ({})",
                t.windows_completed, t.total_frames, t.window_samples
            ));
        }
    } else if t.total_frames > t.window_samples {
        return Err(format!(
            "{ctx}: total_frames ({}) exceeds window_samples ({})",
            t.total_frames, t.window_samples
        ));
    }

    // Lifetime invariants & monotonicity vs window.
    validate_lifetime(&t.lifetime, &format!("{ctx}.lifetime"))?;
    let expected_completed = u64::from(t.windows_completed) * u64::from(t.window_samples);
    if u64::from(t.lifetime.total_frames) < expected_completed {
        return Err(format!(
            "{ctx}: lifetime.total_frames ({}) < windows_completed * window_samples ({expected_completed})",
            t.lifetime.total_frames
        ));
    }
    if t.lifetime.total_frames < t.total_frames
        || t.lifetime.total_acked < t.total_acked
        || t.lifetime.total_crc_errors < t.total_crc_errors
        || t.lifetime.total_drops < t.total_drops
        || t.lifetime.total_bytes_sent < t.total_bytes_sent
    {
        return Err(format!(
            "{ctx}: lifetime counters must be >= window counters"
        ));
    }

    // Latency invariants & sample count lockstep with total_frames.
    validate_latency(&t.latency_us, &format!("{ctx}.latency_us"))?;
    if t.latency_us.samples != t.total_frames {
        return Err(format!(
            "{ctx}: latency_us.samples ({}) != total_frames ({})",
            t.latency_us.samples, t.total_frames
        ));
    }
    if t.lifetime.total_frames == 0 && t.latency_us.lifetime_max != 0 {
        return Err(format!(
            "{ctx}: lifetime.total_frames=0 requires latency_us.lifetime_max=0 (got {})",
            t.latency_us.lifetime_max
        ));
    }

    // Per-sink & aggregate parity.
    if t.sinks.len() != usize::from(t.enabled_sinks) {
        return Err(format!(
            "{ctx}: sinks.len() ({}) != enabled_sinks ({})",
            t.sinks.len(),
            t.enabled_sinks
        ));
    }

    let mut seen_indices = BTreeSet::new();
    let mut sum_frames = 0u64;
    let mut sum_acked = 0u64;
    let mut sum_crc = 0u64;
    let mut sum_drops = 0u64;
    let mut sum_bytes = 0u64;
    let mut counted_stale = 0u8;

    for s in &t.sinks {
        let sctx = format!("{ctx}.sinks[{}]", s.index);
        if !seen_indices.insert(s.index) {
            return Err(format!("{ctx}: duplicate sink index {}", s.index));
        }
        if s.tag.trim().is_empty() {
            return Err(format!("{sctx}: sink tag must be non-empty"));
        }
        if s.frames_acked > s.frames_sent {
            return Err(format!(
                "{sctx}: frames_acked ({}) exceeds frames_sent ({})",
                s.frames_acked, s.frames_sent
            ));
        }
        if s.crc_err_count > s.frames_sent {
            return Err(format!(
                "{sctx}: crc_err_count ({}) exceeds frames_sent ({})",
                s.crc_err_count, s.frames_sent
            ));
        }
        if s.drop_count > s.frames_sent {
            return Err(format!(
                "{sctx}: drop_count ({}) exceeds frames_sent ({})",
                s.drop_count, s.frames_sent
            ));
        }
        let s_exp_crc = permille_u32(s.crc_err_count, s.frames_sent);
        if s.crc_err_rate_permille != s_exp_crc {
            return Err(format!(
                "{sctx}: crc_err_rate_permille ({}) != expected {s_exp_crc} ({}/{})",
                s.crc_err_rate_permille, s.crc_err_count, s.frames_sent
            ));
        }
        let s_exp_drop = permille_u32(s.drop_count, s.frames_sent);
        if s.drop_rate_permille != s_exp_drop {
            return Err(format!(
                "{sctx}: drop_rate_permille ({}) != expected {s_exp_drop} ({}/{})",
                s.drop_rate_permille, s.drop_count, s.frames_sent
            ));
        }

        let elapsed = elapsed_ms_since(t.now_ms, s.last_seen_ms);
        let timed_out = elapsed >= t.stale_timeout_ms;
        if s.frames_sent > 0 && s.stale != timed_out {
            return Err(format!(
                "{sctx}: stale ({}) contradicts elapsed_ms={elapsed} vs stale_timeout_ms={}",
                s.stale, t.stale_timeout_ms
            ));
        }
        if s.stale && !timed_out {
            return Err(format!(
                "{sctx}: stale=true but elapsed_ms={elapsed} < stale_timeout_ms={}",
                t.stale_timeout_ms
            ));
        }
        if s.stale {
            counted_stale = counted_stale.saturating_add(1);
        }

        sum_frames = sum_frames.saturating_add(u64::from(s.frames_sent));
        sum_acked = sum_acked.saturating_add(u64::from(s.frames_acked));
        sum_crc = sum_crc.saturating_add(u64::from(s.crc_err_count));
        sum_drops = sum_drops.saturating_add(u64::from(s.drop_count));
        sum_bytes = sum_bytes.saturating_add(u64::from(s.bytes_sent));
    }

    if counted_stale != t.stale_sinks {
        return Err(format!(
            "{ctx}: stale_sinks ({}) != count of stale sink entries ({counted_stale})",
            t.stale_sinks
        ));
    }
    if sum_frames != u64::from(t.total_frames) {
        return Err(format!(
            "{ctx}: sum(sinks.frames_sent) ({sum_frames}) != total_frames ({})",
            t.total_frames
        ));
    }
    if sum_acked != u64::from(t.total_acked) {
        return Err(format!(
            "{ctx}: sum(sinks.frames_acked) ({sum_acked}) != total_acked ({})",
            t.total_acked
        ));
    }
    if sum_crc != u64::from(t.total_crc_errors) {
        return Err(format!(
            "{ctx}: sum(sinks.crc_err_count) ({sum_crc}) != total_crc_errors ({})",
            t.total_crc_errors
        ));
    }
    if sum_drops != u64::from(t.total_drops) {
        return Err(format!(
            "{ctx}: sum(sinks.drop_count) ({sum_drops}) != total_drops ({})",
            t.total_drops
        ));
    }
    if sum_bytes != u64::from(t.total_bytes_sent) {
        return Err(format!(
            "{ctx}: sum(sinks.bytes_sent) ({sum_bytes}) != total_bytes_sent ({})",
            t.total_bytes_sent
        ));
    }

    // Unconditional verdict invariants across all valid RelayLinkConfig values.
    if t.enabled_sinks > 0 && t.stale_sinks >= t.enabled_sinks && t.verdict != "stalled" {
        return Err(format!(
            "{ctx}: all enabled sinks ({}) are stale -> requires verdict=`stalled` (got `{}`)",
            t.enabled_sinks, t.verdict
        ));
    }
    if t.stale_sinks > 0 && t.verdict == "healthy" {
        return Err(format!(
            "{ctx}: stale_sinks={} cannot produce verdict=`healthy`",
            t.stale_sinks
        ));
    }
    if t.stale_sinks == 0
        && (t.total_frames == 0
            || (t.total_crc_errors == 0 && t.total_drops == 0 && t.latency_us.p99 == 0))
        && t.verdict != "healthy"
    {
        return Err(format!(
            "{ctx}: zero stale sinks, zero errors/drops, and zero p99 latency cannot produce verdict `{}` (expected `healthy`)",
            t.verdict
        ));
    }

    Ok(())
}

fn evaluate_target_policy(
    t: &McuRelayLinkTargetReport,
    policy: &McuRelayLinkPolicy,
) -> Vec<String> {
    let mut violations = Vec::new();
    if policy.require_healthy_or_lossy && t.verdict == "stalled" {
        violations.push(format!(
            "target `{}`: verdict is `stalled` (require_healthy_or_lossy=true)",
            t.target
        ));
    }
    if t.crc_err_rate_permille > policy.max_crc_err_rate_permille {
        violations.push(format!(
            "target `{}`: crc_err_rate_permille {} exceeds max_crc_err_rate_permille {}",
            t.target, t.crc_err_rate_permille, policy.max_crc_err_rate_permille
        ));
    }
    if t.drop_rate_permille > policy.max_drop_rate_permille {
        violations.push(format!(
            "target `{}`: drop_rate_permille {} exceeds max_drop_rate_permille {}",
            t.target, t.drop_rate_permille, policy.max_drop_rate_permille
        ));
    }
    if u64::from(t.stale_sinks) > policy.max_stale_sinks {
        violations.push(format!(
            "target `{}`: stale_sinks {} exceeds max_stale_sinks {}",
            t.target, t.stale_sinks, policy.max_stale_sinks
        ));
    }
    if u64::from(t.latency_us.p99) > policy.max_tx_p99_us {
        violations.push(format!(
            "target `{}`: latency_us.p99 {} us exceeds max_tx_p99_us {} us",
            t.target, t.latency_us.p99, policy.max_tx_p99_us
        ));
    }
    violations
}

fn extract_target_name(obj: &serde_json::Map<String, Value>, fallback: &str) -> String {
    for key in ["target", "name", "id", "device"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    fallback.to_string()
}

fn parse_target_entry(
    val: &Value,
    fallback_name: &str,
    policy: &McuRelayLinkPolicy,
) -> Result<McuRelayLinkTargetReport, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{fallback_name}: target entry must be a JSON object"))?;
    let target = extract_target_name(obj, fallback_name);
    let ctx = format!("target `{target}`");

    let verdict = req_str(obj, "verdict", &ctx)?.to_string();
    let window_samples = req_u32(obj, "window_samples", &ctx)?;
    let windows_completed = req_u32(obj, "windows_completed", &ctx)?;
    let now_ms = req_u32(obj, "now_ms", &ctx)?;
    let stale_timeout_ms = req_u32(obj, "stale_timeout_ms", &ctx)?;
    let enabled_sinks = req_u8(obj, "enabled_sinks", &ctx)?;
    let stale_sinks = req_u8(obj, "stale_sinks", &ctx)?;
    let total_frames = req_u32(obj, "total_frames", &ctx)?;
    let total_acked = req_u32(obj, "total_acked", &ctx)?;
    let total_crc_errors = req_u32(obj, "total_crc_errors", &ctx)?;
    let total_drops = req_u32(obj, "total_drops", &ctx)?;
    let total_bytes_sent = req_u32(obj, "total_bytes_sent", &ctx)?;
    let crc_err_rate_permille = req_permille(obj, "crc_err_rate_permille", &ctx)?;
    let drop_rate_permille = req_permille(obj, "drop_rate_permille", &ctx)?;
    let tx_throughput_kbps = req_u32(obj, "tx_throughput_kbps", &ctx)?;

    let lifetime = parse_lifetime(req_obj(obj, "lifetime", &ctx)?, &format!("{ctx}.lifetime"))?;
    let latency_us = parse_latency(
        req_obj(obj, "latency_us", &ctx)?,
        &format!("{ctx}.latency_us"),
    )?;
    let raw_sinks = req_arr(obj, "sinks", &ctx)?;
    let mut sinks = Vec::with_capacity(raw_sinks.len());
    for (i, sv) in raw_sinks.iter().enumerate() {
        sinks.push(parse_sink(sv, &format!("{ctx}.sinks[{i}]"))?);
    }
    sinks.sort_by_key(|s| s.index);

    let mut report = McuRelayLinkTargetReport {
        target,
        verdict,
        window_samples,
        windows_completed,
        now_ms,
        stale_timeout_ms,
        enabled_sinks,
        stale_sinks,
        total_frames,
        total_acked,
        total_crc_errors,
        total_drops,
        total_bytes_sent,
        crc_err_rate_permille,
        drop_rate_permille,
        tx_throughput_kbps,
        lifetime,
        latency_us,
        sinks,
        passed: true,
        violations: Vec::new(),
    };
    validate_target_invariants(&report)?;
    let violations = evaluate_target_policy(&report, policy);
    report.passed = violations.is_empty();
    report.violations = violations;
    Ok(report)
}

/// Evaluates raw `/v1/relay/health` JSON bytes into a deterministic [`McuRelayLinkGateReport`].
pub fn evaluate_mcu_relay_link_payload(
    product: &str,
    telemetry_bytes: &[u8],
    telemetry_sha256: &str,
    policy: &McuRelayLinkPolicy,
) -> Result<McuRelayLinkGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".into());
    }
    let root: Value = serde_json::from_slice(telemetry_bytes)
        .map_err(|e| format!("parsing relay link telemetry JSON: {e}"))?;
    reject_relay_link_forbidden_min_keys(&root, "")?;

    let mut targets = match &root {
        Value::Array(items) => {
            if items.is_empty() {
                return Err("relay link array must contain at least one target".into());
            }
            let mut parsed = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                let fallback = format!("target-{idx}");
                parsed.push(parse_target_entry(item, &fallback, policy)?);
            }
            parsed
        }
        Value::Object(map) => {
            if let Some(arr) = map.get("targets") {
                let items = arr
                    .as_array()
                    .ok_or_else(|| "`targets` field must be a JSON array".to_string())?;
                if items.is_empty() {
                    return Err("`targets` array must contain at least one target".into());
                }
                let mut parsed = Vec::with_capacity(items.len());
                for (idx, item) in items.iter().enumerate() {
                    let fallback = format!("target-{idx}");
                    parsed.push(parse_target_entry(item, &fallback, policy)?);
                }
                parsed
            } else {
                vec![parse_target_entry(&root, "relay", policy)?]
            }
        }
        _ => {
            return Err(
                "relay link telemetry must be a JSON object, `{ \"targets\": [...] }`, or `[...]` array"
                    .into(),
            );
        }
    };

    targets.sort_by(|a, b| a.target.cmp(&b.target));
    let mut seen = BTreeSet::new();
    for t in &targets {
        if !seen.insert(t.target.clone()) {
            return Err(format!("duplicate relay link target name `{}`", t.target));
        }
    }

    let mut passing_targets = 0usize;
    let mut failing_targets = 0usize;
    let mut worst_verdict = "healthy";
    let mut total_enabled_sinks = 0u64;
    let mut total_stale_sinks = 0u64;
    let mut worst_stale_sinks = 0u8;
    let mut worst_crc_err_rate_permille = 0u16;
    let mut worst_drop_rate_permille = 0u16;
    let mut worst_tx_p99_us = 0u32;
    let mut worst_tx_max_us = 0u32;
    let mut worst_tx_lifetime_max_us = 0u32;
    let mut total_tx_throughput_kbps = 0u64;
    let mut total_window_frames = 0u64;
    let mut total_lifetime_frames = 0u64;
    let mut all_violations = Vec::new();

    for t in &targets {
        if t.passed {
            passing_targets += 1;
        } else {
            failing_targets += 1;
        }
        worst_verdict = worse_verdict(worst_verdict, &t.verdict);
        total_enabled_sinks = total_enabled_sinks.saturating_add(u64::from(t.enabled_sinks));
        total_stale_sinks = total_stale_sinks.saturating_add(u64::from(t.stale_sinks));
        worst_stale_sinks = worst_stale_sinks.max(t.stale_sinks);
        worst_crc_err_rate_permille = worst_crc_err_rate_permille.max(t.crc_err_rate_permille);
        worst_drop_rate_permille = worst_drop_rate_permille.max(t.drop_rate_permille);
        worst_tx_p99_us = worst_tx_p99_us.max(t.latency_us.p99);
        worst_tx_max_us = worst_tx_max_us.max(t.latency_us.max);
        worst_tx_lifetime_max_us = worst_tx_lifetime_max_us.max(t.latency_us.lifetime_max);
        total_tx_throughput_kbps =
            total_tx_throughput_kbps.saturating_add(u64::from(t.tx_throughput_kbps));
        total_window_frames = total_window_frames.saturating_add(u64::from(t.total_frames));
        total_lifetime_frames =
            total_lifetime_frames.saturating_add(u64::from(t.lifetime.total_frames));
        all_violations.extend(t.violations.iter().cloned());
    }

    let report = McuRelayLinkGateReport {
        format: MCU_RELAY_LINK_GATE_FORMAT.to_string(),
        version: MCU_RELAY_LINK_GATE_VERSION,
        product: product.to_string(),
        telemetry_sha256: telemetry_sha256.to_string(),
        policy: *policy,
        passed: failing_targets == 0 && all_violations.is_empty(),
        target_count: targets.len(),
        passing_targets,
        failing_targets,
        worst_verdict: worst_verdict.to_string(),
        total_enabled_sinks,
        total_stale_sinks,
        worst_stale_sinks,
        worst_crc_err_rate_permille,
        worst_drop_rate_permille,
        worst_tx_p99_us,
        worst_tx_max_us,
        worst_tx_lifetime_max_us,
        total_tx_throughput_kbps,
        total_window_frames,
        total_lifetime_frames,
        targets,
        violations: all_violations,
    };

    let val = serde_json::to_value(&report)
        .map_err(|e| format!("encoding relay link report for min-key audit: {e}"))?;
    reject_relay_link_forbidden_min_keys(&val, "")?;
    Ok(report)
}

/// Fail-closed verifier for `gaia.mcu-relay-link-gate` reports.
pub fn verify_mcu_relay_link_gate_report(
    report_bytes: &[u8],
    report_sha256: &str,
    policy: &McuRelayLinkPolicy,
) -> Result<McuRelayLinkGateVerifyReceipt, String> {
    let raw: Value = serde_json::from_slice(report_bytes)
        .map_err(|e| format!("parsing relay link gate report JSON: {e}"))?;
    reject_relay_link_forbidden_min_keys(&raw, "")?;

    let report: McuRelayLinkGateReport = serde_json::from_value(raw)
        .map_err(|e| format!("deserializing relay link gate report: {e}"))?;

    if report.format != MCU_RELAY_LINK_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_RELAY_LINK_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_RELAY_LINK_GATE_VERSION {
        return Err(format!(
            "unexpected report version {} (expected {MCU_RELAY_LINK_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("report `product` must be non-empty".into());
    }
    if report.telemetry_sha256.len() != 64
        || !report
            .telemetry_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    {
        return Err(format!(
            "report `telemetry_sha256` must be a 64-character hex digest (got `{}`)",
            report.telemetry_sha256
        ));
    }
    if report.targets.is_empty() || report.target_count != report.targets.len() {
        return Err(format!(
            "report `target_count` ({}) must be non-zero and match targets.len() ({})",
            report.target_count,
            report.targets.len()
        ));
    }

    let mut prev_name: Option<&str> = None;
    let mut passing_targets = 0usize;
    let mut failing_targets = 0usize;
    let mut worst_verdict = "healthy";
    let mut total_enabled_sinks = 0u64;
    let mut total_stale_sinks = 0u64;
    let mut worst_stale_sinks = 0u8;
    let mut worst_crc_err_rate_permille = 0u16;
    let mut worst_drop_rate_permille = 0u16;
    let mut worst_tx_p99_us = 0u32;
    let mut worst_tx_max_us = 0u32;
    let mut worst_tx_lifetime_max_us = 0u32;
    let mut total_tx_throughput_kbps = 0u64;
    let mut total_window_frames = 0u64;
    let mut total_lifetime_frames = 0u64;
    let mut embedded_violations = Vec::new();
    let mut verify_violations = Vec::new();

    for t in &report.targets {
        if let Some(prev) = prev_name
            && t.target.as_str() <= prev
        {
            return Err(format!(
                "report targets must be strictly sorted and unique (`{}` after `{prev}`)",
                t.target
            ));
        }
        prev_name = Some(t.target.as_str());

        validate_target_invariants(t)?;

        let recomputed_embedded = evaluate_target_policy(t, &report.policy);
        let embedded_pass = recomputed_embedded.is_empty();
        if t.passed != embedded_pass || t.violations != recomputed_embedded {
            return Err(format!(
                "target `{}` pass/violations tampered relative to embedded policy",
                t.target
            ));
        }
        embedded_violations.extend(recomputed_embedded);

        let recomputed_verify = evaluate_target_policy(t, policy);
        if recomputed_verify.is_empty() {
            passing_targets += 1;
        } else {
            failing_targets += 1;
            verify_violations.extend(recomputed_verify);
        }

        worst_verdict = worse_verdict(worst_verdict, &t.verdict);
        total_enabled_sinks = total_enabled_sinks.saturating_add(u64::from(t.enabled_sinks));
        total_stale_sinks = total_stale_sinks.saturating_add(u64::from(t.stale_sinks));
        worst_stale_sinks = worst_stale_sinks.max(t.stale_sinks);
        worst_crc_err_rate_permille = worst_crc_err_rate_permille.max(t.crc_err_rate_permille);
        worst_drop_rate_permille = worst_drop_rate_permille.max(t.drop_rate_permille);
        worst_tx_p99_us = worst_tx_p99_us.max(t.latency_us.p99);
        worst_tx_max_us = worst_tx_max_us.max(t.latency_us.max);
        worst_tx_lifetime_max_us = worst_tx_lifetime_max_us.max(t.latency_us.lifetime_max);
        total_tx_throughput_kbps =
            total_tx_throughput_kbps.saturating_add(u64::from(t.tx_throughput_kbps));
        total_window_frames = total_window_frames.saturating_add(u64::from(t.total_frames));
        total_lifetime_frames =
            total_lifetime_frames.saturating_add(u64::from(t.lifetime.total_frames));
    }

    let embedded_passing = report.targets.iter().filter(|t| t.passed).count();
    let embedded_failing = report.targets.len() - embedded_passing;
    if report.passing_targets != embedded_passing
        || report.failing_targets != embedded_failing
        || report.passed != (embedded_failing == 0 && embedded_violations.is_empty())
        || report.violations != embedded_violations
    {
        return Err("report pass/fail counts or violations tampered".into());
    }
    if report.worst_verdict != worst_verdict
        || report.total_enabled_sinks != total_enabled_sinks
        || report.total_stale_sinks != total_stale_sinks
        || report.worst_stale_sinks != worst_stale_sinks
        || report.worst_crc_err_rate_permille != worst_crc_err_rate_permille
        || report.worst_drop_rate_permille != worst_drop_rate_permille
        || report.worst_tx_p99_us != worst_tx_p99_us
        || report.worst_tx_max_us != worst_tx_max_us
        || report.worst_tx_lifetime_max_us != worst_tx_lifetime_max_us
        || report.total_tx_throughput_kbps != total_tx_throughput_kbps
        || report.total_window_frames != total_window_frames
        || report.total_lifetime_frames != total_lifetime_frames
    {
        return Err("report rollup summary fields do not match targets".into());
    }

    if !report.passed {
        return Err(format!(
            "relay link gate report for `{}` did not pass: {}",
            report.product,
            report.violations.join("; ")
        ));
    }
    if !verify_violations.is_empty() {
        return Err(format!(
            "relay link gate verification failed for `{}`: {}",
            report.product,
            verify_violations.join("; ")
        ));
    }

    let receipt = McuRelayLinkGateVerifyReceipt {
        format: MCU_RELAY_LINK_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_RELAY_LINK_GATE_VERSION,
        verified: true,
        product: report.product,
        report_sha256: report_sha256.to_string(),
        telemetry_sha256: report.telemetry_sha256,
        policy: *policy,
        target_count: report.target_count,
        passing_targets,
        failing_targets,
        worst_verdict: worst_verdict.to_string(),
        total_enabled_sinks,
        total_stale_sinks,
        worst_stale_sinks,
        worst_crc_err_rate_permille,
        worst_drop_rate_permille,
        worst_tx_p99_us,
        worst_tx_max_us,
        worst_tx_lifetime_max_us,
        total_tx_throughput_kbps,
        violations: verify_violations,
    };

    let val = serde_json::to_value(&receipt)
        .map_err(|e| format!("encoding relay link verify receipt: {e}"))?;
    reject_relay_link_forbidden_min_keys(&val, "")?;
    Ok(receipt)
}

fn fmt_permille(pm: u16) -> String {
    format!("{}.{}%", pm / 10, pm % 10)
}

/// Renders deterministic Markdown summary for `mcu-relay-link-gate.md`.
pub fn render_mcu_relay_link_markdown(report: &McuRelayLinkGateReport) -> String {
    let mut md = String::new();
    let status = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        md,
        "# MCU Multi-Sink Relay Link Health Gate — `{}` ({status})\n",
        report.product
    );
    let _ = writeln!(
        md,
        "- **Targets**: {} ({} pass, {} fail)",
        report.target_count, report.passing_targets, report.failing_targets
    );
    let _ = writeln!(md, "- **Worst Verdict**: `{}`", report.worst_verdict);
    let _ = writeln!(
        md,
        "- **Sinks**: {} enabled, {} stale (worst per target: {}, max {})",
        report.total_enabled_sinks,
        report.total_stale_sinks,
        report.worst_stale_sinks,
        report.policy.max_stale_sinks,
    );
    let _ = writeln!(
        md,
        "- **Worst Rates**: CRC {} (max {}), drop {} (max {})",
        fmt_permille(report.worst_crc_err_rate_permille),
        fmt_permille(report.policy.max_crc_err_rate_permille),
        fmt_permille(report.worst_drop_rate_permille),
        fmt_permille(report.policy.max_drop_rate_permille),
    );
    let _ = writeln!(
        md,
        "- **Worst TX Latency**: P99 {} us (max {} us), MAX {} us, Lifetime MAX {} us",
        report.worst_tx_p99_us,
        report.policy.max_tx_p99_us,
        report.worst_tx_max_us,
        report.worst_tx_lifetime_max_us,
    );
    let _ = writeln!(
        md,
        "- **Aggregate TX Throughput**: {} kbps (`require_healthy_or_lossy={}`)\n",
        report.total_tx_throughput_kbps, report.policy.require_healthy_or_lossy
    );

    let _ = writeln!(
        md,
        "| Target | Verdict | Sinks (Stale) | Frames (Acked) | CRC | Drop | Throughput | TX AVG/P50/P90/P99/MAX/LifeMAX (us) | Status |"
    );
    let _ = writeln!(
        md,
        "|--------|---------|--------------:|---------------:|----:|-----:|-----------:|-------------------------------------|--------|"
    );
    for t in &report.targets {
        let row_status = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            md,
            "| `{}` | `{}` | {} ({}) | {} ({}) | {} ({}) | {} ({}) | {} kbps | {}/{}/{}/{}/{}/{} | {} |",
            t.target,
            t.verdict,
            t.enabled_sinks,
            t.stale_sinks,
            t.total_frames,
            t.total_acked,
            fmt_permille(t.crc_err_rate_permille),
            t.total_crc_errors,
            fmt_permille(t.drop_rate_permille),
            t.total_drops,
            t.tx_throughput_kbps,
            t.latency_us.avg,
            t.latency_us.p50,
            t.latency_us.p90,
            t.latency_us.p99,
            t.latency_us.max,
            t.latency_us.lifetime_max,
            row_status,
        );
    }

    if !report.violations.is_empty() {
        let _ = writeln!(md, "\n## Violations\n");
        for v in &report.violations {
            let _ = writeln!(md, "- {v}");
        }
    }

    md
}

fn resolve_artifact_file(
    store: &Store,
    artifact: &Artifact,
    label: &str,
) -> Result<(gaia_store::ObjectRef, std::path::PathBuf), String> {
    let obj = artifact
        .object
        .object_ref()
        .ok_or_else(|| format!("`{label}` artifact is not in the store"))?;
    let path = store.path(&obj);
    if path.is_file() {
        return Ok((obj, path));
    }
    if path.is_dir() {
        let mut files = Vec::new();
        for ent in
            std::fs::read_dir(&path).map_err(|e| format!("reading `{label}` artifact dir: {e}"))?
        {
            let ent = ent.map_err(|e| format!("`{label}` dir entry: {e}"))?;
            let ep = ent.path();
            if ep.is_file() {
                files.push(ep);
            }
        }
        files.sort();
        if files.len() == 1 {
            return Ok((obj, files.remove(0)));
        }
        return Err(format!(
            "`{label}` artifact directory expected 1 file, found {}",
            files.len()
        ));
    }
    Err(format!("`{label}` artifact path does not exist"))
}

/// Evaluates Daedalus `/v1/relay/health` telemetry against policy ceilings and emits
/// `mcu-relay-link-gate.json` + `mcu-relay-link-gate.md`.
#[node(
    id = "gaia.report.mcu-relay-link-gate",
    inputs(
        store,
        product,
        telemetry,
        max_crc_err_rate_permille,
        max_drop_rate_permille,
        max_stale_sinks,
        max_tx_p99_us,
        require_healthy_or_lossy,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_relay_link_gate(
    store: &str,
    product: &str,
    telemetry: Artifact,
    max_crc_err_rate_permille: u64,
    max_drop_rate_permille: u64,
    max_stale_sinks: u64,
    max_tx_p99_us: u64,
    require_healthy_or_lossy: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);
    let product = product.trim();
    if product.is_empty() {
        return Err(fail("`product` must be non-empty".into()));
    }
    let policy = parse_policy(
        max_crc_err_rate_permille,
        max_drop_rate_permille,
        max_stale_sinks,
        max_tx_p99_us,
        require_healthy_or_lossy,
    )
    .map_err(fail)?;
    let (tel_obj, tel_path) =
        resolve_artifact_file(&store, &telemetry, "telemetry").map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product)
        .config(
            "max_crc_err_rate_permille",
            policy.max_crc_err_rate_permille.to_string(),
        )
        .config(
            "max_drop_rate_permille",
            policy.max_drop_rate_permille.to_string(),
        )
        .config("max_stale_sinks", policy.max_stale_sinks.to_string())
        .config("max_tx_p99_us", policy.max_tx_p99_us.to_string())
        .config(
            "require_healthy_or_lossy",
            policy.require_healthy_or_lossy.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("telemetry", tel_obj.digest)
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let bytes = std::fs::read(&tel_path)
                .map_err(|e| fail(format!("reading relay link telemetry: {e}")))?;
            let sha = Digest::of_bytes(&bytes).hex();
            let report =
                evaluate_mcu_relay_link_payload(product, &bytes, &sha, &policy).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "relay link policy violation for `{product}`: {}",
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_mcu_relay_link_markdown(&report);
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
            std::fs::write(work.dir().join(SUMMARY_FILE), md)
                .map_err(|e| fail(format!("writing {SUMMARY_FILE}: {e}")))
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

/// Fail-closed verifier for `gaia.report.mcu-relay-link-gate` reports.
#[node(
    id = "gaia.check.mcu-relay-link-gate",
    inputs(
        store,
        report,
        max_crc_err_rate_permille,
        max_drop_rate_permille,
        max_stale_sinks,
        max_tx_p99_us,
        require_healthy_or_lossy
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_relay_link_gate(
    store: &str,
    report: Artifact,
    max_crc_err_rate_permille: u64,
    max_drop_rate_permille: u64,
    max_stale_sinks: u64,
    max_tx_p99_us: u64,
    require_healthy_or_lossy: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let policy = parse_policy(
        max_crc_err_rate_permille,
        max_drop_rate_permille,
        max_stale_sinks,
        max_tx_p99_us,
        require_healthy_or_lossy,
    )
    .map_err(fail)?;
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config(
            "max_crc_err_rate_permille",
            policy.max_crc_err_rate_permille.to_string(),
        )
        .config(
            "max_drop_rate_permille",
            policy.max_drop_rate_permille.to_string(),
        )
        .config("max_stale_sinks", policy.max_stale_sinks.to_string())
        .config("max_tx_p99_us", policy.max_tx_p99_us.to_string())
        .config(
            "require_healthy_or_lossy",
            policy.require_healthy_or_lossy.to_string(),
        )
        .input("report", rep_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let bytes = std::fs::read(&rep_path)
                .map_err(|e| fail(format!("reading relay link gate report: {e}")))?;
            let sha = Digest::of_bytes(&bytes).hex();
            let receipt = verify_mcu_relay_link_gate_report(&bytes, &sha, &policy).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&receipt)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            std::fs::write(work.dir().join(VERIFY_FILE), json)
                .map_err(|e| fail(format!("writing {VERIFY_FILE}: {e}")))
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

    fn sample_healthy_snapshot() -> Value {
        json!({
            "verdict": "healthy",
            "window_samples": 120,
            "windows_completed": 2,
            "now_ms": 4_200,
            "stale_timeout_ms": 1_500,
            "enabled_sinks": 2,
            "stale_sinks": 0,
            "total_frames": 120,
            "total_acked": 120,
            "total_crc_errors": 0,
            "total_drops": 0,
            "total_bytes_sent": 150_000,
            "crc_err_rate_permille": 0,
            "drop_rate_permille": 0,
            "tx_throughput_kbps": 1_200,
            "lifetime": {
                "total_frames": 240,
                "total_acked": 240,
                "total_crc_errors": 0,
                "total_drops": 0,
                "total_bytes_sent": 300_000,
                "crc_err_rate_permille": 0,
                "drop_rate_permille": 0
            },
            "latency_us": {
                "samples": 120,
                "avg": 1_150,
                "p50": 1_100,
                "p90": 1_450,
                "p99": 1_800,
                "max": 2_100,
                "lifetime_max": 2_300
            },
            "sinks": [
                {
                    "index": 0,
                    "tag": "link_a",
                    "frames_sent": 60,
                    "frames_acked": 60,
                    "crc_err_count": 0,
                    "drop_count": 0,
                    "bytes_sent": 75_000,
                    "crc_err_rate_permille": 0,
                    "drop_rate_permille": 0,
                    "last_seen_ms": 4_190,
                    "stale": false
                },
                {
                    "index": 1,
                    "tag": "link_b",
                    "frames_sent": 60,
                    "frames_acked": 60,
                    "crc_err_count": 0,
                    "drop_count": 0,
                    "bytes_sent": 75_000,
                    "crc_err_rate_permille": 0,
                    "drop_rate_permille": 0,
                    "last_seen_ms": 4_200,
                    "stale": false
                }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_relay_link_reproducibly() {
        let policy = McuRelayLinkPolicy {
            max_crc_err_rate_permille: 10,
            max_drop_rate_permille: 20,
            max_stale_sinks: 1,
            max_tx_p99_us: 5_000,
            require_healthy_or_lossy: true,
        };

        // 1. Verbatim single-object `/v1/relay/health` snapshot.
        let single_bytes = serde_json::to_vec(&sample_healthy_snapshot()).expect("ser single");
        let sha = Digest::of_bytes(&single_bytes).hex();
        let r1 = evaluate_mcu_relay_link_payload("relay-unit", &single_bytes, &sha, &policy)
            .expect("eval single");
        assert!(r1.passed);
        assert_eq!(r1.target_count, 1);
        assert_eq!(r1.worst_verdict, "healthy");
        assert_eq!(r1.total_enabled_sinks, 2);
        assert_eq!(r1.total_stale_sinks, 0);
        assert_eq!(r1.worst_tx_p99_us, 1_800);
        assert_eq!(r1.total_tx_throughput_kbps, 1_200);

        let r1_bytes = serde_json::to_vec_pretty(&r1).expect("ser r1");
        let r1_sha = Digest::of_bytes(&r1_bytes).hex();
        let rec1 =
            verify_mcu_relay_link_gate_report(&r1_bytes, &r1_sha, &policy).expect("verify single");
        assert!(rec1.verified);
        assert_eq!(rec1.worst_verdict, "healthy");
        assert_eq!(rec1.worst_tx_p99_us, 1_800);

        // 2. Multi-target `{ "targets": [...] }` vs `[...]` in reversed order -> byte-identical.
        let mut node_b = sample_healthy_snapshot();
        node_b["target"] = json!("node-b");
        node_b["verdict"] = json!("lossy");
        node_b["stale_sinks"] = json!(1);
        node_b["sinks"][1]["last_seen_ms"] = json!(2_000);
        node_b["sinks"][1]["stale"] = json!(true);

        let mut node_a = sample_healthy_snapshot();
        node_a["target"] = json!("node-a");

        let wrapped =
            serde_json::to_vec(&json!({ "targets": [node_b, node_a] })).expect("ser wrap");
        let array = serde_json::to_vec(&json!([node_a, node_b])).expect("ser arr");
        let r_wrap = evaluate_mcu_relay_link_payload("relay-fleet", &wrapped, &sha, &policy)
            .expect("eval wrapped");
        let r_arr = evaluate_mcu_relay_link_payload("relay-fleet", &array, &sha, &policy)
            .expect("eval arr");
        assert_eq!(r_wrap, r_arr, "order-independent multi-target evaluation");
        assert!(r_wrap.passed);
        assert_eq!(r_wrap.target_count, 2);
        assert_eq!(r_wrap.worst_verdict, "lossy");
        assert_eq!(r_wrap.total_enabled_sinks, 4);
        assert_eq!(r_wrap.total_stale_sinks, 1);
        assert_eq!(r_wrap.worst_stale_sinks, 1);

        // 3. Cross-store node reproducibility under fresh stores.
        let tmp = tempfile::tempdir().expect("tempdir");
        let store_a = tmp.path().join("store-a");
        let store_b = tmp.path().join("store-b");
        let tel_file = tmp.path().join("relay-link.json");
        std::fs::write(&tel_file, &wrapped).expect("write tel");

        let run_once = |store_dir: &Path| -> (Vec<u8>, Vec<u8>, Vec<u8>) {
            let store = Store::open(store_dir).expect("open store");
            let obj = store.put_file(&tel_file).expect("put tel");
            let tel_art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: obj.into(),
            };
            let cx = Ctx::default();
            let (rep, sum) = report_mcu_relay_link_gate(
                store_dir.to_str().expect("utf8"),
                "relay-fleet",
                tel_art,
                10,
                20,
                1,
                5_000,
                true,
                true,
                &cx,
            )
            .expect("report node");
            let ver = check_mcu_relay_link_gate(
                store_dir.to_str().expect("utf8"),
                rep.clone(),
                10,
                20,
                1,
                5_000,
                true,
                &cx,
            )
            .expect("check node");
            let rep_bytes =
                std::fs::read(store.path(&rep.object.object_ref().expect("rep ref"))).expect("r");
            let sum_bytes =
                std::fs::read(store.path(&sum.object.object_ref().expect("sum ref"))).expect("s");
            let ver_bytes =
                std::fs::read(store.path(&ver.object.object_ref().expect("ver ref"))).expect("v");
            (rep_bytes, sum_bytes, ver_bytes)
        };

        let (ra, sa, va) = run_once(&store_a);
        let (rb, sb, vb) = run_once(&store_b);
        assert_eq!(ra, rb, "report JSON must reproduce byte-for-byte");
        assert_eq!(sa, sb, "summary MD must reproduce byte-for-byte");
        assert_eq!(va, vb, "verify receipt JSON must reproduce byte-for-byte");
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_all_five_policy_thresholds() {
        let strict = McuRelayLinkPolicy {
            max_crc_err_rate_permille: 0,
            max_drop_rate_permille: 0,
            max_stale_sinks: 0,
            max_tx_p99_us: 3_000,
            require_healthy_or_lossy: true,
        };
        let dummy_sha = "b".repeat(64);

        // 1. Forbidden `min` / `min_*` / `*_min` keys.
        for bad_key in ["min", "min_latency_us", "latency_min"] {
            let mut v = sample_healthy_snapshot();
            v["latency_us"][bad_key] = json!(500);
            let bytes = serde_json::to_vec(&v).expect("ser");
            let err = evaluate_mcu_relay_link_payload("relay", &bytes, &dummy_sha, &strict)
                .expect_err("min key must fail");
            assert!(err.contains("forbidden `min`"), "{err}");
        }

        // 2. Non-monotonic latency percentiles.
        {
            let mut v = sample_healthy_snapshot();
            v["latency_us"]["p90"] = json!(2_000);
            v["latency_us"]["p99"] = json!(1_800);
            let bytes = serde_json::to_vec(&v).expect("ser");
            let err = evaluate_mcu_relay_link_payload("relay", &bytes, &dummy_sha, &strict)
                .expect_err("non-monotonic latency must fail");
            assert!(err.contains("non-monotonic"), "{err}");
        }

        // 3. Per-sink vs aggregate count mismatch.
        {
            let mut v = sample_healthy_snapshot();
            v["sinks"][0]["frames_sent"] = json!(50);
            v["sinks"][0]["frames_acked"] = json!(50);
            let bytes = serde_json::to_vec(&v).expect("ser");
            let err = evaluate_mcu_relay_link_payload("relay", &bytes, &dummy_sha, &strict)
                .expect_err("sink sum mismatch must fail");
            assert!(err.contains("sum(sinks.frames_sent)"), "{err}");
        }

        // 4. Stale sink contradiction (stale_sinks=1 with verdict=healthy).
        {
            let mut v = sample_healthy_snapshot();
            v["stale_sinks"] = json!(1);
            v["sinks"][1]["last_seen_ms"] = json!(1_000);
            v["sinks"][1]["stale"] = json!(true);
            let bytes = serde_json::to_vec(&v).expect("ser");
            let err = evaluate_mcu_relay_link_payload("relay", &bytes, &dummy_sha, &strict)
                .expect_err("stale healthy contradiction must fail");
            assert!(err.contains("cannot produce verdict=`healthy`"), "{err}");
        }

        // 5. All 5 policy thresholds breached simultaneously + tamper check.
        {
            let mut v = sample_healthy_snapshot();
            v["verdict"] = json!("stalled");
            v["stale_sinks"] = json!(1);
            v["total_crc_errors"] = json!(12);
            v["total_drops"] = json!(6);
            v["crc_err_rate_permille"] = json!(100);
            v["drop_rate_permille"] = json!(50);
            v["lifetime"]["total_crc_errors"] = json!(12);
            v["lifetime"]["total_drops"] = json!(6);
            v["lifetime"]["crc_err_rate_permille"] = json!(50);
            v["lifetime"]["drop_rate_permille"] = json!(25);
            v["latency_us"]["p99"] = json!(6_000);
            v["latency_us"]["max"] = json!(7_000);
            v["latency_us"]["lifetime_max"] = json!(7_000);
            v["sinks"][0]["crc_err_count"] = json!(12);
            v["sinks"][0]["crc_err_rate_permille"] = json!(200);
            v["sinks"][0]["drop_count"] = json!(6);
            v["sinks"][0]["drop_rate_permille"] = json!(100);
            v["sinks"][1]["last_seen_ms"] = json!(1_000);
            v["sinks"][1]["stale"] = json!(true);

            let bytes = serde_json::to_vec(&v).expect("ser");
            let rep = evaluate_mcu_relay_link_payload("relay", &bytes, &dummy_sha, &strict)
                .expect("policy eval succeeds when invariants hold");
            assert!(!rep.passed);
            let joined = rep.violations.join("\n");
            for expected in [
                "require_healthy_or_lossy",
                "max_crc_err_rate_permille",
                "max_drop_rate_permille",
                "max_stale_sinks",
                "max_tx_p99_us",
            ] {
                assert!(
                    joined.contains(expected),
                    "missing `{expected}` in {joined}"
                );
            }

            let rep_bytes = serde_json::to_vec(&rep).expect("ser rep");
            assert!(verify_mcu_relay_link_gate_report(&rep_bytes, &dummy_sha, &strict).is_err());

            let mut tampered = rep;
            tampered.passed = true;
            tampered.failing_targets = 0;
            tampered.passing_targets = 1;
            tampered.violations.clear();
            let tampered_bytes = serde_json::to_vec(&tampered).expect("ser tampered");
            let err = verify_mcu_relay_link_gate_report(&tampered_bytes, &dummy_sha, &strict)
                .expect_err("tampered report must fail");
            assert!(err.contains("tampered"), "{err}");
        }
    }
}
