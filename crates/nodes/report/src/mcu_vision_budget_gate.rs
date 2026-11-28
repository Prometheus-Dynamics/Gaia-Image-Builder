//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU Vision Pipeline Budget Gate
//! (`gaia.report.mcu-vision-budget-gate`) and fail-closed verifier
//! (`gaia.check.mcu-vision-budget-gate`).
//!
//! Consumes Daedalus `/v1/vision/budget` (`McuVisionPipelineBudget` /
//! `write_vision_pipeline_budget_json`) telemetry verbatim (`vision-budget.json`) as a
//! single object, `{ "targets": [...] }`, or `[...]` array:
//! - Enforces configurable policy ceilings (strictly zero `min_` names):
//!   `max_overrun_rate_permille`, `max_loop_utilization_permille`,
//!   `max_total_p99_us`, `max_total_max_us`, `require_on_budget_or_tight`.
//! - Verifies exact monotonic `AVG / P50 / P90 / P99 / MAX` + `lifetime_max` invariants across
//!   `total_us`, `headroom_us`, and all 5 canonical pipeline stages (`detect`, `pose`, `overlay`,
//!   `encode`, `comms`), plus count/rate/sample parity, last-frame arithmetic, dominant-stage
//!   consistency, and verdict consistency.
//! - Fails closed on any `min` / `min_*` / `*_min` key anywhere in the JSON document.

use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const REPORT_NODE_NAME: &str = "gaia.report.mcu-vision-budget-gate";
pub const VERIFY_NODE_NAME: &str = "gaia.check.mcu-vision-budget-gate";
pub const RECIPE_VERSION: u32 = 1;

pub const MCU_VISION_BUDGET_GATE_FORMAT: &str = "gaia.mcu-vision-budget-gate";
pub const MCU_VISION_BUDGET_GATE_VERSION: u32 = 1;

pub const MCU_VISION_BUDGET_GATE_VERIFY_FORMAT: &str = "gaia.mcu-vision-budget-gate-verify";
pub const MCU_VISION_BUDGET_GATE_VERIFY_VERSION: u32 = 1;

pub const REPORT_FILE: &str = "mcu-vision-budget-gate.json";
pub const SUMMARY_FILE: &str = "mcu-vision-budget-gate.md";
pub const VERIFY_FILE: &str = "mcu-vision-budget-gate-verify.json";

/// Fixed canonical number of vision pipeline stages (`5`).
pub const VISION_BUDGET_STAGE_COUNT: usize = 5;

/// Canonical five-stage vision pipeline order matching Daedalus `VisionBudgetStage`.
pub const CANONICAL_VISION_BUDGET_STAGES: [&str; VISION_BUDGET_STAGE_COUNT] =
    ["detect", "pose", "overlay", "encode", "comms"];

/// Canonical vision pipeline stage identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisionBudgetStage {
    Detect,
    Pose,
    Overlay,
    Encode,
    Comms,
}

impl VisionBudgetStage {
    pub fn parse_strict(s: &str) -> Result<Self, String> {
        match s {
            "detect" => Ok(Self::Detect),
            "pose" => Ok(Self::Pose),
            "overlay" => Ok(Self::Overlay),
            "encode" => Ok(Self::Encode),
            "comms" => Ok(Self::Comms),
            other => Err(format!(
                "invalid vision budget stage `{other}` (expected one of: detect, pose, overlay, encode, comms)"
            )),
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Detect => 0,
            Self::Pose => 1,
            Self::Overlay => 2,
            Self::Encode => 3,
            Self::Comms => 4,
        }
    }

    pub const fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::Detect,
            1 => Self::Pose,
            2 => Self::Overlay,
            3 => Self::Encode,
            _ => Self::Comms,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Detect => "detect",
            Self::Pose => "pose",
            Self::Overlay => "overlay",
            Self::Encode => "encode",
            Self::Comms => "comms",
        }
    }
}

/// Real-time vision frame budget verdict (`OnBudget < Tight < Overrun`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisionBudgetVerdict {
    OnBudget,
    Tight,
    Overrun,
}

impl VisionBudgetVerdict {
    pub fn parse_strict(s: &str) -> Result<Self, String> {
        match s {
            "on_budget" => Ok(Self::OnBudget),
            "tight" => Ok(Self::Tight),
            "overrun" => Ok(Self::Overrun),
            other => Err(format!(
                "invalid vision budget verdict `{other}` (expected `on_budget`, `tight`, or `overrun`)"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OnBudget => "on_budget",
            Self::Tight => "tight",
            Self::Overrun => "overrun",
        }
    }
}

/// Configurable policy ceilings for `gaia.report.mcu-vision-budget-gate` (zero `min_` names).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuVisionBudgetCeilings {
    /// Maximum permitted rolling-window overrun rate in permille (`0..=1000`).
    pub max_overrun_rate_permille: u64,
    /// Maximum permitted P99 loop utilization in permille (`0` disables cap, `1..=10000` active).
    pub max_loop_utilization_permille: u64,
    /// Maximum permitted rolling `total_us.p99` in microseconds (`0` disables cap).
    pub max_total_p99_us: u64,
    /// Maximum permitted rolling `total_us.max` in microseconds (`0` disables cap).
    pub max_total_max_us: u64,
    /// When `true`, any target with `verdict == "overrun"` fails the gate.
    pub require_on_budget_or_tight: bool,
}

impl Default for McuVisionBudgetCeilings {
    fn default() -> Self {
        Self {
            max_overrun_rate_permille: 0,
            max_loop_utilization_permille: 850,
            max_total_p99_us: 18_000,
            max_total_max_us: 20_000,
            require_on_budget_or_tight: true,
        }
    }
}

/// Rolling `AVG / P50 / P90 / P99 / MAX` + `lifetime_max` distribution window (strictly omitting
/// `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisionBudgetDistWindow {
    pub samples: u64,
    pub avg: u64,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
    pub lifetime_max: u64,
}

/// Per-window or lifetime frame and overrun counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisionBudgetCounters {
    pub frames: u64,
    pub overrun_frames: u64,
    pub overrun_rate_permille: u64,
    pub max_overrun_us: u64,
}

/// Immediate per-frame five-stage microsecond breakdown (`last`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisionBudgetLastFrame {
    pub detect_us: u64,
    pub pose_us: u64,
    pub overlay_us: u64,
    pub encode_us: u64,
    pub comms_us: u64,
    pub total_us: u64,
    pub headroom_us: u64,
    pub overrun_us: u64,
    pub utilization_permille: u64,
    pub headroom_signed_us: i64,
    pub overrun: bool,
    pub dominant_stage: VisionBudgetStage,
}

/// Five canonical stage distribution windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisionBudgetStages {
    pub detect: VisionBudgetDistWindow,
    pub pose: VisionBudgetDistWindow,
    pub overlay: VisionBudgetDistWindow,
    pub encode: VisionBudgetDistWindow,
    pub comms: VisionBudgetDistWindow,
}

impl VisionBudgetStages {
    pub const fn as_array(&self) -> [(&'static str, VisionBudgetDistWindow); 5] {
        [
            ("detect", self.detect),
            ("pose", self.pose),
            ("overlay", self.overlay),
            ("encode", self.encode),
            ("comms", self.comms),
        ]
    }
}

/// Evaluated target row inside [`McuVisionBudgetGateReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuVisionBudgetTargetRow {
    pub label: String,
    pub passed: bool,
    pub verdict: VisionBudgetVerdict,
    pub dominant_stage: VisionBudgetStage,
    pub target_period_us: u64,
    pub window_samples: u64,
    pub windows_completed: u64,
    pub overrun_frames: u64,
    pub overrun_rate_permille: u64,
    pub loop_utilization_permille: u64,
    pub avg_utilization_permille: u64,
    pub max_utilization_permille: u64,
    pub last: VisionBudgetLastFrame,
    pub window: VisionBudgetCounters,
    pub lifetime: VisionBudgetCounters,
    pub total_us: VisionBudgetDistWindow,
    pub headroom_us: VisionBudgetDistWindow,
    pub stages: VisionBudgetStages,
    pub violations: Vec<String>,
}

/// Gate receipt produced by `gaia.report.mcu-vision-budget-gate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuVisionBudgetGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub ceilings: McuVisionBudgetCeilings,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_verdict: VisionBudgetVerdict,
    pub dominant_stage: VisionBudgetStage,
    pub worst_overrun_rate_permille: u64,
    pub total_overrun_frames: u64,
    pub total_window_frames: u64,
    pub total_lifetime_frames: u64,
    pub total_lifetime_overrun_frames: u64,
    pub worst_loop_utilization_permille: u64,
    pub worst_total_p99_us: u64,
    pub worst_total_max_us: u64,
    pub worst_total_lifetime_max_us: u64,
    pub worst_max_overrun_us: u64,
    pub targets: Vec<McuVisionBudgetTargetRow>,
    pub violations: Vec<String>,
}

/// Verifier receipt produced by `gaia.check.mcu-vision-budget-gate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuVisionBudgetGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub receipt_sha256: String,
    pub ceilings: McuVisionBudgetCeilings,
    pub target_count: usize,
    pub worst_verdict: VisionBudgetVerdict,
    pub dominant_stage: VisionBudgetStage,
    pub worst_overrun_rate_permille: u64,
    pub total_overrun_frames: u64,
    pub total_window_frames: u64,
    pub total_lifetime_frames: u64,
    pub total_lifetime_overrun_frames: u64,
    pub worst_loop_utilization_permille: u64,
    pub worst_total_p99_us: u64,
    pub worst_total_max_us: u64,
    pub worst_total_lifetime_max_us: u64,
    pub worst_max_overrun_us: u64,
}

/// Formats a permille integer (`0..=10000`) as `XX.X%` without floating point.
pub fn fmt_vision_budget_permille_pct(permille: u64) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
}

/// Pure integer `num * 1000 / den` clamped to `0..=1000` (`0` when `den == 0`).
fn permille_clamped_u64(num: u64, den: u64) -> u64 {
    if den == 0 {
        return 0;
    }
    if num >= den {
        return 1_000;
    }
    let scaled = u128::from(num) * 1_000u128;
    let q = scaled.checked_div(u128::from(den)).unwrap_or(0);
    if q > 1_000 { 1_000 } else { q as u64 }
}

/// Pure integer utilization `total_us * 1000 / target_period_us` (`0` when `target_period_us == 0`).
pub fn util_permille_u64(total_us: u64, target_period_us: u64) -> u64 {
    let scaled = u128::from(total_us) * 1_000u128;
    let q = scaled
        .checked_div(u128::from(target_period_us))
        .unwrap_or(0);
    if q > u128::from(u16::MAX) {
        u64::from(u16::MAX)
    } else {
        q as u64
    }
}

/// Recursively rejects any JSON object key matching `min`, `min_*`, or `*_min` (case-insensitive).
pub fn reject_vision_budget_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` metric key `{loc}` violates zero-min telemetry contract"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_vision_budget_forbidden_min_keys(v, &child)?;
            }
        }
        Value::Array(arr) => {
            for (i, v) in arr.iter().enumerate() {
                let child = format!("{path}[{i}]");
                reject_vision_budget_forbidden_min_keys(v, &child)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_ceilings(c: McuVisionBudgetCeilings) -> Result<(), String> {
    if c.max_overrun_rate_permille > 1_000 {
        return Err(format!(
            "max_overrun_rate_permille ({}) must be <= 1000",
            c.max_overrun_rate_permille
        ));
    }
    if c.max_loop_utilization_permille > 10_000 {
        return Err(format!(
            "max_loop_utilization_permille ({}) must be <= 10000",
            c.max_loop_utilization_permille
        ));
    }
    if c.max_total_p99_us > 0 && c.max_total_max_us > 0 && c.max_total_p99_us > c.max_total_max_us {
        return Err(format!(
            "max_total_p99_us ({}) must be <= max_total_max_us ({})",
            c.max_total_p99_us, c.max_total_max_us
        ));
    }
    Ok(())
}

fn req_obj<'a>(
    map: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a serde_json::Map<String, Value>, String> {
    map.get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{ctx}.{key} must be a JSON object"))
}

fn req_u64(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    map.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer"))
}

fn req_i64(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<i64, String> {
    map.get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("{ctx}.{key} must be a signed integer"))
}

fn req_bool(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<bool, String> {
    map.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{ctx}.{key} must be a boolean"))
}

fn req_str<'a>(
    map: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a str, String> {
    map.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}.{key} must be a string"))
}

fn parse_dist_window(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<VisionBudgetDistWindow, String> {
    let w = VisionBudgetDistWindow {
        samples: req_u64(obj, "samples", ctx)?,
        avg: req_u64(obj, "avg", ctx)?,
        p50: req_u64(obj, "p50", ctx)?,
        p90: req_u64(obj, "p90", ctx)?,
        p99: req_u64(obj, "p99", ctx)?,
        max: req_u64(obj, "max", ctx)?,
        lifetime_max: req_u64(obj, "lifetime_max", ctx)?,
    };
    validate_dist_window(&w, ctx)?;
    Ok(w)
}

fn validate_dist_window(w: &VisionBudgetDistWindow, ctx: &str) -> Result<(), String> {
    if w.samples == 0 && (w.avg != 0 || w.p50 != 0 || w.p90 != 0 || w.p99 != 0 || w.max != 0) {
        return Err(format!(
            "{ctx} has samples=0 but non-zero window statistics (avg={}, p50={}, p90={}, p99={}, max={})",
            w.avg, w.p50, w.p90, w.p99, w.max
        ));
    }
    if !(w.p50 <= w.p90 && w.p90 <= w.p99 && w.p99 <= w.max) {
        return Err(format!(
            "{ctx} violates monotonic percentile order p50 ({}) <= p90 ({}) <= p99 ({}) <= max ({})",
            w.p50, w.p90, w.p99, w.max
        ));
    }
    if w.avg > w.max {
        return Err(format!("{ctx} violates avg ({}) <= max ({})", w.avg, w.max));
    }
    if w.lifetime_max < w.max {
        return Err(format!(
            "{ctx} violates max ({}) <= lifetime_max ({})",
            w.max, w.lifetime_max
        ));
    }
    Ok(())
}

fn parse_counters(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<VisionBudgetCounters, String> {
    let c = VisionBudgetCounters {
        frames: req_u64(obj, "frames", ctx)?,
        overrun_frames: req_u64(obj, "overrun_frames", ctx)?,
        overrun_rate_permille: req_u64(obj, "overrun_rate_permille", ctx)?,
        max_overrun_us: req_u64(obj, "max_overrun_us", ctx)?,
    };
    validate_counters(&c, ctx)?;
    Ok(c)
}

fn validate_counters(c: &VisionBudgetCounters, ctx: &str) -> Result<(), String> {
    if c.overrun_frames > c.frames {
        return Err(format!(
            "{ctx}.overrun_frames ({}) exceeds frames ({})",
            c.overrun_frames, c.frames
        ));
    }
    if c.overrun_rate_permille > 1_000 {
        return Err(format!(
            "{ctx}.overrun_rate_permille ({}) exceeds 1000",
            c.overrun_rate_permille
        ));
    }
    if c.overrun_frames == 0 && c.max_overrun_us != 0 {
        return Err(format!(
            "{ctx}.overrun_frames is 0 but max_overrun_us is {}",
            c.max_overrun_us
        ));
    }
    let expected = permille_clamped_u64(c.overrun_frames, c.frames);
    if c.overrun_rate_permille != expected {
        return Err(format!(
            "{ctx}.overrun_rate_permille ({}) contradicts overrun_frames/frames ({}/{} => {expected})",
            c.overrun_rate_permille, c.overrun_frames, c.frames
        ));
    }
    Ok(())
}

fn frame_dominant_stage(vals: [u64; VISION_BUDGET_STAGE_COUNT]) -> VisionBudgetStage {
    let mut best_idx = 0usize;
    let mut best_val = vals[0];
    let mut i = 1usize;
    while i < VISION_BUDGET_STAGE_COUNT {
        if vals[i] > best_val {
            best_val = vals[i];
            best_idx = i;
        }
        i += 1;
    }
    VisionBudgetStage::from_index(best_idx)
}

fn window_dominant_stage(stages: &VisionBudgetStages) -> VisionBudgetStage {
    let arr = stages.as_array();
    let mut best_idx = 0usize;
    let mut i = 1usize;
    while i < VISION_BUDGET_STAGE_COUNT {
        let a = arr[i].1;
        let b = arr[best_idx].1;
        if a.avg > b.avg || (a.avg == b.avg && a.max > b.max) {
            best_idx = i;
        }
        i += 1;
    }
    VisionBudgetStage::from_index(best_idx)
}

fn aggregate_dominant_stage(rows: &[McuVisionBudgetTargetRow]) -> VisionBudgetStage {
    let mut avg_sums = [0u128; VISION_BUDGET_STAGE_COUNT];
    let mut max_peaks = [0u64; VISION_BUDGET_STAGE_COUNT];
    for row in rows {
        for (i, (_, dist)) in row.stages.as_array().iter().enumerate() {
            avg_sums[i] = avg_sums[i].saturating_add(u128::from(dist.avg));
            if dist.max > max_peaks[i] {
                max_peaks[i] = dist.max;
            }
        }
    }
    let mut best_idx = 0usize;
    let mut i = 1usize;
    while i < VISION_BUDGET_STAGE_COUNT {
        if avg_sums[i] > avg_sums[best_idx]
            || (avg_sums[i] == avg_sums[best_idx] && max_peaks[i] > max_peaks[best_idx])
        {
            best_idx = i;
        }
        i += 1;
    }
    VisionBudgetStage::from_index(best_idx)
}

fn parse_last_frame(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<VisionBudgetLastFrame, String> {
    let f = VisionBudgetLastFrame {
        detect_us: req_u64(obj, "detect_us", ctx)?,
        pose_us: req_u64(obj, "pose_us", ctx)?,
        overlay_us: req_u64(obj, "overlay_us", ctx)?,
        encode_us: req_u64(obj, "encode_us", ctx)?,
        comms_us: req_u64(obj, "comms_us", ctx)?,
        total_us: req_u64(obj, "total_us", ctx)?,
        headroom_us: req_u64(obj, "headroom_us", ctx)?,
        overrun_us: req_u64(obj, "overrun_us", ctx)?,
        utilization_permille: req_u64(obj, "utilization_permille", ctx)?,
        headroom_signed_us: req_i64(obj, "headroom_signed_us", ctx)?,
        overrun: req_bool(obj, "overrun", ctx)?,
        dominant_stage: VisionBudgetStage::parse_strict(req_str(obj, "dominant_stage", ctx)?)
            .map_err(|e| format!("{ctx}.dominant_stage: {e}"))?,
    };
    validate_last_frame(&f, ctx)?;
    Ok(f)
}

fn validate_last_frame(f: &VisionBudgetLastFrame, ctx: &str) -> Result<(), String> {
    let stage_sum = f
        .detect_us
        .saturating_add(f.pose_us)
        .saturating_add(f.overlay_us)
        .saturating_add(f.encode_us)
        .saturating_add(f.comms_us);
    let u32_sat_sum = stage_sum.min(u64::from(u32::MAX));
    if f.total_us != stage_sum && f.total_us != u32_sat_sum {
        return Err(format!(
            "{ctx}.total_us ({}) does not equal sum of five stages ({stage_sum})",
            f.total_us
        ));
    }
    if f.headroom_us > 0 && f.overrun_us > 0 {
        return Err(format!(
            "{ctx} cannot have both headroom_us ({}) > 0 and overrun_us ({}) > 0",
            f.headroom_us, f.overrun_us
        ));
    }
    let expected_overrun = f.overrun_us > 0;
    if f.overrun != expected_overrun {
        return Err(format!(
            "{ctx}.overrun ({}) contradicts overrun_us ({})",
            f.overrun, f.overrun_us
        ));
    }
    let expected_signed = if f.overrun_us == 0 {
        i64::try_from(f.headroom_us.min(u64::from(i32::MAX as u32))).unwrap_or(i64::from(i32::MAX))
    } else {
        -i64::try_from(f.overrun_us.min(u64::from(i32::MAX as u32))).unwrap_or(i64::from(i32::MAX))
    };
    let exact_signed = i128::from(f.headroom_us) - i128::from(f.overrun_us);
    if i128::from(f.headroom_signed_us) != exact_signed && f.headroom_signed_us != expected_signed {
        return Err(format!(
            "{ctx}.headroom_signed_us ({}) contradicts headroom_us ({}) - overrun_us ({})",
            f.headroom_signed_us, f.headroom_us, f.overrun_us
        ));
    }
    let expected_dom = frame_dominant_stage([
        f.detect_us,
        f.pose_us,
        f.overlay_us,
        f.encode_us,
        f.comms_us,
    ]);
    if f.dominant_stage != expected_dom {
        return Err(format!(
            "{ctx}.dominant_stage (`{}`) contradicts five-stage breakdown (expected `{}`)",
            f.dominant_stage.as_str(),
            expected_dom.as_str()
        ));
    }
    Ok(())
}

fn validate_row_invariants(row: &McuVisionBudgetTargetRow, ctx: &str) -> Result<(), String> {
    if row.label.trim().is_empty() {
        return Err(format!("{ctx}.label must be non-empty"));
    }
    if row.target_period_us == 0 {
        return Err(format!("{ctx}.target_period_us must be > 0"));
    }
    if row.window_samples == 0 {
        return Err(format!("{ctx}.window_samples must be > 0"));
    }

    validate_counters(&row.window, &format!("{ctx}.window"))?;
    validate_counters(&row.lifetime, &format!("{ctx}.lifetime"))?;
    validate_last_frame(&row.last, &format!("{ctx}.last"))?;
    validate_dist_window(&row.total_us, &format!("{ctx}.total_us"))?;
    validate_dist_window(&row.headroom_us, &format!("{ctx}.headroom_us"))?;

    for (name, dist) in row.stages.as_array() {
        validate_dist_window(&dist, &format!("{ctx}.stages.{name}"))?;
        if dist.samples != row.window.frames {
            return Err(format!(
                "{ctx}.stages.{name}.samples ({}) does not match window.frames ({})",
                dist.samples, row.window.frames
            ));
        }
    }
    if row.total_us.samples != row.window.frames {
        return Err(format!(
            "{ctx}.total_us.samples ({}) does not match window.frames ({})",
            row.total_us.samples, row.window.frames
        ));
    }
    if row.headroom_us.samples != row.window.frames {
        return Err(format!(
            "{ctx}.headroom_us.samples ({}) does not match window.frames ({})",
            row.headroom_us.samples, row.window.frames
        ));
    }

    if row.overrun_frames != row.window.overrun_frames {
        return Err(format!(
            "{ctx}.overrun_frames ({}) does not match window.overrun_frames ({})",
            row.overrun_frames, row.window.overrun_frames
        ));
    }
    if row.overrun_rate_permille != row.window.overrun_rate_permille {
        return Err(format!(
            "{ctx}.overrun_rate_permille ({}) does not match window.overrun_rate_permille ({})",
            row.overrun_rate_permille, row.window.overrun_rate_permille
        ));
    }
    if row.lifetime.frames < row.window.frames {
        return Err(format!(
            "{ctx}.lifetime.frames ({}) is below window.frames ({})",
            row.lifetime.frames, row.window.frames
        ));
    }
    if row.lifetime.overrun_frames < row.window.overrun_frames {
        return Err(format!(
            "{ctx}.lifetime.overrun_frames ({}) is below window.overrun_frames ({})",
            row.lifetime.overrun_frames, row.window.overrun_frames
        ));
    }
    if row.lifetime.max_overrun_us < row.window.max_overrun_us {
        return Err(format!(
            "{ctx}.lifetime.max_overrun_us ({}) is below window.max_overrun_us ({})",
            row.lifetime.max_overrun_us, row.window.max_overrun_us
        ));
    }

    let expected_dom = window_dominant_stage(&row.stages);
    if row.dominant_stage != expected_dom {
        return Err(format!(
            "{ctx}.dominant_stage (`{}`) contradicts stage distributions (expected `{}`)",
            row.dominant_stage.as_str(),
            expected_dom.as_str()
        ));
    }

    // Verdict consistency against unconditional Daedalus classify_verdict rules.
    if row.window.frames == 0 && row.verdict != VisionBudgetVerdict::OnBudget {
        return Err(format!(
            "{ctx}.verdict (`{}`) contradicts window.frames=0 (expected `on_budget`)",
            row.verdict.as_str()
        ));
    }
    if row.total_us.p99 > row.target_period_us && row.verdict != VisionBudgetVerdict::Overrun {
        return Err(format!(
            "{ctx}.verdict (`{}`) contradicts total_us.p99 ({}) > target_period_us ({}) (expected `overrun`)",
            row.verdict.as_str(),
            row.total_us.p99,
            row.target_period_us
        ));
    }
    if (row.window.overrun_frames > 0 || row.total_us.max > row.target_period_us)
        && row.verdict == VisionBudgetVerdict::OnBudget
    {
        return Err(format!(
            "{ctx}.verdict (`on_budget`) contradicts overrun_frames={} / total_us.max={} vs target_period_us={}",
            row.window.overrun_frames, row.total_us.max, row.target_period_us
        ));
    }

    let expected_p99_util = util_permille_u64(row.total_us.p99, row.target_period_us);
    let expected_avg_util = util_permille_u64(row.total_us.avg, row.target_period_us);
    let expected_max_util = util_permille_u64(row.total_us.max, row.target_period_us);
    if row.loop_utilization_permille != expected_p99_util
        || row.avg_utilization_permille != expected_avg_util
        || row.max_utilization_permille != expected_max_util
    {
        return Err(format!(
            "{ctx} derived utilization permilles (p99={}, avg={}, max={}) contradict total_us/target_period_us ({expected_p99_util}, {expected_avg_util}, {expected_max_util})",
            row.loop_utilization_permille,
            row.avg_utilization_permille,
            row.max_utilization_permille
        ));
    }
    Ok(())
}

fn evaluate_row_violations(
    row: &McuVisionBudgetTargetRow,
    ceilings: McuVisionBudgetCeilings,
) -> Vec<String> {
    let mut viols = Vec::new();
    if row.overrun_rate_permille > ceilings.max_overrun_rate_permille {
        viols.push(format!(
            "target `{}`: overrun_rate_permille {} ({}) exceeds max_overrun_rate_permille {} ({})",
            row.label,
            row.overrun_rate_permille,
            fmt_vision_budget_permille_pct(row.overrun_rate_permille),
            ceilings.max_overrun_rate_permille,
            fmt_vision_budget_permille_pct(ceilings.max_overrun_rate_permille)
        ));
    }
    if ceilings.max_loop_utilization_permille > 0
        && row.loop_utilization_permille > ceilings.max_loop_utilization_permille
    {
        viols.push(format!(
            "target `{}`: loop_utilization_permille {} ({}) exceeds max_loop_utilization_permille {} ({})",
            row.label,
            row.loop_utilization_permille,
            fmt_vision_budget_permille_pct(row.loop_utilization_permille),
            ceilings.max_loop_utilization_permille,
            fmt_vision_budget_permille_pct(ceilings.max_loop_utilization_permille)
        ));
    }
    if ceilings.max_total_p99_us > 0 && row.total_us.p99 > ceilings.max_total_p99_us {
        viols.push(format!(
            "target `{}`: total_us.p99 {} us exceeds max_total_p99_us {} us",
            row.label, row.total_us.p99, ceilings.max_total_p99_us
        ));
    }
    if ceilings.max_total_max_us > 0 && row.total_us.max > ceilings.max_total_max_us {
        viols.push(format!(
            "target `{}`: total_us.max {} us exceeds max_total_max_us {} us",
            row.label, row.total_us.max, ceilings.max_total_max_us
        ));
    }
    if ceilings.require_on_budget_or_tight && row.verdict == VisionBudgetVerdict::Overrun {
        viols.push(format!(
            "target `{}`: verdict `overrun` fails require_on_budget_or_tight",
            row.label
        ));
    }
    viols
}

fn parse_target_row(
    val: &Value,
    default_label: &str,
    ceilings: McuVisionBudgetCeilings,
    ctx: &str,
) -> Result<McuVisionBudgetTargetRow, String> {
    let map = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let label = map
        .get("label")
        .or_else(|| map.get("target"))
        .or_else(|| map.get("name"))
        .or_else(|| map.get("node"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_label)
        .to_string();

    let payload = match map.get("budget").or_else(|| map.get("vision_budget")) {
        Some(Value::Object(inner)) => inner,
        _ => map,
    };

    let verdict = VisionBudgetVerdict::parse_strict(req_str(payload, "verdict", ctx)?)
        .map_err(|e| format!("{ctx}.verdict: {e}"))?;
    let dominant_stage = VisionBudgetStage::parse_strict(req_str(payload, "dominant_stage", ctx)?)
        .map_err(|e| format!("{ctx}.dominant_stage: {e}"))?;
    let target_period_us = req_u64(payload, "target_period_us", ctx)?;
    let window_samples = req_u64(payload, "window_samples", ctx)?;
    let windows_completed = req_u64(payload, "windows_completed", ctx)?;
    let overrun_frames = req_u64(payload, "overrun_frames", ctx)?;
    let overrun_rate_permille = req_u64(payload, "overrun_rate_permille", ctx)?;

    let last = parse_last_frame(req_obj(payload, "last", ctx)?, &format!("{ctx}.last"))?;
    let window = parse_counters(req_obj(payload, "window", ctx)?, &format!("{ctx}.window"))?;
    let lifetime = parse_counters(
        req_obj(payload, "lifetime", ctx)?,
        &format!("{ctx}.lifetime"),
    )?;
    let total_us = parse_dist_window(
        req_obj(payload, "total_us", ctx)?,
        &format!("{ctx}.total_us"),
    )?;
    let headroom_us = parse_dist_window(
        req_obj(payload, "headroom_us", ctx)?,
        &format!("{ctx}.headroom_us"),
    )?;

    let stages_obj = req_obj(payload, "stages", ctx)?;
    let stages = VisionBudgetStages {
        detect: parse_dist_window(
            req_obj(stages_obj, "detect", &format!("{ctx}.stages"))?,
            &format!("{ctx}.stages.detect"),
        )?,
        pose: parse_dist_window(
            req_obj(stages_obj, "pose", &format!("{ctx}.stages"))?,
            &format!("{ctx}.stages.pose"),
        )?,
        overlay: parse_dist_window(
            req_obj(stages_obj, "overlay", &format!("{ctx}.stages"))?,
            &format!("{ctx}.stages.overlay"),
        )?,
        encode: parse_dist_window(
            req_obj(stages_obj, "encode", &format!("{ctx}.stages"))?,
            &format!("{ctx}.stages.encode"),
        )?,
        comms: parse_dist_window(
            req_obj(stages_obj, "comms", &format!("{ctx}.stages"))?,
            &format!("{ctx}.stages.comms"),
        )?,
    };

    let loop_utilization_permille = util_permille_u64(total_us.p99, target_period_us);
    let avg_utilization_permille = util_permille_u64(total_us.avg, target_period_us);
    let max_utilization_permille = util_permille_u64(total_us.max, target_period_us);

    let mut row = McuVisionBudgetTargetRow {
        label,
        passed: false,
        verdict,
        dominant_stage,
        target_period_us,
        window_samples,
        windows_completed,
        overrun_frames,
        overrun_rate_permille,
        loop_utilization_permille,
        avg_utilization_permille,
        max_utilization_permille,
        last,
        window,
        lifetime,
        total_us,
        headroom_us,
        stages,
        violations: Vec::new(),
    };
    validate_row_invariants(&row, ctx)?;
    let violations = evaluate_row_violations(&row, ceilings);
    row.passed = violations.is_empty();
    row.violations = violations;
    Ok(row)
}

/// Evaluates raw `/v1/vision/budget` JSON (single object, `{ "targets": [...] }`, or `[...]`)
/// against [`McuVisionBudgetCeilings`].
pub fn evaluate_mcu_vision_budget_gate(
    product: &str,
    raw_json: &[u8],
    ceilings: McuVisionBudgetCeilings,
) -> Result<McuVisionBudgetGateReport, String> {
    if product.trim().is_empty() {
        return Err("product name must be non-empty".into());
    }
    validate_ceilings(ceilings)?;

    let root: Value = serde_json::from_slice(raw_json)
        .map_err(|e| format!("parsing vision-budget telemetry JSON: {e}"))?;
    reject_vision_budget_forbidden_min_keys(&root, "")?;

    let mut targets = Vec::new();
    match &root {
        Value::Object(map) => {
            if let Some(arr) = map.get("targets") {
                let items = arr
                    .as_array()
                    .ok_or_else(|| "`targets` must be a JSON array".to_string())?;
                if items.is_empty() {
                    return Err("`targets` array must contain at least one target".into());
                }
                for (idx, item) in items.iter().enumerate() {
                    let def_label = format!("target-{idx}");
                    let ctx = format!("targets[{idx}]");
                    targets.push(parse_target_row(item, &def_label, ceilings, &ctx)?);
                }
            } else {
                targets.push(parse_target_row(&root, "target-0", ceilings, "root")?);
            }
        }
        Value::Array(items) => {
            if items.is_empty() {
                return Err("vision-budget array must contain at least one target".into());
            }
            for (idx, item) in items.iter().enumerate() {
                let def_label = format!("target-{idx}");
                let ctx = format!("[{idx}]");
                targets.push(parse_target_row(item, &def_label, ceilings, &ctx)?);
            }
        }
        _ => {
            return Err(
                "vision-budget telemetry must be a JSON object, `{ \"targets\": [...] }`, or array"
                    .into(),
            );
        }
    }

    targets.sort_by(|a, b| a.label.cmp(&b.label));
    for w in targets.windows(2) {
        if w[0].label == w[1].label {
            return Err(format!("duplicate target label `{}`", w[0].label));
        }
    }

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_verdict = VisionBudgetVerdict::OnBudget;
    let mut worst_overrun_rate_permille = 0u64;
    let mut total_overrun_frames = 0u64;
    let mut total_window_frames = 0u64;
    let mut total_lifetime_frames = 0u64;
    let mut total_lifetime_overrun_frames = 0u64;
    let mut worst_loop_utilization_permille = 0u64;
    let mut worst_total_p99_us = 0u64;
    let mut worst_total_max_us = 0u64;
    let mut worst_total_lifetime_max_us = 0u64;
    let mut worst_max_overrun_us = 0u64;
    let mut violations = Vec::new();

    for row in &targets {
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            violations.extend(row.violations.iter().cloned());
        }
        if row.verdict > worst_verdict {
            worst_verdict = row.verdict;
        }
        worst_overrun_rate_permille = worst_overrun_rate_permille.max(row.overrun_rate_permille);
        total_overrun_frames = total_overrun_frames.saturating_add(row.overrun_frames);
        total_window_frames = total_window_frames.saturating_add(row.window.frames);
        total_lifetime_frames = total_lifetime_frames.saturating_add(row.lifetime.frames);
        total_lifetime_overrun_frames =
            total_lifetime_overrun_frames.saturating_add(row.lifetime.overrun_frames);
        worst_loop_utilization_permille =
            worst_loop_utilization_permille.max(row.loop_utilization_permille);
        worst_total_p99_us = worst_total_p99_us.max(row.total_us.p99);
        worst_total_max_us = worst_total_max_us.max(row.total_us.max);
        worst_total_lifetime_max_us = worst_total_lifetime_max_us.max(row.total_us.lifetime_max);
        worst_max_overrun_us = worst_max_overrun_us.max(row.window.max_overrun_us);
    }

    let dominant_stage = aggregate_dominant_stage(&targets);
    let pass = failed_targets == 0;

    Ok(McuVisionBudgetGateReport {
        format: MCU_VISION_BUDGET_GATE_FORMAT.into(),
        version: MCU_VISION_BUDGET_GATE_VERSION,
        product: product.to_string(),
        pass,
        passed: pass,
        verified: pass,
        ceilings,
        target_count: targets.len(),
        passed_targets,
        failed_targets,
        worst_verdict,
        dominant_stage,
        worst_overrun_rate_permille,
        total_overrun_frames,
        total_window_frames,
        total_lifetime_frames,
        total_lifetime_overrun_frames,
        worst_loop_utilization_permille,
        worst_total_p99_us,
        worst_total_max_us,
        worst_total_lifetime_max_us,
        worst_max_overrun_us,
        targets,
        violations,
    })
}

/// Renders a deterministic Markdown summary of [`McuVisionBudgetGateReport`].
pub fn render_mcu_vision_budget_gate_markdown(report: &McuVisionBudgetGateReport) -> String {
    let mut md = String::new();
    let status = if report.pass { "PASS" } else { "FAIL" };
    let _ = writeln!(
        md,
        "# MCU Vision Pipeline Budget Gate — {} ({status})\n",
        report.product
    );
    let _ = writeln!(
        md,
        "- **Targets:** {}/{} passed",
        report.passed_targets, report.target_count
    );
    let _ = writeln!(
        md,
        "- **Worst Verdict:** `{}` (dominant stage: `{}`)",
        report.worst_verdict.as_str(),
        report.dominant_stage.as_str()
    );
    let _ = writeln!(
        md,
        "- **Utilization & Total Timing:** P99 util {}, total P99 {} us, total MAX {} us, lifetime MAX {} us",
        fmt_vision_budget_permille_pct(report.worst_loop_utilization_permille),
        report.worst_total_p99_us,
        report.worst_total_max_us,
        report.worst_total_lifetime_max_us
    );
    let _ = writeln!(
        md,
        "- **Overruns:** worst rate {}, window {}/{} frames (max overrun {} us), lifetime {}/{} frames",
        fmt_vision_budget_permille_pct(report.worst_overrun_rate_permille),
        report.total_overrun_frames,
        report.total_window_frames,
        report.worst_max_overrun_us,
        report.total_lifetime_overrun_frames,
        report.total_lifetime_frames
    );
    let _ = writeln!(
        md,
        "- **Policy Ceilings:** max_overrun_rate_permille={} ({}), max_loop_utilization_permille={} ({}), max_total_p99_us={} us, max_total_max_us={} us, require_on_budget_or_tight={}\n",
        report.ceilings.max_overrun_rate_permille,
        fmt_vision_budget_permille_pct(report.ceilings.max_overrun_rate_permille),
        report.ceilings.max_loop_utilization_permille,
        fmt_vision_budget_permille_pct(report.ceilings.max_loop_utilization_permille),
        report.ceilings.max_total_p99_us,
        report.ceilings.max_total_max_us,
        report.ceilings.require_on_budget_or_tight
    );

    let _ = writeln!(
        md,
        "| Target | Verdict | Dominant | Period (us) | P99 Util | Overrun Rate | Total AVG/P50/P90/P99/MAX/LMax (us) | Headroom AVG/P50/P90/P99/MAX (us) | Gate |"
    );
    let _ = writeln!(
        md,
        "| --- | --- | --- | ---: | ---: | ---: | --- | --- | --- |"
    );
    for row in &report.targets {
        let _ = writeln!(
            md,
            "| `{}` | `{}` | `{}` | {} | {} | {} ({}/{}) | {}/{}/{}/{}/{}/{} | {}/{}/{}/{}/{} | {} |",
            row.label,
            row.verdict.as_str(),
            row.dominant_stage.as_str(),
            row.target_period_us,
            fmt_vision_budget_permille_pct(row.loop_utilization_permille),
            fmt_vision_budget_permille_pct(row.overrun_rate_permille),
            row.overrun_frames,
            row.window.frames,
            row.total_us.avg,
            row.total_us.p50,
            row.total_us.p90,
            row.total_us.p99,
            row.total_us.max,
            row.total_us.lifetime_max,
            row.headroom_us.avg,
            row.headroom_us.p50,
            row.headroom_us.p90,
            row.headroom_us.p99,
            row.headroom_us.max,
            if row.passed { "PASS" } else { "FAIL" }
        );
    }

    let _ = writeln!(md, "\n## Five-Stage Breakdown\n");
    let _ = writeln!(
        md,
        "| Target | Stage | Samples | AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us) | Lifetime MAX (us) |"
    );
    let _ = writeln!(
        md,
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );
    for row in &report.targets {
        for (stage, d) in row.stages.as_array() {
            let _ = writeln!(
                md,
                "| `{}` | `{}` | {} | {} | {} | {} | {} | {} | {} |",
                row.label, stage, d.samples, d.avg, d.p50, d.p90, d.p99, d.max, d.lifetime_max
            );
        }
    }

    if !report.violations.is_empty() {
        let _ = writeln!(md, "\n## Policy Violations\n");
        for v in &report.violations {
            let _ = writeln!(md, "- {v}");
        }
    }
    md
}

/// Fail-closed verifier for `gaia.mcu-vision-budget-gate` JSON receipt bytes.
pub fn verify_mcu_vision_budget_gate_bytes(
    raw_json: &[u8],
    ceilings: McuVisionBudgetCeilings,
) -> Result<McuVisionBudgetGateVerifyReport, String> {
    validate_ceilings(ceilings)?;

    let val: Value = serde_json::from_slice(raw_json)
        .map_err(|e| format!("parsing vision-budget gate receipt JSON: {e}"))?;
    reject_vision_budget_forbidden_min_keys(&val, "")?;

    let report: McuVisionBudgetGateReport = serde_json::from_value(val)
        .map_err(|e| format!("deserializing vision-budget gate receipt: {e}"))?;

    if report.format != MCU_VISION_BUDGET_GATE_FORMAT {
        return Err(format!(
            "unexpected format `{}` (expected `{MCU_VISION_BUDGET_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_VISION_BUDGET_GATE_VERSION {
        return Err(format!(
            "unsupported schema version {} (expected {MCU_VISION_BUDGET_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("receipt `product` must be non-empty".into());
    }
    validate_ceilings(report.ceilings)?;
    if report.targets.is_empty() {
        return Err("receipt `targets` must be non-empty".into());
    }
    if report.target_count != report.targets.len() {
        return Err(format!(
            "receipt target_count ({}) does not match targets.len() ({})",
            report.target_count,
            report.targets.len()
        ));
    }

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_verdict = VisionBudgetVerdict::OnBudget;
    let mut worst_overrun_rate_permille = 0u64;
    let mut total_overrun_frames = 0u64;
    let mut total_window_frames = 0u64;
    let mut total_lifetime_frames = 0u64;
    let mut total_lifetime_overrun_frames = 0u64;
    let mut worst_loop_utilization_permille = 0u64;
    let mut worst_total_p99_us = 0u64;
    let mut worst_total_max_us = 0u64;
    let mut worst_total_lifetime_max_us = 0u64;
    let mut worst_max_overrun_us = 0u64;
    let mut policy_violations = Vec::new();

    for (idx, row) in report.targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        validate_row_invariants(row, &ctx)?;
        if idx > 0 {
            if report.targets[idx - 1].label > row.label {
                return Err("receipt targets are not deterministically sorted by label".into());
            }
            if report.targets[idx - 1].label == row.label {
                return Err(format!("duplicate target label `{}`", row.label));
            }
        }

        let stored_viols = evaluate_row_violations(row, report.ceilings);
        let expected_row_pass = stored_viols.is_empty();
        if row.passed != expected_row_pass {
            return Err(format!(
                "receipt {ctx} (`{}`) passed={} contradicts recomputed policy outcome ({expected_row_pass})",
                row.label, row.passed
            ));
        }
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
        }
        policy_violations.extend(evaluate_row_violations(row, ceilings));

        if row.verdict > worst_verdict {
            worst_verdict = row.verdict;
        }
        worst_overrun_rate_permille = worst_overrun_rate_permille.max(row.overrun_rate_permille);
        total_overrun_frames = total_overrun_frames.saturating_add(row.overrun_frames);
        total_window_frames = total_window_frames.saturating_add(row.window.frames);
        total_lifetime_frames = total_lifetime_frames.saturating_add(row.lifetime.frames);
        total_lifetime_overrun_frames =
            total_lifetime_overrun_frames.saturating_add(row.lifetime.overrun_frames);
        worst_loop_utilization_permille =
            worst_loop_utilization_permille.max(row.loop_utilization_permille);
        worst_total_p99_us = worst_total_p99_us.max(row.total_us.p99);
        worst_total_max_us = worst_total_max_us.max(row.total_us.max);
        worst_total_lifetime_max_us = worst_total_lifetime_max_us.max(row.total_us.lifetime_max);
        worst_max_overrun_us = worst_max_overrun_us.max(row.window.max_overrun_us);
    }

    let dominant_stage = aggregate_dominant_stage(&report.targets);

    if report.passed_targets != passed_targets || report.failed_targets != failed_targets {
        return Err(format!(
            "receipt passed/failed counts ({}/{}) do not match recomputed ({passed_targets}/{failed_targets})",
            report.passed_targets, report.failed_targets
        ));
    }
    if report.worst_verdict != worst_verdict
        || report.dominant_stage != dominant_stage
        || report.worst_overrun_rate_permille != worst_overrun_rate_permille
        || report.total_overrun_frames != total_overrun_frames
        || report.total_window_frames != total_window_frames
        || report.total_lifetime_frames != total_lifetime_frames
        || report.total_lifetime_overrun_frames != total_lifetime_overrun_frames
        || report.worst_loop_utilization_permille != worst_loop_utilization_permille
        || report.worst_total_p99_us != worst_total_p99_us
        || report.worst_total_max_us != worst_total_max_us
        || report.worst_total_lifetime_max_us != worst_total_lifetime_max_us
        || report.worst_max_overrun_us != worst_max_overrun_us
    {
        return Err("receipt summary aggregates do not match recomputed target rows".into());
    }

    let expected_report_pass = failed_targets == 0;
    if report.pass != expected_report_pass
        || report.passed != expected_report_pass
        || report.verified != expected_report_pass
    {
        return Err(format!(
            "receipt pass/passed/verified flags ({}/{}/{}) contradict recomputed outcome ({expected_report_pass})",
            report.pass, report.passed, report.verified
        ));
    }
    if !report.pass {
        return Err(format!(
            "vision-budget gate receipt is failing: {}",
            report.violations.join("; ")
        ));
    }
    if !policy_violations.is_empty() {
        return Err(format!(
            "vision-budget verifier policy violation: {}",
            policy_violations.join("; ")
        ));
    }

    let receipt_sha256 = Digest::of_bytes(raw_json).hex();
    Ok(McuVisionBudgetGateVerifyReport {
        format: MCU_VISION_BUDGET_GATE_VERIFY_FORMAT.into(),
        version: MCU_VISION_BUDGET_GATE_VERIFY_VERSION,
        product: report.product,
        pass: true,
        passed: true,
        verified: true,
        receipt_sha256,
        ceilings,
        target_count: report.target_count,
        worst_verdict,
        dominant_stage,
        worst_overrun_rate_permille,
        total_overrun_frames,
        total_window_frames,
        total_lifetime_frames,
        total_lifetime_overrun_frames,
        worst_loop_utilization_permille,
        worst_total_p99_us,
        worst_total_max_us,
        worst_total_lifetime_max_us,
        worst_max_overrun_us,
    })
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod 0644 {}: {e}", path.display()))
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

/// Daedalus node `gaia.report.mcu-vision-budget-gate`.
#[node(
    id = "gaia.report.mcu-vision-budget-gate",
    inputs(
        store,
        telemetry,
        product,
        max_overrun_rate_permille,
        max_loop_utilization_permille,
        max_total_p99_us,
        max_total_max_us,
        require_on_budget_or_tight,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_vision_budget_gate(
    store: &str,
    telemetry: Artifact,
    product: &str,
    max_overrun_rate_permille: i64,
    max_loop_utilization_permille: i64,
    max_total_p99_us: i64,
    max_total_max_us: i64,
    require_on_budget_or_tight: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NODE_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NODE_NAME, msg);
    let (tel_obj, tel_path) =
        resolve_artifact_file(&store, &telemetry, "telemetry").map_err(fail)?;
    let max_ovr = u64::try_from(max_overrun_rate_permille)
        .map_err(|_| fail("max_overrun_rate_permille must be >= 0".into()))?;
    let max_util = u64::try_from(max_loop_utilization_permille)
        .map_err(|_| fail("max_loop_utilization_permille must be >= 0".into()))?;
    let max_p99 = u64::try_from(max_total_p99_us)
        .map_err(|_| fail("max_total_p99_us must be >= 0".into()))?;
    let max_max = u64::try_from(max_total_max_us)
        .map_err(|_| fail("max_total_max_us must be >= 0".into()))?;
    let ceilings = McuVisionBudgetCeilings {
        max_overrun_rate_permille: max_ovr,
        max_loop_utilization_permille: max_util,
        max_total_p99_us: max_p99,
        max_total_max_us: max_max,
        require_on_budget_or_tight,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NODE_NAME, RECIPE_VERSION)
        .input("telemetry", tel_obj.digest)
        .config("product", product)
        .config("max_overrun_rate_permille", max_ovr.to_string())
        .config("max_loop_utilization_permille", max_util.to_string())
        .config("max_total_p99_us", max_p99.to_string())
        .config("max_total_max_us", max_max.to_string())
        .config(
            "require_on_budget_or_tight",
            if require_on_budget_or_tight { "1" } else { "0" },
        )
        .config(
            "fail_on_violation",
            if fail_on_violation { "1" } else { "0" },
        )
        .finish();

    let made = Step::new(&store, cx, REPORT_NODE_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let raw = std::fs::read(&tel_path)
                .map_err(|e| fail(format!("reading telemetry artifact: {e}")))?;
            let report = evaluate_mcu_vision_budget_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "mcu-vision-budget-gate failed: {}",
                    report.violations.join("; ")
                )));
            }
            let json_bytes = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing report JSON: {e}")))?;
            let md = render_mcu_vision_budget_gate_markdown(&report);
            write_file_0644(&work.dir().join(REPORT_FILE), &json_bytes).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), md.as_bytes()).map_err(fail)?;
            Ok(())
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

/// Daedalus node `gaia.check.mcu-vision-budget-gate`.
#[node(
    id = "gaia.check.mcu-vision-budget-gate",
    inputs(
        store,
        report,
        max_overrun_rate_permille,
        max_loop_utilization_permille,
        max_total_p99_us,
        max_total_max_us,
        require_on_budget_or_tight
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_vision_budget_gate(
    store: &str,
    report: Artifact,
    max_overrun_rate_permille: i64,
    max_loop_utilization_permille: i64,
    max_total_p99_us: i64,
    max_total_max_us: i64,
    require_on_budget_or_tight: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(VERIFY_NODE_NAME))?;
    let fail = |msg: String| StepError::body(VERIFY_NODE_NAME, msg);
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;
    let max_ovr = u64::try_from(max_overrun_rate_permille)
        .map_err(|_| fail("max_overrun_rate_permille must be >= 0".into()))?;
    let max_util = u64::try_from(max_loop_utilization_permille)
        .map_err(|_| fail("max_loop_utilization_permille must be >= 0".into()))?;
    let max_p99 = u64::try_from(max_total_p99_us)
        .map_err(|_| fail("max_total_p99_us must be >= 0".into()))?;
    let max_max = u64::try_from(max_total_max_us)
        .map_err(|_| fail("max_total_max_us must be >= 0".into()))?;
    let ceilings = McuVisionBudgetCeilings {
        max_overrun_rate_permille: max_ovr,
        max_loop_utilization_permille: max_util,
        max_total_p99_us: max_p99,
        max_total_max_us: max_max,
        require_on_budget_or_tight,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(VERIFY_NODE_NAME, RECIPE_VERSION)
        .input("report", rep_obj.digest)
        .config("max_overrun_rate_permille", max_ovr.to_string())
        .config("max_loop_utilization_permille", max_util.to_string())
        .config("max_total_p99_us", max_p99.to_string())
        .config("max_total_max_us", max_max.to_string())
        .config(
            "require_on_budget_or_tight",
            if require_on_budget_or_tight { "1" } else { "0" },
        )
        .finish();

    let made = Step::new(&store, cx, VERIFY_NODE_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw =
                std::fs::read(&rep_path).map_err(|e| fail(format!("reading gate receipt: {e}")))?;
            let verified = verify_mcu_vision_budget_gate_bytes(&raw, ceilings).map_err(fail)?;
            let bytes = serde_json::to_vec_pretty(&verified)
                .map_err(|e| fail(format!("serializing verify receipt: {e}")))?;
            write_file_0644(&work.dir().join(VERIFY_FILE), &bytes).map_err(fail)?;
            Ok(())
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

    fn sample_budget_json() -> &'static str {
        r#"{
  "verdict": "on_budget",
  "dominant_stage": "detect",
  "target_period_us": 20000,
  "window_samples": 120,
  "windows_completed": 1,
  "overrun_frames": 0,
  "overrun_rate_permille": 0,
  "last": {
    "detect_us": 6500,
    "pose_us": 2000,
    "overlay_us": 800,
    "encode_us": 2200,
    "comms_us": 500,
    "total_us": 12000,
    "headroom_us": 8000,
    "overrun_us": 0,
    "utilization_permille": 600,
    "headroom_signed_us": 8000,
    "overrun": false,
    "dominant_stage": "detect"
  },
  "window": { "frames": 120, "overrun_frames": 0, "overrun_rate_permille": 0, "max_overrun_us": 0 },
  "lifetime": { "frames": 120, "overrun_frames": 0, "overrun_rate_permille": 0, "max_overrun_us": 0 },
  "total_us": { "samples": 120, "avg": 11800, "p50": 11700, "p90": 12000, "p99": 12400, "max": 12800, "lifetime_max": 13100 },
  "headroom_us": { "samples": 120, "avg": 8200, "p50": 8300, "p90": 8500, "p99": 8700, "max": 9000, "lifetime_max": 9200 },
  "stages": {
    "detect":  { "samples": 120, "avg": 6400, "p50": 6350, "p90": 6550, "p99": 6700, "max": 6900, "lifetime_max": 7000 },
    "pose":    { "samples": 120, "avg": 2000, "p50": 1950, "p90": 2100, "p99": 2200, "max": 2300, "lifetime_max": 2400 },
    "overlay": { "samples": 120, "avg": 800,  "p50": 780,  "p90": 850,  "p99": 900,  "max": 950,  "lifetime_max": 1000 },
    "encode":  { "samples": 120, "avg": 2100, "p50": 2050, "p90": 2200, "p99": 2300, "max": 2400, "lifetime_max": 2500 },
    "comms":   { "samples": 120, "avg": 500,  "p50": 480,  "p90": 540,  "p99": 580,  "max": 620,  "lifetime_max": 650 }
  }
}"#
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_vision_budget_reproducibly() {
        let ceilings = McuVisionBudgetCeilings::default();
        let rep_a = evaluate_mcu_vision_budget_gate(
            "demo-product",
            sample_budget_json().as_bytes(),
            ceilings,
        )
        .expect("single-object budget passes");
        let rep_b = evaluate_mcu_vision_budget_gate(
            "demo-product",
            sample_budget_json().as_bytes(),
            ceilings,
        )
        .expect("reproducible run passes");
        assert!(rep_a.pass && rep_a.passed && rep_a.verified);
        assert_eq!(rep_a.worst_verdict, VisionBudgetVerdict::OnBudget);
        assert_eq!(rep_a.dominant_stage, VisionBudgetStage::Detect);
        assert_eq!(rep_a.worst_loop_utilization_permille, 620);
        assert_eq!(rep_a.worst_total_p99_us, 12_400);
        assert_eq!(rep_a.worst_total_max_us, 12_800);
        assert_eq!(rep_a.worst_total_lifetime_max_us, 13_100);

        let bytes_a = serde_json::to_vec_pretty(&rep_a).expect("serialize a");
        let bytes_b = serde_json::to_vec_pretty(&rep_b).expect("serialize b");
        assert_eq!(bytes_a, bytes_b, "gate JSON must be byte-reproducible");
        let json_str = std::str::from_utf8(&bytes_a).expect("utf8");
        assert!(!json_str.contains("\"min\":"));
        assert!(!json_str.contains("\"min_"));
        assert!(!json_str.contains("_min\":"));

        let verified = verify_mcu_vision_budget_gate_bytes(&bytes_a, ceilings).expect("verify ok");
        assert!(verified.pass && verified.passed && verified.verified);
        assert_eq!(verified.target_count, 1);
        assert_eq!(verified.worst_verdict, VisionBudgetVerdict::OnBudget);

        let md = render_mcu_vision_budget_gate_markdown(&rep_a);
        assert!(md.contains("MCU Vision Pipeline Budget Gate — demo-product (PASS)"));
        assert!(md.contains("Five-Stage Breakdown"));

        // Multi-target `{ "targets": [...] }` and bare array `[...]` must produce identical rows.
        let base: Value = serde_json::from_str(sample_budget_json()).expect("parse base");
        let mut t_b = base.clone();
        if let Some(m) = t_b.as_object_mut() {
            m.insert("label".into(), Value::String("cam-b".into()));
        }
        let mut t_a = base;
        if let Some(m) = t_a.as_object_mut() {
            m.insert("label".into(), Value::String("cam-a".into()));
        }
        let wrapped = serde_json::to_vec(&serde_json::json!({ "targets": [t_b, t_a] })).expect("w");
        let arr_doc = serde_json::to_vec(&serde_json::json!([t_b, t_a])).expect("a");
        let rep_wrapped =
            evaluate_mcu_vision_budget_gate("demo-product", &wrapped, ceilings).expect("wrapped");
        let rep_arr =
            evaluate_mcu_vision_budget_gate("demo-product", &arr_doc, ceilings).expect("array");
        assert_eq!(rep_wrapped, rep_arr);
        assert_eq!(rep_wrapped.targets[0].label, "cam-a");
        assert_eq!(rep_wrapped.targets[1].label, "cam-b");
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_all_five_policy_thresholds() {
        let base: Value = serde_json::from_str(sample_budget_json()).expect("parse base");
        let ceilings = McuVisionBudgetCeilings::default();

        // 1. Forbidden `min` / `min_*` / `*_min` key fails closed.
        let mut with_min = base.clone();
        if let Some(tot) = with_min.get_mut("total_us").and_then(Value::as_object_mut) {
            tot.insert("min".into(), Value::from(9000));
        }
        let err = evaluate_mcu_vision_budget_gate(
            "demo",
            &serde_json::to_vec(&with_min).expect("ser"),
            ceilings,
        )
        .expect_err("must reject min key");
        assert!(err.contains("forbidden `min`"), "got: {err}");

        // 2. Non-monotonic percentile order fails closed.
        let mut bad_mono = base.clone();
        if let Some(tot) = bad_mono.get_mut("total_us").and_then(Value::as_object_mut) {
            tot.insert("p90".into(), Value::from(12600));
        }
        let err = evaluate_mcu_vision_budget_gate(
            "demo",
            &serde_json::to_vec(&bad_mono).expect("ser"),
            ceilings,
        )
        .expect_err("must reject non-monotonic percentiles");
        assert!(err.contains("monotonic percentile"), "got: {err}");

        // 3. lifetime_max < max fails closed.
        let mut bad_lmax = base.clone();
        if let Some(det) = bad_lmax
            .get_mut("stages")
            .and_then(|s| s.get_mut("detect"))
            .and_then(Value::as_object_mut)
        {
            det.insert("lifetime_max".into(), Value::from(6000));
        }
        let err = evaluate_mcu_vision_budget_gate(
            "demo",
            &serde_json::to_vec(&bad_lmax).expect("ser"),
            ceilings,
        )
        .expect_err("must reject lifetime_max < max");
        assert!(err.contains("lifetime_max"), "got: {err}");

        // 4. Stage samples mismatch fails closed.
        let mut bad_samples = base.clone();
        if let Some(pose) = bad_samples
            .get_mut("stages")
            .and_then(|s| s.get_mut("pose"))
            .and_then(Value::as_object_mut)
        {
            pose.insert("samples".into(), Value::from(119));
        }
        let err = evaluate_mcu_vision_budget_gate(
            "demo",
            &serde_json::to_vec(&bad_samples).expect("ser"),
            ceilings,
        )
        .expect_err("must reject stage samples mismatch");
        assert!(err.contains("window.frames"), "got: {err}");

        // 5. All five policy ceilings trip deterministically.
        // 5a: max_loop_utilization_permille
        let strict_util = McuVisionBudgetCeilings {
            max_loop_utilization_permille: 600,
            ..ceilings
        };
        let r =
            evaluate_mcu_vision_budget_gate("demo", sample_budget_json().as_bytes(), strict_util)
                .expect("evaluates");
        assert!(!r.pass);
        assert!(
            r.violations
                .iter()
                .any(|v| v.contains("max_loop_utilization_permille"))
        );

        // 5b: max_total_p99_us
        let strict_p99 = McuVisionBudgetCeilings {
            max_total_p99_us: 12_000,
            ..ceilings
        };
        let r =
            evaluate_mcu_vision_budget_gate("demo", sample_budget_json().as_bytes(), strict_p99)
                .expect("evaluates");
        assert!(!r.pass);
        assert!(r.violations.iter().any(|v| v.contains("max_total_p99_us")));

        // 5c: max_total_max_us
        let strict_max = McuVisionBudgetCeilings {
            max_total_p99_us: 0,
            max_total_max_us: 12_500,
            ..ceilings
        };
        let r =
            evaluate_mcu_vision_budget_gate("demo", sample_budget_json().as_bytes(), strict_max)
                .expect("evaluates");
        assert!(!r.pass);
        assert!(r.violations.iter().any(|v| v.contains("max_total_max_us")));

        // 5d & 5e: max_overrun_rate_permille + require_on_budget_or_tight
        let overrun_json = r#"{
  "verdict": "overrun",
  "dominant_stage": "pose",
  "target_period_us": 20000,
  "window_samples": 4,
  "windows_completed": 1,
  "overrun_frames": 2,
  "overrun_rate_permille": 500,
  "last": {
    "detect_us": 6000,
    "pose_us": 11500,
    "overlay_us": 1200,
    "encode_us": 3500,
    "comms_us": 1300,
    "total_us": 23500,
    "headroom_us": 0,
    "overrun_us": 3500,
    "utilization_permille": 1175,
    "headroom_signed_us": -3500,
    "overrun": true,
    "dominant_stage": "pose"
  },
  "window": { "frames": 4, "overrun_frames": 2, "overrun_rate_permille": 500, "max_overrun_us": 3500 },
  "lifetime": { "frames": 4, "overrun_frames": 2, "overrun_rate_permille": 500, "max_overrun_us": 3500 },
  "total_us": { "samples": 4, "avg": 20000, "p50": 19500, "p90": 22000, "p99": 23500, "max": 23500, "lifetime_max": 23500 },
  "headroom_us": { "samples": 4, "avg": 1500, "p50": 1500, "p90": 3000, "p99": 3000, "max": 3000, "lifetime_max": 3000 },
  "stages": {
    "detect":  { "samples": 4, "avg": 5000, "p50": 5000, "p90": 6000, "p99": 6000, "max": 6000, "lifetime_max": 6000 },
    "pose":    { "samples": 4, "avg": 10000, "p50": 9500, "p90": 11500, "p99": 11500, "max": 11500, "lifetime_max": 11500 },
    "overlay": { "samples": 4, "avg": 1050, "p50": 1000, "p90": 1200, "p99": 1200, "max": 1200, "lifetime_max": 1200 },
    "encode":  { "samples": 4, "avg": 3000, "p50": 3000, "p90": 3500, "p99": 3500, "max": 3500, "lifetime_max": 3500 },
    "comms":   { "samples": 4, "avg": 1200, "p50": 1200, "p90": 1500, "p99": 1500, "max": 1500, "lifetime_max": 1500 }
  }
}"#;
        let r = evaluate_mcu_vision_budget_gate("demo", overrun_json.as_bytes(), ceilings)
            .expect("evaluates overrun");
        assert!(!r.pass);
        assert!(
            r.violations
                .iter()
                .any(|v| v.contains("max_overrun_rate_permille"))
        );
        assert!(
            r.violations
                .iter()
                .any(|v| v.contains("require_on_budget_or_tight"))
        );

        // Tampered pass=true on failing receipt must be rejected by verifier.
        let mut tampered = serde_json::to_value(&r).expect("val");
        if let Some(m) = tampered.as_object_mut() {
            m.insert("pass".into(), Value::Bool(true));
            m.insert("passed".into(), Value::Bool(true));
            m.insert("verified".into(), Value::Bool(true));
        }
        let err = verify_mcu_vision_budget_gate_bytes(
            &serde_json::to_vec(&tampered).expect("ser"),
            ceilings,
        )
        .expect_err("must reject tampered receipt");
        assert!(err.contains("contradict"), "got: {err}");
    }
}
