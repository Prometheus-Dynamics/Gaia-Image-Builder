//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU Camera Frame Integrity Gate
//! (`gaia.report.mcu-camera-integrity-gate` + `gaia.check.mcu-camera-integrity-gate`).
//!
//! Ingests Daedalus `/v1/camera/integrity` telemetry (`McuCameraFrameIntegrityMonitor` /
//! `write_camera_frame_integrity_json`) verbatim as a single object, `{ "targets": [...] }`,
//! or `[...]` array. Validates monotonic `AVG/P50/P90/P99/MAX` + `lifetime_max` inter-frame
//! jitter invariants, window/lifetime/top-level count and permille rate parity, last-frame
//! anomaly/jitter arithmetic, streak bounds, and verdict consistency, enforces configurable
//! policy ceilings with strictly zero `min_` keys, and fails closed on any `min` / `min_*` /
//! `*_min` key anywhere in the payload.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const REPORT_NAME: &str = "gaia.report.mcu-camera-integrity-gate";
const CHECK_NAME: &str = "gaia.check.mcu-camera-integrity-gate";
const RECIPE_VERSION: u32 = 1;

pub const MCU_CAMERA_INTEGRITY_GATE_FORMAT: &str = "gaia.mcu-camera-integrity-gate";
pub const MCU_CAMERA_INTEGRITY_GATE_VERIFY_FORMAT: &str = "gaia.mcu-camera-integrity-gate-verify";
pub const MCU_CAMERA_INTEGRITY_GATE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-camera-integrity-gate.json";
const SUMMARY_FILE: &str = "mcu-camera-integrity-gate.md";
const VERIFY_FILE: &str = "mcu-camera-integrity-gate-verify.json";

const VALID_VERDICTS: [&str; 3] = ["clean", "degraded", "faulted"];

/// Policy ceilings for the MCU Camera Frame Integrity Gate (strictly zero `min_` names).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCameraIntegrityPolicy {
    pub max_drop_rate_permille: u16,
    pub max_crc_err_rate_permille: u16,
    pub max_sof_skip_count: u64,
    pub max_dma_underrun_count: u64,
    pub max_jitter_p99_us: u64,
    pub require_clean_or_degraded: bool,
}

impl Default for McuCameraIntegrityPolicy {
    fn default() -> Self {
        Self {
            max_drop_rate_permille: 0,
            max_crc_err_rate_permille: 0,
            max_sof_skip_count: 0,
            max_dma_underrun_count: 0,
            max_jitter_p99_us: 2_000,
            require_clean_or_degraded: true,
        }
    }
}

/// Immediate last-frame capture & relay observation from `/v1/camera/integrity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraIntegrityLastSnapshot {
    pub period_us: u32,
    pub jitter_us: u32,
    pub clean: bool,
    pub sof_skip: bool,
    pub frame_drop: bool,
    pub crc_err: bool,
    pub dma_underrun: bool,
    pub stale_frame: bool,
}

/// Window or lifetime frame integrity counters & permille rates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraIntegrityWindowCounts {
    pub total_frames: u32,
    pub sof_skip_count: u32,
    pub frame_drop_count: u32,
    pub crc_err_count: u32,
    pub dma_underrun_count: u32,
    pub stale_frame_count: u32,
    pub drop_rate_permille: u16,
    pub crc_err_rate_permille: u16,
}

/// Monotonic inter-frame period jitter distribution (`AVG/P50/P90/P99/MAX` + `lifetime_max`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraJitterStats {
    pub samples: u32,
    pub avg: u32,
    pub p50: u32,
    pub p90: u32,
    pub p99: u32,
    pub max: u32,
    pub lifetime_max: u32,
}

/// Per-target evaluated camera integrity report row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCameraIntegrityTargetReport {
    pub target: String,
    pub verdict: String,
    pub target_period_us: u32,
    pub window_samples: u32,
    pub windows_completed: u32,
    pub total_frames: u32,
    pub sof_skip_count: u32,
    pub frame_drop_count: u32,
    pub crc_err_count: u32,
    pub dma_underrun_count: u32,
    pub stale_frame_count: u32,
    pub drop_rate_permille: u16,
    pub crc_err_rate_permille: u16,
    pub clean_streak: u32,
    pub max_clean_streak: u32,
    pub last: CameraIntegrityLastSnapshot,
    pub window: CameraIntegrityWindowCounts,
    pub lifetime: CameraIntegrityWindowCounts,
    pub jitter_us: CameraJitterStats,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Full structured report emitted by `gaia.report.mcu-camera-integrity-gate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCameraIntegrityGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub telemetry_sha256: String,
    pub policy: McuCameraIntegrityPolicy,
    pub passed: bool,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_verdict: String,
    pub worst_drop_rate_permille: u16,
    pub worst_crc_err_rate_permille: u16,
    pub worst_sof_skip_count: u32,
    pub worst_dma_underrun_count: u32,
    pub worst_stale_frame_count: u32,
    pub worst_jitter_p99_us: u32,
    pub worst_jitter_max_us: u32,
    pub worst_jitter_lifetime_max_us: u32,
    pub total_window_frames: u64,
    pub total_lifetime_frames: u64,
    pub targets: Vec<McuCameraIntegrityTargetReport>,
    pub violations: Vec<String>,
}

/// Fail-closed verification receipt emitted by `gaia.check.mcu-camera-integrity-gate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCameraIntegrityGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub product: String,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub policy: McuCameraIntegrityPolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_verdict: String,
    pub worst_drop_rate_permille: u16,
    pub worst_crc_err_rate_permille: u16,
    pub worst_sof_skip_count: u32,
    pub worst_dma_underrun_count: u32,
    pub worst_stale_frame_count: u32,
    pub worst_jitter_p99_us: u32,
    pub worst_jitter_max_us: u32,
    pub worst_jitter_lifetime_max_us: u32,
    pub violations: Vec<String>,
}

/// Recursively rejects any JSON object key matching `min`, `min_*`, or `*_min` (case-insensitive).
pub fn reject_camera_integrity_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` metric key `{loc}` found in camera integrity payload"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_camera_integrity_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child = format!("{path}[{idx}]");
                reject_camera_integrity_forbidden_min_keys(item, &child)?;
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
        let d = den >> 10;
        match ((num >> 10) * 1_000).checked_div(d) {
            Some(v) => v,
            None => 0,
        }
    };
    if pm > 1_000 { 1_000 } else { pm as u16 }
}

fn verdict_rank(verdict: &str) -> Option<u8> {
    match verdict {
        "clean" => Some(0),
        "degraded" => Some(1),
        "faulted" => Some(2),
        _ => None,
    }
}

fn worse_verdict<'a>(a: &'a str, b: &'a str) -> &'a str {
    let ra = verdict_rank(a).unwrap_or(2);
    let rb = verdict_rank(b).unwrap_or(2);
    if rb > ra { b } else { a }
}

fn parse_policy(
    max_drop_rate_permille: u64,
    max_crc_err_rate_permille: u64,
    max_sof_skip_count: u64,
    max_dma_underrun_count: u64,
    max_jitter_p99_us: u64,
    require_clean_or_degraded: bool,
) -> Result<McuCameraIntegrityPolicy, String> {
    if max_drop_rate_permille > 1_000 {
        return Err(format!(
            "`max_drop_rate_permille` ({max_drop_rate_permille}) must be in 0..=1000"
        ));
    }
    if max_crc_err_rate_permille > 1_000 {
        return Err(format!(
            "`max_crc_err_rate_permille` ({max_crc_err_rate_permille}) must be in 0..=1000"
        ));
    }
    Ok(McuCameraIntegrityPolicy {
        max_drop_rate_permille: max_drop_rate_permille as u16,
        max_crc_err_rate_permille: max_crc_err_rate_permille as u16,
        max_sof_skip_count,
        max_dma_underrun_count,
        max_jitter_p99_us,
        require_clean_or_degraded,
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

fn parse_counts(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<CameraIntegrityWindowCounts, String> {
    let c = CameraIntegrityWindowCounts {
        total_frames: req_u32(obj, "total_frames", ctx)?,
        sof_skip_count: req_u32(obj, "sof_skip_count", ctx)?,
        frame_drop_count: req_u32(obj, "frame_drop_count", ctx)?,
        crc_err_count: req_u32(obj, "crc_err_count", ctx)?,
        dma_underrun_count: req_u32(obj, "dma_underrun_count", ctx)?,
        stale_frame_count: req_u32(obj, "stale_frame_count", ctx)?,
        drop_rate_permille: req_permille(obj, "drop_rate_permille", ctx)?,
        crc_err_rate_permille: req_permille(obj, "crc_err_rate_permille", ctx)?,
    };
    validate_counts(&c, ctx)?;
    Ok(c)
}

fn validate_counts(c: &CameraIntegrityWindowCounts, ctx: &str) -> Result<(), String> {
    if c.sof_skip_count > c.total_frames {
        return Err(format!(
            "{ctx}: sof_skip_count ({}) exceeds total_frames ({})",
            c.sof_skip_count, c.total_frames
        ));
    }
    if c.frame_drop_count > c.total_frames {
        return Err(format!(
            "{ctx}: frame_drop_count ({}) exceeds total_frames ({})",
            c.frame_drop_count, c.total_frames
        ));
    }
    if c.crc_err_count > c.total_frames {
        return Err(format!(
            "{ctx}: crc_err_count ({}) exceeds total_frames ({})",
            c.crc_err_count, c.total_frames
        ));
    }
    if c.dma_underrun_count > c.total_frames {
        return Err(format!(
            "{ctx}: dma_underrun_count ({}) exceeds total_frames ({})",
            c.dma_underrun_count, c.total_frames
        ));
    }
    if c.stale_frame_count > c.total_frames {
        return Err(format!(
            "{ctx}: stale_frame_count ({}) exceeds total_frames ({})",
            c.stale_frame_count, c.total_frames
        ));
    }
    let expected_drop_pm = permille_u32(c.frame_drop_count, c.total_frames);
    if c.drop_rate_permille != expected_drop_pm {
        return Err(format!(
            "{ctx}: drop_rate_permille ({}) != expected {expected_drop_pm} ({}/{})",
            c.drop_rate_permille, c.frame_drop_count, c.total_frames
        ));
    }
    let expected_crc_pm = permille_u32(c.crc_err_count, c.total_frames);
    if c.crc_err_rate_permille != expected_crc_pm {
        return Err(format!(
            "{ctx}: crc_err_rate_permille ({}) != expected {expected_crc_pm} ({}/{})",
            c.crc_err_rate_permille, c.crc_err_count, c.total_frames
        ));
    }
    Ok(())
}

fn parse_jitter(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<CameraJitterStats, String> {
    let j = CameraJitterStats {
        samples: req_u32(obj, "samples", ctx)?,
        avg: req_u32(obj, "avg", ctx)?,
        p50: req_u32(obj, "p50", ctx)?,
        p90: req_u32(obj, "p90", ctx)?,
        p99: req_u32(obj, "p99", ctx)?,
        max: req_u32(obj, "max", ctx)?,
        lifetime_max: req_u32(obj, "lifetime_max", ctx)?,
    };
    validate_jitter(&j, ctx)?;
    Ok(j)
}

fn validate_jitter(j: &CameraJitterStats, ctx: &str) -> Result<(), String> {
    if j.samples == 0 {
        if j.avg != 0 || j.p50 != 0 || j.p90 != 0 || j.p99 != 0 || j.max != 0 {
            return Err(format!(
                "{ctx}: jitter_us has samples=0 but non-zero distribution stats (avg={}, p50={}, p90={}, p99={}, max={})",
                j.avg, j.p50, j.p90, j.p99, j.max
            ));
        }
        return Ok(());
    }
    if !(j.p50 <= j.p90 && j.p90 <= j.p99 && j.p99 <= j.max && j.max <= j.lifetime_max) {
        return Err(format!(
            "{ctx}: jitter_us non-monotonic percentiles/max (p50={}, p90={}, p99={}, max={}, lifetime_max={})",
            j.p50, j.p90, j.p99, j.max, j.lifetime_max
        ));
    }
    if j.avg > j.max {
        return Err(format!(
            "{ctx}: jitter_us avg ({}) exceeds max ({})",
            j.avg, j.max
        ));
    }
    Ok(())
}

fn parse_last(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<CameraIntegrityLastSnapshot, String> {
    Ok(CameraIntegrityLastSnapshot {
        period_us: req_u32(obj, "period_us", ctx)?,
        jitter_us: req_u32(obj, "jitter_us", ctx)?,
        clean: req_bool(obj, "clean", ctx)?,
        sof_skip: req_bool(obj, "sof_skip", ctx)?,
        frame_drop: req_bool(obj, "frame_drop", ctx)?,
        crc_err: req_bool(obj, "crc_err", ctx)?,
        dma_underrun: req_bool(obj, "dma_underrun", ctx)?,
        stale_frame: req_bool(obj, "stale_frame", ctx)?,
    })
}

fn validate_target_invariants(t: &McuCameraIntegrityTargetReport) -> Result<(), String> {
    let ctx = format!("target `{}`", t.target);
    if t.target.trim().is_empty() {
        return Err("camera integrity target name must be non-empty".into());
    }
    if !VALID_VERDICTS.contains(&t.verdict.as_str()) {
        return Err(format!(
            "{ctx}: invalid verdict `{}` (expected clean|degraded|faulted)",
            t.verdict
        ));
    }
    if t.target_period_us == 0 {
        return Err(format!("{ctx}: target_period_us must be >= 1"));
    }
    if t.window_samples == 0 {
        return Err(format!("{ctx}: window_samples must be >= 1"));
    }

    validate_counts(&t.window, &format!("{ctx}.window"))?;
    validate_counts(&t.lifetime, &format!("{ctx}.lifetime"))?;
    validate_jitter(&t.jitter_us, &format!("{ctx}.jitter_us"))?;

    // Top-level parity with window.
    if t.total_frames != t.window.total_frames {
        return Err(format!(
            "{ctx}: total_frames ({}) != window.total_frames ({})",
            t.total_frames, t.window.total_frames
        ));
    }
    if t.sof_skip_count != t.window.sof_skip_count {
        return Err(format!(
            "{ctx}: sof_skip_count ({}) != window.sof_skip_count ({})",
            t.sof_skip_count, t.window.sof_skip_count
        ));
    }
    if t.frame_drop_count != t.window.frame_drop_count {
        return Err(format!(
            "{ctx}: frame_drop_count ({}) != window.frame_drop_count ({})",
            t.frame_drop_count, t.window.frame_drop_count
        ));
    }
    if t.crc_err_count != t.window.crc_err_count {
        return Err(format!(
            "{ctx}: crc_err_count ({}) != window.crc_err_count ({})",
            t.crc_err_count, t.window.crc_err_count
        ));
    }
    if t.dma_underrun_count != t.window.dma_underrun_count {
        return Err(format!(
            "{ctx}: dma_underrun_count ({}) != window.dma_underrun_count ({})",
            t.dma_underrun_count, t.window.dma_underrun_count
        ));
    }
    if t.stale_frame_count != t.window.stale_frame_count {
        return Err(format!(
            "{ctx}: stale_frame_count ({}) != window.stale_frame_count ({})",
            t.stale_frame_count, t.window.stale_frame_count
        ));
    }
    if t.drop_rate_permille != t.window.drop_rate_permille {
        return Err(format!(
            "{ctx}: drop_rate_permille ({}) != window.drop_rate_permille ({})",
            t.drop_rate_permille, t.window.drop_rate_permille
        ));
    }
    if t.crc_err_rate_permille != t.window.crc_err_rate_permille {
        return Err(format!(
            "{ctx}: crc_err_rate_permille ({}) != window.crc_err_rate_permille ({})",
            t.crc_err_rate_permille, t.window.crc_err_rate_permille
        ));
    }

    // Window vs window_samples and windows_completed invariants.
    if t.windows_completed > 0 {
        if t.window.total_frames != t.window_samples {
            return Err(format!(
                "{ctx}: windows_completed={} requires window.total_frames ({}) == window_samples ({})",
                t.windows_completed, t.window.total_frames, t.window_samples
            ));
        }
    } else if t.window.total_frames > t.window_samples {
        return Err(format!(
            "{ctx}: window.total_frames ({}) exceeds window_samples ({})",
            t.window.total_frames, t.window_samples
        ));
    }

    // Lifetime >= window monotonicity for all 6 counters and completed windows.
    let expected_completed_frames = u64::from(t.windows_completed) * u64::from(t.window_samples);
    if u64::from(t.lifetime.total_frames) < expected_completed_frames {
        return Err(format!(
            "{ctx}: lifetime.total_frames ({}) < windows_completed * window_samples ({expected_completed_frames})",
            t.lifetime.total_frames
        ));
    }
    if t.lifetime.total_frames < t.window.total_frames
        || t.lifetime.sof_skip_count < t.window.sof_skip_count
        || t.lifetime.frame_drop_count < t.window.frame_drop_count
        || t.lifetime.crc_err_count < t.window.crc_err_count
        || t.lifetime.dma_underrun_count < t.window.dma_underrun_count
        || t.lifetime.stale_frame_count < t.window.stale_frame_count
    {
        return Err(format!(
            "{ctx}: lifetime counters must be >= window counters"
        ));
    }

    // Jitter sample count & lifetime_max vs frame counts.
    if t.jitter_us.samples > t.window.total_frames {
        return Err(format!(
            "{ctx}: jitter_us.samples ({}) exceeds window.total_frames ({})",
            t.jitter_us.samples, t.window.total_frames
        ));
    }
    if t.lifetime.total_frames == 0 && t.jitter_us.lifetime_max != 0 {
        return Err(format!(
            "{ctx}: lifetime.total_frames=0 requires jitter_us.lifetime_max=0 (got {})",
            t.jitter_us.lifetime_max
        ));
    }

    // Clean streak invariants.
    if t.clean_streak > t.max_clean_streak {
        return Err(format!(
            "{ctx}: clean_streak ({}) exceeds max_clean_streak ({})",
            t.clean_streak, t.max_clean_streak
        ));
    }
    if t.max_clean_streak > t.lifetime.total_frames {
        return Err(format!(
            "{ctx}: max_clean_streak ({}) exceeds lifetime.total_frames ({})",
            t.max_clean_streak, t.lifetime.total_frames
        ));
    }

    // Last-frame arithmetic and clean-flag consistency.
    let expected_last_clean = !t.last.sof_skip
        && !t.last.frame_drop
        && !t.last.crc_err
        && !t.last.dma_underrun
        && !t.last.stale_frame;
    if t.last.clean != expected_last_clean {
        return Err(format!(
            "{ctx}: last.clean ({}) contradicts anomaly flags (expected {expected_last_clean})",
            t.last.clean
        ));
    }
    let expected_last_jitter = if t.last.period_us == 0 {
        0
    } else {
        t.last.period_us.abs_diff(t.target_period_us)
    };
    if t.last.jitter_us != expected_last_jitter {
        return Err(format!(
            "{ctx}: last.jitter_us ({}) != expected {expected_last_jitter} (period_us={}, target_period_us={})",
            t.last.jitter_us, t.last.period_us, t.target_period_us
        ));
    }
    if t.last.period_us > 0 && t.last.jitter_us > t.jitter_us.lifetime_max {
        return Err(format!(
            "{ctx}: last.jitter_us ({}) exceeds jitter_us.lifetime_max ({})",
            t.last.jitter_us, t.jitter_us.lifetime_max
        ));
    }
    if t.lifetime.total_frames == 0 {
        if !t.last.clean || t.last.period_us != 0 || t.last.jitter_us != 0 {
            return Err(format!(
                "{ctx}: lifetime.total_frames=0 requires idle clean last snapshot"
            ));
        }
    } else if !t.last.clean {
        if t.clean_streak != 0 {
            return Err(format!(
                "{ctx}: last.clean=false requires clean_streak=0 (got {})",
                t.clean_streak
            ));
        }
    } else if t.clean_streak == 0 {
        return Err(format!(
            "{ctx}: lifetime.total_frames>0 with last.clean=true requires clean_streak>=1"
        ));
    }

    // Unconditional verdict invariants across all valid CameraFrameIntegrityConfig values.
    if t.window.total_frames == 0 && t.verdict != "clean" {
        return Err(format!(
            "{ctx}: window.total_frames=0 requires verdict=`clean` (got `{}`)",
            t.verdict
        ));
    }
    let zero_anomalies_and_jitter = t.window.sof_skip_count == 0
        && t.window.frame_drop_count == 0
        && t.window.crc_err_count == 0
        && t.window.dma_underrun_count == 0
        && t.window.stale_frame_count == 0
        && (t.jitter_us.samples == 0 || t.jitter_us.p99 == 0);
    if zero_anomalies_and_jitter && t.verdict != "clean" {
        return Err(format!(
            "{ctx}: zero anomalies and zero p99 jitter cannot produce verdict `{}` (expected `clean`)",
            t.verdict
        ));
    }

    Ok(())
}

fn evaluate_target_policy(
    t: &McuCameraIntegrityTargetReport,
    policy: &McuCameraIntegrityPolicy,
) -> Vec<String> {
    let mut violations = Vec::new();
    if policy.require_clean_or_degraded && t.verdict == "faulted" {
        violations.push(format!(
            "target `{}`: verdict is `faulted` (require_clean_or_degraded=true)",
            t.target
        ));
    }
    if t.drop_rate_permille > policy.max_drop_rate_permille {
        violations.push(format!(
            "target `{}`: drop_rate_permille {} exceeds max_drop_rate_permille {}",
            t.target, t.drop_rate_permille, policy.max_drop_rate_permille
        ));
    }
    if t.crc_err_rate_permille > policy.max_crc_err_rate_permille {
        violations.push(format!(
            "target `{}`: crc_err_rate_permille {} exceeds max_crc_err_rate_permille {}",
            t.target, t.crc_err_rate_permille, policy.max_crc_err_rate_permille
        ));
    }
    if u64::from(t.sof_skip_count) > policy.max_sof_skip_count {
        violations.push(format!(
            "target `{}`: sof_skip_count {} exceeds max_sof_skip_count {}",
            t.target, t.sof_skip_count, policy.max_sof_skip_count
        ));
    }
    if u64::from(t.dma_underrun_count) > policy.max_dma_underrun_count {
        violations.push(format!(
            "target `{}`: dma_underrun_count {} exceeds max_dma_underrun_count {}",
            t.target, t.dma_underrun_count, policy.max_dma_underrun_count
        ));
    }
    if u64::from(t.jitter_us.p99) > policy.max_jitter_p99_us {
        violations.push(format!(
            "target `{}`: jitter_us.p99 {} us exceeds max_jitter_p99_us {} us",
            t.target, t.jitter_us.p99, policy.max_jitter_p99_us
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
    policy: &McuCameraIntegrityPolicy,
) -> Result<McuCameraIntegrityTargetReport, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{fallback_name}: target entry must be a JSON object"))?;
    let target = extract_target_name(obj, fallback_name);
    let ctx = format!("target `{target}`");

    let verdict = req_str(obj, "verdict", &ctx)?.to_string();
    let target_period_us = req_u32(obj, "target_period_us", &ctx)?;
    let window_samples = req_u32(obj, "window_samples", &ctx)?;
    let windows_completed = req_u32(obj, "windows_completed", &ctx)?;
    let total_frames = req_u32(obj, "total_frames", &ctx)?;
    let sof_skip_count = req_u32(obj, "sof_skip_count", &ctx)?;
    let frame_drop_count = req_u32(obj, "frame_drop_count", &ctx)?;
    let crc_err_count = req_u32(obj, "crc_err_count", &ctx)?;
    let dma_underrun_count = req_u32(obj, "dma_underrun_count", &ctx)?;
    let stale_frame_count = req_u32(obj, "stale_frame_count", &ctx)?;
    let drop_rate_permille = req_permille(obj, "drop_rate_permille", &ctx)?;
    let crc_err_rate_permille = req_permille(obj, "crc_err_rate_permille", &ctx)?;
    let clean_streak = req_u32(obj, "clean_streak", &ctx)?;
    let max_clean_streak = req_u32(obj, "max_clean_streak", &ctx)?;

    let last = parse_last(req_obj(obj, "last", &ctx)?, &format!("{ctx}.last"))?;
    let window = parse_counts(req_obj(obj, "window", &ctx)?, &format!("{ctx}.window"))?;
    let lifetime = parse_counts(req_obj(obj, "lifetime", &ctx)?, &format!("{ctx}.lifetime"))?;
    let jitter_us = parse_jitter(
        req_obj(obj, "jitter_us", &ctx)?,
        &format!("{ctx}.jitter_us"),
    )?;

    let mut report = McuCameraIntegrityTargetReport {
        target,
        verdict,
        target_period_us,
        window_samples,
        windows_completed,
        total_frames,
        sof_skip_count,
        frame_drop_count,
        crc_err_count,
        dma_underrun_count,
        stale_frame_count,
        drop_rate_permille,
        crc_err_rate_permille,
        clean_streak,
        max_clean_streak,
        last,
        window,
        lifetime,
        jitter_us,
        passed: true,
        violations: Vec::new(),
    };
    validate_target_invariants(&report)?;
    let violations = evaluate_target_policy(&report, policy);
    report.passed = violations.is_empty();
    report.violations = violations;
    Ok(report)
}

/// Evaluates raw `/v1/camera/integrity` JSON bytes into a deterministic [`McuCameraIntegrityGateReport`].
pub fn evaluate_mcu_camera_integrity_payload(
    product: &str,
    telemetry_bytes: &[u8],
    telemetry_sha256: &str,
    policy: &McuCameraIntegrityPolicy,
) -> Result<McuCameraIntegrityGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".into());
    }
    let root: Value = serde_json::from_slice(telemetry_bytes)
        .map_err(|e| format!("parsing camera integrity telemetry JSON: {e}"))?;
    reject_camera_integrity_forbidden_min_keys(&root, "")?;

    let mut targets = match &root {
        Value::Array(items) => {
            if items.is_empty() {
                return Err("camera integrity array must contain at least one target".into());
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
                vec![parse_target_entry(&root, "camera", policy)?]
            }
        }
        _ => {
            return Err(
                "camera integrity telemetry must be a JSON object, `{ \"targets\": [...] }`, or `[...]` array"
                    .into(),
            );
        }
    };

    // Deterministic sort by target name so input array ordering never perturbs digests.
    targets.sort_by(|a, b| a.target.cmp(&b.target));
    let mut seen = BTreeSet::new();
    for t in &targets {
        if !seen.insert(t.target.clone()) {
            return Err(format!(
                "duplicate camera integrity target name `{}`",
                t.target
            ));
        }
    }

    let mut passing_targets = 0usize;
    let mut failing_targets = 0usize;
    let mut worst_verdict = "clean";
    let mut worst_drop_rate_permille = 0u16;
    let mut worst_crc_err_rate_permille = 0u16;
    let mut worst_sof_skip_count = 0u32;
    let mut worst_dma_underrun_count = 0u32;
    let mut worst_stale_frame_count = 0u32;
    let mut worst_jitter_p99_us = 0u32;
    let mut worst_jitter_max_us = 0u32;
    let mut worst_jitter_lifetime_max_us = 0u32;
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
        worst_drop_rate_permille = worst_drop_rate_permille.max(t.drop_rate_permille);
        worst_crc_err_rate_permille = worst_crc_err_rate_permille.max(t.crc_err_rate_permille);
        worst_sof_skip_count = worst_sof_skip_count.max(t.sof_skip_count);
        worst_dma_underrun_count = worst_dma_underrun_count.max(t.dma_underrun_count);
        worst_stale_frame_count = worst_stale_frame_count.max(t.stale_frame_count);
        worst_jitter_p99_us = worst_jitter_p99_us.max(t.jitter_us.p99);
        worst_jitter_max_us = worst_jitter_max_us.max(t.jitter_us.max);
        worst_jitter_lifetime_max_us = worst_jitter_lifetime_max_us.max(t.jitter_us.lifetime_max);
        total_window_frames = total_window_frames.saturating_add(u64::from(t.window.total_frames));
        total_lifetime_frames =
            total_lifetime_frames.saturating_add(u64::from(t.lifetime.total_frames));
        all_violations.extend(t.violations.iter().cloned());
    }

    let report = McuCameraIntegrityGateReport {
        format: MCU_CAMERA_INTEGRITY_GATE_FORMAT.to_string(),
        version: MCU_CAMERA_INTEGRITY_GATE_VERSION,
        product: product.to_string(),
        telemetry_sha256: telemetry_sha256.to_string(),
        policy: *policy,
        passed: failing_targets == 0 && all_violations.is_empty(),
        target_count: targets.len(),
        passing_targets,
        failing_targets,
        worst_verdict: worst_verdict.to_string(),
        worst_drop_rate_permille,
        worst_crc_err_rate_permille,
        worst_sof_skip_count,
        worst_dma_underrun_count,
        worst_stale_frame_count,
        worst_jitter_p99_us,
        worst_jitter_max_us,
        worst_jitter_lifetime_max_us,
        total_window_frames,
        total_lifetime_frames,
        targets,
        violations: all_violations,
    };

    // Defense-in-depth: confirm serialized report itself carries zero `min` keys.
    let val = serde_json::to_value(&report)
        .map_err(|e| format!("encoding camera integrity report for min-key audit: {e}"))?;
    reject_camera_integrity_forbidden_min_keys(&val, "")?;
    Ok(report)
}

/// Fail-closed verifier for `gaia.mcu-camera-integrity-gate` reports.
pub fn verify_mcu_camera_integrity_gate_report(
    report_bytes: &[u8],
    report_sha256: &str,
    policy: &McuCameraIntegrityPolicy,
) -> Result<McuCameraIntegrityGateVerifyReceipt, String> {
    let raw: Value = serde_json::from_slice(report_bytes)
        .map_err(|e| format!("parsing camera integrity gate report JSON: {e}"))?;
    reject_camera_integrity_forbidden_min_keys(&raw, "")?;

    let report: McuCameraIntegrityGateReport = serde_json::from_value(raw)
        .map_err(|e| format!("deserializing camera integrity gate report: {e}"))?;

    if report.format != MCU_CAMERA_INTEGRITY_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_CAMERA_INTEGRITY_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_CAMERA_INTEGRITY_GATE_VERSION {
        return Err(format!(
            "unexpected report version {} (expected {MCU_CAMERA_INTEGRITY_GATE_VERSION})",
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

    // Verify sorted unique target ordering and every target's invariants + rollups.
    let mut prev_name: Option<&str> = None;
    let mut passing_targets = 0usize;
    let mut failing_targets = 0usize;
    let mut worst_verdict = "clean";
    let mut worst_drop_rate_permille = 0u16;
    let mut worst_crc_err_rate_permille = 0u16;
    let mut worst_sof_skip_count = 0u32;
    let mut worst_dma_underrun_count = 0u32;
    let mut worst_stale_frame_count = 0u32;
    let mut worst_jitter_p99_us = 0u32;
    let mut worst_jitter_max_us = 0u32;
    let mut worst_jitter_lifetime_max_us = 0u32;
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
        worst_drop_rate_permille = worst_drop_rate_permille.max(t.drop_rate_permille);
        worst_crc_err_rate_permille = worst_crc_err_rate_permille.max(t.crc_err_rate_permille);
        worst_sof_skip_count = worst_sof_skip_count.max(t.sof_skip_count);
        worst_dma_underrun_count = worst_dma_underrun_count.max(t.dma_underrun_count);
        worst_stale_frame_count = worst_stale_frame_count.max(t.stale_frame_count);
        worst_jitter_p99_us = worst_jitter_p99_us.max(t.jitter_us.p99);
        worst_jitter_max_us = worst_jitter_max_us.max(t.jitter_us.max);
        worst_jitter_lifetime_max_us = worst_jitter_lifetime_max_us.max(t.jitter_us.lifetime_max);
        total_window_frames = total_window_frames.saturating_add(u64::from(t.window.total_frames));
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
        || report.worst_drop_rate_permille != worst_drop_rate_permille
        || report.worst_crc_err_rate_permille != worst_crc_err_rate_permille
        || report.worst_sof_skip_count != worst_sof_skip_count
        || report.worst_dma_underrun_count != worst_dma_underrun_count
        || report.worst_stale_frame_count != worst_stale_frame_count
        || report.worst_jitter_p99_us != worst_jitter_p99_us
        || report.worst_jitter_max_us != worst_jitter_max_us
        || report.worst_jitter_lifetime_max_us != worst_jitter_lifetime_max_us
        || report.total_window_frames != total_window_frames
        || report.total_lifetime_frames != total_lifetime_frames
    {
        return Err("report rollup summary fields do not match targets".into());
    }

    if !report.passed {
        return Err(format!(
            "camera integrity gate report for `{}` did not pass: {}",
            report.product,
            report.violations.join("; ")
        ));
    }
    if !verify_violations.is_empty() {
        return Err(format!(
            "camera integrity gate verification failed for `{}`: {}",
            report.product,
            verify_violations.join("; ")
        ));
    }

    let receipt = McuCameraIntegrityGateVerifyReceipt {
        format: MCU_CAMERA_INTEGRITY_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_CAMERA_INTEGRITY_GATE_VERSION,
        verified: true,
        product: report.product,
        report_sha256: report_sha256.to_string(),
        telemetry_sha256: report.telemetry_sha256,
        policy: *policy,
        target_count: report.target_count,
        passing_targets,
        failing_targets,
        worst_verdict: worst_verdict.to_string(),
        worst_drop_rate_permille,
        worst_crc_err_rate_permille,
        worst_sof_skip_count,
        worst_dma_underrun_count,
        worst_stale_frame_count,
        worst_jitter_p99_us,
        worst_jitter_max_us,
        worst_jitter_lifetime_max_us,
        violations: verify_violations,
    };

    let val = serde_json::to_value(&receipt)
        .map_err(|e| format!("encoding camera integrity verify receipt: {e}"))?;
    reject_camera_integrity_forbidden_min_keys(&val, "")?;
    Ok(receipt)
}

fn fmt_permille(pm: u16) -> String {
    format!("{}.{}%", pm / 10, pm % 10)
}

/// Renders deterministic Markdown summary for `mcu-camera-integrity-gate.md`.
pub fn render_mcu_camera_integrity_markdown(report: &McuCameraIntegrityGateReport) -> String {
    let mut md = String::new();
    let status = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        md,
        "# MCU Camera Frame Integrity Gate — `{}` ({status})\n",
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
        "- **Worst Rates**: drop {} (max {}), CRC {} (max {})",
        fmt_permille(report.worst_drop_rate_permille),
        fmt_permille(report.policy.max_drop_rate_permille),
        fmt_permille(report.worst_crc_err_rate_permille),
        fmt_permille(report.policy.max_crc_err_rate_permille),
    );
    let _ = writeln!(
        md,
        "- **Worst Counts**: SOF skips {} (max {}), DMA underruns {} (max {}), stale frames {}",
        report.worst_sof_skip_count,
        report.policy.max_sof_skip_count,
        report.worst_dma_underrun_count,
        report.policy.max_dma_underrun_count,
        report.worst_stale_frame_count,
    );
    let _ = writeln!(
        md,
        "- **Worst Jitter**: P99 {} us (max {} us), MAX {} us, Lifetime MAX {} us",
        report.worst_jitter_p99_us,
        report.policy.max_jitter_p99_us,
        report.worst_jitter_max_us,
        report.worst_jitter_lifetime_max_us,
    );
    let _ = writeln!(
        md,
        "- **Policy**: `require_clean_or_degraded={}`\n",
        report.policy.require_clean_or_degraded
    );

    let _ = writeln!(
        md,
        "| Target | Verdict | Frames | Drop | CRC | SOF Skip | DMA Underrun | Stale | Streak (Max) | Jitter AVG/P50/P90/P99/MAX/LifeMAX (us) | Status |"
    );
    let _ = writeln!(
        md,
        "|--------|---------|-------:|-----:|----:|---------:|-------------:|------:|-------------:|-----------------------------------------|--------|"
    );
    for t in &report.targets {
        let row_status = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            md,
            "| `{}` | `{}` | {} | {} ({}) | {} ({}) | {} | {} | {} | {} ({}) | {}/{}/{}/{}/{}/{} | {} |",
            t.target,
            t.verdict,
            t.total_frames,
            fmt_permille(t.drop_rate_permille),
            t.frame_drop_count,
            fmt_permille(t.crc_err_rate_permille),
            t.crc_err_count,
            t.sof_skip_count,
            t.dma_underrun_count,
            t.stale_frame_count,
            t.clean_streak,
            t.max_clean_streak,
            t.jitter_us.avg,
            t.jitter_us.p50,
            t.jitter_us.p90,
            t.jitter_us.p99,
            t.jitter_us.max,
            t.jitter_us.lifetime_max,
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

/// Evaluates Daedalus `/v1/camera/integrity` telemetry against policy ceilings and emits
/// `mcu-camera-integrity-gate.json` + `mcu-camera-integrity-gate.md`.
#[node(
    id = "gaia.report.mcu-camera-integrity-gate",
    inputs(
        store,
        product,
        telemetry,
        max_drop_rate_permille,
        max_crc_err_rate_permille,
        max_sof_skip_count,
        max_dma_underrun_count,
        max_jitter_p99_us,
        require_clean_or_degraded,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_camera_integrity_gate(
    store: &str,
    product: &str,
    telemetry: Artifact,
    max_drop_rate_permille: u64,
    max_crc_err_rate_permille: u64,
    max_sof_skip_count: u64,
    max_dma_underrun_count: u64,
    max_jitter_p99_us: u64,
    require_clean_or_degraded: bool,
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
        max_drop_rate_permille,
        max_crc_err_rate_permille,
        max_sof_skip_count,
        max_dma_underrun_count,
        max_jitter_p99_us,
        require_clean_or_degraded,
    )
    .map_err(fail)?;
    let (tel_obj, tel_path) =
        resolve_artifact_file(&store, &telemetry, "telemetry").map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product)
        .config(
            "max_drop_rate_permille",
            policy.max_drop_rate_permille.to_string(),
        )
        .config(
            "max_crc_err_rate_permille",
            policy.max_crc_err_rate_permille.to_string(),
        )
        .config("max_sof_skip_count", policy.max_sof_skip_count.to_string())
        .config(
            "max_dma_underrun_count",
            policy.max_dma_underrun_count.to_string(),
        )
        .config("max_jitter_p99_us", policy.max_jitter_p99_us.to_string())
        .config(
            "require_clean_or_degraded",
            policy.require_clean_or_degraded.to_string(),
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
                .map_err(|e| fail(format!("reading camera integrity telemetry: {e}")))?;
            let sha = Digest::of_bytes(&bytes).hex();
            let report = evaluate_mcu_camera_integrity_payload(product, &bytes, &sha, &policy)
                .map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "camera integrity policy violation for `{product}`: {}",
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_mcu_camera_integrity_markdown(&report);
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

/// Fail-closed verifier for `gaia.report.mcu-camera-integrity-gate` reports.
#[node(
    id = "gaia.check.mcu-camera-integrity-gate",
    inputs(
        store,
        report,
        max_drop_rate_permille,
        max_crc_err_rate_permille,
        max_sof_skip_count,
        max_dma_underrun_count,
        max_jitter_p99_us,
        require_clean_or_degraded
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_camera_integrity_gate(
    store: &str,
    report: Artifact,
    max_drop_rate_permille: u64,
    max_crc_err_rate_permille: u64,
    max_sof_skip_count: u64,
    max_dma_underrun_count: u64,
    max_jitter_p99_us: u64,
    require_clean_or_degraded: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let policy = parse_policy(
        max_drop_rate_permille,
        max_crc_err_rate_permille,
        max_sof_skip_count,
        max_dma_underrun_count,
        max_jitter_p99_us,
        require_clean_or_degraded,
    )
    .map_err(fail)?;
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config(
            "max_drop_rate_permille",
            policy.max_drop_rate_permille.to_string(),
        )
        .config(
            "max_crc_err_rate_permille",
            policy.max_crc_err_rate_permille.to_string(),
        )
        .config("max_sof_skip_count", policy.max_sof_skip_count.to_string())
        .config(
            "max_dma_underrun_count",
            policy.max_dma_underrun_count.to_string(),
        )
        .config("max_jitter_p99_us", policy.max_jitter_p99_us.to_string())
        .config(
            "require_clean_or_degraded",
            policy.require_clean_or_degraded.to_string(),
        )
        .input("report", rep_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let bytes = std::fs::read(&rep_path)
                .map_err(|e| fail(format!("reading camera integrity gate report: {e}")))?;
            let sha = Digest::of_bytes(&bytes).hex();
            let receipt =
                verify_mcu_camera_integrity_gate_report(&bytes, &sha, &policy).map_err(fail)?;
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

    fn sample_clean_snapshot() -> Value {
        json!({
            "verdict": "clean",
            "target_period_us": 20_000,
            "window_samples": 120,
            "windows_completed": 2,
            "total_frames": 120,
            "sof_skip_count": 0,
            "frame_drop_count": 0,
            "crc_err_count": 0,
            "dma_underrun_count": 0,
            "stale_frame_count": 0,
            "drop_rate_permille": 0,
            "crc_err_rate_permille": 0,
            "clean_streak": 240,
            "max_clean_streak": 240,
            "last": {
                "period_us": 20_100,
                "jitter_us": 100,
                "clean": true,
                "sof_skip": false,
                "frame_drop": false,
                "crc_err": false,
                "dma_underrun": false,
                "stale_frame": false
            },
            "window": {
                "total_frames": 120,
                "sof_skip_count": 0,
                "frame_drop_count": 0,
                "crc_err_count": 0,
                "dma_underrun_count": 0,
                "stale_frame_count": 0,
                "drop_rate_permille": 0,
                "crc_err_rate_permille": 0
            },
            "lifetime": {
                "total_frames": 240,
                "sof_skip_count": 0,
                "frame_drop_count": 0,
                "crc_err_count": 0,
                "dma_underrun_count": 0,
                "stale_frame_count": 0,
                "drop_rate_permille": 0,
                "crc_err_rate_permille": 0
            },
            "jitter_us": {
                "samples": 120,
                "avg": 110,
                "p50": 100,
                "p90": 180,
                "p99": 250,
                "max": 320,
                "lifetime_max": 400
            }
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_camera_integrity_reproducibly() {
        let policy = McuCameraIntegrityPolicy {
            max_drop_rate_permille: 10,
            max_crc_err_rate_permille: 5,
            max_sof_skip_count: 1,
            max_dma_underrun_count: 0,
            max_jitter_p99_us: 2_000,
            require_clean_or_degraded: true,
        };

        // 1. Verbatim Daedalus single-object `/v1/camera/integrity` payload.
        let single_bytes = serde_json::to_vec(&sample_clean_snapshot()).expect("ser single");
        let sha = Digest::of_bytes(&single_bytes).hex();
        let r1 = evaluate_mcu_camera_integrity_payload("cam-unit", &single_bytes, &sha, &policy)
            .expect("eval single");
        assert!(r1.passed);
        assert_eq!(r1.target_count, 1);
        assert_eq!(r1.worst_verdict, "clean");
        assert_eq!(r1.worst_jitter_p99_us, 250);
        assert_eq!(r1.worst_jitter_lifetime_max_us, 400);

        let r1_bytes = serde_json::to_vec_pretty(&r1).expect("ser r1");
        let r1_sha = Digest::of_bytes(&r1_bytes).hex();
        let rec1 = verify_mcu_camera_integrity_gate_report(&r1_bytes, &r1_sha, &policy)
            .expect("verify single");
        assert!(rec1.verified);
        assert_eq!(rec1.worst_verdict, "clean");
        assert_eq!(rec1.worst_jitter_p99_us, 250);

        // 2. Multi-target `{ "targets": [...] }` vs `[...]` array in reversed order -> byte-identical targets.
        let mut cam_b = sample_clean_snapshot();
        cam_b["target"] = json!("cam-b");
        cam_b["verdict"] = json!("degraded");
        cam_b["sof_skip_count"] = json!(1);
        cam_b["window"]["sof_skip_count"] = json!(1);
        cam_b["lifetime"]["sof_skip_count"] = json!(1);
        cam_b["jitter_us"]["samples"] = json!(119); // 1 frame had period_us == 0
        cam_b["jitter_us"]["p99"] = json!(1_500);
        cam_b["jitter_us"]["max"] = json!(1_800);
        cam_b["jitter_us"]["lifetime_max"] = json!(1_800);

        let mut cam_a = sample_clean_snapshot();
        cam_a["target"] = json!("cam-a");

        let wrapped = serde_json::to_vec(&json!({ "targets": [cam_b, cam_a] })).expect("ser wrap");
        let array = serde_json::to_vec(&json!([cam_a, cam_b])).expect("ser arr");
        let r_wrap = evaluate_mcu_camera_integrity_payload("cam-fleet", &wrapped, &sha, &policy)
            .expect("eval wrapped");
        let r_arr = evaluate_mcu_camera_integrity_payload("cam-fleet", &array, &sha, &policy)
            .expect("eval array");
        assert_eq!(r_wrap, r_arr, "order-independent multi-target evaluation");
        assert!(r_wrap.passed);
        assert_eq!(r_wrap.target_count, 2);
        assert_eq!(r_wrap.worst_verdict, "degraded");
        assert_eq!(r_wrap.worst_sof_skip_count, 1);
        assert_eq!(r_wrap.worst_jitter_p99_us, 1_500);

        // 3. Cross-store node reproducibility under fresh stores.
        let tmp = tempfile::tempdir().expect("tempdir");
        let store_a = tmp.path().join("store-a");
        let store_b = tmp.path().join("store-b");
        let tel_file = tmp.path().join("camera-integrity.json");
        std::fs::write(&tel_file, &wrapped).expect("write tel");

        let run_once = |store_dir: &Path| -> (Vec<u8>, Vec<u8>, Vec<u8>) {
            let store = Store::open(store_dir).expect("open store");
            let obj = store.put_file(&tel_file).expect("put tel");
            let tel_art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: obj.into(),
            };
            let cx = Ctx::default();
            let (rep, sum) = report_mcu_camera_integrity_gate(
                store_dir.to_str().expect("utf8"),
                "cam-fleet",
                tel_art,
                10,
                5,
                1,
                0,
                2_000,
                true,
                true,
                &cx,
            )
            .expect("report node");
            let ver = check_mcu_camera_integrity_gate(
                store_dir.to_str().expect("utf8"),
                rep.clone(),
                10,
                5,
                1,
                0,
                2_000,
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
    fn fails_closed_on_min_keys_invariants_and_all_six_policy_thresholds() {
        let strict = McuCameraIntegrityPolicy {
            max_drop_rate_permille: 0,
            max_crc_err_rate_permille: 0,
            max_sof_skip_count: 0,
            max_dma_underrun_count: 0,
            max_jitter_p99_us: 1_000,
            require_clean_or_degraded: true,
        };
        let dummy_sha = "a".repeat(64);

        // 1. Forbidden `min` / `min_*` / `*_min` keys.
        for bad_key in ["min", "min_jitter_us", "jitter_min"] {
            let mut v = sample_clean_snapshot();
            v["jitter_us"][bad_key] = json!(10);
            let bytes = serde_json::to_vec(&v).expect("ser");
            let err = evaluate_mcu_camera_integrity_payload("cam", &bytes, &dummy_sha, &strict)
                .expect_err("min key must fail");
            assert!(err.contains("forbidden `min`"), "{err}");
        }

        // 2. Non-monotonic jitter percentiles.
        {
            let mut v = sample_clean_snapshot();
            v["jitter_us"]["p90"] = json!(500);
            v["jitter_us"]["p99"] = json!(250);
            let bytes = serde_json::to_vec(&v).expect("ser");
            let err = evaluate_mcu_camera_integrity_payload("cam", &bytes, &dummy_sha, &strict)
                .expect_err("non-monotonic jitter must fail");
            assert!(err.contains("non-monotonic"), "{err}");
        }

        // 3. Permille rate mismatch.
        {
            let mut v = sample_clean_snapshot();
            v["frame_drop_count"] = json!(12);
            v["window"]["frame_drop_count"] = json!(12);
            v["lifetime"]["frame_drop_count"] = json!(12);
            // Leave drop_rate_permille at 0 instead of 100.
            let bytes = serde_json::to_vec(&v).expect("ser");
            let err = evaluate_mcu_camera_integrity_payload("cam", &bytes, &dummy_sha, &strict)
                .expect_err("rate mismatch must fail");
            assert!(err.contains("drop_rate_permille"), "{err}");
        }

        // 4. Last-frame jitter arithmetic mismatch.
        {
            let mut v = sample_clean_snapshot();
            v["last"]["jitter_us"] = json!(999);
            let bytes = serde_json::to_vec(&v).expect("ser");
            let err = evaluate_mcu_camera_integrity_payload("cam", &bytes, &dummy_sha, &strict)
                .expect_err("last jitter mismatch must fail");
            assert!(err.contains("last.jitter_us"), "{err}");
        }

        // 5. Verdict contradiction (zero anomalies + zero p99 jitter claiming faulted).
        {
            let mut v = sample_clean_snapshot();
            v["verdict"] = json!("faulted");
            v["jitter_us"]["avg"] = json!(0);
            v["jitter_us"]["p50"] = json!(0);
            v["jitter_us"]["p90"] = json!(0);
            v["jitter_us"]["p99"] = json!(0);
            v["jitter_us"]["max"] = json!(0);
            v["last"]["period_us"] = json!(20_000);
            v["last"]["jitter_us"] = json!(0);
            let bytes = serde_json::to_vec(&v).expect("ser");
            let err = evaluate_mcu_camera_integrity_payload("cam", &bytes, &dummy_sha, &strict)
                .expect_err("verdict contradiction must fail");
            assert!(err.contains("cannot produce verdict"), "{err}");
        }

        // 6. All 6 policy thresholds breached simultaneously.
        {
            let mut v = sample_clean_snapshot();
            v["verdict"] = json!("faulted");
            v["sof_skip_count"] = json!(2);
            v["frame_drop_count"] = json!(6);
            v["crc_err_count"] = json!(6);
            v["dma_underrun_count"] = json!(1);
            v["drop_rate_permille"] = json!(50);
            v["crc_err_rate_permille"] = json!(50);
            v["window"]["sof_skip_count"] = json!(2);
            v["window"]["frame_drop_count"] = json!(6);
            v["window"]["crc_err_count"] = json!(6);
            v["window"]["dma_underrun_count"] = json!(1);
            v["window"]["drop_rate_permille"] = json!(50);
            v["window"]["crc_err_rate_permille"] = json!(50);
            v["lifetime"]["sof_skip_count"] = json!(2);
            v["lifetime"]["frame_drop_count"] = json!(6);
            v["lifetime"]["crc_err_count"] = json!(6);
            v["lifetime"]["dma_underrun_count"] = json!(1);
            v["lifetime"]["drop_rate_permille"] = json!(25);
            v["lifetime"]["crc_err_rate_permille"] = json!(25);
            v["jitter_us"]["p99"] = json!(3_000);
            v["jitter_us"]["max"] = json!(3_500);
            v["jitter_us"]["lifetime_max"] = json!(3_500);

            let bytes = serde_json::to_vec(&v).expect("ser");
            let rep = evaluate_mcu_camera_integrity_payload("cam", &bytes, &dummy_sha, &strict)
                .expect("policy eval succeeds when invariants hold");
            assert!(!rep.passed);
            let joined = rep.violations.join("\n");
            for expected in [
                "require_clean_or_degraded",
                "max_drop_rate_permille",
                "max_crc_err_rate_permille",
                "max_sof_skip_count",
                "max_dma_underrun_count",
                "max_jitter_p99_us",
            ] {
                assert!(
                    joined.contains(expected),
                    "missing `{expected}` in {joined}"
                );
            }

            // Verifier must reject a failing report AND reject a tampered `passed: true` report.
            let rep_bytes = serde_json::to_vec(&rep).expect("ser rep");
            assert!(
                verify_mcu_camera_integrity_gate_report(&rep_bytes, &dummy_sha, &strict).is_err()
            );
            let mut tampered = rep;
            tampered.passed = true;
            tampered.failing_targets = 0;
            tampered.passing_targets = 1;
            tampered.violations.clear();
            let tampered_bytes = serde_json::to_vec(&tampered).expect("ser tampered");
            let err = verify_mcu_camera_integrity_gate_report(&tampered_bytes, &dummy_sha, &strict)
                .expect_err("tampered report must fail");
            assert!(err.contains("tampered"), "{err}");
        }
    }
}
