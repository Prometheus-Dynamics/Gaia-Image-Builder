//! `gaia.report.mcu-latency-gate` & `gaia.check.mcu-latency-gate`: pure-Rust,
//! zero-external-tool, zero-unsafe worst-case `MAX` frame-time & detection
//! latency CI gate (schemas `gaia.mcu-latency-gate` v1 /
//! `gaia.mcu-latency-gate-verify` v1).
//!
//! Enforces the hard worst-case `MAX` frame-time contract: when a device
//! claims a target frame rate / latency budget `X`, `MAX` must never exceed
//! `X`. Strictly ingests `AVG / P50 / P90 / P99 / MAX` metrics and rejects
//! any input containing forbidden `min` / `min_*` latency fields fail-closed.
//!
//! Checks configurable ceilings:
//! - `max_frame_us`: hard worst-case `MAX` frame time ceiling in microseconds
//! - `p99_frame_us`: 99th-percentile frame time ceiling in microseconds
//! - `max_det_us`: hard worst-case `MAX` detection/inference latency ceiling
//! - `max_spike_ratio_x100`: ceiling on `round(max_us * 100 / p50_us)`
//!   (e.g. `200` = `2.00x` worst-case jitter ratio)
//!
//! Emits deterministic, host-path-free `mcu-latency-gate.json` and
//! `mcu-latency-gate.md`, reproducible byte-for-byte across fresh stores under
//! `PATH=""`.

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const REPORT_NAME: &str = "gaia.report.mcu-latency-gate";
const CHECK_NAME: &str = "gaia.check.mcu-latency-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-latency-gate.json";
const SUMMARY_FILE: &str = "mcu-latency-gate.md";
const VERIFY_FILE: &str = "mcu-latency-gate-verify.json";

/// Schema identifier of [`McuLatencyGateReport`].
pub const MCU_LATENCY_GATE_FORMAT: &str = "gaia.mcu-latency-gate";
/// Schema version of [`McuLatencyGateReport`].
pub const MCU_LATENCY_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuLatencyGateVerifyReport`].
pub const MCU_LATENCY_GATE_VERIFY_FORMAT: &str = "gaia.mcu-latency-gate-verify";
/// Schema version of [`McuLatencyGateVerifyReport`].
pub const MCU_LATENCY_GATE_VERIFY_VERSION: u32 = 1;

/// Worst-case latency ceilings enforced by [`evaluate_mcu_latency_gate`].
/// Any ceiling set to `0` disables that individual check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuLatencyCeilings {
    pub max_frame_us: u64,
    pub p99_frame_us: u64,
    pub max_det_us: u64,
    pub max_spike_ratio_x100: u64,
}

/// One evaluated benchmark/soak row (`AVG / P50 / P90 / P99 / MAX` only — never `min`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuLatencyRow {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_count: Option<u64>,
    pub avg_us: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_det_us: Option<u64>,
    /// Exact integer jitter ratio `round(max_us * 100 / p50_us)` (`150` = `1.50x`).
    pub spike_ratio_x100: u64,
    /// Worst-case guaranteed frame rate floor in tenths of FPS (`10_000_000 / max_us`).
    pub guaranteed_fps_x10: u64,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic worst-case latency gate report (`mcu-latency-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuLatencyGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub row_count: usize,
    pub passed_rows: usize,
    pub failed_rows: usize,
    pub ceilings: McuLatencyCeilings,
    pub worst_avg_us: u64,
    pub worst_p50_us: u64,
    pub worst_p90_us: u64,
    pub worst_p99_us: u64,
    pub worst_max_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_det_us: Option<u64>,
    pub worst_spike_ratio_x100: u64,
    pub worst_guaranteed_fps_x10: u64,
    pub rows: Vec<McuLatencyRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`mcu-latency-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuLatencyGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub product: String,
    pub row_count: usize,
    pub worst_p99_us: u64,
    pub worst_max_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_det_us: Option<u64>,
    pub worst_spike_ratio_x100: u64,
    pub worst_guaranteed_fps_x10: u64,
    pub ceilings: McuLatencyCeilings,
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

/// Recursively rejects any JSON object key representing a forbidden `min`
/// latency metric (`min`, `min_us`, `min_frame_us`, `min_det_us`, etc.).
pub fn reject_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if lower == "min"
                    || lower == "min_us"
                    || lower == "min_ms"
                    || lower.starts_with("min_")
                    || lower.ends_with("_min_us")
                    || lower.ends_with("_min_ms")
                {
                    let loc = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    return Err(format!(
                        "forbidden `min` latency metric key `{loc}` is prohibited (only AVG / P50 / P90 / P99 / MAX are allowed)"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_forbidden_min_keys(v, &child)?;
            }
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                reject_forbidden_min_keys(item, &format!("{path}[{i}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Computes `round(max_us * 100 / p50_us)` using exact integer arithmetic.
pub fn compute_spike_ratio_x100(max_us: u64, p50_us: u64) -> Result<u64, String> {
    if p50_us == 0 {
        return Err("`p50_us` must be > 0 to compute spike ratio".into());
    }
    let num = u128::from(max_us) * 100 + u128::from(p50_us) / 2;
    let ratio = num / u128::from(p50_us);
    u64::try_from(ratio).map_err(|_| "spike_ratio_x100 overflow".to_string())
}

fn compute_guaranteed_fps_x10(max_us: u64) -> u64 {
    10_000_000u64.checked_div(max_us).unwrap_or(0)
}

fn read_u64_any(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(v) = obj.get(*k).and_then(Value::as_u64) {
            return Some(v);
        }
    }
    None
}

type JsonRowRef<'a> = (&'a serde_json::Map<String, Value>, String);

struct RawRowMetrics {
    label: String,
    frame_count: Option<u64>,
    avg_us: u64,
    p50_us: u64,
    p90_us: u64,
    p99_us: u64,
    max_us: u64,
    max_det_us: Option<u64>,
}

fn extract_raw_rows(root: &Value) -> Result<Vec<JsonRowRef<'_>>, String> {
    let Some(obj) = root.as_object() else {
        return Err("latency input JSON must be an object".into());
    };

    for array_key in ["rows", "boards", "samples", "benchmarks"] {
        if let Some(arr) = obj.get(array_key).and_then(Value::as_array) {
            if arr.is_empty() {
                return Err(format!("latency input `{array_key}` array is empty"));
            }
            let mut out = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let row_obj = item
                    .as_object()
                    .ok_or_else(|| format!("`{array_key}[{idx}]` is not a JSON object"))?;
                let label = row_obj
                    .get("label")
                    .or_else(|| row_obj.get("board"))
                    .or_else(|| row_obj.get("target"))
                    .or_else(|| row_obj.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| format!("row-{idx}"));
                let label = match row_obj
                    .get("resolution")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(res) => format!("{label}@{res}"),
                    None => label,
                };
                out.push((row_obj, label));
            }
            return Ok(out);
        }
    }

    // Single-device flat JSON object fallback.
    let label = obj
        .get("label")
        .or_else(|| obj.get("board"))
        .or_else(|| obj.get("target"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("device")
        .to_string();
    Ok(vec![(obj, label)])
}

fn evaluate_row(m: RawRowMetrics, ceilings: McuLatencyCeilings) -> Result<McuLatencyRow, String> {
    let RawRowMetrics {
        label,
        frame_count,
        avg_us,
        p50_us,
        p90_us,
        p99_us,
        max_us,
        max_det_us,
    } = m;
    if p50_us == 0 || max_us == 0 {
        return Err(format!(
            "row `{label}` must have non-zero `p50_us` ({p50_us}) and `max_us` ({max_us})"
        ));
    }
    if !(p50_us <= p90_us && p90_us <= p99_us && p99_us <= max_us) {
        return Err(format!(
            "row `{label}` violates percentile monotonicity (p50={p50_us}, p90={p90_us}, p99={p99_us}, max={max_us})"
        ));
    }
    if avg_us > max_us {
        return Err(format!(
            "row `{label}` has avg_us ({avg_us}) > max_us ({max_us})"
        ));
    }

    let spike_ratio_x100 = compute_spike_ratio_x100(max_us, p50_us)?;
    let guaranteed_fps_x10 = compute_guaranteed_fps_x10(max_us);
    let mut violations = Vec::new();

    if ceilings.max_frame_us > 0 && max_us > ceilings.max_frame_us {
        violations.push(format!(
            "`{label}` MAX frame time {max_us} us exceeds max_frame_us ceiling {} us (+{} us)",
            ceilings.max_frame_us,
            max_us - ceilings.max_frame_us
        ));
    }
    if ceilings.p99_frame_us > 0 && p99_us > ceilings.p99_frame_us {
        violations.push(format!(
            "`{label}` P99 frame time {p99_us} us exceeds p99_frame_us ceiling {} us (+{} us)",
            ceilings.p99_frame_us,
            p99_us - ceilings.p99_frame_us
        ));
    }
    if ceilings.max_det_us > 0 {
        match max_det_us {
            Some(det) if det > ceilings.max_det_us => {
                violations.push(format!(
                    "`{label}` MAX detection latency {det} us exceeds max_det_us ceiling {} us (+{} us)",
                    ceilings.max_det_us,
                    det - ceilings.max_det_us
                ));
            }
            None => {
                violations.push(format!(
                    "`{label}` is missing `max_det_us` while max_det_us ceiling ({} us) is enabled",
                    ceilings.max_det_us
                ));
            }
            Some(_) => {}
        }
    }
    if ceilings.max_spike_ratio_x100 > 0 && spike_ratio_x100 > ceilings.max_spike_ratio_x100 {
        violations.push(format!(
            "`{label}` spike ratio {}.{:02}x (max={max_us} us / p50={p50_us} us) exceeds max_spike_ratio ceiling {}.{:02}x",
            spike_ratio_x100 / 100,
            spike_ratio_x100 % 100,
            ceilings.max_spike_ratio_x100 / 100,
            ceilings.max_spike_ratio_x100 % 100
        ));
    }

    let passed = violations.is_empty();
    Ok(McuLatencyRow {
        label,
        frame_count,
        avg_us,
        p50_us,
        p90_us,
        p99_us,
        max_us,
        max_det_us,
        spike_ratio_x100,
        guaranteed_fps_x10,
        passed,
        violations,
    })
}

/// Evaluates an arbitrary benchmark/soak JSON report (`AVG / P50 / P90 / P99 / MAX`,
/// forbidding any `min` field) against hard worst-case [`McuLatencyCeilings`].
pub fn evaluate_mcu_latency_gate(
    product: &str,
    input_json: &[u8],
    ceilings: McuLatencyCeilings,
) -> Result<(McuLatencyGateReport, String), String> {
    let clean_product = product.trim();
    if clean_product.is_empty() {
        return Err("`product` must not be empty".into());
    }

    let val: Value = serde_json::from_slice(input_json)
        .map_err(|e| format!("parsing latency metrics JSON: {e}"))?;
    reject_forbidden_min_keys(&val, "")?;

    let raw_rows = extract_raw_rows(&val)?;
    let mut rows = Vec::with_capacity(raw_rows.len());
    for (row_obj, label) in raw_rows {
        let avg_us = read_u64_any(row_obj, &["avg_us", "avg_frame_us"])
            .ok_or_else(|| format!("row `{label}` missing required `avg_us`"))?;
        let p50_us = read_u64_any(row_obj, &["p50_us", "p50_frame_us"])
            .ok_or_else(|| format!("row `{label}` missing required `p50_us`"))?;
        let p90_us = read_u64_any(row_obj, &["p90_us", "p90_frame_us"])
            .ok_or_else(|| format!("row `{label}` missing required `p90_us`"))?;
        let p99_us = read_u64_any(row_obj, &["p99_us", "p99_frame_us"])
            .ok_or_else(|| format!("row `{label}` missing required `p99_us`"))?;
        let max_us = read_u64_any(row_obj, &["max_us", "max_frame_us"])
            .ok_or_else(|| format!("row `{label}` missing required `max_us`"))?;
        let max_det_us = read_u64_any(row_obj, &["max_det_us", "det_max_us"]);
        let frame_count = read_u64_any(row_obj, &["frame_count", "frames"]);

        rows.push(evaluate_row(
            RawRowMetrics {
                label,
                frame_count,
                avg_us,
                p50_us,
                p90_us,
                p99_us,
                max_us,
                max_det_us,
            },
            ceilings,
        )?);
    }

    rows.sort_by(|a, b| a.label.cmp(&b.label));

    let mut violations = Vec::new();
    let mut passed_rows = 0usize;
    let mut worst_avg_us = 0u64;
    let mut worst_p50_us = 0u64;
    let mut worst_p90_us = 0u64;
    let mut worst_p99_us = 0u64;
    let mut worst_max_us = 0u64;
    let mut worst_det_us: Option<u64> = None;
    let mut worst_spike_ratio_x100 = 0u64;

    for r in &rows {
        if r.passed {
            passed_rows += 1;
        } else {
            violations.extend(r.violations.iter().cloned());
        }
        worst_avg_us = worst_avg_us.max(r.avg_us);
        worst_p50_us = worst_p50_us.max(r.p50_us);
        worst_p90_us = worst_p90_us.max(r.p90_us);
        worst_p99_us = worst_p99_us.max(r.p99_us);
        worst_max_us = worst_max_us.max(r.max_us);
        worst_spike_ratio_x100 = worst_spike_ratio_x100.max(r.spike_ratio_x100);
        if let Some(det) = r.max_det_us {
            worst_det_us = Some(worst_det_us.map_or(det, |cur| cur.max(det)));
        }
    }

    let failed_rows = rows.len() - passed_rows;
    let passed = failed_rows == 0;
    let report = McuLatencyGateReport {
        format: MCU_LATENCY_GATE_FORMAT.into(),
        version: MCU_LATENCY_GATE_VERSION,
        product: clean_product.to_string(),
        passed,
        row_count: rows.len(),
        passed_rows,
        failed_rows,
        ceilings,
        worst_avg_us,
        worst_p50_us,
        worst_p90_us,
        worst_p99_us,
        worst_max_us,
        worst_det_us,
        worst_spike_ratio_x100,
        worst_guaranteed_fps_x10: compute_guaranteed_fps_x10(worst_max_us),
        rows,
        violations,
    };
    let summary_md = render_mcu_latency_gate_markdown(&report);
    Ok((report, summary_md))
}

/// Renders a deterministic, host-path-free Markdown summary (`mcu-latency-gate.md`)
/// reporting strictly `AVG / P50 / P90 / P99 / MAX` (never `min`).
pub fn render_mcu_latency_gate_markdown(report: &McuLatencyGateReport) -> String {
    let mut out = String::with_capacity(1280);
    let status = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(out, "# MCU Worst-Case Latency Gate (`{}`)", report.product);
    let _ = writeln!(
        out,
        "\n- **Status:** `{status}` ({}/{} rows passed)",
        report.passed_rows, report.row_count
    );
    let _ = writeln!(
        out,
        "- **Worst Observed:** AVG {} us | P50 {} us | P90 {} us | P99 {} us | **MAX {} us** (Guaranteed Floor: {}.{} FPS | Spike Ratio: {}.{:02}x{})",
        report.worst_avg_us,
        report.worst_p50_us,
        report.worst_p90_us,
        report.worst_p99_us,
        report.worst_max_us,
        report.worst_guaranteed_fps_x10 / 10,
        report.worst_guaranteed_fps_x10 % 10,
        report.worst_spike_ratio_x100 / 100,
        report.worst_spike_ratio_x100 % 100,
        report
            .worst_det_us
            .map(|d| format!(" | MAX Det: {d} us"))
            .unwrap_or_default()
    );
    let _ = writeln!(
        out,
        "- **Ceilings:** `max_frame_us={}` | `p99_frame_us={}` | `max_det_us={}` | `max_spike_ratio={}.{:02}x`",
        report.ceilings.max_frame_us,
        report.ceilings.p99_frame_us,
        report.ceilings.max_det_us,
        report.ceilings.max_spike_ratio_x100 / 100,
        report.ceilings.max_spike_ratio_x100 % 100
    );

    out.push_str("\n## Per-Target Latency Breakdown (AVG / P50 / P90 / P99 / MAX)\n\n");
    out.push_str(
        "| Target | AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us) | MAX Det (us) | Spike (MAX/P50) | Floor FPS | Status |\n",
    );
    out.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
    for r in &report.rows {
        let det = r
            .max_det_us
            .map(|d| d.to_string())
            .unwrap_or_else(|| "-".into());
        let st = if r.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} | {} | **{}** | {det} | {}.{:02}x | {}.{} | `{st}` |",
            r.label,
            r.avg_us,
            r.p50_us,
            r.p90_us,
            r.p99_us,
            r.max_us,
            r.spike_ratio_x100 / 100,
            r.spike_ratio_x100 % 100,
            r.guaranteed_fps_x10 / 10,
            r.guaranteed_fps_x10 % 10
        );
    }

    if !report.violations.is_empty() {
        out.push_str("\n## Violations\n\n");
        for v in &report.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

/// Fail-closed verifier for a `gaia.mcu-latency-gate` v1 JSON payload against
/// optional stricter verifier-side [`McuLatencyCeilings`].
pub fn verify_mcu_latency_gate_bytes(
    report_bytes: &[u8],
    ceilings: McuLatencyCeilings,
) -> Result<McuLatencyGateVerifyReport, String> {
    let raw_val: Value = serde_json::from_slice(report_bytes)
        .map_err(|e| format!("parsing mcu-latency-gate.json: {e}"))?;
    reject_forbidden_min_keys(&raw_val, "")?;

    let report: McuLatencyGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("decoding McuLatencyGateReport: {e}"))?;
    if report.format != MCU_LATENCY_GATE_FORMAT || report.version != MCU_LATENCY_GATE_VERSION {
        return Err(format!(
            "latency gate report has format `{}` version {}, expected `{MCU_LATENCY_GATE_FORMAT}` version {MCU_LATENCY_GATE_VERSION}",
            report.format, report.version
        ));
    }
    if report.rows.is_empty() || report.rows.len() != report.row_count {
        return Err(format!(
            "latency gate report declares {} row(s), found {}",
            report.row_count,
            report.rows.len()
        ));
    }

    let mut violations = Vec::new();
    if !report.passed {
        violations.extend(report.violations.iter().cloned());
        if violations.is_empty() {
            violations.push("mcu-latency-gate report has passed=false".into());
        }
    }

    let mut worst_p99_us = 0u64;
    let mut worst_max_us = 0u64;
    let mut worst_det_us: Option<u64> = None;
    let mut worst_spike_ratio_x100 = 0u64;

    for r in &report.rows {
        let recomputed = evaluate_row(
            RawRowMetrics {
                label: r.label.clone(),
                frame_count: r.frame_count,
                avg_us: r.avg_us,
                p50_us: r.p50_us,
                p90_us: r.p90_us,
                p99_us: r.p99_us,
                max_us: r.max_us,
                max_det_us: r.max_det_us,
            },
            ceilings,
        )?;
        if r.spike_ratio_x100 != recomputed.spike_ratio_x100 {
            return Err(format!(
                "row `{}` spike_ratio_x100 ({}) does not match recomputed {}",
                r.label, r.spike_ratio_x100, recomputed.spike_ratio_x100
            ));
        }
        if !recomputed.passed {
            violations.extend(recomputed.violations);
        }
        worst_p99_us = worst_p99_us.max(r.p99_us);
        worst_max_us = worst_max_us.max(r.max_us);
        worst_spike_ratio_x100 = worst_spike_ratio_x100.max(r.spike_ratio_x100);
        if let Some(det) = r.max_det_us {
            worst_det_us = Some(worst_det_us.map_or(det, |cur| cur.max(det)));
        }
    }

    if worst_max_us != report.worst_max_us || worst_p99_us != report.worst_p99_us {
        return Err("mcu-latency-gate summary worst_max_us / worst_p99_us mismatch".into());
    }

    if !violations.is_empty() {
        return Err(format!(
            "mcu-latency-gate verification failed: {}",
            violations.join("; ")
        ));
    }

    Ok(McuLatencyGateVerifyReport {
        format: MCU_LATENCY_GATE_VERIFY_FORMAT.into(),
        version: MCU_LATENCY_GATE_VERIFY_VERSION,
        verified: true,
        product: report.product,
        row_count: report.row_count,
        worst_p99_us,
        worst_max_us,
        worst_det_us,
        worst_spike_ratio_x100,
        worst_guaranteed_fps_x10: compute_guaranteed_fps_x10(worst_max_us),
        ceilings,
    })
}

/// Pure-Rust zero-external-tool MCU worst-case `MAX` frame-time & detection
/// latency report generator (forbidding any `min` field).
#[node(
    id = "gaia.report.mcu-latency-gate",
    inputs(
        store,
        product,
        metrics_report,
        max_frame_us,
        p99_frame_us,
        max_det_us,
        max_spike_ratio_x100,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_latency_gate(
    store: &str,
    product: &str,
    metrics_report: Artifact,
    max_frame_us: u64,
    p99_frame_us: u64,
    max_det_us: u64,
    max_spike_ratio_x100: u64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);
    let clean_product = product.trim();
    if clean_product.is_empty() {
        return Err(fail("`product` must not be empty".into()));
    }
    let metrics_obj = metrics_report
        .object
        .object_ref()
        .ok_or_else(|| fail("`metrics_report` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", clean_product)
        .config("max_frame_us", max_frame_us.to_string())
        .config("p99_frame_us", p99_frame_us.to_string())
        .config("max_det_us", max_det_us.to_string())
        .config("max_spike_ratio_x100", max_spike_ratio_x100.to_string())
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("metrics_report", metrics_obj.digest)
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let raw =
                std::fs::read(resolve_artifact_file(&store.path(&metrics_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading metrics_report: {e}")))?;
            let ceilings = McuLatencyCeilings {
                max_frame_us,
                p99_frame_us,
                max_det_us,
                max_spike_ratio_x100,
            };
            let (report, summary_md) =
                evaluate_mcu_latency_gate(clean_product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "mcu-latency-gate `{}` failed: {}",
                    report.product,
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            write_file_0644(&work.dir().join(REPORT_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), summary_md.as_bytes()).map_err(fail)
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

/// Fail-closed verifier node enforcing hard worst-case `MAX` frame-time, P99,
/// detection latency, and `max/p50` spike ratio ceilings on a
/// `gaia.report.mcu-latency-gate` report.
#[node(
    id = "gaia.check.mcu-latency-gate",
    inputs(
        store,
        latency_report,
        max_frame_us,
        p99_frame_us,
        max_det_us,
        max_spike_ratio_x100
    ),
    outputs(report)
)]
pub fn check_mcu_latency_gate(
    store: &str,
    latency_report: Artifact,
    max_frame_us: u64,
    p99_frame_us: u64,
    max_det_us: u64,
    max_spike_ratio_x100: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let rep_obj = latency_report
        .object
        .object_ref()
        .ok_or_else(|| fail("`latency_report` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config("max_frame_us", max_frame_us.to_string())
        .config("p99_frame_us", p99_frame_us.to_string())
        .config("max_det_us", max_det_us.to_string())
        .config("max_spike_ratio_x100", max_spike_ratio_x100.to_string())
        .input("latency_report", rep_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw = std::fs::read(resolve_artifact_file(&store.path(&rep_obj)).map_err(fail)?)
                .map_err(|e| fail(format!("reading mcu-latency-gate.json: {e}")))?;
            let ceilings = McuLatencyCeilings {
                max_frame_us,
                p99_frame_us,
                max_det_us,
                max_spike_ratio_x100,
            };
            let report = verify_mcu_latency_gate_bytes(&raw, ceilings).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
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

    #[test]
    fn enforces_worst_case_max_ceilings_forbids_min_and_reproduces() {
        let work = tempfile::tempdir().expect("tempdir");
        let good_json = serde_json::to_vec_pretty(&json!({
            "boards": [
                {
                    "board": "mcu-a",
                    "resolution": "320x240",
                    "frame_count": 300,
                    "avg_us": 12400,
                    "p50_us": 12100,
                    "p90_us": 13200,
                    "p99_us": 14100,
                    "max_us": 15200,
                    "max_det_us": 4200
                },
                {
                    "board": "mcu-b",
                    "resolution": "640x480",
                    "frame_count": 300,
                    "avg_us": 24100,
                    "p50_us": 23800,
                    "p90_us": 25900,
                    "p99_us": 27400,
                    "max_us": 31000,
                    "max_det_us": 8100
                }
            ]
        }))
        .expect("json");
        let in_p = work.path().join("bench.json");
        std::fs::write(&in_p, &good_json).expect("w bench");

        let sa_path = work.path().join("store-a");
        let sb_path = work.path().join("store-b");
        let store_a = Store::open(&sa_path).expect("store a");
        let store_b = Store::open(&sb_path).expect("store b");
        let sa = sa_path.display().to_string();
        let sb = sb_path.display().to_string();

        let run = |store: &Store, sp: &str| {
            let art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&in_p).expect("put bench").into(),
            };
            let (rep, md) = report_mcu_latency_gate(
                sp,
                "vision-mcu",
                art,
                33333,
                30000,
                10000,
                150,
                true,
                &Ctx::new(),
            )
            .expect("report");
            let ver =
                check_mcu_latency_gate(sp, rep.clone(), 33333, 30000, 10000, 150, &Ctx::new())
                    .expect("verify");
            (rep, md, ver)
        };

        let (ra, mda, va) = run(&store_a, &sa);
        let (rb, mdb, vb) = run(&store_b, &sb);
        assert_eq!(ra.object, rb.object);
        assert_eq!(mda.object, mdb.object);
        assert_eq!(va.object, vb.object);

        let rep_text =
            std::fs::read_to_string(ra.object.path_in(&store_a).expect("ra")).expect("read ra");
        let md_text =
            std::fs::read_to_string(mda.object.path_in(&store_a).expect("mda")).expect("read mda");
        assert!(!rep_text.to_ascii_lowercase().contains("min_us"));
        assert!(!md_text.to_ascii_lowercase().contains("min (us)"));

        let rep: McuLatencyGateReport = serde_json::from_str(&rep_text).expect("parse rep");
        assert!(rep.passed);
        assert_eq!(rep.row_count, 2);
        assert_eq!(rep.worst_max_us, 31000);
        assert_eq!(rep.worst_det_us, Some(8100));
        assert_eq!(rep.worst_spike_ratio_x100, 130); // round(31000*100/23800) = 130

        // Fail-closed 1: Forbidden `min_us` field in input is rejected immediately.
        let bad_min = serde_json::to_vec(&json!({
            "board": "mcu-a",
            "min_us": 9000,
            "avg_us": 12000,
            "p50_us": 12000,
            "p90_us": 13000,
            "p99_us": 14000,
            "max_us": 15000
        }))
        .expect("bad min");
        let err_min = evaluate_mcu_latency_gate("p", &bad_min, McuLatencyCeilings::default())
            .expect_err("min_us must be rejected");
        assert!(
            err_min.contains("forbidden `min` latency metric key"),
            "{err_min}"
        );

        // Fail-closed 2: Worst-case MAX spike exceeds max_frame_us (even when AVG & P99 are well under!).
        let spike_json = serde_json::to_vec(&json!({
            "board": "mcu-a",
            "avg_us": 12000,
            "p50_us": 12000,
            "p90_us": 13000,
            "p99_us": 15000,
            "max_us": 41000,
            "max_det_us": 4000
        }))
        .expect("spike");
        let (sp_rep, _) = evaluate_mcu_latency_gate(
            "p",
            &spike_json,
            McuLatencyCeilings {
                max_frame_us: 33333,
                p99_frame_us: 20000,
                max_det_us: 10000,
                max_spike_ratio_x100: 200,
            },
        )
        .expect("eval spike");
        assert!(!sp_rep.passed);
        assert!(
            sp_rep.violations.iter().any(
                |v| v.contains("MAX frame time 41000 us exceeds max_frame_us ceiling 33333 us")
            ),
            "{:?}",
            sp_rep.violations
        );
        assert!(
            sp_rep
                .violations
                .iter()
                .any(|v| v.contains("spike ratio 3.42x")),
            "{:?}",
            sp_rep.violations
        );
    }
}
