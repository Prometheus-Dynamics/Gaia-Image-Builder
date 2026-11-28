//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU Display Pipeline Commit & VSYNC Health Gate
//! (`gaia.report.mcu-display-health-gate`) and fail-closed offline verifier
//! (`gaia.check.mcu-display-health-gate`).
//!
//! Consumes Daedalus's `#![no_std]` `McuDisplayPipelineMonitor` `/v1/display/health` snapshot JSON
//! (`write_display_pipeline_health_json`, Daedalus commit `3132d198`) verbatim — either as a
//! single display health object, a `{ "targets": [...] }` fleet object, or a JSON array of
//! display health snapshots — and enforces:
//!
//! - Configurable policy ceilings & floors (strictly zero `min_` knob names):
//!   - `max_underrun_count`: rolling-window framebuffer underrun count ceiling,
//!   - `max_vsync_timeout_count`: rolling-window VSYNC timeout count ceiling,
//!   - `max_vsync_wait_p99_us`: rolling-window `vsync_wait_us.p99` ceiling (`0` disables),
//!   - `max_redraw_p99_us`: rolling-window `redraw_us.p99` ceiling (`0` disables),
//!   - `required_refresh_fps_x10`: minimum refresh rate floor in tenths of FPS (`0` disables),
//!   - `require_smooth_or_tearing_risk`: when `true`, any `verdict == "underrun"` fails.
//! - Monotonic `AVG / P50 / P90 / P99 / MAX` + `lifetime_max` distribution invariants for BOTH
//!   `vsync_wait_us` and `redraw_us`, sample-count parity (`samples == window.events`),
//!   top-level/window/lifetime counter parity, dirty-area permille bounds (`0..=1000`), and
//!   unconditional verdict invariants.
//! - Strict zero-`min` metric contract: any `min`, `min_*`, or `*_min` key anywhere in inputs or
//!   emitted reports fails closed.
//!
//! Reproduces byte-for-byte across fresh stores under `PATH=""`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const REPORT_NAME: &str = "gaia.report.mcu-display-health-gate";
const CHECK_NAME: &str = "gaia.check.mcu-display-health-gate";
const RECIPE_VERSION: u32 = 1;

pub const MCU_DISPLAY_HEALTH_GATE_FORMAT: &str = "gaia.mcu-display-health-gate";
pub const MCU_DISPLAY_HEALTH_GATE_VERIFY_FORMAT: &str = "gaia.mcu-display-health-gate-verify";
pub const MCU_DISPLAY_HEALTH_GATE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-display-health-gate.json";
const SUMMARY_FILE: &str = "mcu-display-health-gate.md";
const VERIFY_FILE: &str = "mcu-display-health-gate-verify.json";

/// Policy thresholds enforced by `gaia.report.mcu-display-health-gate` and
/// re-verified by `gaia.check.mcu-display-health-gate`. Strictly omits any `min_*` names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuDisplayHealthPolicy {
    pub max_underrun_count: u64,
    pub max_vsync_timeout_count: u64,
    pub max_vsync_wait_p99_us: u64,
    pub max_redraw_p99_us: u64,
    pub required_refresh_fps_x10: u64,
    pub require_smooth_or_tearing_risk: bool,
}

/// Immediate last commit observation from `/v1/display/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayLastCommit {
    pub vsync_wait_us: u32,
    pub redraw_us: u32,
    pub dirty_area_permille: u16,
    pub committed: bool,
    pub underrun: bool,
    pub vsync_timeout: bool,
    pub skipped: bool,
}

/// Window or lifetime display commit & fault counters from `/v1/display/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayHealthCounts {
    pub events: u32,
    pub frames_committed: u32,
    pub underrun_count: u32,
    pub vsync_timeout_count: u32,
    pub skipped_commits: u32,
    pub dirty_area_permille: u16,
}

/// Rolling `AVG / P50 / P90 / P99 / MAX` + `lifetime_max` distribution summary (strictly zero
/// `min` keys).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayDistStats {
    pub samples: u32,
    pub avg: u32,
    pub p50: u32,
    pub p90: u32,
    pub p99: u32,
    pub max: u32,
    pub lifetime_max: u32,
}

/// Per-target evaluated display pipeline health snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuDisplayHealthTargetReport {
    pub label: String,
    pub verdict: String,
    pub target_period_us: u32,
    pub fb_pixels: u32,
    pub window_samples: u32,
    pub windows_completed: u32,
    pub frames_committed: u32,
    pub underrun_count: u32,
    pub vsync_timeout_count: u32,
    pub skipped_commits: u32,
    pub refresh_fps_x10: u32,
    pub dirty_area_permille: u16,
    pub last: DisplayLastCommit,
    pub window: DisplayHealthCounts,
    pub lifetime: DisplayHealthCounts,
    pub vsync_wait_us: DisplayDistStats,
    pub redraw_us: DisplayDistStats,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Canonical JSON report emitted by `gaia.report.mcu-display-health-gate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuDisplayHealthGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub telemetry_sha256: String,
    pub policy: McuDisplayHealthPolicy,
    pub passed: bool,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_verdict: String,
    pub total_frames_committed: u64,
    pub total_underrun_count: u64,
    pub total_vsync_timeout_count: u64,
    pub total_skipped_commits: u64,
    pub worst_underrun_count: u32,
    pub worst_vsync_timeout_count: u32,
    pub worst_skipped_commits: u32,
    pub floor_refresh_fps_x10: u32,
    pub worst_dirty_area_permille: u16,
    pub worst_vsync_wait_p99_us: u32,
    pub worst_vsync_wait_max_us: u32,
    pub worst_vsync_wait_lifetime_max_us: u32,
    pub worst_redraw_p99_us: u32,
    pub worst_redraw_max_us: u32,
    pub worst_redraw_lifetime_max_us: u32,
    pub targets: Vec<McuDisplayHealthTargetReport>,
    pub violations: Vec<String>,
}

/// Fail-closed verification receipt emitted by `gaia.check.mcu-display-health-gate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuDisplayHealthGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub product: String,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub policy: McuDisplayHealthPolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_verdict: String,
    pub total_frames_committed: u64,
    pub total_underrun_count: u64,
    pub total_vsync_timeout_count: u64,
    pub total_skipped_commits: u64,
    pub worst_underrun_count: u32,
    pub worst_vsync_timeout_count: u32,
    pub worst_skipped_commits: u32,
    pub floor_refresh_fps_x10: u32,
    pub worst_dirty_area_permille: u16,
    pub worst_vsync_wait_p99_us: u32,
    pub worst_vsync_wait_max_us: u32,
    pub worst_vsync_wait_lifetime_max_us: u32,
    pub worst_redraw_p99_us: u32,
    pub worst_redraw_max_us: u32,
    pub worst_redraw_lifetime_max_us: u32,
    pub violations: Vec<String>,
}

/// Recursively rejects any JSON object key matching `min`, `min_*`, or `*_min` (case-insensitive).
pub fn reject_display_health_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` metric key `{loc}` found in display health payload"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_display_health_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child = format!("{path}[{idx}]");
                reject_display_health_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn verdict_rank(verdict: &str) -> Option<u8> {
    match verdict {
        "smooth" => Some(0),
        "tearing_risk" => Some(1),
        "underrun" => Some(2),
        _ => None,
    }
}

fn worse_verdict<'a>(a: &'a str, b: &'a str) -> &'a str {
    let ra = verdict_rank(a).unwrap_or(2);
    let rb = verdict_rank(b).unwrap_or(2);
    if rb > ra { b } else { a }
}

fn parse_policy(
    max_underrun_count: u64,
    max_vsync_timeout_count: u64,
    max_vsync_wait_p99_us: u64,
    max_redraw_p99_us: u64,
    required_refresh_fps_x10: u64,
    require_smooth_or_tearing_risk: bool,
) -> McuDisplayHealthPolicy {
    McuDisplayHealthPolicy {
        max_underrun_count,
        max_vsync_timeout_count,
        max_vsync_wait_p99_us,
        max_redraw_p99_us,
        required_refresh_fps_x10,
        require_smooth_or_tearing_risk,
    }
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
    let v = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u32 `{key}`"))?;
    u32::try_from(v).map_err(|_| format!("{ctx}: `{key}` ({v}) exceeds u32::MAX"))
}

fn req_permille(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u16, String> {
    let v = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u16 `{key}`"))?;
    if v > 1_000 {
        return Err(format!("{ctx}: `{key}` ({v}) must be in 0..=1000"));
    }
    Ok(v as u16)
}

fn parse_last(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<DisplayLastCommit, String> {
    let sub = format!("{ctx}.last");
    Ok(DisplayLastCommit {
        vsync_wait_us: req_u32(obj, "vsync_wait_us", &sub)?,
        redraw_us: req_u32(obj, "redraw_us", &sub)?,
        dirty_area_permille: req_permille(obj, "dirty_area_permille", &sub)?,
        committed: req_bool(obj, "committed", &sub)?,
        underrun: req_bool(obj, "underrun", &sub)?,
        vsync_timeout: req_bool(obj, "vsync_timeout", &sub)?,
        skipped: req_bool(obj, "skipped", &sub)?,
    })
}

fn parse_counts(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<DisplayHealthCounts, String> {
    let events = req_u32(obj, "events", ctx)?;
    let frames_committed = req_u32(obj, "frames_committed", ctx)?;
    let underrun_count = req_u32(obj, "underrun_count", ctx)?;
    let vsync_timeout_count = req_u32(obj, "vsync_timeout_count", ctx)?;
    let skipped_commits = req_u32(obj, "skipped_commits", ctx)?;
    let dirty_area_permille = req_permille(obj, "dirty_area_permille", ctx)?;

    for (name, val) in [
        ("frames_committed", frames_committed),
        ("underrun_count", underrun_count),
        ("vsync_timeout_count", vsync_timeout_count),
        ("skipped_commits", skipped_commits),
    ] {
        if val > events {
            return Err(format!(
                "{ctx}: `{name}` ({val}) exceeds `events` ({events})"
            ));
        }
    }

    Ok(DisplayHealthCounts {
        events,
        frames_committed,
        underrun_count,
        vsync_timeout_count,
        skipped_commits,
        dirty_area_permille,
    })
}

fn parse_dist(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
    expected_samples: u32,
) -> Result<DisplayDistStats, String> {
    let samples = req_u32(obj, "samples", ctx)?;
    let avg = req_u32(obj, "avg", ctx)?;
    let p50 = req_u32(obj, "p50", ctx)?;
    let p90 = req_u32(obj, "p90", ctx)?;
    let p99 = req_u32(obj, "p99", ctx)?;
    let max = req_u32(obj, "max", ctx)?;
    let lifetime_max = req_u32(obj, "lifetime_max", ctx)?;

    if samples != expected_samples {
        return Err(format!(
            "{ctx}: `samples` ({samples}) must equal `window.events` ({expected_samples})"
        ));
    }

    if samples == 0 {
        if avg != 0 || p50 != 0 || p90 != 0 || p99 != 0 || max != 0 {
            return Err(format!(
                "{ctx}: empty distribution (`samples == 0`) must have zero avg/p50/p90/p99/max"
            ));
        }
    } else {
        if p50 > p90 || p90 > p99 || p99 > max {
            return Err(format!(
                "{ctx}: non-monotonic percentiles p50={p50}, p90={p90}, p99={p99}, max={max}"
            ));
        }
        if avg > max {
            return Err(format!("{ctx}: `avg` ({avg}) exceeds `max` ({max})"));
        }
    }
    if max > lifetime_max {
        return Err(format!(
            "{ctx}: `max` ({max}) exceeds `lifetime_max` ({lifetime_max})"
        ));
    }

    Ok(DisplayDistStats {
        samples,
        avg,
        p50,
        p90,
        p99,
        max,
        lifetime_max,
    })
}

fn validate_counts_monotonic(
    window: &DisplayHealthCounts,
    lifetime: &DisplayHealthCounts,
    ctx: &str,
) -> Result<(), String> {
    for (name, w, l) in [
        ("events", window.events, lifetime.events),
        (
            "frames_committed",
            window.frames_committed,
            lifetime.frames_committed,
        ),
        (
            "underrun_count",
            window.underrun_count,
            lifetime.underrun_count,
        ),
        (
            "vsync_timeout_count",
            window.vsync_timeout_count,
            lifetime.vsync_timeout_count,
        ),
        (
            "skipped_commits",
            window.skipped_commits,
            lifetime.skipped_commits,
        ),
    ] {
        if w > l {
            return Err(format!(
                "{ctx}: `window.{name}` ({w}) exceeds `lifetime.{name}` ({l})"
            ));
        }
    }
    Ok(())
}

fn validate_verdict_invariants(
    verdict: &str,
    target_period_us: u32,
    window: &DisplayHealthCounts,
    redraw_us: &DisplayDistStats,
    ctx: &str,
) -> Result<(), String> {
    if verdict_rank(verdict).is_none() {
        return Err(format!(
            "{ctx}: invalid `verdict` `{verdict}` (expected smooth|tearing_risk|underrun)"
        ));
    }
    if window.events == 0 && verdict != "smooth" {
        return Err(format!(
            "{ctx}: empty window (`window.events == 0`) must report verdict `smooth`, got `{verdict}`"
        ));
    }
    if redraw_us.samples > 0 && redraw_us.p99 > target_period_us && verdict != "underrun" {
        return Err(format!(
            "{ctx}: `redraw_us.p99` ({}) exceeds `target_period_us` ({target_period_us}) so verdict must be `underrun`, got `{verdict}`",
            redraw_us.p99
        ));
    }
    if window.underrun_count == 0
        && window.vsync_timeout_count == 0
        && window.skipped_commits == 0
        && redraw_us.p99 == 0
        && target_period_us >= 1_000
        && verdict != "smooth"
    {
        return Err(format!(
            "{ctx}: zero-fault zero-redraw window must report verdict `smooth`, got `{verdict}`"
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn evaluate_target_policy(
    label: &str,
    verdict: &str,
    underrun_count: u32,
    vsync_timeout_count: u32,
    refresh_fps_x10: u32,
    vsync_wait_p99_us: u32,
    redraw_p99_us: u32,
    policy: &McuDisplayHealthPolicy,
) -> Vec<String> {
    let mut violations = Vec::new();
    if policy.require_smooth_or_tearing_risk && verdict == "underrun" {
        violations.push(format!(
            "{label}: verdict is `underrun` (policy `require_smooth_or_tearing_risk = true`)"
        ));
    }
    if u64::from(underrun_count) > policy.max_underrun_count {
        violations.push(format!(
            "{label}: `underrun_count` ({underrun_count}) exceeds `max_underrun_count` ({})",
            policy.max_underrun_count
        ));
    }
    if u64::from(vsync_timeout_count) > policy.max_vsync_timeout_count {
        violations.push(format!(
            "{label}: `vsync_timeout_count` ({vsync_timeout_count}) exceeds `max_vsync_timeout_count` ({})",
            policy.max_vsync_timeout_count
        ));
    }
    if policy.max_vsync_wait_p99_us > 0
        && u64::from(vsync_wait_p99_us) > policy.max_vsync_wait_p99_us
    {
        violations.push(format!(
            "{label}: `vsync_wait_us.p99` ({vsync_wait_p99_us} us) exceeds `max_vsync_wait_p99_us` ({} us)",
            policy.max_vsync_wait_p99_us
        ));
    }
    if policy.max_redraw_p99_us > 0 && u64::from(redraw_p99_us) > policy.max_redraw_p99_us {
        violations.push(format!(
            "{label}: `redraw_us.p99` ({redraw_p99_us} us) exceeds `max_redraw_p99_us` ({} us)",
            policy.max_redraw_p99_us
        ));
    }
    if policy.required_refresh_fps_x10 > 0
        && u64::from(refresh_fps_x10) < policy.required_refresh_fps_x10
    {
        violations.push(format!(
            "{label}: `refresh_fps_x10` ({refresh_fps_x10}) is below `required_refresh_fps_x10` ({})",
            policy.required_refresh_fps_x10
        ));
    }
    violations
}

fn parse_target_snapshot(
    label: String,
    obj: &serde_json::Map<String, Value>,
    policy: &McuDisplayHealthPolicy,
) -> Result<McuDisplayHealthTargetReport, String> {
    let ctx = format!("target `{label}`");
    let verdict = req_str(obj, "verdict", &ctx)?;
    let target_period_us = req_u32(obj, "target_period_us", &ctx)?;
    if target_period_us == 0 {
        return Err(format!("{ctx}: `target_period_us` must be >= 1"));
    }
    let fb_pixels = req_u32(obj, "fb_pixels", &ctx)?;
    if fb_pixels == 0 {
        return Err(format!("{ctx}: `fb_pixels` must be >= 1"));
    }
    let window_samples = req_u32(obj, "window_samples", &ctx)?;
    if window_samples == 0 {
        return Err(format!("{ctx}: `window_samples` must be >= 1"));
    }
    let windows_completed = req_u32(obj, "windows_completed", &ctx)?;
    let frames_committed = req_u32(obj, "frames_committed", &ctx)?;
    let underrun_count = req_u32(obj, "underrun_count", &ctx)?;
    let vsync_timeout_count = req_u32(obj, "vsync_timeout_count", &ctx)?;
    let skipped_commits = req_u32(obj, "skipped_commits", &ctx)?;
    let refresh_fps_x10 = req_u32(obj, "refresh_fps_x10", &ctx)?;
    let dirty_area_permille = req_permille(obj, "dirty_area_permille", &ctx)?;

    let last = parse_last(req_obj(obj, "last", &ctx)?, &ctx)?;
    let window = parse_counts(req_obj(obj, "window", &ctx)?, &format!("{ctx}.window"))?;
    let lifetime = parse_counts(req_obj(obj, "lifetime", &ctx)?, &format!("{ctx}.lifetime"))?;

    if frames_committed != window.frames_committed {
        return Err(format!(
            "{ctx}: top-level `frames_committed` ({frames_committed}) != `window.frames_committed` ({})",
            window.frames_committed
        ));
    }
    if underrun_count != window.underrun_count {
        return Err(format!(
            "{ctx}: top-level `underrun_count` ({underrun_count}) != `window.underrun_count` ({})",
            window.underrun_count
        ));
    }
    if vsync_timeout_count != window.vsync_timeout_count {
        return Err(format!(
            "{ctx}: top-level `vsync_timeout_count` ({vsync_timeout_count}) != `window.vsync_timeout_count` ({})",
            window.vsync_timeout_count
        ));
    }
    if skipped_commits != window.skipped_commits {
        return Err(format!(
            "{ctx}: top-level `skipped_commits` ({skipped_commits}) != `window.skipped_commits` ({})",
            window.skipped_commits
        ));
    }
    if dirty_area_permille != window.dirty_area_permille {
        return Err(format!(
            "{ctx}: top-level `dirty_area_permille` ({dirty_area_permille}) != `window.dirty_area_permille` ({})",
            window.dirty_area_permille
        ));
    }
    if windows_completed > 0 && window.events == 0 {
        return Err(format!(
            "{ctx}: `windows_completed` ({windows_completed}) > 0 requires `window.events >= 1`"
        ));
    }

    validate_counts_monotonic(&window, &lifetime, &ctx)?;

    let vsync_wait_us = parse_dist(
        req_obj(obj, "vsync_wait_us", &ctx)?,
        &format!("{ctx}.vsync_wait_us"),
        window.events,
    )?;
    let redraw_us = parse_dist(
        req_obj(obj, "redraw_us", &ctx)?,
        &format!("{ctx}.redraw_us"),
        window.events,
    )?;

    if lifetime.events > 0 {
        if last.vsync_wait_us > vsync_wait_us.lifetime_max {
            return Err(format!(
                "{ctx}: `last.vsync_wait_us` ({}) exceeds `vsync_wait_us.lifetime_max` ({})",
                last.vsync_wait_us, vsync_wait_us.lifetime_max
            ));
        }
        if last.redraw_us > redraw_us.lifetime_max {
            return Err(format!(
                "{ctx}: `last.redraw_us` ({}) exceeds `redraw_us.lifetime_max` ({})",
                last.redraw_us, redraw_us.lifetime_max
            ));
        }
    }

    validate_verdict_invariants(verdict, target_period_us, &window, &redraw_us, &ctx)?;

    let violations = evaluate_target_policy(
        &label,
        verdict,
        underrun_count,
        vsync_timeout_count,
        refresh_fps_x10,
        vsync_wait_us.p99,
        redraw_us.p99,
        policy,
    );
    let passed = violations.is_empty();

    Ok(McuDisplayHealthTargetReport {
        label,
        verdict: verdict.to_string(),
        target_period_us,
        fb_pixels,
        window_samples,
        windows_completed,
        frames_committed,
        underrun_count,
        vsync_timeout_count,
        skipped_commits,
        refresh_fps_x10,
        dirty_area_permille,
        last,
        window,
        lifetime,
        vsync_wait_us,
        redraw_us,
        passed,
        violations,
    })
}

type TargetObjectEntry<'a> = (String, &'a serde_json::Map<String, Value>);

fn extract_target_objects<'a>(
    root: &'a Value,
    default_label: &str,
) -> Result<Vec<TargetObjectEntry<'a>>, String> {
    match root {
        Value::Object(map) => {
            if let Some(targets_val) = map.get("targets") {
                let arr = targets_val
                    .as_array()
                    .ok_or_else(|| "`targets` must be a JSON array".to_string())?;
                if arr.is_empty() {
                    return Err("`targets` array must contain at least one target".to_string());
                }
                let mut out = Vec::with_capacity(arr.len());
                for (idx, item) in arr.iter().enumerate() {
                    let obj = item
                        .as_object()
                        .ok_or_else(|| format!("targets[{idx}] must be a JSON object"))?;
                    let label = obj
                        .get("label")
                        .or_else(|| obj.get("target"))
                        .or_else(|| obj.get("name"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("target-{idx}"));
                    out.push((label, obj));
                }
                Ok(out)
            } else {
                let label = map
                    .get("label")
                    .or_else(|| map.get("target"))
                    .or_else(|| map.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| default_label.to_string());
                Ok(vec![(label, map)])
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                return Err("display health array must contain at least one target".to_string());
            }
            let mut out = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let obj = item
                    .as_object()
                    .ok_or_else(|| format!("targets[{idx}] must be a JSON object"))?;
                let label = obj
                    .get("label")
                    .or_else(|| obj.get("target"))
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("target-{idx}"));
                out.push((label, obj));
            }
            Ok(out)
        }
        _ => Err("display health telemetry must be a JSON object or array".to_string()),
    }
}

/// Evaluates raw `/v1/display/health` telemetry JSON bytes into a canonical
/// [`McuDisplayHealthGateReport`].
pub fn evaluate_mcu_display_health_payload(
    raw: &[u8],
    product: &str,
    policy: &McuDisplayHealthPolicy,
) -> Result<McuDisplayHealthGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".to_string());
    }

    let telemetry_sha256 = Digest::of_bytes(raw).hex();
    let root: Value =
        serde_json::from_slice(raw).map_err(|e| format!("parsing display health JSON: {e}"))?;
    reject_display_health_forbidden_min_keys(&root, "")?;

    let raw_targets = extract_target_objects(&root, product)?;
    let mut by_label: BTreeMap<String, McuDisplayHealthTargetReport> = BTreeMap::new();
    for (label, obj) in raw_targets {
        if by_label.contains_key(&label) {
            return Err(format!("duplicate display health target label `{label}`"));
        }
        let target = parse_target_snapshot(label.clone(), obj, policy)?;
        by_label.insert(label, target);
    }

    let targets: Vec<McuDisplayHealthTargetReport> = by_label.into_values().collect();
    let target_count = targets.len();
    let mut passing_targets = 0usize;
    let mut failing_targets = 0usize;
    let mut worst_verdict = "smooth";
    let mut total_frames_committed = 0u64;
    let mut total_underrun_count = 0u64;
    let mut total_vsync_timeout_count = 0u64;
    let mut total_skipped_commits = 0u64;
    let mut worst_underrun_count = 0u32;
    let mut worst_vsync_timeout_count = 0u32;
    let mut worst_skipped_commits = 0u32;
    let mut floor_refresh_fps_x10 = u32::MAX;
    let mut worst_dirty_area_permille = 0u16;
    let mut worst_vsync_wait_p99_us = 0u32;
    let mut worst_vsync_wait_max_us = 0u32;
    let mut worst_vsync_wait_lifetime_max_us = 0u32;
    let mut worst_redraw_p99_us = 0u32;
    let mut worst_redraw_max_us = 0u32;
    let mut worst_redraw_lifetime_max_us = 0u32;
    let mut violations = Vec::new();

    for t in &targets {
        if t.passed {
            passing_targets += 1;
        } else {
            failing_targets += 1;
            violations.extend(t.violations.iter().cloned());
        }
        worst_verdict = worse_verdict(worst_verdict, &t.verdict);
        total_frames_committed =
            total_frames_committed.saturating_add(u64::from(t.frames_committed));
        total_underrun_count = total_underrun_count.saturating_add(u64::from(t.underrun_count));
        total_vsync_timeout_count =
            total_vsync_timeout_count.saturating_add(u64::from(t.vsync_timeout_count));
        total_skipped_commits = total_skipped_commits.saturating_add(u64::from(t.skipped_commits));
        worst_underrun_count = worst_underrun_count.max(t.underrun_count);
        worst_vsync_timeout_count = worst_vsync_timeout_count.max(t.vsync_timeout_count);
        worst_skipped_commits = worst_skipped_commits.max(t.skipped_commits);
        floor_refresh_fps_x10 = floor_refresh_fps_x10.min(t.refresh_fps_x10);
        worst_dirty_area_permille = worst_dirty_area_permille.max(t.dirty_area_permille);
        worst_vsync_wait_p99_us = worst_vsync_wait_p99_us.max(t.vsync_wait_us.p99);
        worst_vsync_wait_max_us = worst_vsync_wait_max_us.max(t.vsync_wait_us.max);
        worst_vsync_wait_lifetime_max_us =
            worst_vsync_wait_lifetime_max_us.max(t.vsync_wait_us.lifetime_max);
        worst_redraw_p99_us = worst_redraw_p99_us.max(t.redraw_us.p99);
        worst_redraw_max_us = worst_redraw_max_us.max(t.redraw_us.max);
        worst_redraw_lifetime_max_us = worst_redraw_lifetime_max_us.max(t.redraw_us.lifetime_max);
    }
    if floor_refresh_fps_x10 == u32::MAX {
        floor_refresh_fps_x10 = 0;
    }

    let report = McuDisplayHealthGateReport {
        format: MCU_DISPLAY_HEALTH_GATE_FORMAT.to_string(),
        version: MCU_DISPLAY_HEALTH_GATE_VERSION,
        product: product.to_string(),
        telemetry_sha256,
        policy: policy.clone(),
        passed: failing_targets == 0,
        target_count,
        passing_targets,
        failing_targets,
        worst_verdict: worst_verdict.to_string(),
        total_frames_committed,
        total_underrun_count,
        total_vsync_timeout_count,
        total_skipped_commits,
        worst_underrun_count,
        worst_vsync_timeout_count,
        worst_skipped_commits,
        floor_refresh_fps_x10,
        worst_dirty_area_permille,
        worst_vsync_wait_p99_us,
        worst_vsync_wait_max_us,
        worst_vsync_wait_lifetime_max_us,
        worst_redraw_p99_us,
        worst_redraw_max_us,
        worst_redraw_lifetime_max_us,
        targets,
        violations,
    };

    let val = serde_json::to_value(&report)
        .map_err(|e| format!("serializing display health gate report: {e}"))?;
    reject_display_health_forbidden_min_keys(&val, "")?;

    Ok(report)
}

/// Fail-closed verifier for a `gaia.mcu-display-health-gate` JSON report.
pub fn verify_mcu_display_health_gate_report(
    raw: &[u8],
    policy: &McuDisplayHealthPolicy,
) -> Result<McuDisplayHealthGateVerifyReceipt, String> {
    let report_sha256 = Digest::of_bytes(raw).hex();
    let val: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing display health gate report JSON: {e}"))?;
    reject_display_health_forbidden_min_keys(&val, "")?;

    let report: McuDisplayHealthGateReport = serde_json::from_value(val)
        .map_err(|e| format!("deserializing display health gate report: {e}"))?;

    if report.format != MCU_DISPLAY_HEALTH_GATE_FORMAT {
        return Err(format!(
            "unexpected format `{}` (expected `{MCU_DISPLAY_HEALTH_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_DISPLAY_HEALTH_GATE_VERSION {
        return Err(format!(
            "unexpected version {} (expected {MCU_DISPLAY_HEALTH_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("display health gate report has empty `product`".to_string());
    }
    if report.telemetry_sha256.len() != 64
        || !report
            .telemetry_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    {
        return Err("display health gate report has invalid `telemetry_sha256`".to_string());
    }
    if report.targets.is_empty() {
        return Err("display health gate report has zero targets".to_string());
    }
    if report.target_count != report.targets.len() {
        return Err(format!(
            "`target_count` ({}) != `targets.len()` ({})",
            report.target_count,
            report.targets.len()
        ));
    }

    let mut seen_labels = BTreeMap::new();
    let mut exp_passing = 0usize;
    let mut exp_failing = 0usize;
    let mut exp_worst_verdict = "smooth";
    let mut exp_total_committed = 0u64;
    let mut exp_total_underrun = 0u64;
    let mut exp_total_vsync_to = 0u64;
    let mut exp_total_skipped = 0u64;
    let mut exp_worst_underrun = 0u32;
    let mut exp_worst_vsync_to = 0u32;
    let mut exp_worst_skipped = 0u32;
    let mut exp_floor_fps_x10 = u32::MAX;
    let mut exp_worst_dirty_pm = 0u16;
    let mut exp_worst_vs_p99 = 0u32;
    let mut exp_worst_vs_max = 0u32;
    let mut exp_worst_vs_life = 0u32;
    let mut exp_worst_rd_p99 = 0u32;
    let mut exp_worst_rd_max = 0u32;
    let mut exp_worst_rd_life = 0u32;
    let mut policy_violations = Vec::new();

    for t in &report.targets {
        let ctx = format!("target `{}`", t.label);
        if seen_labels.insert(t.label.clone(), ()).is_some() {
            return Err(format!("duplicate target label `{}`", t.label));
        }
        if t.target_period_us == 0 || t.fb_pixels == 0 || t.window_samples == 0 {
            return Err(format!(
                "{ctx}: `target_period_us`, `fb_pixels`, and `window_samples` must be >= 1"
            ));
        }
        if t.dirty_area_permille > 1_000
            || t.last.dirty_area_permille > 1_000
            || t.window.dirty_area_permille > 1_000
            || t.lifetime.dirty_area_permille > 1_000
        {
            return Err(format!("{ctx}: dirty_area_permille exceeds 1000"));
        }
        if t.frames_committed != t.window.frames_committed
            || t.underrun_count != t.window.underrun_count
            || t.vsync_timeout_count != t.window.vsync_timeout_count
            || t.skipped_commits != t.window.skipped_commits
            || t.dirty_area_permille != t.window.dirty_area_permille
        {
            return Err(format!("{ctx}: top-level / `window` counter mismatch"));
        }
        if t.windows_completed > 0 && t.window.events == 0 {
            return Err(format!(
                "{ctx}: `windows_completed` > 0 requires `window.events >= 1`"
            ));
        }
        for (scope, c) in [("window", &t.window), ("lifetime", &t.lifetime)] {
            if c.frames_committed > c.events
                || c.underrun_count > c.events
                || c.vsync_timeout_count > c.events
                || c.skipped_commits > c.events
            {
                return Err(format!("{ctx}.{scope}: counter exceeds `events`"));
            }
        }
        validate_counts_monotonic(&t.window, &t.lifetime, &ctx)?;

        for (dist_name, d) in [
            ("vsync_wait_us", &t.vsync_wait_us),
            ("redraw_us", &t.redraw_us),
        ] {
            if d.samples != t.window.events {
                return Err(format!(
                    "{ctx}.{dist_name}: `samples` ({}) != `window.events` ({})",
                    d.samples, t.window.events
                ));
            }
            if d.samples == 0 {
                if d.avg != 0 || d.p50 != 0 || d.p90 != 0 || d.p99 != 0 || d.max != 0 {
                    return Err(format!(
                        "{ctx}.{dist_name}: empty distribution must have zero avg/p50/p90/p99/max"
                    ));
                }
            } else {
                if d.p50 > d.p90 || d.p90 > d.p99 || d.p99 > d.max {
                    return Err(format!("{ctx}.{dist_name}: non-monotonic percentiles"));
                }
                if d.avg > d.max {
                    return Err(format!("{ctx}.{dist_name}: `avg` exceeds `max`"));
                }
            }
            if d.max > d.lifetime_max {
                return Err(format!("{ctx}.{dist_name}: `max` exceeds `lifetime_max`"));
            }
        }
        if t.lifetime.events > 0
            && (t.last.vsync_wait_us > t.vsync_wait_us.lifetime_max
                || t.last.redraw_us > t.redraw_us.lifetime_max)
        {
            return Err(format!("{ctx}: `last` latency exceeds `lifetime_max`"));
        }

        validate_verdict_invariants(
            &t.verdict,
            t.target_period_us,
            &t.window,
            &t.redraw_us,
            &ctx,
        )?;

        // Check embedded report policy consistency.
        let rep_v = evaluate_target_policy(
            &t.label,
            &t.verdict,
            t.underrun_count,
            t.vsync_timeout_count,
            t.refresh_fps_x10,
            t.vsync_wait_us.p99,
            t.redraw_us.p99,
            &report.policy,
        );
        if t.passed != rep_v.is_empty() {
            return Err(format!(
                "{ctx}: `passed` ({}) inconsistent with report policy evaluation",
                t.passed
            ));
        }

        // Evaluate against the verifier's own policy ceilings/floors.
        let check_v = evaluate_target_policy(
            &t.label,
            &t.verdict,
            t.underrun_count,
            t.vsync_timeout_count,
            t.refresh_fps_x10,
            t.vsync_wait_us.p99,
            t.redraw_us.p99,
            policy,
        );
        if check_v.is_empty() {
            exp_passing += 1;
        } else {
            exp_failing += 1;
            policy_violations.extend(check_v);
        }

        exp_worst_verdict = worse_verdict(exp_worst_verdict, &t.verdict);
        exp_total_committed = exp_total_committed.saturating_add(u64::from(t.frames_committed));
        exp_total_underrun = exp_total_underrun.saturating_add(u64::from(t.underrun_count));
        exp_total_vsync_to = exp_total_vsync_to.saturating_add(u64::from(t.vsync_timeout_count));
        exp_total_skipped = exp_total_skipped.saturating_add(u64::from(t.skipped_commits));
        exp_worst_underrun = exp_worst_underrun.max(t.underrun_count);
        exp_worst_vsync_to = exp_worst_vsync_to.max(t.vsync_timeout_count);
        exp_worst_skipped = exp_worst_skipped.max(t.skipped_commits);
        exp_floor_fps_x10 = exp_floor_fps_x10.min(t.refresh_fps_x10);
        exp_worst_dirty_pm = exp_worst_dirty_pm.max(t.dirty_area_permille);
        exp_worst_vs_p99 = exp_worst_vs_p99.max(t.vsync_wait_us.p99);
        exp_worst_vs_max = exp_worst_vs_max.max(t.vsync_wait_us.max);
        exp_worst_vs_life = exp_worst_vs_life.max(t.vsync_wait_us.lifetime_max);
        exp_worst_rd_p99 = exp_worst_rd_p99.max(t.redraw_us.p99);
        exp_worst_rd_max = exp_worst_rd_max.max(t.redraw_us.max);
        exp_worst_rd_life = exp_worst_rd_life.max(t.redraw_us.lifetime_max);
    }
    if exp_floor_fps_x10 == u32::MAX {
        exp_floor_fps_x10 = 0;
    }

    // Verify top-level aggregate parity in the report.
    let rep_passing = report.targets.iter().filter(|t| t.passed).count();
    let rep_failing = report.targets.len() - rep_passing;
    if report.passing_targets != rep_passing
        || report.failing_targets != rep_failing
        || report.passed != (rep_failing == 0)
        || report.worst_verdict != exp_worst_verdict
        || report.total_frames_committed != exp_total_committed
        || report.total_underrun_count != exp_total_underrun
        || report.total_vsync_timeout_count != exp_total_vsync_to
        || report.total_skipped_commits != exp_total_skipped
        || report.worst_underrun_count != exp_worst_underrun
        || report.worst_vsync_timeout_count != exp_worst_vsync_to
        || report.worst_skipped_commits != exp_worst_skipped
        || report.floor_refresh_fps_x10 != exp_floor_fps_x10
        || report.worst_dirty_area_permille != exp_worst_dirty_pm
        || report.worst_vsync_wait_p99_us != exp_worst_vs_p99
        || report.worst_vsync_wait_max_us != exp_worst_vs_max
        || report.worst_vsync_wait_lifetime_max_us != exp_worst_vs_life
        || report.worst_redraw_p99_us != exp_worst_rd_p99
        || report.worst_redraw_max_us != exp_worst_rd_max
        || report.worst_redraw_lifetime_max_us != exp_worst_rd_life
    {
        return Err("display health gate report aggregate fields do not match targets".to_string());
    }

    if !report.passed {
        return Err(format!(
            "display health gate report marked FAILED: {}",
            report.violations.join("; ")
        ));
    }
    if !policy_violations.is_empty() {
        return Err(format!(
            "display health gate verifier policy failure: {}",
            policy_violations.join("; ")
        ));
    }

    let receipt = McuDisplayHealthGateVerifyReceipt {
        format: MCU_DISPLAY_HEALTH_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_DISPLAY_HEALTH_GATE_VERSION,
        verified: true,
        product: report.product,
        report_sha256,
        telemetry_sha256: report.telemetry_sha256,
        policy: policy.clone(),
        target_count: report.target_count,
        passing_targets: exp_passing,
        failing_targets: exp_failing,
        worst_verdict: exp_worst_verdict.to_string(),
        total_frames_committed: exp_total_committed,
        total_underrun_count: exp_total_underrun,
        total_vsync_timeout_count: exp_total_vsync_to,
        total_skipped_commits: exp_total_skipped,
        worst_underrun_count: exp_worst_underrun,
        worst_vsync_timeout_count: exp_worst_vsync_to,
        worst_skipped_commits: exp_worst_skipped,
        floor_refresh_fps_x10: exp_floor_fps_x10,
        worst_dirty_area_permille: exp_worst_dirty_pm,
        worst_vsync_wait_p99_us: exp_worst_vs_p99,
        worst_vsync_wait_max_us: exp_worst_vs_max,
        worst_vsync_wait_lifetime_max_us: exp_worst_vs_life,
        worst_redraw_p99_us: exp_worst_rd_p99,
        worst_redraw_max_us: exp_worst_rd_max,
        worst_redraw_lifetime_max_us: exp_worst_rd_life,
        violations: Vec::new(),
    };

    let receipt_val = serde_json::to_value(&receipt)
        .map_err(|e| format!("serializing display health verify receipt: {e}"))?;
    reject_display_health_forbidden_min_keys(&receipt_val, "")?;

    Ok(receipt)
}

/// Renders a deterministic Markdown summary of [`McuDisplayHealthGateReport`] (strictly zero `min`
/// columns).
pub fn render_mcu_display_health_markdown(report: &McuDisplayHealthGateReport) -> String {
    let mut md = String::new();
    let _ = writeln!(
        md,
        "# MCU Display Pipeline Commit & VSYNC Health Gate — `{}`",
        report.product
    );
    let _ = writeln!(md);
    let _ = writeln!(
        md,
        "- **Status**: {}",
        if report.passed { "PASS" } else { "FAIL" }
    );
    let _ = writeln!(
        md,
        "- **Targets**: {}/{} passing (worst verdict: `{}`)",
        report.passing_targets, report.target_count, report.worst_verdict
    );
    let _ = writeln!(
        md,
        "- **Refresh & Faults**: floor `{}.{} FPS`, committed `{}`, underruns `{}`, VSYNC timeouts `{}`, skipped `{}`, worst dirty `{}.{}%`",
        report.floor_refresh_fps_x10 / 10,
        report.floor_refresh_fps_x10 % 10,
        report.total_frames_committed,
        report.total_underrun_count,
        report.total_vsync_timeout_count,
        report.total_skipped_commits,
        report.worst_dirty_area_permille / 10,
        report.worst_dirty_area_permille % 10
    );
    let _ = writeln!(
        md,
        "- **Worst VSYNC Wait**: P99 `{} us`, MAX `{} us`, lifetime MAX `{} us`",
        report.worst_vsync_wait_p99_us,
        report.worst_vsync_wait_max_us,
        report.worst_vsync_wait_lifetime_max_us
    );
    let _ = writeln!(
        md,
        "- **Worst Redraw**: P99 `{} us`, MAX `{} us`, lifetime MAX `{} us`",
        report.worst_redraw_p99_us, report.worst_redraw_max_us, report.worst_redraw_lifetime_max_us
    );
    let _ = writeln!(md);
    let _ = writeln!(
        md,
        "| Target | Verdict | FPS | Committed/Events | Underruns | VSYNC TO | Skipped | Dirty % | VSYNC P99/MAX/Life (us) | Redraw P99/MAX/Life (us) | Status |"
    );
    let _ = writeln!(
        md,
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |"
    );
    for t in &report.targets {
        let _ = writeln!(
            md,
            "| `{}` | `{}` | {}.{} | {}/{} | {} | {} | {} | {}.{}% | {} / {} / {} | {} / {} / {} | {} |",
            t.label,
            t.verdict,
            t.refresh_fps_x10 / 10,
            t.refresh_fps_x10 % 10,
            t.frames_committed,
            t.window.events,
            t.underrun_count,
            t.vsync_timeout_count,
            t.skipped_commits,
            t.dirty_area_permille / 10,
            t.dirty_area_permille % 10,
            t.vsync_wait_us.p99,
            t.vsync_wait_us.max,
            t.vsync_wait_us.lifetime_max,
            t.redraw_us.p99,
            t.redraw_us.max,
            t.redraw_us.lifetime_max,
            if t.passed { "PASS" } else { "FAIL" }
        );
    }
    if !report.violations.is_empty() {
        let _ = writeln!(md);
        let _ = writeln!(md, "## Violations");
        for v in &report.violations {
            let _ = writeln!(md, "- {v}");
        }
    }
    md
}

/// Resolves an [`Artifact`] to its single file path inside `store`.
/// Supports both single-file artifacts and 1-file tree artifacts from `gaia.tree.pick`.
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
        let mut stack = vec![path];
        while let Some(dir) = stack.pop() {
            let mut entries = Vec::new();
            for ent in std::fs::read_dir(&dir)
                .map_err(|e| format!("reading `{label}` artifact dir: {e}"))?
            {
                let ent = ent.map_err(|e| format!("`{label}` dir entry: {e}"))?;
                entries.push(ent.path());
            }
            entries.sort();
            for ep in entries {
                if ep.is_dir() {
                    stack.push(ep);
                } else if ep.is_file() {
                    files.push(ep);
                }
            }
        }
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

#[node(
    id = "gaia.report.mcu-display-health-gate",
    inputs(
        store,
        telemetry,
        product,
        max_underrun_count,
        max_vsync_timeout_count,
        max_vsync_wait_p99_us,
        max_redraw_p99_us,
        required_refresh_fps_x10,
        require_smooth_or_tearing_risk,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_display_health_gate(
    store: &str,
    telemetry: Artifact,
    product: &str,
    max_underrun_count: u64,
    max_vsync_timeout_count: u64,
    max_vsync_wait_p99_us: u64,
    max_redraw_p99_us: u64,
    required_refresh_fps_x10: u64,
    require_smooth_or_tearing_risk: bool,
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
        max_underrun_count,
        max_vsync_timeout_count,
        max_vsync_wait_p99_us,
        max_redraw_p99_us,
        required_refresh_fps_x10,
        require_smooth_or_tearing_risk,
    );
    let (tel_obj, tel_path) =
        resolve_artifact_file(&store, &telemetry, "telemetry").map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product)
        .config("max_underrun_count", policy.max_underrun_count.to_string())
        .config(
            "max_vsync_timeout_count",
            policy.max_vsync_timeout_count.to_string(),
        )
        .config(
            "max_vsync_wait_p99_us",
            policy.max_vsync_wait_p99_us.to_string(),
        )
        .config("max_redraw_p99_us", policy.max_redraw_p99_us.to_string())
        .config(
            "required_refresh_fps_x10",
            policy.required_refresh_fps_x10.to_string(),
        )
        .config(
            "require_smooth_or_tearing_risk",
            policy.require_smooth_or_tearing_risk.to_string(),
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
            let raw = std::fs::read(&tel_path)
                .map_err(|e| fail(format!("reading display health telemetry: {e}")))?;
            let report =
                evaluate_mcu_display_health_payload(&raw, product, &policy).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "display health policy violation for `{product}` ({}/{} targets failed): {}",
                    report.failing_targets,
                    report.target_count,
                    report.violations.join("; ")
                )));
            }
            let mut json_bytes = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            json_bytes.push(b'\n');
            let md = render_mcu_display_health_markdown(&report);
            std::fs::write(work.dir().join(REPORT_FILE), &json_bytes)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
            std::fs::write(work.dir().join(SUMMARY_FILE), md.as_bytes())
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

#[node(
    id = "gaia.check.mcu-display-health-gate",
    inputs(
        store,
        report,
        max_underrun_count,
        max_vsync_timeout_count,
        max_vsync_wait_p99_us,
        max_redraw_p99_us,
        required_refresh_fps_x10,
        require_smooth_or_tearing_risk
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_display_health_gate(
    store: &str,
    report: Artifact,
    max_underrun_count: u64,
    max_vsync_timeout_count: u64,
    max_vsync_wait_p99_us: u64,
    max_redraw_p99_us: u64,
    required_refresh_fps_x10: u64,
    require_smooth_or_tearing_risk: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let policy = parse_policy(
        max_underrun_count,
        max_vsync_timeout_count,
        max_vsync_wait_p99_us,
        max_redraw_p99_us,
        required_refresh_fps_x10,
        require_smooth_or_tearing_risk,
    );
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config("max_underrun_count", policy.max_underrun_count.to_string())
        .config(
            "max_vsync_timeout_count",
            policy.max_vsync_timeout_count.to_string(),
        )
        .config(
            "max_vsync_wait_p99_us",
            policy.max_vsync_wait_p99_us.to_string(),
        )
        .config("max_redraw_p99_us", policy.max_redraw_p99_us.to_string())
        .config(
            "required_refresh_fps_x10",
            policy.required_refresh_fps_x10.to_string(),
        )
        .config(
            "require_smooth_or_tearing_risk",
            policy.require_smooth_or_tearing_risk.to_string(),
        )
        .input("report", rep_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw = std::fs::read(&rep_path)
                .map_err(|e| fail(format!("reading display health gate report: {e}")))?;
            let receipt = verify_mcu_display_health_gate_report(&raw, &policy).map_err(fail)?;
            let mut json_bytes = serde_json::to_vec_pretty(&receipt)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            json_bytes.push(b'\n');
            std::fs::write(work.dir().join(VERIFY_FILE), &json_bytes)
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

    fn sample_smooth_snapshot() -> Value {
        json!({
            "verdict": "smooth",
            "target_period_us": 16667,
            "fb_pixels": 384000,
            "window_samples": 120,
            "windows_completed": 2,
            "frames_committed": 120,
            "underrun_count": 0,
            "vsync_timeout_count": 0,
            "skipped_commits": 0,
            "refresh_fps_x10": 600,
            "dirty_area_permille": 350,
            "last": {
                "vsync_wait_us": 900,
                "redraw_us": 4200,
                "dirty_area_permille": 350,
                "committed": true,
                "underrun": false,
                "vsync_timeout": false,
                "skipped": false
            },
            "window": {
                "events": 120,
                "frames_committed": 120,
                "underrun_count": 0,
                "vsync_timeout_count": 0,
                "skipped_commits": 0,
                "dirty_area_permille": 350
            },
            "lifetime": {
                "events": 240,
                "frames_committed": 240,
                "underrun_count": 0,
                "vsync_timeout_count": 0,
                "skipped_commits": 0,
                "dirty_area_permille": 350
            },
            "vsync_wait_us": {
                "samples": 120,
                "avg": 950,
                "p50": 900,
                "p90": 1400,
                "p99": 1800,
                "max": 2100,
                "lifetime_max": 2400
            },
            "redraw_us": {
                "samples": 120,
                "avg": 4500,
                "p50": 4200,
                "p90": 5800,
                "p99": 6800,
                "max": 7500,
                "lifetime_max": 8200
            }
        })
    }

    fn strict_policy() -> McuDisplayHealthPolicy {
        McuDisplayHealthPolicy {
            max_underrun_count: 0,
            max_vsync_timeout_count: 0,
            max_vsync_wait_p99_us: 5000,
            max_redraw_p99_us: 14000,
            required_refresh_fps_x10: 450,
            require_smooth_or_tearing_risk: true,
        }
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_display_health_reproducibly() {
        let policy = strict_policy();

        // 1. Single verbatim /v1/display/health object.
        let single_raw = serde_json::to_vec_pretty(&sample_smooth_snapshot()).expect("ser");
        let rep = evaluate_mcu_display_health_payload(&single_raw, "demo-disp", &policy)
            .expect("eval single");
        assert!(rep.passed);
        assert_eq!(rep.target_count, 1);
        assert_eq!(rep.worst_verdict, "smooth");
        assert_eq!(rep.floor_refresh_fps_x10, 600);
        assert_eq!(rep.worst_vsync_wait_p99_us, 1800);
        assert_eq!(rep.worst_redraw_p99_us, 6800);

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("ser rep");
        let receipt =
            verify_mcu_display_health_gate_report(&rep_bytes, &policy).expect("verify single");
        assert!(receipt.verified);
        assert_eq!(receipt.floor_refresh_fps_x10, 600);

        // 2. `{ "targets": [...] }` fleet object and `[...]` array in reverse order reproduce identically.
        let mut a = sample_smooth_snapshot();
        a["label"] = json!("panel_a");
        let mut b = sample_smooth_snapshot();
        b["label"] = json!("panel_b");
        b["refresh_fps_x10"] = json!(500);
        b["redraw_us"]["p99"] = json!(7100);

        let fleet_obj = serde_json::to_vec_pretty(&json!({ "targets": [b.clone(), a.clone()] }))
            .expect("ser fleet obj");
        let fleet_arr = serde_json::to_vec_pretty(&json!([a, b])).expect("ser fleet arr");
        let rep_obj =
            evaluate_mcu_display_health_payload(&fleet_obj, "demo-disp", &policy).expect("obj");
        let rep_arr =
            evaluate_mcu_display_health_payload(&fleet_arr, "demo-disp", &policy).expect("arr");
        assert_eq!(rep_obj.targets, rep_arr.targets);
        assert_eq!(rep_obj.targets[0].label, "panel_a");
        assert_eq!(rep_obj.targets[1].label, "panel_b");
        assert_eq!(rep_obj.floor_refresh_fps_x10, 500);
        assert_eq!(rep_obj.worst_redraw_p99_us, 7100);

        // 3. Cross-store node reproducibility.
        let tmp = tempfile::tempdir().expect("tempdir");
        let input_file = tmp.path().join("display-health.json");
        std::fs::write(&input_file, &single_raw).expect("write");

        let run_in = |store_dir: &std::path::Path| {
            let store = Store::open(store_dir).expect("open store");
            let art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&input_file).expect("put").into(),
            };
            let sp = store_dir.display().to_string();
            let (r, s) = report_mcu_display_health_gate(
                &sp,
                art,
                "demo-disp",
                0,
                0,
                5000,
                14000,
                450,
                true,
                true,
                &Ctx::new(),
            )
            .expect("report node");
            let v = check_mcu_display_health_gate(
                &sp,
                r.clone(),
                0,
                0,
                5000,
                14000,
                450,
                true,
                &Ctx::new(),
            )
            .expect("check node");
            (
                std::fs::read(r.object.path_in(&store).expect("rp")).expect("read r"),
                std::fs::read(s.object.path_in(&store).expect("sp")).expect("read s"),
                std::fs::read(v.object.path_in(&store).expect("vp")).expect("read v"),
            )
        };

        let a_out = run_in(&tmp.path().join("store-a"));
        let b_out = run_in(&tmp.path().join("store-b"));
        assert_eq!(a_out, b_out);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_all_six_policy_thresholds() {
        let policy = strict_policy();

        // 1. Forbidden `min` key.
        let mut bad_min = sample_smooth_snapshot();
        bad_min["redraw_us"]["min"] = json!(1000);
        let err = evaluate_mcu_display_health_payload(
            &serde_json::to_vec(&bad_min).expect("ser"),
            "demo",
            &policy,
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Non-monotonic vsync_wait_us and redraw_us percentiles.
        let mut bad_vs = sample_smooth_snapshot();
        bad_vs["vsync_wait_us"]["p90"] = json!(1900);
        let err = evaluate_mcu_display_health_payload(
            &serde_json::to_vec(&bad_vs).expect("ser"),
            "demo",
            &policy,
        )
        .expect_err("non-monotonic vsync must fail");
        assert!(err.contains("non-monotonic"), "{err}");

        let mut bad_rd = sample_smooth_snapshot();
        bad_rd["redraw_us"]["max"] = json!(9000);
        bad_rd["redraw_us"]["lifetime_max"] = json!(8200);
        let err = evaluate_mcu_display_health_payload(
            &serde_json::to_vec(&bad_rd).expect("ser"),
            "demo",
            &policy,
        )
        .expect_err("max > lifetime_max must fail");
        assert!(err.contains("lifetime_max"), "{err}");

        // 3. Top-level / window count parity mismatch.
        let mut bad_cnt = sample_smooth_snapshot();
        bad_cnt["underrun_count"] = json!(1);
        let err = evaluate_mcu_display_health_payload(
            &serde_json::to_vec(&bad_cnt).expect("ser"),
            "demo",
            &policy,
        )
        .expect_err("window parity mismatch must fail");
        assert!(err.contains("underrun_count"), "{err}");

        // 4. Verdict invariant: redraw_us.p99 > target_period_us must be `underrun`.
        let mut bad_verdict = sample_smooth_snapshot();
        bad_verdict["redraw_us"]["p99"] = json!(17000);
        bad_verdict["redraw_us"]["max"] = json!(18000);
        bad_verdict["redraw_us"]["lifetime_max"] = json!(18000);
        let err = evaluate_mcu_display_health_payload(
            &serde_json::to_vec(&bad_verdict).expect("ser"),
            "demo",
            &policy,
        )
        .expect_err("verdict invariant must fail");
        assert!(err.contains("must be `underrun`"), "{err}");

        // 5. All 6 policy threshold breaches simultaneously.
        let mut bad_pol = sample_smooth_snapshot();
        bad_pol["verdict"] = json!("underrun");
        bad_pol["underrun_count"] = json!(2);
        bad_pol["vsync_timeout_count"] = json!(3);
        bad_pol["refresh_fps_x10"] = json!(300);
        bad_pol["window"]["underrun_count"] = json!(2);
        bad_pol["window"]["vsync_timeout_count"] = json!(3);
        bad_pol["lifetime"]["underrun_count"] = json!(2);
        bad_pol["lifetime"]["vsync_timeout_count"] = json!(3);
        bad_pol["vsync_wait_us"]["p99"] = json!(6500);
        bad_pol["vsync_wait_us"]["max"] = json!(7000);
        bad_pol["vsync_wait_us"]["lifetime_max"] = json!(7000);
        bad_pol["redraw_us"]["p99"] = json!(17500);
        bad_pol["redraw_us"]["max"] = json!(18000);
        bad_pol["redraw_us"]["lifetime_max"] = json!(18000);

        let rep = evaluate_mcu_display_health_payload(
            &serde_json::to_vec(&bad_pol).expect("ser"),
            "demo",
            &policy,
        )
        .expect("eval policy fail");
        assert!(!rep.passed);
        let joined = rep.violations.join(" | ");
        for expected in [
            "require_smooth_or_tearing_risk",
            "max_underrun_count",
            "max_vsync_timeout_count",
            "max_vsync_wait_p99_us",
            "max_redraw_p99_us",
            "required_refresh_fps_x10",
        ] {
            assert!(
                joined.contains(expected),
                "missing `{expected}` in `{joined}`"
            );
        }

        // Verify fails closed on failed report.
        let err =
            verify_mcu_display_health_gate_report(&serde_json::to_vec(&rep).expect("ser"), &policy)
                .expect_err("verify must reject failed report");
        assert!(err.contains("marked FAILED"), "{err}");
    }
}
