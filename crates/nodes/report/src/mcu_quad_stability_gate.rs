//! `gaia.report.mcu-quad-stability-gate` & `gaia.check.mcu-quad-stability-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe quad corner-stability, trapezoid
//! skew, and 3D pose-flip factory quality gate (schemas
//! `gaia.mcu-quad-stability-gate` v1 / `gaia.mcu-quad-stability-gate-verify` v1).
//!
//! Prevents corner-drift, opposite-side trapezoid skew, and 3D pose-flip
//! regressions from passing factory release signoff. Strictly ingests
//! `AVG / P50 / P90 / P99 / MAX` corner-jitter quantiles (in px, quantized
//! deterministically to integer milli-pixels) and `AVG / P90 / MAX` opposite-side
//! skew quantiles (in %, quantized to hundredths of percent), while rejecting
//! any forbidden `min` / `min_*` keys anywhere in the input JSON fail-closed.
//!
//! Fails closed when any target has:
//! - `frames_ok == 0`
//! - `corner_jitter_px.max > max_jitter_px`
//! - `opp_side_skew_pct.max > max_skew_pct`
//! - `pose_flip_count > max_pose_flips`
//! - `drift_events > max_drift_events`
//!
//! Emits deterministic, host-path-free, zero-timestamp `quad-stability-gate.json`
//! and `quad-stability-gate.md`, reproducible byte-for-byte across fresh stores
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

const REPORT_NAME: &str = "gaia.report.mcu-quad-stability-gate";
const CHECK_NAME: &str = "gaia.check.mcu-quad-stability-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "quad-stability-gate.json";
const SUMMARY_FILE: &str = "quad-stability-gate.md";
const VERIFY_FILE: &str = "quad-stability-gate-verify.json";

/// Schema identifier of [`McuQuadStabilityGateReport`].
pub const MCU_QUAD_STABILITY_GATE_FORMAT: &str = "gaia.mcu-quad-stability-gate";
/// Schema version of [`McuQuadStabilityGateReport`].
pub const MCU_QUAD_STABILITY_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuQuadStabilityGateVerifyReport`].
pub const MCU_QUAD_STABILITY_GATE_VERIFY_FORMAT: &str = "gaia.mcu-quad-stability-gate-verify";
/// Schema version of [`McuQuadStabilityGateVerifyReport`].
pub const MCU_QUAD_STABILITY_GATE_VERIFY_VERSION: u32 = 1;

/// Hard factory ceilings enforced by [`evaluate_mcu_quad_stability_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuQuadStabilityCeilings {
    /// Maximum allowed corner jitter in milli-pixels (`3000` = `3.000 px`).
    pub max_jitter_mpx: u64,
    /// Maximum allowed opposite-side trapezoid skew in hundredths of percent (`1200` = `12.00%`).
    pub max_skew_pct_x100: u64,
    /// Maximum allowed 3D pose-flip count (`0` enforces zero pose flips).
    pub max_pose_flips: u64,
    /// Maximum allowed corner-drift events (`0` enforces zero drift events).
    pub max_drift_events: u64,
}

impl McuQuadStabilityCeilings {
    /// Quantizes caller floating-point pixel/percent ceilings into deterministic
    /// exact integers, rejecting negative, NaN, or infinite values fail-closed.
    pub fn from_floats(
        max_jitter_px: f64,
        max_skew_pct: f64,
        max_pose_flips: u64,
        max_drift_events: u64,
    ) -> Result<Self, String> {
        let max_jitter_mpx = quantize_nonneg_scaled("max_jitter_px", max_jitter_px, 1000.0)?;
        let max_skew_pct_x100 = quantize_nonneg_scaled("max_skew_pct", max_skew_pct, 100.0)?;
        Ok(Self {
            max_jitter_mpx,
            max_skew_pct_x100,
            max_pose_flips,
            max_drift_events,
        })
    }
}

/// Corner jitter quantiles in milli-pixels (`AVG / P50 / P90 / P99 / MAX` only — never `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuadJitterStatsMpx {
    pub avg_mpx: u64,
    pub p50_mpx: u64,
    pub p90_mpx: u64,
    pub p99_mpx: u64,
    pub max_mpx: u64,
}

/// Opposite-side trapezoid skew quantiles in hundredths of percent (`AVG / P90 / MAX` only — never `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuadSkewStatsPctX100 {
    pub avg_pct_x100: u64,
    pub p90_pct_x100: u64,
    pub max_pct_x100: u64,
}

/// One evaluated quad-stability target row, canonically sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuQuadStabilityRow {
    pub label: String,
    pub frames_ok: u64,
    pub tags_observed: u64,
    pub corner_jitter_mpx: QuadJitterStatsMpx,
    pub opp_side_skew_pct_x100: QuadSkewStatsPctX100,
    pub pose_flip_count: u64,
    pub drift_events: u64,
    pub skew_rejects: u64,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic quad corner-stability & 3D pose-flip gate report (`quad-stability-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuQuadStabilityGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub total_frames_ok: u64,
    pub total_tags_observed: u64,
    pub ceilings: McuQuadStabilityCeilings,
    pub worst_jitter_avg_mpx: u64,
    pub worst_jitter_p50_mpx: u64,
    pub worst_jitter_p90_mpx: u64,
    pub worst_jitter_p99_mpx: u64,
    pub worst_jitter_max_mpx: u64,
    pub worst_skew_avg_pct_x100: u64,
    pub worst_skew_p90_pct_x100: u64,
    pub worst_skew_max_pct_x100: u64,
    pub total_pose_flips: u64,
    pub total_drift_events: u64,
    pub total_skew_rejects: u64,
    pub targets: Vec<McuQuadStabilityRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`quad-stability-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuQuadStabilityGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub total_frames_ok: u64,
    pub total_tags_observed: u64,
    pub worst_jitter_max_mpx: u64,
    pub worst_skew_max_pct_x100: u64,
    pub total_pose_flips: u64,
    pub total_drift_events: u64,
    pub total_skew_rejects: u64,
    pub ceilings: McuQuadStabilityCeilings,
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
    if meta.file_type().is_symlink() {
        return Err("symlink artifact input is forbidden".into());
    }
    if meta.is_file() {
        return Ok(path.to_path_buf());
    }
    if !meta.is_dir() {
        return Err(format!(
            "artifact `{}` is neither a regular file nor a directory",
            path.display()
        ));
    }
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) -> Result<(), String> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| format!("reading directory: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("iterating directory: {e}"))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let m = std::fs::symlink_metadata(&p).map_err(|e| format!("stat: {e}"))?;
            if m.file_type().is_symlink() {
                return Err("symlink inside artifact directory is forbidden".into());
            }
            if m.is_dir() {
                walk(&p, found)?;
            } else if m.is_file() {
                found.push(p);
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    walk(path, &mut found)?;
    match found.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err("artifact directory contains no regular file".into()),
        many => Err(format!(
            "artifact directory contains {} regular files (expected 1)",
            many.len()
        )),
    }
}

/// Strictly rejects any forbidden `min` keys anywhere in a JSON tree (including
/// `min`, `min_*`, `*_min`, `*_min_px`, `*_min_pct`, `*_min_us`, `*_min_ms`).
pub fn reject_quad_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)?;
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if lower.ends_with("_min")
                    || lower.ends_with("_min_px")
                    || lower.ends_with("_min_pct")
                    || lower.ends_with("_min_mpx")
                {
                    let loc = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    return Err(format!(
                        "forbidden `min` metric key `{loc}` is prohibited (only AVG / P50 / P90 / P99 / MAX are allowed)"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_quad_forbidden_min_keys(v, &child)?;
            }
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                reject_quad_forbidden_min_keys(item, &format!("{path}[{i}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn quantize_nonneg_scaled(field: &str, v: f64, scale: f64) -> Result<u64, String> {
    if !v.is_finite() || v < 0.0 {
        return Err(format!("`{field}` must be finite and >= 0 (got {v})"));
    }
    let scaled = (v * scale).round();
    if !scaled.is_finite() || scaled < 0.0 || scaled > (u64::MAX as f64) {
        return Err(format!("`{field}` value {v} overflows quantized integer"));
    }
    Ok(scaled as u64)
}

fn read_scaled_num(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    scale: f64,
    ctx: &str,
) -> Result<u64, String> {
    let raw = obj
        .get(key)
        .ok_or_else(|| format!("{ctx} missing numeric field `{key}`"))?;
    let f = raw
        .as_f64()
        .ok_or_else(|| format!("{ctx} field `{key}` must be a finite number"))?;
    quantize_nonneg_scaled(&format!("{ctx}.{key}"), f, scale)
}

fn read_req_u64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx} missing unsigned integer `{key}`"))
}

fn validate_clean_token(field: &str, raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(format!("`{field}` must not be empty"));
    }
    if s.chars().any(|c| c.is_control()) || s.contains('/') || s.contains('\\') || s.contains("..")
    {
        return Err(format!(
            "`{field}` `{s}` contains forbidden control or path characters"
        ));
    }
    Ok(s.to_string())
}

/// Formats integer milli-pixels (`1420` -> `"1.42"`).
pub fn fmt_mpx_2dp(mpx: u64) -> String {
    let hundredths = (mpx.saturating_add(5)) / 10;
    format!("{}.{:02}", hundredths / 100, hundredths % 100)
}

/// Formats integer hundredths of percent (`490` -> `"4.90"`).
pub fn fmt_pct_x100_2dp(pct_x100: u64) -> String {
    format!("{}.{:02}", pct_x100 / 100, pct_x100 % 100)
}

fn validate_jitter_order(j: QuadJitterStatsMpx, ctx: &str) -> Result<(), String> {
    if j.p50_mpx > j.p90_mpx || j.p90_mpx > j.p99_mpx || j.p99_mpx > j.max_mpx {
        return Err(format!(
            "{ctx}.corner_jitter_px quantiles are not monotonic (p50={}, p90={}, p99={}, max={} mpx)",
            j.p50_mpx, j.p90_mpx, j.p99_mpx, j.max_mpx
        ));
    }
    if j.avg_mpx > j.max_mpx {
        return Err(format!(
            "{ctx}.corner_jitter_px avg ({} mpx) exceeds max ({} mpx)",
            j.avg_mpx, j.max_mpx
        ));
    }
    Ok(())
}

fn validate_skew_order(s: QuadSkewStatsPctX100, ctx: &str) -> Result<(), String> {
    if s.p90_pct_x100 > s.max_pct_x100 {
        return Err(format!(
            "{ctx}.opp_side_skew_pct p90 ({}) exceeds max ({})",
            s.p90_pct_x100, s.max_pct_x100
        ));
    }
    if s.avg_pct_x100 > s.max_pct_x100 {
        return Err(format!(
            "{ctx}.opp_side_skew_pct avg ({}) exceeds max ({})",
            s.avg_pct_x100, s.max_pct_x100
        ));
    }
    Ok(())
}

/// Pure-Rust evaluator for recorded quad corner-stability & 3D pose-flip audit JSON.
pub fn evaluate_mcu_quad_stability_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuQuadStabilityCeilings,
    fail_on_violation: bool,
) -> Result<McuQuadStabilityGateReport, String> {
    let product = validate_clean_token("product", product)?;
    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing quad-stability JSON: {e}"))?;
    reject_quad_forbidden_min_keys(&val, "")?;

    // Extract target objects from `{ targets: [...] }`, `{ rows: [...] }`, top-level array, or single object.
    let raw_items: Vec<&serde_json::Map<String, Value>> = match &val {
        Value::Array(arr) => arr
            .iter()
            .enumerate()
            .map(|(i, item)| {
                item.as_object()
                    .ok_or_else(|| format!("targets[{i}] must be a JSON object"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        Value::Object(map) => {
            if let Some(arr) = map.get("targets").or_else(|| map.get("rows")) {
                let list = arr
                    .as_array()
                    .ok_or_else(|| "`targets`/`rows` must be a JSON array".to_string())?;
                list.iter()
                    .enumerate()
                    .map(|(i, item)| {
                        item.as_object()
                            .ok_or_else(|| format!("targets[{i}] must be a JSON object"))
                    })
                    .collect::<Result<Vec<_>, _>>()?
            } else {
                vec![map]
            }
        }
        _ => {
            return Err(
                "quad-stability JSON must be an object or array of per-target objects".into(),
            );
        }
    };

    if raw_items.is_empty() {
        return Err("quad-stability JSON must contain at least one target entry".into());
    }

    let mut seen_labels = BTreeSet::new();
    let mut rows = Vec::with_capacity(raw_items.len());

    for (idx, obj) in raw_items.iter().enumerate() {
        let fallback_label = format!("target-{idx}");
        let raw_label = obj
            .get("label")
            .or_else(|| obj.get("target"))
            .or_else(|| obj.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(&fallback_label);
        let label = validate_clean_token(&format!("targets[{idx}].label"), raw_label)?;
        if !seen_labels.insert(label.clone()) {
            return Err(format!(
                "duplicate quad-stability target label `{label}` is forbidden"
            ));
        }

        let frames_ok = read_req_u64(obj, "frames_ok", &label)?;
        let tags_observed = read_req_u64(obj, "tags_observed", &label)?;

        let jitter_obj = obj
            .get("corner_jitter_px")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("{label} missing object `corner_jitter_px`"))?;
        let corner_jitter_mpx = QuadJitterStatsMpx {
            avg_mpx: read_scaled_num(
                jitter_obj,
                "avg",
                1000.0,
                &format!("{label}.corner_jitter_px"),
            )?,
            p50_mpx: read_scaled_num(
                jitter_obj,
                "p50",
                1000.0,
                &format!("{label}.corner_jitter_px"),
            )?,
            p90_mpx: read_scaled_num(
                jitter_obj,
                "p90",
                1000.0,
                &format!("{label}.corner_jitter_px"),
            )?,
            p99_mpx: read_scaled_num(
                jitter_obj,
                "p99",
                1000.0,
                &format!("{label}.corner_jitter_px"),
            )?,
            max_mpx: read_scaled_num(
                jitter_obj,
                "max",
                1000.0,
                &format!("{label}.corner_jitter_px"),
            )?,
        };
        validate_jitter_order(corner_jitter_mpx, &label)?;

        let skew_obj = obj
            .get("opp_side_skew_pct")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("{label} missing object `opp_side_skew_pct`"))?;
        let opp_side_skew_pct_x100 = QuadSkewStatsPctX100 {
            avg_pct_x100: read_scaled_num(
                skew_obj,
                "avg",
                100.0,
                &format!("{label}.opp_side_skew_pct"),
            )?,
            p90_pct_x100: read_scaled_num(
                skew_obj,
                "p90",
                100.0,
                &format!("{label}.opp_side_skew_pct"),
            )?,
            max_pct_x100: read_scaled_num(
                skew_obj,
                "max",
                100.0,
                &format!("{label}.opp_side_skew_pct"),
            )?,
        };
        validate_skew_order(opp_side_skew_pct_x100, &label)?;

        let pose_flip_count = read_req_u64(obj, "pose_flip_count", &label)?;
        let drift_events = read_req_u64(obj, "drift_events", &label)?;
        let skew_rejects = match obj.get("skew_rejects") {
            Some(v) => v.as_u64().ok_or_else(|| {
                format!("{label} field `skew_rejects` must be an unsigned integer")
            })?,
            None => 0,
        };

        let mut violations = Vec::new();
        if frames_ok == 0 {
            violations.push(format!("{label}: frames_ok is 0 (no verified frames)"));
        }
        if corner_jitter_mpx.max_mpx > ceilings.max_jitter_mpx {
            violations.push(format!(
                "{label}: corner_jitter_px.max {}px exceeds ceiling {}px",
                fmt_mpx_2dp(corner_jitter_mpx.max_mpx),
                fmt_mpx_2dp(ceilings.max_jitter_mpx)
            ));
        }
        if opp_side_skew_pct_x100.max_pct_x100 > ceilings.max_skew_pct_x100 {
            violations.push(format!(
                "{label}: opp_side_skew_pct.max {}% exceeds ceiling {}%",
                fmt_pct_x100_2dp(opp_side_skew_pct_x100.max_pct_x100),
                fmt_pct_x100_2dp(ceilings.max_skew_pct_x100)
            ));
        }
        if pose_flip_count > ceilings.max_pose_flips {
            violations.push(format!(
                "{label}: pose_flip_count {pose_flip_count} exceeds ceiling {}",
                ceilings.max_pose_flips
            ));
        }
        if drift_events > ceilings.max_drift_events {
            violations.push(format!(
                "{label}: drift_events {drift_events} exceeds ceiling {}",
                ceilings.max_drift_events
            ));
        }

        let passed = violations.is_empty();
        rows.push(McuQuadStabilityRow {
            label,
            frames_ok,
            tags_observed,
            corner_jitter_mpx,
            opp_side_skew_pct_x100,
            pose_flip_count,
            drift_events,
            skew_rejects,
            passed,
            violations,
        });
    }

    rows.sort_by(|a, b| a.label.cmp(&b.label));

    let passed_targets = rows.iter().filter(|r| r.passed).count();
    let failed_targets = rows.len() - passed_targets;
    let total_frames_ok: u64 = rows.iter().map(|r| r.frames_ok).sum();
    let total_tags_observed: u64 = rows.iter().map(|r| r.tags_observed).sum();
    let worst_jitter_avg_mpx = rows
        .iter()
        .map(|r| r.corner_jitter_mpx.avg_mpx)
        .max()
        .unwrap_or(0);
    let worst_jitter_p50_mpx = rows
        .iter()
        .map(|r| r.corner_jitter_mpx.p50_mpx)
        .max()
        .unwrap_or(0);
    let worst_jitter_p90_mpx = rows
        .iter()
        .map(|r| r.corner_jitter_mpx.p90_mpx)
        .max()
        .unwrap_or(0);
    let worst_jitter_p99_mpx = rows
        .iter()
        .map(|r| r.corner_jitter_mpx.p99_mpx)
        .max()
        .unwrap_or(0);
    let worst_jitter_max_mpx = rows
        .iter()
        .map(|r| r.corner_jitter_mpx.max_mpx)
        .max()
        .unwrap_or(0);
    let worst_skew_avg_pct_x100 = rows
        .iter()
        .map(|r| r.opp_side_skew_pct_x100.avg_pct_x100)
        .max()
        .unwrap_or(0);
    let worst_skew_p90_pct_x100 = rows
        .iter()
        .map(|r| r.opp_side_skew_pct_x100.p90_pct_x100)
        .max()
        .unwrap_or(0);
    let worst_skew_max_pct_x100 = rows
        .iter()
        .map(|r| r.opp_side_skew_pct_x100.max_pct_x100)
        .max()
        .unwrap_or(0);
    let total_pose_flips: u64 = rows.iter().map(|r| r.pose_flip_count).sum();
    let total_drift_events: u64 = rows.iter().map(|r| r.drift_events).sum();
    let total_skew_rejects: u64 = rows.iter().map(|r| r.skew_rejects).sum();

    let mut all_violations = Vec::new();
    for r in &rows {
        all_violations.extend(r.violations.iter().cloned());
    }
    let ok = failed_targets == 0 && all_violations.is_empty();

    let report = McuQuadStabilityGateReport {
        format: MCU_QUAD_STABILITY_GATE_FORMAT.into(),
        version: MCU_QUAD_STABILITY_GATE_VERSION,
        product,
        pass: ok,
        passed: ok,
        verified: ok,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        total_frames_ok,
        total_tags_observed,
        ceilings,
        worst_jitter_avg_mpx,
        worst_jitter_p50_mpx,
        worst_jitter_p90_mpx,
        worst_jitter_p99_mpx,
        worst_jitter_max_mpx,
        worst_skew_avg_pct_x100,
        worst_skew_p90_pct_x100,
        worst_skew_max_pct_x100,
        total_pose_flips,
        total_drift_events,
        total_skew_rejects,
        targets: rows,
        violations: all_violations,
    };

    if fail_on_violation && !report.pass {
        return Err(format!(
            "quad corner-stability & pose-flip gate failed ({} violation(s)): {}",
            report.violations.len(),
            report.violations.join("; ")
        ));
    }

    Ok(report)
}

/// Renders a deterministic, host-path-free Markdown summary for [`McuQuadStabilityGateReport`].
pub fn render_mcu_quad_stability_gate_markdown(r: &McuQuadStabilityGateReport) -> String {
    let mut out = String::new();
    let badge = if r.pass { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# Quad Corner-Stability & 3D Pose-Flip Gate: {} — {badge}\n",
        r.product
    );
    let _ = writeln!(
        out,
        "- **Ceilings:** MAX Jitter <= {} px | MAX Opp-Side Skew <= {}% | Pose Flips <= {} | Drift Events <= {}",
        fmt_mpx_2dp(r.ceilings.max_jitter_mpx),
        fmt_pct_x100_2dp(r.ceilings.max_skew_pct_x100),
        r.ceilings.max_pose_flips,
        r.ceilings.max_drift_events
    );
    let _ = writeln!(
        out,
        "- **Fleet Worst:** Jitter MAX {} px | Skew MAX {}% | Flips {} | Drift {} | Skew Rejects {} | Frames OK {} | Tags {}\n",
        fmt_mpx_2dp(r.worst_jitter_max_mpx),
        fmt_pct_x100_2dp(r.worst_skew_max_pct_x100),
        r.total_pose_flips,
        r.total_drift_events,
        r.total_skew_rejects,
        r.total_frames_ok,
        r.total_tags_observed
    );
    out.push_str(
        "| Target | Frames OK | Tags | Jitter AVG / P50 / P90 / P99 / MAX (px) | Skew AVG / P90 / MAX (%) | Flips | Drift | Skew Rejects | Status |\n",
    );
    out.push_str("|---|---:|---:|---|---|---:|---:|---:|---|\n");
    for t in &r.targets {
        let j = &t.corner_jitter_mpx;
        let s = &t.opp_side_skew_pct_x100;
        let st = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} / {} / {} / {} / {} | {} / {} / {} | {} | {} | {} | {} |",
            t.label,
            t.frames_ok,
            t.tags_observed,
            fmt_mpx_2dp(j.avg_mpx),
            fmt_mpx_2dp(j.p50_mpx),
            fmt_mpx_2dp(j.p90_mpx),
            fmt_mpx_2dp(j.p99_mpx),
            fmt_mpx_2dp(j.max_mpx),
            fmt_pct_x100_2dp(s.avg_pct_x100),
            fmt_pct_x100_2dp(s.p90_pct_x100),
            fmt_pct_x100_2dp(s.max_pct_x100),
            t.pose_flip_count,
            t.drift_events,
            t.skew_rejects,
            st,
        );
    }
    if !r.violations.is_empty() {
        out.push_str("\n## Violations\n");
        for v in &r.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

/// Pure-Rust offline fail-closed verifier for `quad-stability-gate.json`.
pub fn verify_mcu_quad_stability_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuQuadStabilityCeilings,
) -> Result<McuQuadStabilityGateVerifyReport, String> {
    let val: Value =
        serde_json::from_slice(receipt_bytes).map_err(|e| format!("parsing {REPORT_FILE}: {e}"))?;
    reject_quad_forbidden_min_keys(&val, "quad-stability-gate")?;

    let r: McuQuadStabilityGateReport =
        serde_json::from_value(val).map_err(|e| format!("deserializing {REPORT_FILE}: {e}"))?;

    if r.format != MCU_QUAD_STABILITY_GATE_FORMAT || r.version != MCU_QUAD_STABILITY_GATE_VERSION {
        return Err(format!(
            "{REPORT_FILE} has format `{}` v{}, expected `{MCU_QUAD_STABILITY_GATE_FORMAT}` v{MCU_QUAD_STABILITY_GATE_VERSION}",
            r.format, r.version
        ));
    }
    validate_clean_token("product", &r.product)?;
    if r.targets.is_empty() || r.target_count != r.targets.len() {
        return Err(format!(
            "{REPORT_FILE} target_count ({}) does not match targets.len() ({})",
            r.target_count,
            r.targets.len()
        ));
    }

    let mut seen = BTreeSet::new();
    let mut prev_label: Option<&str> = None;

    for (idx, t) in r.targets.iter().enumerate() {
        validate_clean_token(&format!("targets[{idx}].label"), &t.label)?;
        if !seen.insert(t.label.as_str()) {
            return Err(format!("duplicate target `{}` in {REPORT_FILE}", t.label));
        }
        if let Some(prev) = prev_label
            && t.label.as_str() < prev
        {
            return Err(format!(
                "targets array is not canonically sorted: `{prev}` before `{}`",
                t.label
            ));
        }
        prev_label = Some(t.label.as_str());

        if t.frames_ok == 0 {
            return Err(format!("target `{}` has frames_ok == 0", t.label));
        }
        validate_jitter_order(t.corner_jitter_mpx, &t.label)?;
        validate_skew_order(t.opp_side_skew_pct_x100, &t.label)?;

        for (src, cap) in [("receipt", r.ceilings), ("verifier", ceilings)] {
            if t.corner_jitter_mpx.max_mpx > cap.max_jitter_mpx {
                return Err(format!(
                    "target `{}`: jitter max {}px exceeds {src} ceiling {}px",
                    t.label,
                    fmt_mpx_2dp(t.corner_jitter_mpx.max_mpx),
                    fmt_mpx_2dp(cap.max_jitter_mpx)
                ));
            }
            if t.opp_side_skew_pct_x100.max_pct_x100 > cap.max_skew_pct_x100 {
                return Err(format!(
                    "target `{}`: skew max {}% exceeds {src} ceiling {}%",
                    t.label,
                    fmt_pct_x100_2dp(t.opp_side_skew_pct_x100.max_pct_x100),
                    fmt_pct_x100_2dp(cap.max_skew_pct_x100)
                ));
            }
            if t.pose_flip_count > cap.max_pose_flips {
                return Err(format!(
                    "target `{}`: pose_flip_count {} exceeds {src} ceiling {}",
                    t.label, t.pose_flip_count, cap.max_pose_flips
                ));
            }
            if t.drift_events > cap.max_drift_events {
                return Err(format!(
                    "target `{}`: drift_events {} exceeds {src} ceiling {}",
                    t.label, t.drift_events, cap.max_drift_events
                ));
            }
        }

        if !t.passed || !t.violations.is_empty() {
            return Err(format!(
                "target `{}` is not passing (passed={}, violations={})",
                t.label,
                t.passed,
                t.violations.len()
            ));
        }
    }

    let sum_frames: u64 = r.targets.iter().map(|t| t.frames_ok).sum();
    let sum_tags: u64 = r.targets.iter().map(|t| t.tags_observed).sum();
    let sum_flips: u64 = r.targets.iter().map(|t| t.pose_flip_count).sum();
    let sum_drift: u64 = r.targets.iter().map(|t| t.drift_events).sum();
    let sum_skew_rej: u64 = r.targets.iter().map(|t| t.skew_rejects).sum();
    let max_j = r
        .targets
        .iter()
        .map(|t| t.corner_jitter_mpx.max_mpx)
        .max()
        .unwrap_or(0);
    let max_s = r
        .targets
        .iter()
        .map(|t| t.opp_side_skew_pct_x100.max_pct_x100)
        .max()
        .unwrap_or(0);

    if r.total_frames_ok != sum_frames
        || r.total_tags_observed != sum_tags
        || r.total_pose_flips != sum_flips
        || r.total_drift_events != sum_drift
        || r.total_skew_rejects != sum_skew_rej
        || r.worst_jitter_max_mpx != max_j
        || r.worst_skew_max_pct_x100 != max_s
    {
        return Err(format!(
            "{REPORT_FILE} aggregate totals/worsts do not match target rows"
        ));
    }

    if !r.pass || !r.passed || !r.verified || r.failed_targets != 0 || !r.violations.is_empty() {
        return Err(format!(
            "{REPORT_FILE} is not passing (pass={}, passed={}, verified={}, failed={})",
            r.pass, r.passed, r.verified, r.failed_targets
        ));
    }

    Ok(McuQuadStabilityGateVerifyReport {
        format: MCU_QUAD_STABILITY_GATE_VERIFY_FORMAT.into(),
        version: MCU_QUAD_STABILITY_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: r.product,
        target_count: r.target_count,
        total_frames_ok: r.total_frames_ok,
        total_tags_observed: r.total_tags_observed,
        worst_jitter_max_mpx: r.worst_jitter_max_mpx,
        worst_skew_max_pct_x100: r.worst_skew_max_pct_x100,
        total_pose_flips: r.total_pose_flips,
        total_drift_events: r.total_drift_events,
        total_skew_rejects: r.total_skew_rejects,
        ceilings,
        receipt_sha256: Digest::of_bytes(receipt_bytes).hex(),
    })
}

/// Evaluates recorded quad corner-stability & 3D pose-flip JSON against hard
/// ceilings and emits `quad-stability-gate.json` + `quad-stability-gate.md`.
#[node(
    id = "gaia.report.mcu-quad-stability-gate",
    inputs(
        store,
        product,
        stability_json,
        max_jitter_px,
        max_skew_pct,
        max_pose_flips,
        max_drift_events,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_quad_stability_gate(
    store: &str,
    product: &str,
    stability_json: Artifact,
    max_jitter_px: f64,
    max_skew_pct: f64,
    max_pose_flips: u64,
    max_drift_events: u64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let ceilings = McuQuadStabilityCeilings::from_floats(
        max_jitter_px,
        max_skew_pct,
        max_pose_flips,
        max_drift_events,
    )
    .map_err(fail)?;
    let in_obj = stability_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`stability_json` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product.trim())
        .config("max_jitter_mpx", ceilings.max_jitter_mpx.to_string())
        .config("max_skew_pct_x100", ceilings.max_skew_pct_x100.to_string())
        .config("max_pose_flips", ceilings.max_pose_flips.to_string())
        .config("max_drift_events", ceilings.max_drift_events.to_string())
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("stability_json", in_obj.digest)
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let p = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let raw =
                std::fs::read(&p).map_err(|e| fail(format!("reading stability_json: {e}")))?;
            let report =
                evaluate_mcu_quad_stability_gate(product, &raw, ceilings, fail_on_violation)
                    .map_err(fail)?;
            let mut json_bytes = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            json_bytes.push(b'\n');
            let md = render_mcu_quad_stability_gate_markdown(&report);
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

/// Offline fail-closed verifier for `gaia.mcu-quad-stability-gate` v1: checks
/// schema, quantile monotonicity, ceilings, aggregate totals, and zero `min` keys.
#[node(
    id = "gaia.check.mcu-quad-stability-gate",
    inputs(
        store,
        receipt,
        max_jitter_px,
        max_skew_pct,
        max_pose_flips,
        max_drift_events
    ),
    outputs(report)
)]
pub fn check_mcu_quad_stability_gate(
    store: &str,
    receipt: Artifact,
    max_jitter_px: f64,
    max_skew_pct: f64,
    max_pose_flips: u64,
    max_drift_events: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let ceilings = McuQuadStabilityCeilings::from_floats(
        max_jitter_px,
        max_skew_pct,
        max_pose_flips,
        max_drift_events,
    )
    .map_err(fail)?;
    let rec_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", rec_obj.digest)
        .config("max_jitter_mpx", ceilings.max_jitter_mpx.to_string())
        .config("max_skew_pct_x100", ceilings.max_skew_pct_x100.to_string())
        .config("max_pose_flips", ceilings.max_pose_flips.to_string())
        .config("max_drift_events", ceilings.max_drift_events.to_string())
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let p = resolve_artifact_file(&store.path(&rec_obj)).map_err(fail)?;
            let raw = std::fs::read(&p).map_err(|e| fail(format!("reading receipt: {e}")))?;
            let ver = verify_mcu_quad_stability_gate_bytes(&raw, ceilings).map_err(fail)?;
            let mut out = serde_json::to_vec_pretty(&ver)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            out.push(b'\n');
            write_file_0644(&work.dir().join(VERIFY_FILE), &out).map_err(fail)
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

    #[test]
    fn evaluates_and_verifies_clean_quad_stability_order_independently() {
        let ceilings = McuQuadStabilityCeilings::from_floats(3.0, 12.0, 0, 0).expect("ceil");
        let input_a = serde_json::to_vec(&json!({
            "targets": [
                {
                    "label": "cam-rear",
                    "frames_ok": 240,
                    "tags_observed": 480,
                    "corner_jitter_px": { "avg": 0.48, "p50": 0.42, "p90": 0.88, "p99": 1.18, "max": 1.42 },
                    "opp_side_skew_pct": { "avg": 1.80, "p90": 3.40, "max": 4.90 },
                    "pose_flip_count": 0,
                    "drift_events": 0,
                    "skew_rejects": 2
                },
                {
                    "label": "cam-front",
                    "frames_ok": 300,
                    "tags_observed": 600,
                    "corner_jitter_px": { "avg": 0.35, "p50": 0.30, "p90": 0.65, "p99": 0.90, "max": 1.10 },
                    "opp_side_skew_pct": { "avg": 1.20, "p90": 2.50, "max": 3.60 },
                    "pose_flip_count": 0,
                    "drift_events": 0,
                    "skew_rejects": 1
                }
            ]
        }))
        .expect("a");
        let input_b = serde_json::to_vec(&json!({
            "targets": [
                {
                    "label": "cam-front",
                    "frames_ok": 300,
                    "tags_observed": 600,
                    "corner_jitter_px": { "avg": 0.35, "p50": 0.30, "p90": 0.65, "p99": 0.90, "max": 1.10 },
                    "opp_side_skew_pct": { "avg": 1.20, "p90": 2.50, "max": 3.60 },
                    "pose_flip_count": 0,
                    "drift_events": 0,
                    "skew_rejects": 1
                },
                {
                    "label": "cam-rear",
                    "frames_ok": 240,
                    "tags_observed": 480,
                    "corner_jitter_px": { "avg": 0.48, "p50": 0.42, "p90": 0.88, "p99": 1.18, "max": 1.42 },
                    "opp_side_skew_pct": { "avg": 1.80, "p90": 3.40, "max": 4.90 },
                    "pose_flip_count": 0,
                    "drift_events": 0,
                    "skew_rejects": 2
                }
            ]
        }))
        .expect("b");

        let r1 = evaluate_mcu_quad_stability_gate("vision-fleet", &input_a, ceilings, true)
            .expect("eval a");
        let r2 = evaluate_mcu_quad_stability_gate("vision-fleet", &input_b, ceilings, true)
            .expect("eval b");

        let j1 = serde_json::to_vec_pretty(&r1).expect("j1");
        let j2 = serde_json::to_vec_pretty(&r2).expect("j2");
        assert_eq!(j1, j2, "output JSON must be target-order independent");
        assert_eq!(
            render_mcu_quad_stability_gate_markdown(&r1),
            render_mcu_quad_stability_gate_markdown(&r2)
        );
        assert!(r1.pass && r1.passed && r1.verified);
        assert_eq!(r1.target_count, 2);
        assert_eq!(r1.total_frames_ok, 540);
        assert_eq!(r1.total_tags_observed, 1080);
        assert_eq!(r1.worst_jitter_max_mpx, 1420);
        assert_eq!(r1.worst_skew_max_pct_x100, 490);
        assert_eq!(r1.total_pose_flips, 0);
        assert_eq!(r1.total_drift_events, 0);
        assert_eq!(r1.total_skew_rejects, 3);

        let ver = verify_mcu_quad_stability_gate_bytes(&j1, ceilings).expect("verify ok");
        assert!(ver.verified && ver.pass);
        assert_eq!(ver.worst_jitter_max_mpx, 1420);
        assert_eq!(ver.worst_skew_max_pct_x100, 490);
    }

    #[test]
    fn fails_closed_on_drift_skew_flips_zero_frames_min_keys_and_tampered_receipt() {
        let ceilings = McuQuadStabilityCeilings::from_floats(3.0, 12.0, 0, 0).expect("ceil");
        let base = json!({
            "label": "cam-0",
            "frames_ok": 120,
            "tags_observed": 240,
            "corner_jitter_px": { "avg": 0.4, "p50": 0.35, "p90": 0.8, "p99": 1.1, "max": 1.3 },
            "opp_side_skew_pct": { "avg": 1.5, "p90": 3.0, "max": 4.5 },
            "pose_flip_count": 0,
            "drift_events": 0,
            "skew_rejects": 0
        });

        // 1. Real-world ±77 px corner drift bug fails closed!
        let mut drift_77 = base.clone();
        drift_77["corner_jitter_px"]["max"] = json!(77.0);
        let err = evaluate_mcu_quad_stability_gate(
            "fleet",
            &serde_json::to_vec(&drift_77).expect("s"),
            ceilings,
            true,
        )
        .expect_err("77px corner jitter must fail");
        assert!(err.contains("77.00px exceeds ceiling 3.00px"), "{err}");

        // 2. Trapezoid skew overrun fails closed.
        let mut bad_skew = base.clone();
        bad_skew["opp_side_skew_pct"]["max"] = json!(18.5);
        let err = evaluate_mcu_quad_stability_gate(
            "fleet",
            &serde_json::to_vec(&bad_skew).expect("s"),
            ceilings,
            true,
        )
        .expect_err("skew overrun must fail");
        assert!(err.contains("18.50% exceeds ceiling 12.00%"), "{err}");

        // 3. 3D pose flip fails closed.
        let mut flipped = base.clone();
        flipped["pose_flip_count"] = json!(1);
        let err = evaluate_mcu_quad_stability_gate(
            "fleet",
            &serde_json::to_vec(&flipped).expect("s"),
            ceilings,
            true,
        )
        .expect_err("pose flip must fail");
        assert!(err.contains("pose_flip_count 1 exceeds ceiling 0"), "{err}");

        // 4. Drift event fails closed.
        let mut drifted = base.clone();
        drifted["drift_events"] = json!(2);
        let err = evaluate_mcu_quad_stability_gate(
            "fleet",
            &serde_json::to_vec(&drifted).expect("s"),
            ceilings,
            true,
        )
        .expect_err("drift event must fail");
        assert!(err.contains("drift_events 2 exceeds ceiling 0"), "{err}");

        // 5. frames_ok == 0 fails closed.
        let mut zero_f = base.clone();
        zero_f["frames_ok"] = json!(0);
        let err = evaluate_mcu_quad_stability_gate(
            "fleet",
            &serde_json::to_vec(&zero_f).expect("s"),
            ceilings,
            true,
        )
        .expect_err("frames_ok=0 must fail");
        assert!(err.contains("frames_ok is 0"), "{err}");

        // 6. Forbidden `min` key fails closed.
        let mut with_min = base.clone();
        with_min["corner_jitter_px"]["min"] = json!(0.1);
        let err = evaluate_mcu_quad_stability_gate(
            "fleet",
            &serde_json::to_vec(&with_min).expect("s"),
            ceilings,
            true,
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 7. Offline verifier fails closed on tighter ceiling or tampered receipt.
        let good = evaluate_mcu_quad_stability_gate(
            "fleet",
            &serde_json::to_vec(&base).expect("s"),
            ceilings,
            true,
        )
        .expect("ok");
        let good_bytes = serde_json::to_vec(&good).expect("s");
        let tight = McuQuadStabilityCeilings::from_floats(1.0, 12.0, 0, 0).expect("tight");
        let err = verify_mcu_quad_stability_gate_bytes(&good_bytes, tight)
            .expect_err("tighter ceiling must fail");
        assert!(err.contains("exceeds verifier ceiling"), "{err}");

        let mut bad_rec: Value = serde_json::from_slice(&good_bytes).expect("v");
        bad_rec["min_jitter_px"] = json!(0.05);
        let err = verify_mcu_quad_stability_gate_bytes(
            &serde_json::to_vec(&bad_rec).expect("s"),
            ceilings,
        )
        .expect_err("min key in receipt must fail");
        assert!(err.contains("forbidden `min`"), "{err}");
    }
}
