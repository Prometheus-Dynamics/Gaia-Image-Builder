//! Pure-Rust, zero-`unsafe`, zero-external-tool Camera/Display Frame Pacer Discipline &
//! VSYNC Slip Gate (`gaia.report.mcu-frame-pacer-gate` + fail-closed
//! `gaia.check.mcu-frame-pacer-gate`).
//!
//! Aligned directly with Daedalus `McuFramePacerDiscipline` / `write_frame_pacer_json`:
//! ingests verbatim Daedalus single-object JSON (with nested `window` slip counters) as well
//! as flat or multi-target `{ "targets": [...] }` / `[...]` snapshots containing
//! `nominal_period_us`, `on_time_frames`, `jitter_frames`, `single_slip_frames`,
//! `double_slip_frames`, `severe_slip_frames`, `vsync_timeout_count`, `underrun_count`,
//! `on_time_permille`, `pacing_verdict` (`locked | jittery | slipping | stalled`), and
//! monotonic `AVG / P50 / P90 / P99 / MAX` windows for `frame_period_us`, `capture_wait_us`,
//! and `display_vsync_us`.
//!
//! Enforces:
//! - `required_on_time_permille` (floor on `on_time_permille`, `0..=1000`, `0` disables)
//! - `max_severe_slip_frames` (`0` enforces zero severe VSYNC slips)
//! - `max_vsync_timeout_count` (`0` enforces zero VSYNC timeouts)
//! - `max_underrun_count` (`0` enforces zero display/buffer underruns)
//! - `max_frame_period_max_us` (`0` disables; hard worst-case ceiling on `frame_period_us.max_us`)
//! - Monotonic `P50 <= P90 <= P99 <= MAX`, `AVG <= MAX`, and `MAX <= lifetime_max_us` invariants
//!   across `frame_period_us`, `capture_wait_us`, and `display_vsync_us`
//! - Exact slip-bucket sum, `on_time_permille`, and `pacing_verdict` consistency invariants
//! - Fail-closed rejection of any forbidden `min` / `min_*` / `*_min` key anywhere in JSON

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::mcu_latency_gate::reject_forbidden_min_keys;
use crate::mcu_link_health_gate::fmt_rtt_compact;
use crate::mcu_stage_profiler_gate::fmt_share_permille_pct;

const REPORT_NAME: &str = "gaia.report.mcu-frame-pacer-gate";
const CHECK_NAME: &str = "gaia.check.mcu-frame-pacer-gate";
const RECIPE_VERSION: u32 = 1;

/// Schema identifier for `frame-pacer-gate.json`.
pub const MCU_FRAME_PACER_GATE_FORMAT: &str = "gaia.mcu-frame-pacer-gate";
/// Schema version for `frame-pacer-gate.json`.
pub const MCU_FRAME_PACER_GATE_VERSION: u32 = 1;
/// Schema identifier for `frame-pacer-gate-verify.json`.
pub const MCU_FRAME_PACER_GATE_VERIFY_FORMAT: &str = "gaia.mcu-frame-pacer-gate-verify";
/// Schema version for `frame-pacer-gate-verify.json`.
pub const MCU_FRAME_PACER_GATE_VERIFY_VERSION: u32 = 1;

const REPORT_FILE: &str = "frame-pacer-gate.json";
const SUMMARY_FILE: &str = "frame-pacer-gate.md";
const VERIFY_FILE: &str = "frame-pacer-gate-verify.json";

/// Overall rolling-window pacing health verdict matching Daedalus `FramePacingHealth`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FramePacingVerdict {
    Locked,
    Jittery,
    Slipping,
    Stalled,
}

impl FramePacingVerdict {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "locked" => Ok(Self::Locked),
            "jittery" => Ok(Self::Jittery),
            "slipping" => Ok(Self::Slipping),
            "stalled" => Ok(Self::Stalled),
            other => Err(format!(
                "invalid pacing_verdict `{other}` (expected locked|jittery|slipping|stalled)"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Locked => "locked",
            Self::Jittery => "jittery",
            Self::Slipping => "slipping",
            Self::Stalled => "stalled",
        }
    }
}

/// Monotonic microsecond latency window (`AVG / P50 / P90 / P99 / MAX` + `lifetime_max_us`,
/// strictly omitting `min`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FramePacerWindowUs {
    pub avg_us: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    pub lifetime_max_us: u64,
}

/// Policy ceilings enforced by `gaia.report.mcu-frame-pacer-gate` and
/// `gaia.check.mcu-frame-pacer-gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFramePacerCeilings {
    /// Required floor on `on_time_permille` (`0..=1000`; `0` disables).
    pub required_on_time_permille: u64,
    /// Maximum allowed `severe_slip_frames` per target (`0` enforces zero severe slips).
    pub max_severe_slip_frames: u64,
    /// Maximum allowed `vsync_timeout_count` per target (`0` enforces zero VSYNC timeouts).
    pub max_vsync_timeout_count: u64,
    /// Maximum allowed `underrun_count` per target (`0` enforces zero underruns).
    pub max_underrun_count: u64,
    /// Hard ceiling on `frame_period_us.max_us` (`0` disables).
    pub max_frame_period_max_us: u64,
}

/// Per-target evaluated frame pacer discipline row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFramePacerRow {
    pub label: String,
    pub nominal_period_us: u64,
    pub frames: u64,
    pub on_time_frames: u64,
    pub jitter_frames: u64,
    pub single_slip_frames: u64,
    pub double_slip_frames: u64,
    pub severe_slip_frames: u64,
    pub vsync_timeout_count: u64,
    pub underrun_count: u64,
    pub on_time_permille: u64,
    pub pacing_verdict: FramePacingVerdict,
    pub frame_period_us: FramePacerWindowUs,
    pub capture_wait_us: FramePacerWindowUs,
    pub display_vsync_us: FramePacerWindowUs,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Full structured report emitted as `frame-pacer-gate.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFramePacerGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub ceilings: McuFramePacerCeilings,
    pub worst_pacing_verdict: FramePacingVerdict,
    pub floor_on_time_permille: u64,
    pub total_severe_slip_frames: u64,
    pub total_vsync_timeout_count: u64,
    pub total_underrun_count: u64,
    pub worst_frame_period_p99_us: u64,
    pub worst_frame_period_max_us: u64,
    pub worst_capture_wait_max_us: u64,
    pub worst_display_vsync_max_us: u64,
    pub targets: Vec<McuFramePacerRow>,
    pub violations: Vec<String>,
}

/// Offline verification receipt emitted as `frame-pacer-gate-verify.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFramePacerGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub worst_pacing_verdict: FramePacingVerdict,
    pub floor_on_time_permille: u64,
    pub total_severe_slip_frames: u64,
    pub total_vsync_timeout_count: u64,
    pub total_underrun_count: u64,
    pub worst_frame_period_p99_us: u64,
    pub worst_frame_period_max_us: u64,
    pub worst_capture_wait_max_us: u64,
    pub worst_display_vsync_max_us: u64,
    pub ceilings: McuFramePacerCeilings,
    pub receipt_sha256: String,
}

/// Rejects any forbidden `min` / `min_*` / `*_min` key recursively across a JSON value.
pub fn reject_frame_pacer_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)
}

fn write_file_0644(path: &Path, data: &[u8]) -> Result<(), String> {
    std::fs::write(path, data).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod 0644 {}: {e}", path.display()))
}

fn resolve_artifact_file(path: &Path) -> Result<std::path::PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if path.is_dir() {
        let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(path)
            .map_err(|e| format!("reading artifact directory {}: {e}", path.display()))?
            .filter_map(|e| e.ok().map(|d| d.path()))
            .filter(|p| p.is_file())
            .collect();
        entries.sort();
        if let Some(first) = entries.into_iter().next() {
            return Ok(first);
        }
    }
    Err(format!(
        "artifact path {} does not contain a readable file",
        path.display()
    ))
}

fn require_u64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx} missing required non-negative integer `{key}`"))
}

fn require_u64_window_or_top(
    obj: &serde_json::Map<String, Value>,
    win: Option<&serde_json::Map<String, Value>>,
    key: &str,
    ctx: &str,
) -> Result<u64, String> {
    if let Some(w) = win
        && let Some(v) = w.get(key)
    {
        return v
            .as_u64()
            .ok_or_else(|| format!("{ctx}.window.{key} must be a non-negative integer"));
    }
    require_u64(obj, key, ctx)
}

fn validate_window_invariants(w: FramePacerWindowUs, ctx: &str) -> Result<(), String> {
    if !(w.p50_us <= w.p90_us && w.p90_us <= w.p99_us && w.p99_us <= w.max_us) {
        return Err(format!(
            "{ctx} latency window is not monotonic (p50={} p90={} p99={} max={})",
            w.p50_us, w.p90_us, w.p99_us, w.max_us
        ));
    }
    if w.avg_us > w.max_us {
        return Err(format!(
            "{ctx} avg_us ({}) exceeds max_us ({})",
            w.avg_us, w.max_us
        ));
    }
    if w.lifetime_max_us < w.max_us {
        return Err(format!(
            "{ctx} lifetime_max_us ({}) is below max_us ({})",
            w.lifetime_max_us, w.max_us
        ));
    }
    Ok(())
}

fn parse_window(val: &Value, ctx: &str) -> Result<FramePacerWindowUs, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let get_stat = |k_us: &str, k_short: &str| -> Result<u64, String> {
        obj.get(k_us)
            .or_else(|| obj.get(k_short))
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("{ctx} missing required non-negative integer `{k_us}`"))
    };
    let avg_us = get_stat("avg_us", "avg")?;
    let p50_us = get_stat("p50_us", "p50")?;
    let p90_us = get_stat("p90_us", "p90")?;
    let p99_us = get_stat("p99_us", "p99")?;
    let max_us = get_stat("max_us", "max")?;
    let lifetime_max_us = match obj.get("lifetime_max_us") {
        None => max_us,
        Some(v) => v
            .as_u64()
            .ok_or_else(|| format!("{ctx}.lifetime_max_us must be a non-negative integer"))?,
    };
    let w = FramePacerWindowUs {
        avg_us,
        p50_us,
        p90_us,
        p99_us,
        max_us,
        lifetime_max_us,
    };
    validate_window_invariants(w, ctx)?;
    Ok(w)
}

fn compute_on_time_permille(on_time_frames: u64, total_frames: u64) -> u64 {
    if total_frames == 0 {
        return 0;
    }
    if on_time_frames >= total_frames {
        return 1000;
    }
    ((on_time_frames as u128 * 1000) / (total_frames as u128)).min(1000) as u64
}

fn validate_ceilings(ceilings: McuFramePacerCeilings) -> Result<(), String> {
    if ceilings.required_on_time_permille > 1000 {
        return Err(format!(
            "`required_on_time_permille` ({}) must be in 0..=1000",
            ceilings.required_on_time_permille
        ));
    }
    Ok(())
}

fn validate_row_invariants(row: &McuFramePacerRow, ctx: &str) -> Result<(), String> {
    if row.nominal_period_us == 0 {
        return Err(format!("{ctx}.nominal_period_us must be > 0"));
    }
    let sum_frames = row
        .on_time_frames
        .saturating_add(row.jitter_frames)
        .saturating_add(row.single_slip_frames)
        .saturating_add(row.double_slip_frames)
        .saturating_add(row.severe_slip_frames);
    if sum_frames == 0 {
        return Err(format!(
            "{ctx} has zero paced frames (at least one completed frame is required)"
        ));
    }
    if row.frames != sum_frames {
        return Err(format!(
            "{ctx}.frames ({}) does not match slip-bucket sum ({sum_frames})",
            row.frames
        ));
    }
    if row.on_time_permille > 1000 {
        return Err(format!(
            "{ctx}.on_time_permille ({}) exceeds 1000",
            row.on_time_permille
        ));
    }
    let expected_pm = compute_on_time_permille(row.on_time_frames, sum_frames);
    if row.on_time_permille != expected_pm {
        return Err(format!(
            "{ctx}.on_time_permille ({}) does not match computed ({expected_pm}) from {}/{sum_frames}",
            row.on_time_permille, row.on_time_frames
        ));
    }
    if row.pacing_verdict == FramePacingVerdict::Locked
        && (row.jitter_frames > 0
            || row.single_slip_frames > 0
            || row.double_slip_frames > 0
            || row.severe_slip_frames > 0
            || row.vsync_timeout_count > 0
            || row.underrun_count > 0)
    {
        return Err(format!(
            "{ctx}.pacing_verdict is `locked` despite non-zero jitter/slip/timeout/underrun counts"
        ));
    }
    validate_window_invariants(row.frame_period_us, &format!("{ctx}.frame_period_us"))?;
    validate_window_invariants(row.capture_wait_us, &format!("{ctx}.capture_wait_us"))?;
    validate_window_invariants(row.display_vsync_us, &format!("{ctx}.display_vsync_us"))?;
    Ok(())
}

fn evaluate_row_violations(row: &McuFramePacerRow, ceilings: McuFramePacerCeilings) -> Vec<String> {
    let mut viols = Vec::new();
    let lbl = &row.label;
    if ceilings.required_on_time_permille > 0
        && row.on_time_permille < ceilings.required_on_time_permille
    {
        viols.push(format!(
            "target `{lbl}` on_time_permille ({}, {}) below required_on_time_permille ({}, {})",
            row.on_time_permille,
            fmt_share_permille_pct(row.on_time_permille),
            ceilings.required_on_time_permille,
            fmt_share_permille_pct(ceilings.required_on_time_permille)
        ));
    }
    if row.severe_slip_frames > ceilings.max_severe_slip_frames {
        viols.push(format!(
            "target `{lbl}` severe_slip_frames ({}) exceeds max_severe_slip_frames ({})",
            row.severe_slip_frames, ceilings.max_severe_slip_frames
        ));
    }
    if row.vsync_timeout_count > ceilings.max_vsync_timeout_count {
        viols.push(format!(
            "target `{lbl}` vsync_timeout_count ({}) exceeds max_vsync_timeout_count ({})",
            row.vsync_timeout_count, ceilings.max_vsync_timeout_count
        ));
    }
    if row.underrun_count > ceilings.max_underrun_count {
        viols.push(format!(
            "target `{lbl}` underrun_count ({}) exceeds max_underrun_count ({})",
            row.underrun_count, ceilings.max_underrun_count
        ));
    }
    if ceilings.max_frame_period_max_us > 0
        && row.frame_period_us.max_us > ceilings.max_frame_period_max_us
    {
        viols.push(format!(
            "target `{lbl}` frame_period_us.max_us ({} us) exceeds max_frame_period_max_us ({} us)",
            row.frame_period_us.max_us, ceilings.max_frame_period_max_us
        ));
    }
    if row.pacing_verdict == FramePacingVerdict::Stalled {
        viols.push(format!("target `{lbl}` pacing_verdict is `stalled`"));
    }
    viols
}

/// Evaluates raw frame pacer telemetry JSON (accepting Daedalus's verbatim single-object
/// `write_frame_pacer_json` output as well as flat or multi-target `{ "targets": [...] }` / `[...]`)
/// into a deterministic [`McuFramePacerGateReport`] and Markdown summary.
pub fn evaluate_mcu_frame_pacer_gate(
    product: &str,
    raw_json: &[u8],
    ceilings: McuFramePacerCeilings,
) -> Result<(McuFramePacerGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".to_string());
    }
    validate_ceilings(ceilings)?;

    let val: Value = serde_json::from_slice(raw_json)
        .map_err(|e| format!("parsing frame-pacer telemetry JSON: {e}"))?;
    reject_forbidden_min_keys(&val, "")?;

    let (raw_targets, single_obj_mode): (Vec<&Value>, bool) = match &val {
        Value::Array(arr) => (arr.iter().collect(), false),
        Value::Object(map) => {
            if let Some(t) = map.get("targets") {
                let arr = t
                    .as_array()
                    .ok_or_else(|| "`targets` must be a JSON array".to_string())?;
                (arr.iter().collect(), false)
            } else {
                (vec![&val], true)
            }
        }
        _ => {
            return Err(
                "frame-pacer telemetry JSON must be an object, array, or `{ \"targets\": [...] }`"
                    .to_string(),
            );
        }
    };
    if raw_targets.is_empty() {
        return Err("frame-pacer telemetry JSON contains zero targets".to_string());
    }

    let mut rows = Vec::with_capacity(raw_targets.len());
    let mut seen_labels = BTreeSet::new();

    for (idx, tval) in raw_targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        let obj = tval
            .as_object()
            .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
        let label = match obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => s.to_string(),
            None if single_obj_mode => "pacer".to_string(),
            None => {
                return Err(format!("{ctx} missing required non-empty string `label`"));
            }
        };
        if !seen_labels.insert(label.clone()) {
            return Err(format!("duplicate target label `{label}`"));
        }

        let win_obj = match obj.get("window") {
            None => None,
            Some(v) => Some(
                v.as_object()
                    .ok_or_else(|| format!("{ctx}.window must be a JSON object"))?,
            ),
        };

        let nominal_period_us = require_u64(obj, "nominal_period_us", &ctx)?;
        let on_time_frames = require_u64_window_or_top(obj, win_obj, "on_time_frames", &ctx)?;
        let jitter_frames = require_u64_window_or_top(obj, win_obj, "jitter_frames", &ctx)?;
        let single_slip_frames =
            require_u64_window_or_top(obj, win_obj, "single_slip_frames", &ctx)?;
        let double_slip_frames =
            require_u64_window_or_top(obj, win_obj, "double_slip_frames", &ctx)?;
        let severe_slip_frames =
            require_u64_window_or_top(obj, win_obj, "severe_slip_frames", &ctx)?;
        let vsync_timeout_count =
            require_u64_window_or_top(obj, win_obj, "vsync_timeout_count", &ctx)?;
        let underrun_count = require_u64_window_or_top(obj, win_obj, "underrun_count", &ctx)?;
        let frames = if let Some(w) = win_obj
            && let Some(v) = w.get("frames")
        {
            v.as_u64()
                .ok_or_else(|| format!("{ctx}.window.frames must be a non-negative integer"))?
        } else if let Some(v) = obj.get("frames") {
            v.as_u64()
                .ok_or_else(|| format!("{ctx}.frames must be a non-negative integer"))?
        } else {
            on_time_frames
                .saturating_add(jitter_frames)
                .saturating_add(single_slip_frames)
                .saturating_add(double_slip_frames)
                .saturating_add(severe_slip_frames)
        };
        let on_time_permille = require_u64(obj, "on_time_permille", &ctx)?;
        let verdict_raw = obj
            .get("pacing_verdict")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx} missing required string `pacing_verdict`"))?;
        let pacing_verdict = FramePacingVerdict::parse(verdict_raw)?;

        let frame_period_us = parse_window(
            obj.get("frame_period_us")
                .ok_or_else(|| format!("{ctx} missing required object `frame_period_us`"))?,
            &format!("{ctx}.frame_period_us"),
        )?;
        let capture_wait_us = parse_window(
            obj.get("capture_wait_us")
                .ok_or_else(|| format!("{ctx} missing required object `capture_wait_us`"))?,
            &format!("{ctx}.capture_wait_us"),
        )?;
        let display_vsync_us = parse_window(
            obj.get("display_vsync_us")
                .ok_or_else(|| format!("{ctx} missing required object `display_vsync_us`"))?,
            &format!("{ctx}.display_vsync_us"),
        )?;

        let mut row = McuFramePacerRow {
            label,
            nominal_period_us,
            frames,
            on_time_frames,
            jitter_frames,
            single_slip_frames,
            double_slip_frames,
            severe_slip_frames,
            vsync_timeout_count,
            underrun_count,
            on_time_permille,
            pacing_verdict,
            frame_period_us,
            capture_wait_us,
            display_vsync_us,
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

    let mut worst_pacing_verdict = FramePacingVerdict::Locked;
    let mut floor_on_time_permille = u64::MAX;
    let mut total_severe_slip_frames = 0u64;
    let mut total_vsync_timeout_count = 0u64;
    let mut total_underrun_count = 0u64;
    let mut worst_frame_period_p99_us = 0u64;
    let mut worst_frame_period_max_us = 0u64;
    let mut worst_capture_wait_max_us = 0u64;
    let mut worst_display_vsync_max_us = 0u64;
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut all_violations = Vec::new();

    for row in &rows {
        if row.pacing_verdict > worst_pacing_verdict {
            worst_pacing_verdict = row.pacing_verdict;
        }
        floor_on_time_permille = floor_on_time_permille.min(row.on_time_permille);
        total_severe_slip_frames = total_severe_slip_frames.saturating_add(row.severe_slip_frames);
        total_vsync_timeout_count =
            total_vsync_timeout_count.saturating_add(row.vsync_timeout_count);
        total_underrun_count = total_underrun_count.saturating_add(row.underrun_count);
        worst_frame_period_p99_us = worst_frame_period_p99_us.max(row.frame_period_us.p99_us);
        worst_frame_period_max_us = worst_frame_period_max_us.max(row.frame_period_us.max_us);
        worst_capture_wait_max_us = worst_capture_wait_max_us.max(row.capture_wait_us.max_us);
        worst_display_vsync_max_us = worst_display_vsync_max_us.max(row.display_vsync_us.max_us);
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            all_violations.extend(row.violations.iter().cloned());
        }
    }
    if floor_on_time_permille == u64::MAX {
        floor_on_time_permille = 0;
    }

    let pass = all_violations.is_empty();
    let report = McuFramePacerGateReport {
        format: MCU_FRAME_PACER_GATE_FORMAT.to_string(),
        version: MCU_FRAME_PACER_GATE_VERSION,
        product: product.to_string(),
        pass,
        passed: pass,
        verified: pass,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        ceilings,
        worst_pacing_verdict,
        floor_on_time_permille,
        total_severe_slip_frames,
        total_vsync_timeout_count,
        total_underrun_count,
        worst_frame_period_p99_us,
        worst_frame_period_max_us,
        worst_capture_wait_max_us,
        worst_display_vsync_max_us,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_frame_pacer_gate_markdown(&report);
    Ok((report, md))
}

/// Renders [`McuFramePacerGateReport`] as deterministic, zero-`min` Markdown.
pub fn render_mcu_frame_pacer_gate_markdown(report: &McuFramePacerGateReport) -> String {
    let mut out = String::new();
    let badge = if report.pass { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# Camera/Display Frame Pacer Discipline & VSYNC Slip Gate: `{}`",
        report.product
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- **Verdict:** `{badge}` ({}/{} targets passed, worst pacing `{}`, floor on-time `{}`)",
        report.passed_targets,
        report.target_count,
        report.worst_pacing_verdict.as_str(),
        fmt_share_permille_pct(report.floor_on_time_permille)
    );
    let _ = writeln!(
        out,
        "- **Fleet Worst:** frame period p99 `{}` / max `{}`, capture wait max `{}`, display vsync max `{}`, {} severe slips, {} VSYNC timeouts, {} underruns",
        fmt_rtt_compact(report.worst_frame_period_p99_us),
        fmt_rtt_compact(report.worst_frame_period_max_us),
        fmt_rtt_compact(report.worst_capture_wait_max_us),
        fmt_rtt_compact(report.worst_display_vsync_max_us),
        report.total_severe_slip_frames,
        report.total_vsync_timeout_count,
        report.total_underrun_count
    );
    let _ = writeln!(
        out,
        "- **Policy:** required_on_time_permille=`{}` ({}), max_severe_slip_frames=`{}`, max_vsync_timeout_count=`{}`, max_underrun_count=`{}`, max_frame_period_max_us=`{}`",
        report.ceilings.required_on_time_permille,
        fmt_share_permille_pct(report.ceilings.required_on_time_permille),
        report.ceilings.max_severe_slip_frames,
        report.ceilings.max_vsync_timeout_count,
        report.ceilings.max_underrun_count,
        report.ceilings.max_frame_period_max_us
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Verdict | Nominal (us) | On-Time | Buckets (OT / Jit / 1x / 2x / Sev) | Timeouts / Underruns | Frame Period P99 / MAX (us) | Status |"
    );
    let _ = writeln!(out, "| --- | --- | ---: | ---: | --- | ---: | ---: | --- |");
    for row in &report.targets {
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {} | {} | {} / {} / {} / {} / {} | {} / {} | {} / {} | {} |",
            row.label,
            row.pacing_verdict.as_str(),
            row.nominal_period_us,
            fmt_share_permille_pct(row.on_time_permille),
            row.on_time_frames,
            row.jitter_frames,
            row.single_slip_frames,
            row.double_slip_frames,
            row.severe_slip_frames,
            row.vsync_timeout_count,
            row.underrun_count,
            row.frame_period_us.p99_us,
            row.frame_period_us.max_us,
            if row.passed { "PASS" } else { "FAIL" }
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Metric | AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us) | Lifetime MAX (us) |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |"
    );
    for row in &report.targets {
        for (metric, w) in [
            ("frame_period_us", row.frame_period_us),
            ("capture_wait_us", row.capture_wait_us),
            ("display_vsync_us", row.display_vsync_us),
        ] {
            let _ = writeln!(
                out,
                "| `{}` | `{metric}` | {} | {} | {} | {} | {} | {} |",
                row.label, w.avg_us, w.p50_us, w.p90_us, w.p99_us, w.max_us, w.lifetime_max_us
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

/// Independently verifies a serialized `frame-pacer-gate.json` receipt fail-closed
/// against caller-supplied policy ceilings and all pacing/monotonic/zero-`min` invariants.
pub fn verify_mcu_frame_pacer_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuFramePacerCeilings,
) -> Result<McuFramePacerGateVerifyReport, String> {
    validate_ceilings(ceilings)?;
    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing {REPORT_FILE} receipt JSON: {e}"))?;
    reject_forbidden_min_keys(&raw_val, "")?;

    let report: McuFramePacerGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("decoding {REPORT_FILE} receipt: {e}"))?;

    if report.format != MCU_FRAME_PACER_GATE_FORMAT {
        return Err(format!(
            "unexpected receipt format `{}`, expected `{MCU_FRAME_PACER_GATE_FORMAT}`",
            report.format
        ));
    }
    if report.version != MCU_FRAME_PACER_GATE_VERSION {
        return Err(format!(
            "unexpected receipt version {}, expected {MCU_FRAME_PACER_GATE_VERSION}",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("receipt `product` must not be empty".to_string());
    }
    if report.targets.is_empty() {
        return Err("receipt `targets` must not be empty".to_string());
    }
    if report.target_count != report.targets.len() {
        return Err(format!(
            "target_count ({}) does not match targets.len() ({})",
            report.target_count,
            report.targets.len()
        ));
    }
    if !(report.pass && report.passed && report.verified) {
        return Err(format!(
            "frame-pacer gate receipt is not passing: {}",
            report.violations.join("; ")
        ));
    }
    if !report.violations.is_empty() {
        return Err("passing receipt must have empty `violations`".to_string());
    }

    let mut prev_label: Option<&str> = None;
    let mut calc_worst_verdict = FramePacingVerdict::Locked;
    let mut calc_floor_pm = u64::MAX;
    let mut calc_sev = 0u64;
    let mut calc_to = 0u64;
    let mut calc_ur = 0u64;
    let mut calc_fp_p99 = 0u64;
    let mut calc_fp_max = 0u64;
    let mut calc_cw_max = 0u64;
    let mut calc_dv_max = 0u64;
    let mut calc_passed = 0usize;

    for (idx, row) in report.targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        if row.label.trim().is_empty() {
            return Err(format!("{ctx}.label must not be empty"));
        }
        if let Some(prev) = prev_label
            && row.label.as_str() <= prev
        {
            return Err(format!(
                "targets must be strictly sorted by unique label (`{}` after `{prev}`)",
                row.label
            ));
        }
        prev_label = Some(row.label.as_str());

        validate_row_invariants(row, &ctx)?;
        let viols = evaluate_row_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "frame-pacer verification failed: {}",
                viols.join("; ")
            ));
        }
        if !row.passed || !row.violations.is_empty() {
            return Err(format!(
                "{ctx} (`{}`) is marked failed inside passing receipt",
                row.label
            ));
        }

        if row.pacing_verdict > calc_worst_verdict {
            calc_worst_verdict = row.pacing_verdict;
        }
        calc_floor_pm = calc_floor_pm.min(row.on_time_permille);
        calc_sev = calc_sev.saturating_add(row.severe_slip_frames);
        calc_to = calc_to.saturating_add(row.vsync_timeout_count);
        calc_ur = calc_ur.saturating_add(row.underrun_count);
        calc_fp_p99 = calc_fp_p99.max(row.frame_period_us.p99_us);
        calc_fp_max = calc_fp_max.max(row.frame_period_us.max_us);
        calc_cw_max = calc_cw_max.max(row.capture_wait_us.max_us);
        calc_dv_max = calc_dv_max.max(row.display_vsync_us.max_us);
        calc_passed += 1;
    }
    if calc_floor_pm == u64::MAX {
        calc_floor_pm = 0;
    }

    if report.passed_targets != calc_passed || report.failed_targets != 0 {
        return Err(format!(
            "passed_targets/failed_targets ({}/{}) mismatch computed ({calc_passed}/0)",
            report.passed_targets, report.failed_targets
        ));
    }
    if report.worst_pacing_verdict != calc_worst_verdict {
        return Err(format!(
            "worst_pacing_verdict (`{}`) != computed (`{}`)",
            report.worst_pacing_verdict.as_str(),
            calc_worst_verdict.as_str()
        ));
    }
    if report.floor_on_time_permille != calc_floor_pm {
        return Err(format!(
            "floor_on_time_permille ({}) != computed ({calc_floor_pm})",
            report.floor_on_time_permille
        ));
    }
    if report.total_severe_slip_frames != calc_sev {
        return Err(format!(
            "total_severe_slip_frames ({}) != computed ({calc_sev})",
            report.total_severe_slip_frames
        ));
    }
    if report.total_vsync_timeout_count != calc_to {
        return Err(format!(
            "total_vsync_timeout_count ({}) != computed ({calc_to})",
            report.total_vsync_timeout_count
        ));
    }
    if report.total_underrun_count != calc_ur {
        return Err(format!(
            "total_underrun_count ({}) != computed ({calc_ur})",
            report.total_underrun_count
        ));
    }
    if report.worst_frame_period_p99_us != calc_fp_p99 {
        return Err(format!(
            "worst_frame_period_p99_us ({}) != computed ({calc_fp_p99})",
            report.worst_frame_period_p99_us
        ));
    }
    if report.worst_frame_period_max_us != calc_fp_max {
        return Err(format!(
            "worst_frame_period_max_us ({}) != computed ({calc_fp_max})",
            report.worst_frame_period_max_us
        ));
    }
    if report.worst_capture_wait_max_us != calc_cw_max {
        return Err(format!(
            "worst_capture_wait_max_us ({}) != computed ({calc_cw_max})",
            report.worst_capture_wait_max_us
        ));
    }
    if report.worst_display_vsync_max_us != calc_dv_max {
        return Err(format!(
            "worst_display_vsync_max_us ({}) != computed ({calc_dv_max})",
            report.worst_display_vsync_max_us
        ));
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuFramePacerGateVerifyReport {
        format: MCU_FRAME_PACER_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_FRAME_PACER_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: report.product,
        target_count: report.target_count,
        worst_pacing_verdict: report.worst_pacing_verdict,
        floor_on_time_permille: report.floor_on_time_permille,
        total_severe_slip_frames: report.total_severe_slip_frames,
        total_vsync_timeout_count: report.total_vsync_timeout_count,
        total_underrun_count: report.total_underrun_count,
        worst_frame_period_p99_us: report.worst_frame_period_p99_us,
        worst_frame_period_max_us: report.worst_frame_period_max_us,
        worst_capture_wait_max_us: report.worst_capture_wait_max_us,
        worst_display_vsync_max_us: report.worst_display_vsync_max_us,
        ceilings,
        receipt_sha256,
    })
}

/// Evaluates frame pacer discipline telemetry JSON and emits deterministic
/// `frame-pacer-gate.json` (`gaia.mcu-frame-pacer-gate` v1) and `frame-pacer-gate.md`.
#[node(
    id = "gaia.report.mcu-frame-pacer-gate",
    inputs(
        store,
        frame_pacer_json,
        product,
        required_on_time_permille,
        max_severe_slip_frames,
        max_vsync_timeout_count,
        max_underrun_count,
        max_frame_period_max_us,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_frame_pacer_gate(
    store: &str,
    frame_pacer_json: Artifact,
    product: &str,
    required_on_time_permille: i64,
    max_severe_slip_frames: i64,
    max_vsync_timeout_count: i64,
    max_underrun_count: i64,
    max_frame_period_max_us: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    if !(0..=1000).contains(&required_on_time_permille) {
        return Err(fail(
            "`required_on_time_permille` must be in 0..=1000".into(),
        ));
    }
    if max_severe_slip_frames < 0 {
        return Err(fail("`max_severe_slip_frames` must be >= 0".into()));
    }
    if max_vsync_timeout_count < 0 {
        return Err(fail("`max_vsync_timeout_count` must be >= 0".into()));
    }
    if max_underrun_count < 0 {
        return Err(fail("`max_underrun_count` must be >= 0".into()));
    }
    if max_frame_period_max_us < 0 {
        return Err(fail("`max_frame_period_max_us` must be >= 0".into()));
    }
    let ceilings = McuFramePacerCeilings {
        required_on_time_permille: required_on_time_permille as u64,
        max_severe_slip_frames: max_severe_slip_frames as u64,
        max_vsync_timeout_count: max_vsync_timeout_count as u64,
        max_underrun_count: max_underrun_count as u64,
        max_frame_period_max_us: max_frame_period_max_us as u64,
    };

    let in_obj = frame_pacer_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`frame_pacer_json` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("frame_pacer_json", in_obj.digest)
        .config("product", product.trim())
        .config(
            "required_on_time_permille",
            ceilings.required_on_time_permille.to_string(),
        )
        .config(
            "max_severe_slip_frames",
            ceilings.max_severe_slip_frames.to_string(),
        )
        .config(
            "max_vsync_timeout_count",
            ceilings.max_vsync_timeout_count.to_string(),
        )
        .config(
            "max_underrun_count",
            ceilings.max_underrun_count.to_string(),
        )
        .config(
            "max_frame_period_max_us",
            ceilings.max_frame_period_max_us.to_string(),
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
                .map_err(|e| fail(format!("reading frame-pacer telemetry JSON: {e}")))?;
            let (report, md) =
                evaluate_mcu_frame_pacer_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "MCU frame-pacer gate failed for `{}`: {}",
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

/// Fail-closed offline verifier for `frame-pacer-gate.json` (`gaia.mcu-frame-pacer-gate` v1).
#[node(
    id = "gaia.check.mcu-frame-pacer-gate",
    inputs(
        store,
        receipt,
        required_on_time_permille,
        max_severe_slip_frames,
        max_vsync_timeout_count,
        max_underrun_count,
        max_frame_period_max_us
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_frame_pacer_gate(
    store: &str,
    receipt: Artifact,
    required_on_time_permille: i64,
    max_severe_slip_frames: i64,
    max_vsync_timeout_count: i64,
    max_underrun_count: i64,
    max_frame_period_max_us: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    if !(0..=1000).contains(&required_on_time_permille) {
        return Err(fail(
            "`required_on_time_permille` must be in 0..=1000".into(),
        ));
    }
    if max_severe_slip_frames < 0 {
        return Err(fail("`max_severe_slip_frames` must be >= 0".into()));
    }
    if max_vsync_timeout_count < 0 {
        return Err(fail("`max_vsync_timeout_count` must be >= 0".into()));
    }
    if max_underrun_count < 0 {
        return Err(fail("`max_underrun_count` must be >= 0".into()));
    }
    if max_frame_period_max_us < 0 {
        return Err(fail("`max_frame_period_max_us` must be >= 0".into()));
    }
    let ceilings = McuFramePacerCeilings {
        required_on_time_permille: required_on_time_permille as u64,
        max_severe_slip_frames: max_severe_slip_frames as u64,
        max_vsync_timeout_count: max_vsync_timeout_count as u64,
        max_underrun_count: max_underrun_count as u64,
        max_frame_period_max_us: max_frame_period_max_us as u64,
    };

    let in_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", in_obj.digest)
        .config(
            "required_on_time_permille",
            ceilings.required_on_time_permille.to_string(),
        )
        .config(
            "max_severe_slip_frames",
            ceilings.max_severe_slip_frames.to_string(),
        )
        .config(
            "max_vsync_timeout_count",
            ceilings.max_vsync_timeout_count.to_string(),
        )
        .config(
            "max_underrun_count",
            ceilings.max_underrun_count.to_string(),
        )
        .config(
            "max_frame_period_max_us",
            ceilings.max_frame_period_max_us.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let in_file = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let bytes = std::fs::read(&in_file)
                .map_err(|e| fail(format!("reading frame-pacer receipt: {e}")))?;
            let verify = verify_mcu_frame_pacer_gate_bytes(&bytes, ceilings).map_err(fail)?;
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

    fn default_ceilings() -> McuFramePacerCeilings {
        McuFramePacerCeilings {
            required_on_time_permille: 980,
            max_severe_slip_frames: 0,
            max_vsync_timeout_count: 0,
            max_underrun_count: 0,
            max_frame_period_max_us: 40_000,
        }
    }

    fn clean_daedalus_payload() -> Value {
        json!({
            "nominal_period_us": 33_333,
            "margin_us": 2_000,
            "pacing_verdict": "locked",
            "on_time_permille": 1_000,
            "lifetime_on_time_permille": 1_000,
            "window_samples": 120,
            "windows_completed": 1,
            "window": {
                "frames": 120,
                "on_time_frames": 120,
                "jitter_frames": 0,
                "single_slip_frames": 0,
                "double_slip_frames": 0,
                "severe_slip_frames": 0,
                "vsync_timeout_count": 0,
                "underrun_count": 0
            },
            "lifetime": {
                "frames": 120,
                "on_time_frames": 120,
                "jitter_frames": 0,
                "single_slip_frames": 0,
                "double_slip_frames": 0,
                "severe_slip_frames": 0,
                "vsync_timeout_count": 0,
                "underrun_count": 0
            },
            "frame_period_us": {
                "samples": 120,
                "avg_us": 33_340,
                "p50_us": 33_333,
                "p90_us": 33_450,
                "p99_us": 33_600,
                "max_us": 33_800,
                "lifetime_max_us": 34_000
            },
            "capture_wait_us": {
                "samples": 120,
                "avg_us": 2_100,
                "p50_us": 2_050,
                "p90_us": 2_300,
                "p99_us": 2_450,
                "max_us": 2_600,
                "lifetime_max_us": 2_800
            },
            "display_vsync_us": {
                "samples": 120,
                "avg_us": 1_200,
                "p50_us": 1_150,
                "p90_us": 1_350,
                "p99_us": 1_450,
                "max_us": 1_600,
                "lifetime_max_us": 1_700
            }
        })
    }

    #[test]
    fn evaluates_and_verifies_daedalus_frame_pacer_json_reproducibly() {
        let raw = serde_json::to_vec(&clean_daedalus_payload()).expect("serialize clean");
        let (rep_a, md_a) =
            evaluate_mcu_frame_pacer_gate("demo-pacer", &raw, default_ceilings()).expect("eval a");
        let (rep_b, md_b) =
            evaluate_mcu_frame_pacer_gate("demo-pacer", &raw, default_ceilings()).expect("eval b");
        assert_eq!(rep_a, rep_b);
        assert_eq!(md_a, md_b);
        assert!(rep_a.pass && rep_a.passed && rep_a.verified);
        assert_eq!(rep_a.target_count, 1);
        assert_eq!(rep_a.targets[0].label, "pacer");
        assert_eq!(rep_a.worst_pacing_verdict, FramePacingVerdict::Locked);
        assert_eq!(rep_a.floor_on_time_permille, 1_000);
        assert_eq!(rep_a.worst_frame_period_max_us, 33_800);
        assert_eq!(rep_a.worst_capture_wait_max_us, 2_600);
        assert_eq!(rep_a.worst_display_vsync_max_us, 1_600);
        assert!(md_a.contains("`locked`"), "{md_a}");
        assert!(md_a.contains("100.0%"), "{md_a}");

        let bytes = serde_json::to_vec_pretty(&rep_a).expect("serialize receipt");
        let receipt_val: Value = serde_json::from_slice(&bytes).expect("parse receipt");
        reject_forbidden_min_keys(&receipt_val, "").expect("zero min keys");

        let ver =
            verify_mcu_frame_pacer_gate_bytes(&bytes, default_ceilings()).expect("verify receipt");
        assert!(ver.pass && ver.verified);
        assert_eq!(ver.worst_pacing_verdict, FramePacingVerdict::Locked);

        // Also accept flat multi-target JSON sorted deterministically by label.
        let multi = json!({
            "targets": [
                {
                    "label": "cam-b",
                    "nominal_period_us": 16_667,
                    "on_time_frames": 99,
                    "jitter_frames": 1,
                    "single_slip_frames": 0,
                    "double_slip_frames": 0,
                    "severe_slip_frames": 0,
                    "vsync_timeout_count": 0,
                    "underrun_count": 0,
                    "on_time_permille": 990,
                    "pacing_verdict": "jittery",
                    "frame_period_us": { "avg_us": 16_700, "p50_us": 16_667, "p90_us": 16_900, "p99_us": 17_500, "max_us": 19_200 },
                    "capture_wait_us": { "avg_us": 1_100, "p50_us": 1_050, "p90_us": 1_200, "p99_us": 1_300, "max_us": 1_400 },
                    "display_vsync_us": { "avg_us": 900, "p50_us": 880, "p90_us": 950, "p99_us": 1_000, "max_us": 1_100 }
                },
                {
                    "label": "cam-a",
                    "nominal_period_us": 16_667,
                    "on_time_frames": 100,
                    "jitter_frames": 0,
                    "single_slip_frames": 0,
                    "double_slip_frames": 0,
                    "severe_slip_frames": 0,
                    "vsync_timeout_count": 0,
                    "underrun_count": 0,
                    "on_time_permille": 1_000,
                    "pacing_verdict": "locked",
                    "frame_period_us": { "avg_us": 16_670, "p50_us": 16_667, "p90_us": 16_720, "p99_us": 16_800, "max_us": 16_900 },
                    "capture_wait_us": { "avg_us": 1_000, "p50_us": 1_000, "p90_us": 1_100, "p99_us": 1_150, "max_us": 1_200 },
                    "display_vsync_us": { "avg_us": 850, "p50_us": 840, "p90_us": 900, "p99_us": 950, "max_us": 1_000 }
                }
            ]
        });
        let (mrep, _) = evaluate_mcu_frame_pacer_gate(
            "demo-multi",
            &serde_json::to_vec(&multi).expect("serialize multi"),
            default_ceilings(),
        )
        .expect("eval multi");
        assert!(mrep.pass);
        assert_eq!(mrep.targets[0].label, "cam-a");
        assert_eq!(mrep.targets[1].label, "cam-b");
        assert_eq!(mrep.worst_pacing_verdict, FramePacingVerdict::Jittery);
        assert_eq!(mrep.floor_on_time_permille, 990);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_pacing_policy_violations() {
        // 1. Forbidden `min` key rejected.
        let mut bad_min = clean_daedalus_payload();
        bad_min["frame_period_us"]["min_us"] = json!(32_000);
        let err = evaluate_mcu_frame_pacer_gate(
            "demo",
            &serde_json::to_vec(&bad_min).expect("serialize bad_min"),
            default_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Non-monotonic capture_wait_us window rejected.
        let mut bad_mono = clean_daedalus_payload();
        bad_mono["capture_wait_us"]["p99_us"] = json!(2_900);
        let err = evaluate_mcu_frame_pacer_gate(
            "demo",
            &serde_json::to_vec(&bad_mono).expect("serialize bad_mono"),
            default_ceilings(),
        )
        .expect_err("non-monotonic must fail");
        assert!(err.contains("not monotonic"), "{err}");

        // 3. on_time_permille mismatch rejected.
        let mut bad_pm = clean_daedalus_payload();
        bad_pm["on_time_permille"] = json!(995);
        let err = evaluate_mcu_frame_pacer_gate(
            "demo",
            &serde_json::to_vec(&bad_pm).expect("serialize bad_pm"),
            default_ceilings(),
        )
        .expect_err("permille mismatch must fail");
        assert!(
            err.contains("on_time_permille (995) does not match"),
            "{err}"
        );

        // 4. Stalled target with severe slip, VSYNC timeout, underrun, and 150ms period fails all ceilings.
        let mut stalled = clean_daedalus_payload();
        stalled["pacing_verdict"] = json!("stalled");
        stalled["on_time_permille"] = json!(950);
        stalled["window"] = json!({
            "frames": 120,
            "on_time_frames": 114,
            "jitter_frames": 3,
            "single_slip_frames": 1,
            "double_slip_frames": 1,
            "severe_slip_frames": 1,
            "vsync_timeout_count": 1,
            "underrun_count": 2
        });
        stalled["frame_period_us"]["max_us"] = json!(150_000);
        stalled["frame_period_us"]["lifetime_max_us"] = json!(150_000);
        let (rep, _) = evaluate_mcu_frame_pacer_gate(
            "demo",
            &serde_json::to_vec(&stalled).expect("serialize stalled"),
            default_ceilings(),
        )
        .expect("eval stalled");
        assert!(!rep.pass);
        assert_eq!(rep.worst_pacing_verdict, FramePacingVerdict::Stalled);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("on_time_permille"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("severe_slip_frames"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("vsync_timeout_count"))
        );
        assert!(rep.violations.iter().any(|v| v.contains("underrun_count")));
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("frame_period_us.max_us"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("pacing_verdict is `stalled`"))
        );

        // 5. Verifier rejects stricter ceiling even on a passing receipt.
        let (ok_rep, _) = evaluate_mcu_frame_pacer_gate(
            "demo",
            &serde_json::to_vec(&clean_daedalus_payload()).expect("serialize ok"),
            default_ceilings(),
        )
        .expect("eval ok");
        let ok_bytes = serde_json::to_vec(&ok_rep).expect("serialize ok_rep");
        let stricter = McuFramePacerCeilings {
            max_frame_period_max_us: 33_500,
            ..default_ceilings()
        };
        let err = verify_mcu_frame_pacer_gate_bytes(&ok_bytes, stricter)
            .expect_err("stricter ceiling must fail");
        assert!(err.contains("frame_period_us.max_us"), "{err}");
    }
}
