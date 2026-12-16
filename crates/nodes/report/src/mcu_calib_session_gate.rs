//! `gaia.report.mcu-calib-session-gate` & `gaia.check.mcu-calib-session-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe Factory Camera Calibration
//! Coverage & Reprojection Readiness Gate (schemas
//! `gaia.mcu-calib-session-gate` v1 / `gaia.mcu-calib-session-gate-verify` v1).
//!
//! Aligns directly with Daedalus's `#![no_std]` `McuSensorCalibSession` guided
//! 8x6 spatial coverage capture assistant (`grid_mask`, `cells_covered`,
//! `shots_accepted`, 3-bit `scale_mask`, 4-bit `tilt_mask`) and the camera
//! calibration intrinsics solver (`reprojection_rms_mpx`, `reprojection_max_mpx`, `fx_x10`,
//! `fy_x10`, signed `k1_x10000`, `k2_x10000`, `converged`).
//!
//! Fails closed when any target violates:
//! - `grid_mask > 0x0000_FFFF_FFFF_FFFF`, `cells_covered != grid_mask.count_ones()`,
//!   `scale_mask > 0x7`, `tilt_mask > 0xF`, `reprojection_rms_mpx > reprojection_max_mpx`,
//!   or `fx_x10 == 0 || fy_x10 == 0`
//! - `required_cells_covered > 0 && cells_covered < required_cells_covered`
//! - `required_shots > 0 && shots_accepted < required_shots`
//! - `require_all_scales && scale_mask != 0x7`
//! - `require_all_tilts && tilt_mask != 0xF`
//! - `max_reprojection_rms_mpx > 0 && reprojection_rms_mpx > max_reprojection_rms_mpx`
//! - `max_reprojection_max_mpx > 0 && reprojection_max_mpx > max_reprojection_max_mpx`
//! - `require_converged && !converged`
//! - any forbidden `min` / `min_*` / `*_min` key anywhere in the JSON input
//!
//! Emits deterministic, host-path-free, zero-timestamp `calib-session-gate.json`
//! and `calib-session-gate.md`, reproducible byte-for-byte across fresh stores
//! under `PATH=""`.

use crate::mcu_latency_gate::reject_forbidden_min_keys;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const REPORT_NAME: &str = "gaia.report.mcu-calib-session-gate";
const CHECK_NAME: &str = "gaia.check.mcu-calib-session-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "calib-session-gate.json";
const SUMMARY_FILE: &str = "calib-session-gate.md";
const VERIFY_FILE: &str = "calib-session-gate-verify.json";

/// Schema identifier of [`McuCalibSessionGateReport`].
pub const MCU_CALIB_SESSION_GATE_FORMAT: &str = "gaia.mcu-calib-session-gate";
/// Schema version of [`McuCalibSessionGateReport`].
pub const MCU_CALIB_SESSION_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuCalibSessionGateVerifyReport`].
pub const MCU_CALIB_SESSION_GATE_VERIFY_FORMAT: &str = "gaia.mcu-calib-session-gate-verify";
/// Schema version of [`McuCalibSessionGateVerifyReport`].
pub const MCU_CALIB_SESSION_GATE_VERIFY_VERSION: u32 = 1;

/// Total cells in the 8x6 guided calibration grid (`48`).
pub const CALIB_GRID_CELLS: u64 = 48;
/// Maximum valid 48-bit spatial coverage bitmask (`0x0000_FFFF_FFFF_FFFF`).
pub const CALIB_GRID_MASK_MAX: u64 = 0x0000_FFFF_FFFF_FFFF;
/// Full 3-bit scale coverage mask (`far | mid | near` = `0x7`).
pub const CALIB_SCALE_MASK_ALL: u8 = 0x7;
/// Full 4-bit tilt coverage mask (`pitch+ | pitch- | yaw+ | yaw-` = `0xF`).
pub const CALIB_TILT_MASK_ALL: u8 = 0xF;

/// Hard calibration coverage & reprojection ceilings enforced by
/// [`evaluate_mcu_calib_session_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCalibSessionCeilings {
    /// Required floor count of covered 8x6 grid cells (`0..=48`; `0` disables).
    pub required_cells_covered: u64,
    /// Required floor count of accepted calibration shots (`0` disables).
    pub required_shots: u64,
    /// When `true`, every target must cover all 3 scale buckets (`scale_mask == 0x7`).
    pub require_all_scales: bool,
    /// When `true`, every target must cover all 4 tilt quadrants (`tilt_mask == 0xF`).
    pub require_all_tilts: bool,
    /// Hard ceiling on RMS reprojection error in millipixels (`0` disables; e.g. `350` = `0.350px`).
    pub max_reprojection_rms_mpx: u64,
    /// Hard ceiling on max reprojection error in millipixels (`0` disables; e.g. `900` = `0.900px`).
    pub max_reprojection_max_mpx: u64,
    /// When `true`, every target's intrinsics solve must report `converged == true`.
    pub require_converged: bool,
}

/// One evaluated calibration session & intrinsics solve target row, canonically sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCalibSessionRow {
    pub label: String,
    pub grid_mask: u64,
    pub cells_covered: u64,
    pub coverage_permille: u64,
    pub shots_accepted: u64,
    pub scale_mask: u8,
    pub tilt_mask: u8,
    pub reprojection_rms_mpx: u64,
    pub reprojection_max_mpx: u64,
    pub fx_x10: u64,
    pub fy_x10: u64,
    pub k1_x10000: i64,
    pub k2_x10000: i64,
    pub converged: bool,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic Factory Camera Calibration Coverage & Reprojection Readiness
/// Gate report (`calib-session-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCalibSessionGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub converged_targets: usize,
    pub unconverged_targets: usize,
    pub ceilings: McuCalibSessionCeilings,
    pub floor_cells_covered: u64,
    pub floor_shots_accepted: u64,
    pub worst_reprojection_rms_mpx: u64,
    pub worst_reprojection_max_mpx: u64,
    pub common_scale_mask: u8,
    pub common_tilt_mask: u8,
    pub targets: Vec<McuCalibSessionRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`calib-session-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCalibSessionGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub converged_targets: usize,
    pub unconverged_targets: usize,
    pub floor_cells_covered: u64,
    pub floor_shots_accepted: u64,
    pub worst_reprojection_rms_mpx: u64,
    pub worst_reprojection_max_mpx: u64,
    pub common_scale_mask: u8,
    pub common_tilt_mask: u8,
    pub ceilings: McuCalibSessionCeilings,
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
pub fn reject_calib_session_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` calib-session metric key `{loc}`: `min` metrics are prohibited"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_calib_session_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let child = format!("{path}[{i}]");
                reject_calib_session_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Computes integer floor grid coverage ratio in permille (`cells_covered * 1000 / 48`).
pub fn compute_coverage_permille(cells_covered: u64) -> u64 {
    (cells_covered.saturating_mul(1000)) / CALIB_GRID_CELLS
}

/// Formats a 48-bit 8x6 spatial coverage mask as lowercase 12-digit hex (`0x...`).
pub fn fmt_grid_mask_hex(mask: u64) -> String {
    format!("0x{mask:012x}")
}

/// Formats millipixels as decimal pixels with 3 decimal places (e.g. `185` -> `"0.185px"`).
pub fn fmt_reproj_mpx_3dp(mpx: u64) -> String {
    format!("{}.{:03}px", mpx / 1000, mpx % 1000)
}

/// Formats tenths of focal-length pixels with 1 decimal place (e.g. `6125` -> `"612.5"`).
pub fn fmt_focal_x10_1dp(fx_x10: u64) -> String {
    format!("{}.{}", fx_x10 / 10, fx_x10 % 10)
}

/// Formats signed `k * 10000` radial distortion with 4 decimal places (e.g. `-2150` -> `"-0.2150"`).
pub fn fmt_dist_x10000_4dp(k_x10000: i64) -> String {
    let neg = k_x10000 < 0;
    let abs = k_x10000.unsigned_abs();
    if neg {
        format!("-{}.{:04}", abs / 10_000, abs % 10_000)
    } else {
        format!("+{}.{:04}", abs / 10_000, abs % 10_000)
    }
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

fn validate_ceilings(ceilings: McuCalibSessionCeilings) -> Result<(), String> {
    if ceilings.required_cells_covered > CALIB_GRID_CELLS {
        return Err(format!(
            "`required_cells_covered` ({}) exceeds 8x6 grid capacity ({CALIB_GRID_CELLS})",
            ceilings.required_cells_covered
        ));
    }
    Ok(())
}

fn validate_row_invariants(row: &McuCalibSessionRow, ctx: &str) -> Result<(), String> {
    if row.grid_mask > CALIB_GRID_MASK_MAX {
        return Err(format!(
            "{ctx}.grid_mask ({}) exceeds 48-bit 8x6 mask ceiling ({})",
            fmt_grid_mask_hex(row.grid_mask),
            fmt_grid_mask_hex(CALIB_GRID_MASK_MAX)
        ));
    }
    let popcount = u64::from(row.grid_mask.count_ones());
    if row.cells_covered != popcount {
        return Err(format!(
            "{ctx}.cells_covered ({}) does not match grid_mask popcount ({popcount})",
            row.cells_covered
        ));
    }
    if row.scale_mask > CALIB_SCALE_MASK_ALL {
        return Err(format!(
            "{ctx}.scale_mask (0x{:x}) exceeds 3-bit ceiling (0x7)",
            row.scale_mask
        ));
    }
    if row.tilt_mask > CALIB_TILT_MASK_ALL {
        return Err(format!(
            "{ctx}.tilt_mask (0x{:x}) exceeds 4-bit ceiling (0xf)",
            row.tilt_mask
        ));
    }
    if row.reprojection_rms_mpx > row.reprojection_max_mpx {
        return Err(format!(
            "{ctx}.reprojection_rms_mpx ({}) exceeds reprojection_max_mpx ({})",
            row.reprojection_rms_mpx, row.reprojection_max_mpx
        ));
    }
    if row.fx_x10 == 0 || row.fy_x10 == 0 {
        return Err(format!(
            "{ctx} focal lengths fx_x10 ({}) and fy_x10 ({}) must be > 0",
            row.fx_x10, row.fy_x10
        ));
    }
    Ok(())
}

fn evaluate_row_violations(
    row: &McuCalibSessionRow,
    ceilings: McuCalibSessionCeilings,
) -> Vec<String> {
    let mut v = Vec::new();
    if ceilings.required_cells_covered > 0 && row.cells_covered < ceilings.required_cells_covered {
        v.push(format!(
            "target `{}` cells_covered ({}/48) below required_cells_covered ({})",
            row.label, row.cells_covered, ceilings.required_cells_covered
        ));
    }
    if ceilings.required_shots > 0 && row.shots_accepted < ceilings.required_shots {
        v.push(format!(
            "target `{}` shots_accepted ({}) below required_shots ({})",
            row.label, row.shots_accepted, ceilings.required_shots
        ));
    }
    if ceilings.require_all_scales && row.scale_mask != CALIB_SCALE_MASK_ALL {
        v.push(format!(
            "target `{}` scale_mask 0x{:x} missing required scale buckets (expected 0x7)",
            row.label, row.scale_mask
        ));
    }
    if ceilings.require_all_tilts && row.tilt_mask != CALIB_TILT_MASK_ALL {
        v.push(format!(
            "target `{}` tilt_mask 0x{:x} missing required tilt quadrants (expected 0xf)",
            row.label, row.tilt_mask
        ));
    }
    if ceilings.max_reprojection_rms_mpx > 0
        && row.reprojection_rms_mpx > ceilings.max_reprojection_rms_mpx
    {
        v.push(format!(
            "target `{}` reprojection_rms {} exceeds ceiling {}",
            row.label,
            fmt_reproj_mpx_3dp(row.reprojection_rms_mpx),
            fmt_reproj_mpx_3dp(ceilings.max_reprojection_rms_mpx)
        ));
    }
    if ceilings.max_reprojection_max_mpx > 0
        && row.reprojection_max_mpx > ceilings.max_reprojection_max_mpx
    {
        v.push(format!(
            "target `{}` reprojection_max {} exceeds ceiling {}",
            row.label,
            fmt_reproj_mpx_3dp(row.reprojection_max_mpx),
            fmt_reproj_mpx_3dp(ceilings.max_reprojection_max_mpx)
        ));
    }
    if ceilings.require_converged && !row.converged {
        v.push(format!(
            "target `{}` intrinsics solver did not converge (converged=false)",
            row.label
        ));
    }
    v
}

/// Evaluates raw lens-calibration session & intrinsics solve telemetry JSON into
/// a deterministic [`McuCalibSessionGateReport`] and Markdown summary.
pub fn evaluate_mcu_calib_session_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuCalibSessionCeilings,
) -> Result<(McuCalibSessionGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }
    validate_ceilings(ceilings)?;

    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing calib-session input JSON: {e}"))?;
    reject_calib_session_forbidden_min_keys(&val, "")?;

    let raw_targets: Vec<&Value> = if let Some(arr) = val.get("targets").and_then(Value::as_array) {
        arr.iter().collect()
    } else if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if val.is_object() {
        vec![&val]
    } else {
        return Err(
            "calib-session JSON must be an object with `targets`, a target object, or an array of targets"
                .into(),
        );
    };
    if raw_targets.is_empty() {
        return Err("calib-session JSON must contain at least one target".into());
    }

    let mut seen_labels = BTreeSet::new();
    let mut rows = Vec::with_capacity(raw_targets.len());

    for (idx, item) in raw_targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        let obj = item
            .as_object()
            .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
        let label = obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{ctx} missing required non-empty string `label`"))?
            .to_string();
        if !seen_labels.insert(label.clone()) {
            return Err(format!("duplicate target label `{label}`"));
        }

        let grid_mask = parse_u64_or_hex(
            obj.get("grid_mask")
                .ok_or_else(|| format!("{ctx} missing required field `grid_mask`"))?,
            &format!("{ctx}.grid_mask"),
        )?;
        let cells_covered = require_u64(obj, "cells_covered", &ctx)?;
        let shots_accepted = require_u64(obj, "shots_accepted", &ctx)?;
        let scale_mask_u64 = parse_u64_or_hex(
            obj.get("scale_mask")
                .ok_or_else(|| format!("{ctx} missing required field `scale_mask`"))?,
            &format!("{ctx}.scale_mask"),
        )?;
        let scale_mask = u8::try_from(scale_mask_u64)
            .map_err(|_| format!("{ctx}.scale_mask ({scale_mask_u64}) exceeds 0x7"))?;
        let tilt_mask_u64 = parse_u64_or_hex(
            obj.get("tilt_mask")
                .ok_or_else(|| format!("{ctx} missing required field `tilt_mask`"))?,
            &format!("{ctx}.tilt_mask"),
        )?;
        let tilt_mask = u8::try_from(tilt_mask_u64)
            .map_err(|_| format!("{ctx}.tilt_mask ({tilt_mask_u64}) exceeds 0xf"))?;
        let reprojection_rms_mpx = require_u64(obj, "reprojection_rms_mpx", &ctx)?;
        let reprojection_max_mpx = require_u64(obj, "reprojection_max_mpx", &ctx)?;
        let fx_x10 = require_u64(obj, "fx_x10", &ctx)?;
        let fy_x10 = require_u64(obj, "fy_x10", &ctx)?;
        let k1_x10000 = require_i64(obj, "k1_x10000", &ctx)?;
        let k2_x10000 = require_i64(obj, "k2_x10000", &ctx)?;
        let converged = obj
            .get("converged")
            .and_then(Value::as_bool)
            .ok_or_else(|| format!("{ctx} missing required boolean `converged`"))?;

        let mut row = McuCalibSessionRow {
            label,
            grid_mask,
            cells_covered,
            coverage_permille: compute_coverage_permille(cells_covered),
            shots_accepted,
            scale_mask,
            tilt_mask,
            reprojection_rms_mpx,
            reprojection_max_mpx,
            fx_x10,
            fy_x10,
            k1_x10000,
            k2_x10000,
            converged,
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

    let mut floor_cells_covered = u64::MAX;
    let mut floor_shots_accepted = u64::MAX;
    let mut worst_reprojection_rms_mpx = 0u64;
    let mut worst_reprojection_max_mpx = 0u64;
    let mut common_scale_mask = CALIB_SCALE_MASK_ALL;
    let mut common_tilt_mask = CALIB_TILT_MASK_ALL;
    let mut converged_targets = 0usize;
    let mut unconverged_targets = 0usize;
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut all_violations = Vec::new();

    for row in &rows {
        floor_cells_covered = floor_cells_covered.min(row.cells_covered);
        floor_shots_accepted = floor_shots_accepted.min(row.shots_accepted);
        worst_reprojection_rms_mpx = worst_reprojection_rms_mpx.max(row.reprojection_rms_mpx);
        worst_reprojection_max_mpx = worst_reprojection_max_mpx.max(row.reprojection_max_mpx);
        common_scale_mask &= row.scale_mask;
        common_tilt_mask &= row.tilt_mask;
        if row.converged {
            converged_targets += 1;
        } else {
            unconverged_targets += 1;
        }
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            all_violations.extend(row.violations.iter().cloned());
        }
    }

    let ok = failed_targets == 0 && all_violations.is_empty();
    let report = McuCalibSessionGateReport {
        format: MCU_CALIB_SESSION_GATE_FORMAT.into(),
        version: MCU_CALIB_SESSION_GATE_VERSION,
        product: product.to_string(),
        pass: ok,
        passed: ok,
        verified: ok,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        converged_targets,
        unconverged_targets,
        ceilings,
        floor_cells_covered,
        floor_shots_accepted,
        worst_reprojection_rms_mpx,
        worst_reprojection_max_mpx,
        common_scale_mask,
        common_tilt_mask,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_calib_session_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic, zero-timestamp Markdown summary of
/// [`McuCalibSessionGateReport`].
pub fn render_mcu_calib_session_gate_markdown(report: &McuCalibSessionGateReport) -> String {
    let mut out = String::new();
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# MCU Camera Calibration Coverage & Reprojection Readiness Gate: {verdict}"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "- Product: `{}`", report.product);
    let _ = writeln!(
        out,
        "- Targets: `{}/{}` passed (`{}/{}` converged)",
        report.passed_targets, report.target_count, report.converged_targets, report.target_count
    );
    let _ = writeln!(
        out,
        "- Coverage & Reprojection: floor `{}/48` cells, floor `{}` shots, scales `0x{:x}`, tilts `0x{:x}`, worst RMS `{}`, worst MAX `{}`",
        report.floor_cells_covered,
        report.floor_shots_accepted,
        report.common_scale_mask,
        report.common_tilt_mask,
        fmt_reproj_mpx_3dp(report.worst_reprojection_rms_mpx),
        fmt_reproj_mpx_3dp(report.worst_reprojection_max_mpx)
    );
    let _ = writeln!(
        out,
        "- Ceilings: required_cells `{}/48`, required_shots `{}`, require_all_scales `{}`, require_all_tilts `{}`, max_rms `{}`, max_reproj `{}`, require_converged `{}`",
        report.ceilings.required_cells_covered,
        report.ceilings.required_shots,
        report.ceilings.require_all_scales,
        report.ceilings.require_all_tilts,
        fmt_reproj_mpx_3dp(report.ceilings.max_reprojection_rms_mpx),
        fmt_reproj_mpx_3dp(report.ceilings.max_reprojection_max_mpx),
        report.ceilings.require_converged
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Cells | Shots | Scale | Tilt | RMS | MAX | fx / fy | k1 / k2 | Conv | Status |"
    );
    let _ = writeln!(out, "|---|---:|---:|---|---|---:|---:|---|---|---|");
    for row in &report.targets {
        let status = if row.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | `{}/48` | `{}` | `0x{:x}` | `0x{:x}` | `{}` | `{}` | `{}/{}` | `{}/{}` | `{}` | **{}** |",
            row.label,
            row.cells_covered,
            row.shots_accepted,
            row.scale_mask,
            row.tilt_mask,
            fmt_reproj_mpx_3dp(row.reprojection_rms_mpx),
            fmt_reproj_mpx_3dp(row.reprojection_max_mpx),
            fmt_focal_x10_1dp(row.fx_x10),
            fmt_focal_x10_1dp(row.fy_x10),
            fmt_dist_x10000_4dp(row.k1_x10000),
            fmt_dist_x10000_4dp(row.k2_x10000),
            row.converged,
            status
        );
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

/// Fail-closed offline verifier for `calib-session-gate.json`.
pub fn verify_mcu_calib_session_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuCalibSessionCeilings,
) -> Result<McuCalibSessionGateVerifyReport, String> {
    validate_ceilings(ceilings)?;

    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing calib-session gate receipt JSON: {e}"))?;
    reject_calib_session_forbidden_min_keys(&raw_val, "")?;

    let rep: McuCalibSessionGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("decoding calib-session gate receipt: {e}"))?;

    if rep.format != MCU_CALIB_SESSION_GATE_FORMAT {
        return Err(format!(
            "unexpected receipt format `{}` (expected `{MCU_CALIB_SESSION_GATE_FORMAT}`)",
            rep.format
        ));
    }
    if rep.version != MCU_CALIB_SESSION_GATE_VERSION {
        return Err(format!(
            "unsupported receipt version {} (expected {MCU_CALIB_SESSION_GATE_VERSION})",
            rep.version
        ));
    }
    if rep.product.trim().is_empty() {
        return Err("receipt `product` must not be empty".into());
    }
    if rep.targets.is_empty() {
        return Err("receipt must contain at least one target".into());
    }
    if rep.target_count != rep.targets.len() {
        return Err(format!(
            "receipt target_count ({}) does not match targets.len() ({})",
            rep.target_count,
            rep.targets.len()
        ));
    }
    if rep.passed_targets + rep.failed_targets != rep.target_count {
        return Err(format!(
            "receipt passed_targets ({}) + failed_targets ({}) != target_count ({})",
            rep.passed_targets, rep.failed_targets, rep.target_count
        ));
    }
    if !rep.pass || !rep.passed || !rep.verified {
        return Err(format!(
            "calib-session gate receipt did not pass (pass={}, passed={}, verified={})",
            rep.pass, rep.passed, rep.verified
        ));
    }
    if !rep.violations.is_empty() || rep.failed_targets != 0 {
        return Err(format!(
            "calib-session gate receipt has {} failed target(s) / {} violation(s)",
            rep.failed_targets,
            rep.violations.len()
        ));
    }

    let mut prev_label: Option<&str> = None;
    let mut floor_cells_covered = u64::MAX;
    let mut floor_shots_accepted = u64::MAX;
    let mut worst_reprojection_rms_mpx = 0u64;
    let mut worst_reprojection_max_mpx = 0u64;
    let mut common_scale_mask = CALIB_SCALE_MASK_ALL;
    let mut common_tilt_mask = CALIB_TILT_MASK_ALL;
    let mut converged_targets = 0usize;
    let mut unconverged_targets = 0usize;

    for row in &rep.targets {
        if row.label.trim().is_empty() {
            return Err("receipt contains empty target label".into());
        }
        if let Some(prev) = prev_label
            && row.label.as_str() <= prev
        {
            return Err(format!(
                "receipt targets are not strictly sorted/unique (`{}` after `{prev}`)",
                row.label
            ));
        }
        prev_label = Some(&row.label);

        if !row.passed || !row.violations.is_empty() {
            return Err(format!(
                "receipt target `{}` did not pass (passed={}, violations={})",
                row.label,
                row.passed,
                row.violations.len()
            ));
        }
        let rctx = format!("receipt target `{}`", row.label);
        validate_row_invariants(row, &rctx)?;

        let expected_cov = compute_coverage_permille(row.cells_covered);
        if row.coverage_permille != expected_cov {
            return Err(format!(
                "{rctx} coverage_permille ({}) does not match computed ({expected_cov})",
                row.coverage_permille
            ));
        }

        let viols = evaluate_row_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "calib-session gate ceiling check failed: {}",
                viols.join("; ")
            ));
        }

        floor_cells_covered = floor_cells_covered.min(row.cells_covered);
        floor_shots_accepted = floor_shots_accepted.min(row.shots_accepted);
        worst_reprojection_rms_mpx = worst_reprojection_rms_mpx.max(row.reprojection_rms_mpx);
        worst_reprojection_max_mpx = worst_reprojection_max_mpx.max(row.reprojection_max_mpx);
        common_scale_mask &= row.scale_mask;
        common_tilt_mask &= row.tilt_mask;
        if row.converged {
            converged_targets += 1;
        } else {
            unconverged_targets += 1;
        }
    }

    if rep.floor_cells_covered != floor_cells_covered
        || rep.floor_shots_accepted != floor_shots_accepted
        || rep.worst_reprojection_rms_mpx != worst_reprojection_rms_mpx
        || rep.worst_reprojection_max_mpx != worst_reprojection_max_mpx
        || rep.common_scale_mask != common_scale_mask
        || rep.common_tilt_mask != common_tilt_mask
        || rep.converged_targets != converged_targets
        || rep.unconverged_targets != unconverged_targets
    {
        return Err("calib-session gate receipt summary fields do not match target rows".into());
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuCalibSessionGateVerifyReport {
        format: MCU_CALIB_SESSION_GATE_VERIFY_FORMAT.into(),
        version: MCU_CALIB_SESSION_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: rep.product,
        target_count: rep.target_count,
        converged_targets,
        unconverged_targets,
        floor_cells_covered,
        floor_shots_accepted,
        worst_reprojection_rms_mpx,
        worst_reprojection_max_mpx,
        common_scale_mask,
        common_tilt_mask,
        ceilings,
        receipt_sha256,
    })
}

/// Evaluates factory camera calibration session & intrinsics solve JSON and emits
/// deterministic `calib-session-gate.json` (`gaia.mcu-calib-session-gate` v1)
/// + `calib-session-gate.md`.
#[node(
    id = "gaia.report.mcu-calib-session-gate",
    inputs(
        store,
        calib_session_json,
        product,
        required_cells_covered,
        required_shots,
        require_all_scales,
        require_all_tilts,
        max_reprojection_rms_mpx,
        max_reprojection_max_mpx,
        require_converged,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_calib_session_gate(
    store: &str,
    calib_session_json: Artifact,
    product: &str,
    required_cells_covered: i64,
    required_shots: i64,
    require_all_scales: bool,
    require_all_tilts: bool,
    max_reprojection_rms_mpx: i64,
    max_reprojection_max_mpx: i64,
    require_converged: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let in_obj = calib_session_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`calib_session_json` artifact is not in the store".into()))?;
    let ceilings = McuCalibSessionCeilings {
        required_cells_covered: u64::try_from(required_cells_covered)
            .map_err(|_| fail("`required_cells_covered` must be >= 0".into()))?,
        required_shots: u64::try_from(required_shots)
            .map_err(|_| fail("`required_shots` must be >= 0".into()))?,
        require_all_scales,
        require_all_tilts,
        max_reprojection_rms_mpx: u64::try_from(max_reprojection_rms_mpx)
            .map_err(|_| fail("`max_reprojection_rms_mpx` must be >= 0".into()))?,
        max_reprojection_max_mpx: u64::try_from(max_reprojection_max_mpx)
            .map_err(|_| fail("`max_reprojection_max_mpx` must be >= 0".into()))?,
        require_converged,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("calib_session_json", in_obj.digest)
        .config("product", product.trim())
        .config(
            "required_cells_covered",
            ceilings.required_cells_covered.to_string(),
        )
        .config("required_shots", ceilings.required_shots.to_string())
        .config("require_all_scales", require_all_scales.to_string())
        .config("require_all_tilts", require_all_tilts.to_string())
        .config(
            "max_reprojection_rms_mpx",
            ceilings.max_reprojection_rms_mpx.to_string(),
        )
        .config(
            "max_reprojection_max_mpx",
            ceilings.max_reprojection_max_mpx.to_string(),
        )
        .config("require_converged", require_converged.to_string())
        .config("fail_on_violation", fail_on_violation.to_string())
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let input_file = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let raw = std::fs::read(&input_file)
                .map_err(|e| fail(format!("reading calib_session_json: {e}")))?;
            let (report, md) =
                evaluate_mcu_calib_session_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "calib-session gate failed for `{}`: {}",
                    report.product,
                    report.violations.join("; ")
                )));
            }
            let json_bytes = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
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
            kind: ArtifactKind::parse("report"),
            object: made.outputs["summary"].into(),
        },
    ))
}

/// Fail-closed offline verifier for `calib-session-gate.json`
/// (`gaia.mcu-calib-session-gate-verify` v1).
#[node(
    id = "gaia.check.mcu-calib-session-gate",
    inputs(
        store,
        receipt,
        required_cells_covered,
        required_shots,
        require_all_scales,
        require_all_tilts,
        max_reprojection_rms_mpx,
        max_reprojection_max_mpx,
        require_converged
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_calib_session_gate(
    store: &str,
    receipt: Artifact,
    required_cells_covered: i64,
    required_shots: i64,
    require_all_scales: bool,
    require_all_tilts: bool,
    max_reprojection_rms_mpx: i64,
    max_reprojection_max_mpx: i64,
    require_converged: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let in_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;
    let ceilings = McuCalibSessionCeilings {
        required_cells_covered: u64::try_from(required_cells_covered)
            .map_err(|_| fail("`required_cells_covered` must be >= 0".into()))?,
        required_shots: u64::try_from(required_shots)
            .map_err(|_| fail("`required_shots` must be >= 0".into()))?,
        require_all_scales,
        require_all_tilts,
        max_reprojection_rms_mpx: u64::try_from(max_reprojection_rms_mpx)
            .map_err(|_| fail("`max_reprojection_rms_mpx` must be >= 0".into()))?,
        max_reprojection_max_mpx: u64::try_from(max_reprojection_max_mpx)
            .map_err(|_| fail("`max_reprojection_max_mpx` must be >= 0".into()))?,
        require_converged,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", in_obj.digest)
        .config(
            "required_cells_covered",
            ceilings.required_cells_covered.to_string(),
        )
        .config("required_shots", ceilings.required_shots.to_string())
        .config("require_all_scales", require_all_scales.to_string())
        .config("require_all_tilts", require_all_tilts.to_string())
        .config(
            "max_reprojection_rms_mpx",
            ceilings.max_reprojection_rms_mpx.to_string(),
        )
        .config(
            "max_reprojection_max_mpx",
            ceilings.max_reprojection_max_mpx.to_string(),
        )
        .config("require_converged", require_converged.to_string())
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let receipt_file = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let raw =
                std::fs::read(&receipt_file).map_err(|e| fail(format!("reading receipt: {e}")))?;
            let verified = verify_mcu_calib_session_gate_bytes(&raw, ceilings).map_err(fail)?;
            let json_bytes = serde_json::to_vec_pretty(&verified)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            write_file_0644(&work.dir().join(VERIFY_FILE), &json_bytes).map_err(fail)?;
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

    fn default_ceilings() -> McuCalibSessionCeilings {
        McuCalibSessionCeilings {
            required_cells_covered: 24,
            required_shots: 24,
            require_all_scales: true,
            require_all_tilts: true,
            max_reprojection_rms_mpx: 350,
            max_reprojection_max_mpx: 900,
            require_converged: true,
        }
    }

    #[test]
    fn evaluates_and_verifies_calib_session_gate_reproducibly_with_int_and_hex_masks() {
        // 0x0000_0fff_ffff_ffff = 44 bits set; 0x0000_00ff_ffff_ffff = 40 bits set.
        let input_a = br#"{
  "targets": [
    {
      "label": "cam-b",
      "grid_mask": "0x0000ffffffff",
      "cells_covered": 32,
      "shots_accepted": 30,
      "scale_mask": "0x7",
      "tilt_mask": "0xf",
      "reprojection_rms_mpx": 210,
      "reprojection_max_mpx": 540,
      "fx_x10": 6125,
      "fy_x10": 6118,
      "k1_x10000": -2150,
      "k2_x10000": 420,
      "converged": true
    },
    {
      "label": "cam-a",
      "grid_mask": 17592186044415,
      "cells_covered": 44,
      "shots_accepted": 40,
      "scale_mask": 7,
      "tilt_mask": 15,
      "reprojection_rms_mpx": 165,
      "reprojection_max_mpx": 410,
      "fx_x10": 6100,
      "fy_x10": 6095,
      "k1_x10000": -1980,
      "k2_x10000": 380,
      "converged": true
    }
  ]
}"#;
        let input_b = br#"{
  "targets": [
    {
      "label": "cam-a",
      "grid_mask": "0x0fffffffffff",
      "cells_covered": 44,
      "shots_accepted": 40,
      "scale_mask": 7,
      "tilt_mask": 15,
      "reprojection_rms_mpx": 165,
      "reprojection_max_mpx": 410,
      "fx_x10": 6100,
      "fy_x10": 6095,
      "k1_x10000": -1980,
      "k2_x10000": 380,
      "converged": true
    },
    {
      "label": "cam-b",
      "grid_mask": 4294967295,
      "cells_covered": 32,
      "shots_accepted": 30,
      "scale_mask": 7,
      "tilt_mask": 15,
      "reprojection_rms_mpx": 210,
      "reprojection_max_mpx": 540,
      "fx_x10": 6125,
      "fy_x10": 6118,
      "k1_x10000": -2150,
      "k2_x10000": 420,
      "converged": true
    }
  ]
}"#;

        let ceilings = default_ceilings();
        let (rep_a, md_a) =
            evaluate_mcu_calib_session_gate("demo-product", input_a, ceilings).expect("eval A");
        let (rep_b, md_b) =
            evaluate_mcu_calib_session_gate("demo-product", input_b, ceilings).expect("eval B");
        assert_eq!(rep_a, rep_b);
        assert_eq!(md_a, md_b);
        assert!(rep_a.pass && rep_a.passed && rep_a.verified);
        assert_eq!(rep_a.target_count, 2);
        assert_eq!(rep_a.converged_targets, 2);
        assert_eq!(rep_a.floor_cells_covered, 32);
        assert_eq!(rep_a.floor_shots_accepted, 30);
        assert_eq!(rep_a.worst_reprojection_rms_mpx, 210);
        assert_eq!(rep_a.worst_reprojection_max_mpx, 540);
        assert_eq!(rep_a.common_scale_mask, 0x7);
        assert_eq!(rep_a.common_tilt_mask, 0xf);

        let bytes = serde_json::to_vec_pretty(&rep_a).expect("serialize");
        let text = String::from_utf8(bytes.clone()).expect("utf8");
        assert!(!text.contains("\"min\""));
        assert!(!text.contains("min_"));
        assert!(!text.contains("_min"));

        let verified = verify_mcu_calib_session_gate_bytes(&bytes, ceilings).expect("verify");
        assert!(verified.pass && verified.verified);
        assert_eq!(verified.floor_cells_covered, 32);
        assert_eq!(verified.worst_reprojection_rms_mpx, 210);

        // Stricter ceiling must fail offline verification.
        let strict = McuCalibSessionCeilings {
            max_reprojection_rms_mpx: 200,
            ..ceilings
        };
        let err = verify_mcu_calib_session_gate_bytes(&bytes, strict)
            .expect_err("strict rms ceiling error");
        assert!(err.contains("reprojection_rms"), "unexpected err: {err}");

        // Tampered summary field must fail offline verification.
        let mut tampered: Value = serde_json::from_slice(&bytes).expect("parse");
        tampered["floor_cells_covered"] = Value::from(48);
        let tampered_bytes = serde_json::to_vec(&tampered).expect("ser");
        let err = verify_mcu_calib_session_gate_bytes(&tampered_bytes, ceilings)
            .expect_err("tampered summary error");
        assert!(err.contains("summary fields do not match"), "err: {err}");
    }

    #[test]
    fn fails_closed_on_min_keys_popcount_mismatch_48bit_overflow_rms_gt_max_and_policy_violations()
    {
        let ceilings = default_ceilings();

        // Forbidden `min` key
        let with_min = br#"{
  "targets": [{
    "label": "cam-a",
    "grid_mask": 4294967295,
    "cells_covered": 32,
    "shots_accepted": 30,
    "scale_mask": 7,
    "tilt_mask": 15,
    "reprojection_rms_mpx": 200,
    "reprojection_max_mpx": 450,
    "fx_x10": 6100,
    "fy_x10": 6100,
    "k1_x10000": -2000,
    "k2_x10000": 350,
    "converged": true,
    "reproj_min": 50
  }]
}"#;
        let err = evaluate_mcu_calib_session_gate("demo", with_min, ceilings)
            .expect_err("forbidden min key error");
        assert!(err.contains("forbidden `min`"), "unexpected err: {err}");

        // grid_mask > 48-bit ceiling
        let mask_overflow = br#"{
  "targets": [{
    "label": "cam-a",
    "grid_mask": "0x0001000000000000",
    "cells_covered": 1,
    "shots_accepted": 30,
    "scale_mask": 7,
    "tilt_mask": 15,
    "reprojection_rms_mpx": 200,
    "reprojection_max_mpx": 450,
    "fx_x10": 6100,
    "fy_x10": 6100,
    "k1_x10000": -2000,
    "k2_x10000": 350,
    "converged": true
  }]
}"#;
        let err = evaluate_mcu_calib_session_gate("demo", mask_overflow, ceilings)
            .expect_err("48-bit mask overflow error");
        assert!(err.contains("exceeds 48-bit"), "unexpected err: {err}");

        // cells_covered != popcount(grid_mask)
        let bad_pop = br#"{
  "targets": [{
    "label": "cam-a",
    "grid_mask": 4294967295,
    "cells_covered": 31,
    "shots_accepted": 30,
    "scale_mask": 7,
    "tilt_mask": 15,
    "reprojection_rms_mpx": 200,
    "reprojection_max_mpx": 450,
    "fx_x10": 6100,
    "fy_x10": 6100,
    "k1_x10000": -2000,
    "k2_x10000": 350,
    "converged": true
  }]
}"#;
        let err = evaluate_mcu_calib_session_gate("demo", bad_pop, ceilings)
            .expect_err("popcount mismatch error");
        assert!(err.contains("popcount (32)"), "unexpected err: {err}");

        // reprojection_rms_mpx > reprojection_max_mpx
        let bad_rms = br#"{
  "targets": [{
    "label": "cam-a",
    "grid_mask": 4294967295,
    "cells_covered": 32,
    "shots_accepted": 30,
    "scale_mask": 7,
    "tilt_mask": 15,
    "reprojection_rms_mpx": 500,
    "reprojection_max_mpx": 450,
    "fx_x10": 6100,
    "fy_x10": 6100,
    "k1_x10000": -2000,
    "k2_x10000": 350,
    "converged": true
  }]
}"#;
        let err = evaluate_mcu_calib_session_gate("demo", bad_rms, ceilings)
            .expect_err("rms > max error");
        assert!(
            err.contains("exceeds reprojection_max_mpx"),
            "unexpected err: {err}"
        );

        // All 7 policy violations triggered at once
        let violating = br#"{
  "targets": [{
    "label": "cam-bad",
    "grid_mask": 65535,
    "cells_covered": 16,
    "shots_accepted": 12,
    "scale_mask": 3,
    "tilt_mask": 7,
    "reprojection_rms_mpx": 480,
    "reprojection_max_mpx": 1200,
    "fx_x10": 6100,
    "fy_x10": 6100,
    "k1_x10000": -2000,
    "k2_x10000": 350,
    "converged": false
  }]
}"#;
        let (rep, md) = evaluate_mcu_calib_session_gate("demo", violating, ceilings).expect("eval");
        assert!(!rep.pass && !rep.passed && !rep.verified);
        assert_eq!(rep.failed_targets, 1);
        assert_eq!(rep.unconverged_targets, 1);
        assert_eq!(rep.violations.len(), 7);
        assert!(md.contains("FAIL"));
        assert!(md.contains("## Violations"));

        let bytes = serde_json::to_vec(&rep).expect("ser");
        let err = verify_mcu_calib_session_gate_bytes(&bytes, ceilings)
            .expect_err("failed receipt verify error");
        assert!(err.contains("did not pass"), "unexpected err: {err}");
    }
}
