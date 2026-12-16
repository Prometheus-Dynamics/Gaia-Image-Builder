//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU AE/AWB Exposure Telemetry Gate
//! (`gaia.report.mcu-exposure-gate` + fail-closed `gaia.check.mcu-exposure-gate`).
//!
//! Aligned directly with Daedalus `McuExposureTelemetryMonitor` / `write_exposure_telemetry_json`:
//! ingests verbatim Daedalus single-object JSON as well as multi-target `{ "targets": [...] }` /
//! `[...]` snapshots containing `health` (`nominal | dim_high_gain | clipped | budget_limited |
//! faulted`), `driver_fault`, `window` / `lifetime` frame anomaly counters (`budget_exceeded_frames`,
//! `clipped_frames`, `saturated_gain_frames`, `underexposed_frames`, `fault_frames`), and monotonic
//! `AVG/P50/P90/P99/MAX` + `lifetime_max` windows for `exposure_us`, `gain_q8`, and `mean_luma`.
//!
//! Enforces:
//! - `max_exposure_p99_us` (`0` disables; checked against rolling `exposure_us.p99`)
//! - `max_exposure_max_us` (`0` disables; checked against rolling `exposure_us.max`)
//! - `max_budget_exceeded_frames` (strict rolling window ceiling; `0` requires zero budget overruns)
//! - `max_clipped_frames` (strict rolling window ceiling; `0` requires zero clipped frames)
//! - `require_zero_fault_frames` (when `true`, rejects any rolling/lifetime fault frame or driver fault)
//! - Monotonic `P50 <= P90 <= P99 <= MAX`, `AVG <= MAX`, and `MAX <= lifetime_max` invariants across
//!   `exposure_us`, `gain_q8`, and `mean_luma`
//! - Exact frame-count, permille, `driver_fault`/`health`, and `lifetime >= window` consistency checks
//! - Fail-closed rejection of any `min`, `min_*`, or `*_min` key anywhere in inputs or receipts.

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

const REPORT_NAME: &str = "gaia.report.mcu-exposure-gate";
const CHECK_NAME: &str = "gaia.check.mcu-exposure-gate";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "mcu-exposure-gate.json";
const SUMMARY_FILE: &str = "mcu-exposure-gate.md";
const VERIFY_FILE: &str = "mcu-exposure-gate-verify.json";

/// Schema identifier of [`McuExposureGateReport`].
pub const MCU_EXPOSURE_GATE_FORMAT: &str = "gaia.mcu-exposure-gate";
/// Schema version of [`McuExposureGateReport`].
pub const MCU_EXPOSURE_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuExposureGateVerifyReport`].
pub const MCU_EXPOSURE_GATE_VERIFY_FORMAT: &str = "gaia.mcu-exposure-gate-verify";
/// Schema version of [`McuExposureGateVerifyReport`].
pub const MCU_EXPOSURE_GATE_VERIFY_VERSION: u32 = 1;

/// Non-latching exposure health state emitted by Daedalus `McuExposureTelemetryMonitor`,
/// ordered from healthiest (`Nominal`) to worst (`Faulted`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExposureHealthState {
    Nominal = 0,
    DimHighGain = 1,
    Clipped = 2,
    BudgetLimited = 3,
    Faulted = 4,
}

impl ExposureHealthState {
    /// Canonical lowercase JSON string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::DimHighGain => "dim_high_gain",
            Self::Clipped => "clipped",
            Self::BudgetLimited => "budget_limited",
            Self::Faulted => "faulted",
        }
    }

    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "nominal" => Ok(Self::Nominal),
            "dim_high_gain" => Ok(Self::DimHighGain),
            "clipped" => Ok(Self::Clipped),
            "budget_limited" => Ok(Self::BudgetLimited),
            "faulted" => Ok(Self::Faulted),
            other => Err(format!(
                "invalid exposure health `{other}` (expected `nominal`, `dim_high_gain`, `clipped`, `budget_limited`, or `faulted`)"
            )),
        }
    }
}

/// Rolling `AVG / P50 / P90 / P99 / MAX` + `lifetime_max` distribution window
/// (strictly omitting any `min` field).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExposureDistWindow {
    pub samples: u64,
    pub avg: u64,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
    pub lifetime_max: u64,
}

/// Most recent frame exposure sample recorded by Daedalus `McuExposureTelemetryMonitor`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExposureLastSample {
    pub exposure_us: u64,
    pub gain_q8: u64,
    pub mean_luma: u64,
    pub dark_permille: u64,
    pub bright_permille: u64,
    pub frame_budget_us: u64,
}

/// Frame anomaly counters over either the rolling window or lifetime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExposureCounts {
    pub frames: u64,
    pub budget_exceeded_frames: u64,
    pub clipped_frames: u64,
    pub saturated_gain_frames: u64,
    pub underexposed_frames: u64,
    pub fault_frames: u64,
    pub budget_exceeded_permille: u64,
    pub clipped_permille: u64,
    pub saturated_gain_permille: u64,
}

/// Enforced policy ceilings for `gaia.report.mcu-exposure-gate` and
/// `gaia.check.mcu-exposure-gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuExposureCeilings {
    /// Maximum allowed rolling `exposure_us.p99` in microseconds (`0` disables).
    pub max_exposure_p99_us: u64,
    /// Maximum allowed rolling `exposure_us.max` in microseconds (`0` disables).
    pub max_exposure_max_us: u64,
    /// Maximum allowed rolling `window.budget_exceeded_frames` (`0` requires zero).
    pub max_budget_exceeded_frames: u64,
    /// Maximum allowed rolling `window.clipped_frames` (`0` requires zero).
    pub max_clipped_frames: u64,
    /// When `true`, rejects any rolling/lifetime `fault_frames` or `driver_fault`.
    pub require_zero_fault_frames: bool,
}

/// Evaluated per-target exposure telemetry row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuExposureRow {
    pub label: String,
    pub health: ExposureHealthState,
    pub driver_fault: bool,
    pub window_samples: u64,
    pub windows_completed: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<ExposureLastSample>,
    pub window: ExposureCounts,
    pub lifetime: ExposureCounts,
    pub exposure_us: ExposureDistWindow,
    pub gain_q8: ExposureDistWindow,
    pub mean_luma: ExposureDistWindow,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.report.mcu-exposure-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuExposureGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub ceilings: McuExposureCeilings,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_health: ExposureHealthState,
    pub any_driver_fault: bool,
    pub total_frames: u64,
    pub total_budget_exceeded_frames: u64,
    pub total_clipped_frames: u64,
    pub total_saturated_gain_frames: u64,
    pub total_underexposed_frames: u64,
    pub total_fault_frames: u64,
    pub total_lifetime_fault_frames: u64,
    pub worst_exposure_p99_us: u64,
    pub worst_exposure_max_us: u64,
    pub worst_exposure_lifetime_max_us: u64,
    pub worst_gain_q8_max: u64,
    pub worst_mean_luma_max: u64,
    pub targets: Vec<McuExposureRow>,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.check.mcu-exposure-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuExposureGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub receipt_sha256: String,
    pub ceilings: McuExposureCeilings,
    pub target_count: usize,
    pub worst_health: ExposureHealthState,
    pub total_frames: u64,
    pub total_budget_exceeded_frames: u64,
    pub total_clipped_frames: u64,
    pub total_saturated_gain_frames: u64,
    pub total_underexposed_frames: u64,
    pub total_fault_frames: u64,
    pub total_lifetime_fault_frames: u64,
    pub worst_exposure_p99_us: u64,
    pub worst_exposure_max_us: u64,
    pub worst_gain_q8_max: u64,
    pub worst_mean_luma_max: u64,
}

/// Formats microseconds compactly using pure integer arithmetic (`950 us` or `8.25 ms`).
pub fn fmt_us_compact(us: u64) -> String {
    if us < 1_000 {
        format!("{us} us")
    } else {
        let hundredths_ms = us / 10;
        format!("{}.{:02} ms", hundredths_ms / 100, hundredths_ms % 100)
    }
}

/// Formats Q8.8 gain (`256` = `1.00x`) using pure integer rounding.
pub fn fmt_gain_q8(q8: u64) -> String {
    let hundredths = (q8.saturating_mul(100).saturating_add(128)) / 256;
    format!("{}.{:02}x", hundredths / 100, hundredths % 100)
}

fn is_forbidden_min_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower == "min" || lower.starts_with("min_") || lower.ends_with("_min")
}

/// Recursively rejects any `min`, `min_*`, or `*_min` key anywhere in a JSON payload.
pub fn reject_exposure_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if is_forbidden_min_key(k) {
                    return Err(format!(
                        "forbidden `min` metric key `{child}` (MCU exposure gate enforces AVG/P50/P90/P99/MAX only)"
                    ));
                }
                reject_exposure_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                reject_exposure_forbidden_min_keys(item, &format!("{path}[{i}]"))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_ceilings(ceilings: McuExposureCeilings) -> Result<(), String> {
    if ceilings.max_exposure_p99_us > 0
        && ceilings.max_exposure_max_us > 0
        && ceilings.max_exposure_p99_us > ceilings.max_exposure_max_us
    {
        return Err(format!(
            "max_exposure_p99_us ({}) exceeds max_exposure_max_us ({})",
            ceilings.max_exposure_p99_us, ceilings.max_exposure_max_us
        ));
    }
    Ok(())
}

/// Matches Daedalus's exact `permille_u32` formula (including the `>> 10` overflow guard).
fn daedalus_permille_u32(part: u64, total: u64) -> Option<u64> {
    let part = u32::try_from(part).ok()?;
    let total = u32::try_from(total).ok()?;
    if total == 0 {
        return Some(0);
    }
    if part >= total {
        return Some(1000);
    }
    let val = if part <= (u32::MAX / 1000) {
        (part * 1000) / total
    } else {
        ((part >> 10) * 1000)
            .checked_div(total >> 10)
            .unwrap_or(1000)
    };
    Some(u64::from(val.min(1000)))
}

fn exact_permille_u64(part: u64, total: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    if part >= total {
        return 1000;
    }
    ((u128::from(part) * 1000) / u128::from(total)).min(1000) as u64
}

fn permille_matches(part: u64, total: u64, reported: u64) -> bool {
    if reported > 1000 {
        return false;
    }
    let exact = exact_permille_u64(part, total);
    if reported == exact {
        return true;
    }
    if let Some(d) = daedalus_permille_u32(part, total)
        && reported == d
    {
        return true;
    }
    false
}

fn require_u64(obj: &Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx} missing or invalid non-negative integer `{key}`"))
}

fn optional_u64(
    obj: &Map<String, Value>,
    key: &str,
    default_val: u64,
    ctx: &str,
) -> Result<u64, String> {
    match obj.get(key) {
        None => Ok(default_val),
        Some(v) => v
            .as_u64()
            .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer")),
    }
}

fn optional_bool(
    obj: &Map<String, Value>,
    key: &str,
    default_val: bool,
    ctx: &str,
) -> Result<bool, String> {
    match obj.get(key) {
        None => Ok(default_val),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| format!("{ctx}.{key} must be a boolean")),
    }
}

fn parse_dist_window(val: &Value, ctx: &str) -> Result<ExposureDistWindow, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let samples = require_u64(obj, "samples", ctx)?;
    let avg = require_u64(obj, "avg", ctx)?;
    let p50 = require_u64(obj, "p50", ctx)?;
    let p90 = require_u64(obj, "p90", ctx)?;
    let p99 = require_u64(obj, "p99", ctx)?;
    let max = require_u64(obj, "max", ctx)?;
    let lifetime_max = optional_u64(obj, "lifetime_max", max, ctx)?;
    let win = ExposureDistWindow {
        samples,
        avg,
        p50,
        p90,
        p99,
        max,
        lifetime_max,
    };
    validate_dist_window_invariants(win, ctx)?;
    Ok(win)
}

fn validate_dist_window_invariants(w: ExposureDistWindow, ctx: &str) -> Result<(), String> {
    if w.samples == 0 {
        return Err(format!(
            "{ctx}.samples must be > 0 (at least one exposure frame sample is required)"
        ));
    }
    if w.p50 > w.p90 || w.p90 > w.p99 || w.p99 > w.max {
        return Err(format!(
            "{ctx} percentiles are not monotonic (p50={} p90={} p99={} max={})",
            w.p50, w.p90, w.p99, w.max
        ));
    }
    if w.avg > w.max {
        return Err(format!("{ctx}.avg ({}) exceeds max ({})", w.avg, w.max));
    }
    if w.max > w.lifetime_max {
        return Err(format!(
            "{ctx}.max ({}) exceeds lifetime_max ({})",
            w.max, w.lifetime_max
        ));
    }
    Ok(())
}

fn parse_last_sample(val: &Value, ctx: &str) -> Result<ExposureLastSample, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let s = ExposureLastSample {
        exposure_us: require_u64(obj, "exposure_us", ctx)?,
        gain_q8: require_u64(obj, "gain_q8", ctx)?,
        mean_luma: require_u64(obj, "mean_luma", ctx)?,
        dark_permille: require_u64(obj, "dark_permille", ctx)?,
        bright_permille: require_u64(obj, "bright_permille", ctx)?,
        frame_budget_us: require_u64(obj, "frame_budget_us", ctx)?,
    };
    validate_last_sample_invariants(s, ctx)?;
    Ok(s)
}

fn validate_last_sample_invariants(s: ExposureLastSample, ctx: &str) -> Result<(), String> {
    if s.gain_q8 > u64::from(u16::MAX) {
        return Err(format!(
            "{ctx}.gain_q8 ({}) exceeds u16::MAX ({})",
            s.gain_q8,
            u16::MAX
        ));
    }
    if s.mean_luma > 255 {
        return Err(format!("{ctx}.mean_luma ({}) exceeds 255", s.mean_luma));
    }
    if s.dark_permille > 1000 {
        return Err(format!(
            "{ctx}.dark_permille ({}) exceeds 1000",
            s.dark_permille
        ));
    }
    if s.bright_permille > 1000 {
        return Err(format!(
            "{ctx}.bright_permille ({}) exceeds 1000",
            s.bright_permille
        ));
    }
    Ok(())
}

fn parse_counts_obj(obj: &Map<String, Value>, ctx: &str) -> Result<ExposureCounts, String> {
    let frames = require_u64(obj, "frames", ctx)?;
    let budget_exceeded_frames = require_u64(obj, "budget_exceeded_frames", ctx)?;
    let clipped_frames = require_u64(obj, "clipped_frames", ctx)?;
    let saturated_gain_frames = require_u64(obj, "saturated_gain_frames", ctx)?;
    let underexposed_frames = require_u64(obj, "underexposed_frames", ctx)?;
    let fault_frames = require_u64(obj, "fault_frames", ctx)?;
    let budget_exceeded_permille = optional_u64(
        obj,
        "budget_exceeded_permille",
        exact_permille_u64(budget_exceeded_frames, frames),
        ctx,
    )?;
    let clipped_permille = optional_u64(
        obj,
        "clipped_permille",
        exact_permille_u64(clipped_frames, frames),
        ctx,
    )?;
    let saturated_gain_permille = optional_u64(
        obj,
        "saturated_gain_permille",
        exact_permille_u64(saturated_gain_frames, frames),
        ctx,
    )?;
    let c = ExposureCounts {
        frames,
        budget_exceeded_frames,
        clipped_frames,
        saturated_gain_frames,
        underexposed_frames,
        fault_frames,
        budget_exceeded_permille,
        clipped_permille,
        saturated_gain_permille,
    };
    validate_counts_invariants(c, ctx)?;
    Ok(c)
}

fn validate_counts_invariants(c: ExposureCounts, ctx: &str) -> Result<(), String> {
    if c.frames == 0 {
        return Err(format!(
            "{ctx}.frames must be > 0 (at least one exposure frame is required)"
        ));
    }
    for (name, val) in [
        ("budget_exceeded_frames", c.budget_exceeded_frames),
        ("clipped_frames", c.clipped_frames),
        ("saturated_gain_frames", c.saturated_gain_frames),
        ("underexposed_frames", c.underexposed_frames),
        ("fault_frames", c.fault_frames),
    ] {
        if val > c.frames {
            return Err(format!(
                "{ctx}.{name} ({val}) exceeds frames ({})",
                c.frames
            ));
        }
    }
    for (name, count, pm) in [
        (
            "budget_exceeded_permille",
            c.budget_exceeded_frames,
            c.budget_exceeded_permille,
        ),
        ("clipped_permille", c.clipped_frames, c.clipped_permille),
        (
            "saturated_gain_permille",
            c.saturated_gain_frames,
            c.saturated_gain_permille,
        ),
    ] {
        if !permille_matches(count, c.frames, pm) {
            return Err(format!(
                "{ctx}.{name} ({pm}) does not match {count}/{} (expected {})",
                c.frames,
                exact_permille_u64(count, c.frames)
            ));
        }
    }
    Ok(())
}

fn validate_row_invariants(row: &McuExposureRow, ctx: &str) -> Result<(), String> {
    if row.label.trim().is_empty() {
        return Err(format!("{ctx}.label must be non-empty"));
    }
    if row.driver_fault && row.health != ExposureHealthState::Faulted {
        return Err(format!(
            "{ctx}.driver_fault is true but health is `{}` (must be `faulted`)",
            row.health.as_str()
        ));
    }
    if let Some(last) = row.last {
        validate_last_sample_invariants(last, &format!("{ctx}.last"))?;
    }
    validate_counts_invariants(row.window, &format!("{ctx}.window"))?;
    validate_counts_invariants(row.lifetime, &format!("{ctx}.lifetime"))?;
    for (name, win_val, life_val) in [
        ("frames", row.window.frames, row.lifetime.frames),
        (
            "budget_exceeded_frames",
            row.window.budget_exceeded_frames,
            row.lifetime.budget_exceeded_frames,
        ),
        (
            "clipped_frames",
            row.window.clipped_frames,
            row.lifetime.clipped_frames,
        ),
        (
            "saturated_gain_frames",
            row.window.saturated_gain_frames,
            row.lifetime.saturated_gain_frames,
        ),
        (
            "underexposed_frames",
            row.window.underexposed_frames,
            row.lifetime.underexposed_frames,
        ),
        (
            "fault_frames",
            row.window.fault_frames,
            row.lifetime.fault_frames,
        ),
    ] {
        if life_val < win_val {
            return Err(format!(
                "{ctx}.lifetime.{name} ({life_val}) is less than window.{name} ({win_val})"
            ));
        }
    }

    validate_dist_window_invariants(row.exposure_us, &format!("{ctx}.exposure_us"))?;
    validate_dist_window_invariants(row.gain_q8, &format!("{ctx}.gain_q8"))?;
    validate_dist_window_invariants(row.mean_luma, &format!("{ctx}.mean_luma"))?;

    if row.exposure_us.samples != row.window.frames {
        return Err(format!(
            "{ctx}.exposure_us.samples ({}) != window.frames ({})",
            row.exposure_us.samples, row.window.frames
        ));
    }
    if row.gain_q8.samples != row.window.frames {
        return Err(format!(
            "{ctx}.gain_q8.samples ({}) != window.frames ({})",
            row.gain_q8.samples, row.window.frames
        ));
    }
    if row.mean_luma.samples != row.window.frames {
        return Err(format!(
            "{ctx}.mean_luma.samples ({}) != window.frames ({})",
            row.mean_luma.samples, row.window.frames
        ));
    }
    if row.gain_q8.max > u64::from(u16::MAX) || row.gain_q8.lifetime_max > u64::from(u16::MAX) {
        return Err(format!(
            "{ctx}.gain_q8 max/lifetime_max ({}/{}) exceeds u16::MAX ({})",
            row.gain_q8.max,
            row.gain_q8.lifetime_max,
            u16::MAX
        ));
    }
    if row.mean_luma.max > 255 || row.mean_luma.lifetime_max > 255 {
        return Err(format!(
            "{ctx}.mean_luma max/lifetime_max ({}/{}) exceeds 255",
            row.mean_luma.max, row.mean_luma.lifetime_max
        ));
    }
    Ok(())
}

fn evaluate_row_violations(row: &McuExposureRow, ceilings: McuExposureCeilings) -> Vec<String> {
    let mut viols = Vec::new();
    let lbl = &row.label;
    if ceilings.max_exposure_p99_us > 0 && row.exposure_us.p99 > ceilings.max_exposure_p99_us {
        viols.push(format!(
            "target `{lbl}` exposure_us.p99 ({} us, {}) exceeds max_exposure_p99_us ({} us, {})",
            row.exposure_us.p99,
            fmt_us_compact(row.exposure_us.p99),
            ceilings.max_exposure_p99_us,
            fmt_us_compact(ceilings.max_exposure_p99_us)
        ));
    }
    if ceilings.max_exposure_max_us > 0 && row.exposure_us.max > ceilings.max_exposure_max_us {
        viols.push(format!(
            "target `{lbl}` exposure_us.max ({} us, {}) exceeds max_exposure_max_us ({} us, {})",
            row.exposure_us.max,
            fmt_us_compact(row.exposure_us.max),
            ceilings.max_exposure_max_us,
            fmt_us_compact(ceilings.max_exposure_max_us)
        ));
    }
    if row.window.budget_exceeded_frames > ceilings.max_budget_exceeded_frames {
        viols.push(format!(
            "target `{lbl}` budget_exceeded_frames ({}) exceeds max_budget_exceeded_frames ({})",
            row.window.budget_exceeded_frames, ceilings.max_budget_exceeded_frames
        ));
    }
    if row.window.clipped_frames > ceilings.max_clipped_frames {
        viols.push(format!(
            "target `{lbl}` clipped_frames ({}) exceeds max_clipped_frames ({})",
            row.window.clipped_frames, ceilings.max_clipped_frames
        ));
    }
    if ceilings.require_zero_fault_frames
        && (row.driver_fault || row.window.fault_frames > 0 || row.lifetime.fault_frames > 0)
    {
        viols.push(format!(
            "target `{lbl}` exposure faults present (driver_fault={}, window={}, lifetime={}) with require_zero_fault_frames=true",
            row.driver_fault, row.window.fault_frames, row.lifetime.fault_frames
        ));
    }
    if row.health == ExposureHealthState::Faulted {
        viols.push(format!("target `{lbl}` exposure health is `faulted`"));
    }
    viols
}

/// Evaluates raw MCU exposure telemetry JSON (accepting Daedalus's verbatim single-object
/// `write_exposure_telemetry_json` output as well as multi-target `{ "targets": [...] }` / `[...]`)
/// into a deterministic [`McuExposureGateReport`] and Markdown summary.
pub fn evaluate_mcu_exposure_gate(
    product: &str,
    raw_bytes: &[u8],
    ceilings: McuExposureCeilings,
) -> Result<(McuExposureGateReport, String), String> {
    if product.trim().is_empty() {
        return Err("product must be non-empty".to_string());
    }
    validate_ceilings(ceilings)?;

    let root: Value = serde_json::from_slice(raw_bytes)
        .map_err(|e| format!("exposure telemetry JSON parse failed: {e}"))?;
    reject_exposure_forbidden_min_keys(&root, "")?;

    let target_values: Vec<&Value> = match &root {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(map) => {
            if let Some(arr) = map.get("targets").and_then(Value::as_array) {
                arr.iter().collect()
            } else {
                vec![&root]
            }
        }
        _ => {
            return Err(
                "exposure telemetry JSON must be an object, `{ \"targets\": [...] }`, or `[...]`"
                    .to_string(),
            );
        }
    };
    if target_values.is_empty() {
        return Err("exposure telemetry input contains zero targets".to_string());
    }

    let mut seen_labels = BTreeSet::new();
    let mut rows = Vec::with_capacity(target_values.len());
    for (idx, tv) in target_values.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        let obj = tv
            .as_object()
            .ok_or_else(|| format!("{ctx} must be a JSON object"))?;

        let label = obj
            .get("label")
            .or_else(|| obj.get("target"))
            .or_else(|| obj.get("camera"))
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if target_values.len() == 1 {
                    product.trim().to_string()
                } else {
                    format!("target-{idx}")
                }
            });
        if !seen_labels.insert(label.clone()) {
            return Err(format!(
                "duplicate exposure telemetry target label `{label}`"
            ));
        }

        let health_raw = obj
            .get("health")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx} missing required string `health`"))?;
        let health = ExposureHealthState::parse(health_raw)?;
        let driver_fault = optional_bool(obj, "driver_fault", false, &ctx)?;
        let window_samples = optional_u64(obj, "window_samples", 0, &ctx)?;
        let windows_completed = optional_u64(obj, "windows_completed", 0, &ctx)?;

        let last = match obj.get("last") {
            None | Some(Value::Null) => None,
            Some(v) => Some(parse_last_sample(v, &format!("{ctx}.last"))?),
        };

        let window = match obj.get("window") {
            Some(v) => {
                let wobj = v
                    .as_object()
                    .ok_or_else(|| format!("{ctx}.window must be a JSON object"))?;
                parse_counts_obj(wobj, &format!("{ctx}.window"))?
            }
            None => parse_counts_obj(obj, &ctx)?,
        };

        let lifetime = match obj.get("lifetime") {
            None | Some(Value::Null) => window,
            Some(v) => {
                let lobj = v
                    .as_object()
                    .ok_or_else(|| format!("{ctx}.lifetime must be a JSON object"))?;
                parse_counts_obj(lobj, &format!("{ctx}.lifetime"))?
            }
        };

        let exposure_us = parse_dist_window(
            obj.get("exposure_us")
                .ok_or_else(|| format!("{ctx} missing required object `exposure_us`"))?,
            &format!("{ctx}.exposure_us"),
        )?;
        let gain_q8 = parse_dist_window(
            obj.get("gain_q8")
                .ok_or_else(|| format!("{ctx} missing required object `gain_q8`"))?,
            &format!("{ctx}.gain_q8"),
        )?;
        let mean_luma = parse_dist_window(
            obj.get("mean_luma")
                .ok_or_else(|| format!("{ctx} missing required object `mean_luma`"))?,
            &format!("{ctx}.mean_luma"),
        )?;

        let mut row = McuExposureRow {
            label,
            health,
            driver_fault,
            window_samples,
            windows_completed,
            last,
            window,
            lifetime,
            exposure_us,
            gain_q8,
            mean_luma,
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

    let mut worst_health = ExposureHealthState::Nominal;
    let mut any_driver_fault = false;
    let mut total_frames = 0u64;
    let mut total_budget_exceeded_frames = 0u64;
    let mut total_clipped_frames = 0u64;
    let mut total_saturated_gain_frames = 0u64;
    let mut total_underexposed_frames = 0u64;
    let mut total_fault_frames = 0u64;
    let mut total_lifetime_fault_frames = 0u64;
    let mut worst_exposure_p99_us = 0u64;
    let mut worst_exposure_max_us = 0u64;
    let mut worst_exposure_lifetime_max_us = 0u64;
    let mut worst_gain_q8_max = 0u64;
    let mut worst_mean_luma_max = 0u64;
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut all_violations = Vec::new();

    for row in &rows {
        if row.health > worst_health {
            worst_health = row.health;
        }
        any_driver_fault |= row.driver_fault;
        total_frames = total_frames.saturating_add(row.window.frames);
        total_budget_exceeded_frames =
            total_budget_exceeded_frames.saturating_add(row.window.budget_exceeded_frames);
        total_clipped_frames = total_clipped_frames.saturating_add(row.window.clipped_frames);
        total_saturated_gain_frames =
            total_saturated_gain_frames.saturating_add(row.window.saturated_gain_frames);
        total_underexposed_frames =
            total_underexposed_frames.saturating_add(row.window.underexposed_frames);
        total_fault_frames = total_fault_frames.saturating_add(row.window.fault_frames);
        total_lifetime_fault_frames =
            total_lifetime_fault_frames.saturating_add(row.lifetime.fault_frames);
        worst_exposure_p99_us = worst_exposure_p99_us.max(row.exposure_us.p99);
        worst_exposure_max_us = worst_exposure_max_us.max(row.exposure_us.max);
        worst_exposure_lifetime_max_us =
            worst_exposure_lifetime_max_us.max(row.exposure_us.lifetime_max);
        worst_gain_q8_max = worst_gain_q8_max.max(row.gain_q8.max);
        worst_mean_luma_max = worst_mean_luma_max.max(row.mean_luma.max);
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            all_violations.extend(row.violations.iter().cloned());
        }
    }

    let pass = failed_targets == 0 && all_violations.is_empty();
    let report = McuExposureGateReport {
        format: MCU_EXPOSURE_GATE_FORMAT.to_string(),
        version: MCU_EXPOSURE_GATE_VERSION,
        product: product.trim().to_string(),
        pass,
        passed: pass,
        verified: pass,
        ceilings,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        worst_health,
        any_driver_fault,
        total_frames,
        total_budget_exceeded_frames,
        total_clipped_frames,
        total_saturated_gain_frames,
        total_underexposed_frames,
        total_fault_frames,
        total_lifetime_fault_frames,
        worst_exposure_p99_us,
        worst_exposure_max_us,
        worst_exposure_lifetime_max_us,
        worst_gain_q8_max,
        worst_mean_luma_max,
        targets: rows,
        violations: all_violations,
    };

    let md = render_mcu_exposure_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic, host-path-free Markdown scorecard for [`McuExposureGateReport`]
/// (strictly omitting any `min` columns).
pub fn render_mcu_exposure_gate_markdown(r: &McuExposureGateReport) -> String {
    let mut md = String::new();
    let status = if r.pass { "PASS" } else { "FAIL" };
    let _ = writeln!(md, "# MCU AE/AWB Exposure Telemetry Gate — {}", r.product);
    let _ = writeln!(md);
    let _ = writeln!(
        md,
        "- **Status:** {status} ({}/{} targets passing, worst health `{}`)",
        r.passed_targets,
        r.target_count,
        r.worst_health.as_str()
    );
    let _ = writeln!(
        md,
        "- **Worst Exposure:** P99 {} (`{} us`), MAX {} (`{} us`), Lifetime MAX {} (`{} us`)",
        fmt_us_compact(r.worst_exposure_p99_us),
        r.worst_exposure_p99_us,
        fmt_us_compact(r.worst_exposure_max_us),
        r.worst_exposure_max_us,
        fmt_us_compact(r.worst_exposure_lifetime_max_us),
        r.worst_exposure_lifetime_max_us
    );
    let _ = writeln!(
        md,
        "- **Worst Gain / Luma:** gain MAX {} (`q8={}`), mean_luma MAX {}",
        fmt_gain_q8(r.worst_gain_q8_max),
        r.worst_gain_q8_max,
        r.worst_mean_luma_max
    );
    let _ = writeln!(
        md,
        "- **Anomaly Totals ({} frames):** budget_exceeded={}, clipped={}, saturated_gain={}, underexposed={}, faults={} (lifetime={})",
        r.total_frames,
        r.total_budget_exceeded_frames,
        r.total_clipped_frames,
        r.total_saturated_gain_frames,
        r.total_underexposed_frames,
        r.total_fault_frames,
        r.total_lifetime_fault_frames
    );
    let _ = writeln!(
        md,
        "- **Ceilings:** max_exposure_p99_us={}, max_exposure_max_us={}, max_budget_exceeded_frames={}, max_clipped_frames={}, require_zero_fault_frames={}",
        r.ceilings.max_exposure_p99_us,
        r.ceilings.max_exposure_max_us,
        r.ceilings.max_budget_exceeded_frames,
        r.ceilings.max_clipped_frames,
        r.ceilings.require_zero_fault_frames
    );
    let _ = writeln!(md);
    let _ = writeln!(
        md,
        "| Target | Health | Frames | Exposure AVG/P50/P90/P99/MAX | Gain P50/P99/MAX | Luma AVG/P50/MAX | Budget / Clipped / SatGain / Underexp / Faults | Status |"
    );
    let _ = writeln!(md, "| --- | --- | ---: | --- | --- | --- | --- | --- |");
    for t in &r.targets {
        let _ = writeln!(
            md,
            "| `{}` | `{}` | {} | {} / {} / {} / {} / {} | {} / {} / {} | {} / {} / {} | {} / {} / {} / {} / {} (life {}) | {} |",
            t.label,
            t.health.as_str(),
            t.window.frames,
            fmt_us_compact(t.exposure_us.avg),
            fmt_us_compact(t.exposure_us.p50),
            fmt_us_compact(t.exposure_us.p90),
            fmt_us_compact(t.exposure_us.p99),
            fmt_us_compact(t.exposure_us.max),
            fmt_gain_q8(t.gain_q8.p50),
            fmt_gain_q8(t.gain_q8.p99),
            fmt_gain_q8(t.gain_q8.max),
            t.mean_luma.avg,
            t.mean_luma.p50,
            t.mean_luma.max,
            t.window.budget_exceeded_frames,
            t.window.clipped_frames,
            t.window.saturated_gain_frames,
            t.window.underexposed_frames,
            t.window.fault_frames,
            t.lifetime.fault_frames,
            if t.passed { "PASS" } else { "FAIL" }
        );
    }
    if !r.violations.is_empty() {
        let _ = writeln!(md);
        let _ = writeln!(md, "## Violations");
        let _ = writeln!(md);
        for v in &r.violations {
            let _ = writeln!(md, "- {v}");
        }
    }
    md
}

/// Fail-closed verification of a `gaia.mcu-exposure-gate` JSON receipt against verifier ceilings.
pub fn verify_mcu_exposure_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuExposureCeilings,
) -> Result<McuExposureGateVerifyReport, String> {
    validate_ceilings(ceilings)?;

    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("exposure gate receipt JSON parse failed: {e}"))?;
    reject_exposure_forbidden_min_keys(&raw_val, "")?;

    let report: McuExposureGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("exposure gate receipt schema mismatch: {e}"))?;

    if report.format != MCU_EXPOSURE_GATE_FORMAT {
        return Err(format!(
            "unexpected format `{}` (expected `{MCU_EXPOSURE_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_EXPOSURE_GATE_VERSION {
        return Err(format!(
            "unexpected version {} (expected {MCU_EXPOSURE_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("receipt product must be non-empty".to_string());
    }
    if report.targets.is_empty() || report.target_count != report.targets.len() {
        return Err(format!(
            "target_count ({}) does not match non-empty targets length ({})",
            report.target_count,
            report.targets.len()
        ));
    }
    if !report.pass || !report.passed || !report.verified || !report.violations.is_empty() {
        return Err(format!(
            "exposure gate receipt is not passing (pass={}, passed={}, verified={}, violations={})",
            report.pass,
            report.passed,
            report.verified,
            report.violations.len()
        ));
    }

    let mut seen_labels = BTreeSet::new();
    let mut calc_worst_health = ExposureHealthState::Nominal;
    let mut calc_any_driver_fault = false;
    let mut calc_frames = 0u64;
    let mut calc_budget = 0u64;
    let mut calc_clipped = 0u64;
    let mut calc_sat_gain = 0u64;
    let mut calc_underexp = 0u64;
    let mut calc_faults = 0u64;
    let mut calc_life_faults = 0u64;
    let mut calc_exp_p99 = 0u64;
    let mut calc_exp_max = 0u64;
    let mut calc_exp_life_max = 0u64;
    let mut calc_gain_max = 0u64;
    let mut calc_luma_max = 0u64;
    let mut calc_passed = 0usize;

    for (idx, row) in report.targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        if !seen_labels.insert(row.label.clone()) {
            return Err(format!("duplicate target label `{}` in receipt", row.label));
        }
        validate_row_invariants(row, &ctx)?;
        if !row.passed || !row.violations.is_empty() {
            return Err(format!(
                "{ctx} (`{}`) is marked failed inside a passing receipt",
                row.label
            ));
        }
        let viols = evaluate_row_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "verifier ceiling violation(s): {}",
                viols.join("; ")
            ));
        }

        if row.health > calc_worst_health {
            calc_worst_health = row.health;
        }
        calc_any_driver_fault |= row.driver_fault;
        calc_frames = calc_frames.saturating_add(row.window.frames);
        calc_budget = calc_budget.saturating_add(row.window.budget_exceeded_frames);
        calc_clipped = calc_clipped.saturating_add(row.window.clipped_frames);
        calc_sat_gain = calc_sat_gain.saturating_add(row.window.saturated_gain_frames);
        calc_underexp = calc_underexp.saturating_add(row.window.underexposed_frames);
        calc_faults = calc_faults.saturating_add(row.window.fault_frames);
        calc_life_faults = calc_life_faults.saturating_add(row.lifetime.fault_frames);
        calc_exp_p99 = calc_exp_p99.max(row.exposure_us.p99);
        calc_exp_max = calc_exp_max.max(row.exposure_us.max);
        calc_exp_life_max = calc_exp_life_max.max(row.exposure_us.lifetime_max);
        calc_gain_max = calc_gain_max.max(row.gain_q8.max);
        calc_luma_max = calc_luma_max.max(row.mean_luma.max);
        calc_passed += 1;
    }

    if report.passed_targets != calc_passed || report.failed_targets != 0 {
        return Err(format!(
            "passed_targets/failed_targets ({}/{}) != computed ({calc_passed}/0)",
            report.passed_targets, report.failed_targets
        ));
    }
    if report.worst_health != calc_worst_health {
        return Err(format!(
            "worst_health (`{}`) != computed (`{}`)",
            report.worst_health.as_str(),
            calc_worst_health.as_str()
        ));
    }
    if report.any_driver_fault != calc_any_driver_fault {
        return Err(format!(
            "any_driver_fault ({}) != computed ({calc_any_driver_fault})",
            report.any_driver_fault
        ));
    }
    if report.total_frames != calc_frames {
        return Err(format!(
            "total_frames ({}) != computed ({calc_frames})",
            report.total_frames
        ));
    }
    if report.total_budget_exceeded_frames != calc_budget {
        return Err(format!(
            "total_budget_exceeded_frames ({}) != computed ({calc_budget})",
            report.total_budget_exceeded_frames
        ));
    }
    if report.total_clipped_frames != calc_clipped {
        return Err(format!(
            "total_clipped_frames ({}) != computed ({calc_clipped})",
            report.total_clipped_frames
        ));
    }
    if report.total_saturated_gain_frames != calc_sat_gain {
        return Err(format!(
            "total_saturated_gain_frames ({}) != computed ({calc_sat_gain})",
            report.total_saturated_gain_frames
        ));
    }
    if report.total_underexposed_frames != calc_underexp {
        return Err(format!(
            "total_underexposed_frames ({}) != computed ({calc_underexp})",
            report.total_underexposed_frames
        ));
    }
    if report.total_fault_frames != calc_faults {
        return Err(format!(
            "total_fault_frames ({}) != computed ({calc_faults})",
            report.total_fault_frames
        ));
    }
    if report.total_lifetime_fault_frames != calc_life_faults {
        return Err(format!(
            "total_lifetime_fault_frames ({}) != computed ({calc_life_faults})",
            report.total_lifetime_fault_frames
        ));
    }
    if report.worst_exposure_p99_us != calc_exp_p99 {
        return Err(format!(
            "worst_exposure_p99_us ({}) != computed ({calc_exp_p99})",
            report.worst_exposure_p99_us
        ));
    }
    if report.worst_exposure_max_us != calc_exp_max {
        return Err(format!(
            "worst_exposure_max_us ({}) != computed ({calc_exp_max})",
            report.worst_exposure_max_us
        ));
    }
    if report.worst_exposure_lifetime_max_us != calc_exp_life_max {
        return Err(format!(
            "worst_exposure_lifetime_max_us ({}) != computed ({calc_exp_life_max})",
            report.worst_exposure_lifetime_max_us
        ));
    }
    if report.worst_gain_q8_max != calc_gain_max {
        return Err(format!(
            "worst_gain_q8_max ({}) != computed ({calc_gain_max})",
            report.worst_gain_q8_max
        ));
    }
    if report.worst_mean_luma_max != calc_luma_max {
        return Err(format!(
            "worst_mean_luma_max ({}) != computed ({calc_luma_max})",
            report.worst_mean_luma_max
        ));
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuExposureGateVerifyReport {
        format: MCU_EXPOSURE_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_EXPOSURE_GATE_VERIFY_VERSION,
        product: report.product,
        pass: true,
        passed: true,
        verified: true,
        receipt_sha256,
        ceilings,
        target_count: report.target_count,
        worst_health: report.worst_health,
        total_frames: report.total_frames,
        total_budget_exceeded_frames: report.total_budget_exceeded_frames,
        total_clipped_frames: report.total_clipped_frames,
        total_saturated_gain_frames: report.total_saturated_gain_frames,
        total_underexposed_frames: report.total_underexposed_frames,
        total_fault_frames: report.total_fault_frames,
        total_lifetime_fault_frames: report.total_lifetime_fault_frames,
        worst_exposure_p99_us: report.worst_exposure_p99_us,
        worst_exposure_max_us: report.worst_exposure_max_us,
        worst_gain_q8_max: report.worst_gain_q8_max,
        worst_mean_luma_max: report.worst_mean_luma_max,
    })
}

/// Evaluates MCU AE/AWB exposure telemetry JSON and emits deterministic
/// `mcu-exposure-gate.json` (`gaia.mcu-exposure-gate` v1) and `mcu-exposure-gate.md`.
#[node(
    id = "gaia.report.mcu-exposure-gate",
    inputs(
        store,
        telemetry,
        product,
        max_exposure_p99_us,
        max_exposure_max_us,
        max_budget_exceeded_frames,
        max_clipped_frames,
        require_zero_fault_frames,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_exposure_gate(
    store: &str,
    telemetry: Artifact,
    product: &str,
    max_exposure_p99_us: i64,
    max_exposure_max_us: i64,
    max_budget_exceeded_frames: i64,
    max_clipped_frames: i64,
    require_zero_fault_frames: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    if max_exposure_p99_us < 0 {
        return Err(fail("`max_exposure_p99_us` must be >= 0".into()));
    }
    if max_exposure_max_us < 0 {
        return Err(fail("`max_exposure_max_us` must be >= 0".into()));
    }
    if max_budget_exceeded_frames < 0 {
        return Err(fail("`max_budget_exceeded_frames` must be >= 0".into()));
    }
    if max_clipped_frames < 0 {
        return Err(fail("`max_clipped_frames` must be >= 0".into()));
    }
    let ceilings = McuExposureCeilings {
        max_exposure_p99_us: max_exposure_p99_us as u64,
        max_exposure_max_us: max_exposure_max_us as u64,
        max_budget_exceeded_frames: max_budget_exceeded_frames as u64,
        max_clipped_frames: max_clipped_frames as u64,
        require_zero_fault_frames,
    };

    let in_obj = telemetry
        .object
        .object_ref()
        .ok_or_else(|| fail("`telemetry` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("telemetry", in_obj.digest)
        .config("product", product.trim())
        .config(
            "max_exposure_p99_us",
            ceilings.max_exposure_p99_us.to_string(),
        )
        .config(
            "max_exposure_max_us",
            ceilings.max_exposure_max_us.to_string(),
        )
        .config(
            "max_budget_exceeded_frames",
            ceilings.max_budget_exceeded_frames.to_string(),
        )
        .config(
            "max_clipped_frames",
            ceilings.max_clipped_frames.to_string(),
        )
        .config(
            "require_zero_fault_frames",
            ceilings.require_zero_fault_frames.to_string(),
        )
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
                .map_err(|e| fail(format!("reading exposure telemetry JSON: {e}")))?;
            let (report, md) = evaluate_mcu_exposure_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "MCU exposure telemetry gate failed for `{}`: {}",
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

/// Fail-closed offline verifier for `mcu-exposure-gate.json` (`gaia.mcu-exposure-gate` v1).
#[node(
    id = "gaia.check.mcu-exposure-gate",
    inputs(
        store,
        report,
        max_exposure_p99_us,
        max_exposure_max_us,
        max_budget_exceeded_frames,
        max_clipped_frames,
        require_zero_fault_frames
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_exposure_gate(
    store: &str,
    report: Artifact,
    max_exposure_p99_us: i64,
    max_exposure_max_us: i64,
    max_budget_exceeded_frames: i64,
    max_clipped_frames: i64,
    require_zero_fault_frames: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    if max_exposure_p99_us < 0 {
        return Err(fail("`max_exposure_p99_us` must be >= 0".into()));
    }
    if max_exposure_max_us < 0 {
        return Err(fail("`max_exposure_max_us` must be >= 0".into()));
    }
    if max_budget_exceeded_frames < 0 {
        return Err(fail("`max_budget_exceeded_frames` must be >= 0".into()));
    }
    if max_clipped_frames < 0 {
        return Err(fail("`max_clipped_frames` must be >= 0".into()));
    }
    let ceilings = McuExposureCeilings {
        max_exposure_p99_us: max_exposure_p99_us as u64,
        max_exposure_max_us: max_exposure_max_us as u64,
        max_budget_exceeded_frames: max_budget_exceeded_frames as u64,
        max_clipped_frames: max_clipped_frames as u64,
        require_zero_fault_frames,
    };

    let rc_obj = report
        .object
        .object_ref()
        .ok_or_else(|| fail("`report` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("report", rc_obj.digest)
        .config(
            "max_exposure_p99_us",
            ceilings.max_exposure_p99_us.to_string(),
        )
        .config(
            "max_exposure_max_us",
            ceilings.max_exposure_max_us.to_string(),
        )
        .config(
            "max_budget_exceeded_frames",
            ceilings.max_budget_exceeded_frames.to_string(),
        )
        .config(
            "max_clipped_frames",
            ceilings.max_clipped_frames.to_string(),
        )
        .config(
            "require_zero_fault_frames",
            ceilings.require_zero_fault_frames.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let rc_file = resolve_artifact_file(&store.path(&rc_obj)).map_err(fail)?;
            let bytes = std::fs::read(&rc_file)
                .map_err(|e| fail(format!("reading {REPORT_FILE} receipt: {e}")))?;
            let verify = verify_mcu_exposure_gate_bytes(&bytes, ceilings).map_err(fail)?;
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

fn resolve_artifact_file(p: &Path) -> Result<std::path::PathBuf, String> {
    if p.is_file() {
        return Ok(p.to_path_buf());
    }
    if p.is_dir() {
        let mut files = Vec::new();
        for ent in std::fs::read_dir(p).map_err(|e| format!("reading artifact directory: {e}"))? {
            let ent = ent.map_err(|e| format!("dir entry: {e}"))?;
            let ep = ent.path();
            if ep.is_file() {
                files.push(ep);
            }
        }
        files.sort();
        if files.len() == 1 {
            return Ok(files.remove(0));
        }
        return Err(format!(
            "artifact directory expected 1 file, found {}",
            files.len()
        ));
    }
    Err("artifact path does not exist".to_string())
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod 0644 {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_daedalus_nominal_json() -> Value {
        serde_json::json!({
            "health": "nominal",
            "driver_fault": false,
            "window_samples": 120,
            "windows_completed": 3,
            "last": {
                "exposure_us": 8500,
                "gain_q8": 512,
                "mean_luma": 124,
                "dark_permille": 45,
                "bright_permille": 18,
                "frame_budget_us": 33333
            },
            "window": {
                "frames": 120,
                "budget_exceeded_frames": 0,
                "clipped_frames": 0,
                "saturated_gain_frames": 0,
                "underexposed_frames": 0,
                "fault_frames": 0,
                "budget_exceeded_permille": 0,
                "clipped_permille": 0,
                "saturated_gain_permille": 0
            },
            "lifetime": {
                "frames": 360,
                "budget_exceeded_frames": 0,
                "clipped_frames": 0,
                "saturated_gain_frames": 0,
                "underexposed_frames": 0,
                "fault_frames": 0,
                "budget_exceeded_permille": 0,
                "clipped_permille": 0,
                "saturated_gain_permille": 0
            },
            "exposure_us": {
                "samples": 120,
                "avg": 8250,
                "p50": 8000,
                "p90": 9000,
                "p99": 9500,
                "max": 10000,
                "lifetime_max": 11000
            },
            "gain_q8": {
                "samples": 120,
                "avg": 512,
                "p50": 512,
                "p90": 576,
                "p99": 640,
                "max": 768,
                "lifetime_max": 768
            },
            "mean_luma": {
                "samples": 120,
                "avg": 122,
                "p50": 120,
                "p90": 130,
                "p99": 136,
                "max": 140,
                "lifetime_max": 145
            }
        })
    }

    fn default_ceilings() -> McuExposureCeilings {
        McuExposureCeilings {
            max_exposure_p99_us: 20_000,
            max_exposure_max_us: 30_000,
            max_budget_exceeded_frames: 0,
            max_clipped_frames: 0,
            require_zero_fault_frames: true,
        }
    }

    #[test]
    fn evaluates_and_verifies_daedalus_exposure_json_reproducibly() {
        let nominal = serde_json::to_vec(&sample_daedalus_nominal_json()).expect("ser");
        let (rep, md) = evaluate_mcu_exposure_gate("cam-unit", &nominal, default_ceilings())
            .expect("nominal eval");
        assert!(rep.pass && rep.passed && rep.verified);
        assert_eq!(rep.worst_health, ExposureHealthState::Nominal);
        assert_eq!(rep.total_frames, 120);
        assert_eq!(rep.worst_exposure_p99_us, 9500);
        assert_eq!(rep.worst_exposure_max_us, 10000);
        assert_eq!(rep.worst_gain_q8_max, 768);
        assert_eq!(rep.worst_mean_luma_max, 140);
        assert!(md.contains("MCU AE/AWB Exposure Telemetry Gate"));
        assert!(!md.to_ascii_lowercase().contains("| min"));

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("ser rep");
        let ver = verify_mcu_exposure_gate_bytes(&rep_bytes, default_ceilings()).expect("verify");
        assert!(ver.pass && ver.passed && ver.verified);
        assert_eq!(ver.worst_exposure_p99_us, 9500);

        // Multi-target fleet cross-store byte reproducibility (order-independent)
        let mut t1 = sample_daedalus_nominal_json();
        t1["label"] = serde_json::json!("cam-left");
        let mut t2 = sample_daedalus_nominal_json();
        t2["label"] = serde_json::json!("cam-right");
        t2["exposure_us"]["p99"] = serde_json::json!(12000);
        t2["exposure_us"]["max"] = serde_json::json!(12500);
        t2["exposure_us"]["lifetime_max"] = serde_json::json!(12500);

        let multi_ab =
            serde_json::to_vec_pretty(&serde_json::json!({ "targets": [t1, t2] })).expect("ser ab");
        let multi_ba = serde_json::to_vec_pretty(
            &serde_json::json!({ "targets": [t2.clone(), sample_daedalus_nominal_json_labeled("cam-left")] }),
        )
        .expect("ser ba");

        let tmp = tempfile::tempdir().expect("tmp");
        let p_ab = tmp.path().join("ab.json");
        let p_ba = tmp.path().join("ba.json");
        std::fs::write(&p_ab, &multi_ab).expect("write ab");
        std::fs::write(&p_ba, &multi_ba).expect("write ba");

        let run = |name: &str, p: &std::path::Path| {
            let sdir = tmp.path().join(name);
            let store = Store::open(&sdir).expect("store");
            let obj = store.put_file(p).expect("put");
            let in_art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: obj.into(),
            };
            let sp = sdir.display().to_string();
            let cx = Ctx::new();
            let (r, m) = report_mcu_exposure_gate(
                &sp, in_art, "fleet-ae", 20_000, 30_000, 0, 0, true, true, &cx,
            )
            .expect("report");
            let v = check_mcu_exposure_gate(&sp, r.clone(), 20_000, 30_000, 0, 0, true, &cx)
                .expect("check");
            let rb = std::fs::read(r.object.path_in(&store).expect("rp")).expect("rb");
            let mb = std::fs::read(m.object.path_in(&store).expect("mp")).expect("mb");
            let vb = std::fs::read(v.object.path_in(&store).expect("vp")).expect("vb");
            (rb, mb, vb)
        };

        let (r1, m1, v1) = run("s1", &p_ab);
        let (r2, m2, v2) = run("s2", &p_ba);
        assert_eq!(r1, r2, "order-independent report bytes must match");
        assert_eq!(m1, m2, "order-independent markdown bytes must match");
        assert_eq!(v1, v2, "order-independent verify bytes must match");
    }

    fn sample_daedalus_nominal_json_labeled(label: &str) -> Value {
        let mut v = sample_daedalus_nominal_json();
        v["label"] = serde_json::json!(label);
        v
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_exposure_policy_violations() {
        // 1. Forbidden `min` key rejected anywhere in input
        let mut with_min = sample_daedalus_nominal_json();
        with_min["exposure_us"]["min"] = serde_json::json!(4000);
        let err = evaluate_mcu_exposure_gate(
            "cam",
            &serde_json::to_vec(&with_min).expect("ser with_min"),
            default_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "got: {err}");

        // 2. Forbidden `*_min` key rejected
        let mut with_suffix_min = sample_daedalus_nominal_json();
        with_suffix_min["luma_min"] = serde_json::json!(10);
        let err = evaluate_mcu_exposure_gate(
            "cam",
            &serde_json::to_vec(&with_suffix_min).expect("ser suffix_min"),
            default_ceilings(),
        )
        .expect_err("suffix min key must fail");
        assert!(err.contains("forbidden `min`"), "got: {err}");

        // 3. Non-monotonic exposure_us percentiles rejected
        let mut bad_mono = sample_daedalus_nominal_json();
        bad_mono["exposure_us"]["p90"] = serde_json::json!(12000);
        bad_mono["exposure_us"]["p99"] = serde_json::json!(9500);
        let err = evaluate_mcu_exposure_gate(
            "cam",
            &serde_json::to_vec(&bad_mono).expect("ser bad_mono"),
            default_ceilings(),
        )
        .expect_err("non-monotonic must fail");
        assert!(err.contains("not monotonic"), "got: {err}");

        // 4. driver_fault=true with non-faulted health rejected
        let mut bad_fault_health = sample_daedalus_nominal_json();
        bad_fault_health["driver_fault"] = serde_json::json!(true);
        let err = evaluate_mcu_exposure_gate(
            "cam",
            &serde_json::to_vec(&bad_fault_health).expect("ser bad_fault"),
            default_ceilings(),
        )
        .expect_err("driver_fault mismatch must fail");
        assert!(err.contains("must be `faulted`"), "got: {err}");

        // 5. Policy violations: p99, max, budget_exceeded, clipped, and lifetime fault_frames
        let mut viol = sample_daedalus_nominal_json();
        viol["health"] = serde_json::json!("budget_limited");
        viol["window"]["budget_exceeded_frames"] = serde_json::json!(6);
        viol["window"]["budget_exceeded_permille"] = serde_json::json!(50);
        viol["window"]["clipped_frames"] = serde_json::json!(3);
        viol["window"]["clipped_permille"] = serde_json::json!(25);
        viol["lifetime"]["budget_exceeded_frames"] = serde_json::json!(6);
        viol["lifetime"]["budget_exceeded_permille"] = serde_json::json!(16);
        viol["lifetime"]["clipped_frames"] = serde_json::json!(3);
        viol["lifetime"]["clipped_permille"] = serde_json::json!(8);
        viol["lifetime"]["fault_frames"] = serde_json::json!(1);
        viol["exposure_us"]["p99"] = serde_json::json!(25_000);
        viol["exposure_us"]["max"] = serde_json::json!(35_000);
        viol["exposure_us"]["lifetime_max"] = serde_json::json!(35_000);

        let (rep, _) = evaluate_mcu_exposure_gate(
            "cam",
            &serde_json::to_vec(&viol).expect("ser viol"),
            default_ceilings(),
        )
        .expect("eval produces failing report");
        assert!(!rep.pass && !rep.passed && !rep.verified);
        assert_eq!(rep.failed_targets, 1);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_exposure_p99_us"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_exposure_max_us"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_budget_exceeded_frames"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_clipped_frames"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("require_zero_fault_frames"))
        );

        // 6. Tighter verifier ceiling rejects passing receipt
        let (ok_rep, _) = evaluate_mcu_exposure_gate(
            "cam",
            &serde_json::to_vec(&sample_daedalus_nominal_json()).expect("ser ok"),
            default_ceilings(),
        )
        .expect("ok eval");
        let ok_bytes = serde_json::to_vec_pretty(&ok_rep).expect("ser ok_rep");
        let tighter = McuExposureCeilings {
            max_exposure_p99_us: 8_000,
            ..default_ceilings()
        };
        let err = verify_mcu_exposure_gate_bytes(&ok_bytes, tighter)
            .expect_err("tighter verifier ceiling must fail");
        assert!(err.contains("max_exposure_p99_us"), "got: {err}");
    }
}
