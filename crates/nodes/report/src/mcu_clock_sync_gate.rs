//! `gaia.report.mcu-clock-sync-gate` & `gaia.check.mcu-clock-sync-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe multi-MCU fleet clock-discipline
//! and synchronized trigger readiness gate (schemas `gaia.mcu-clock-sync-gate` v1 /
//! `gaia.mcu-clock-sync-gate-verify` v1).
//!
//! Aligns with Daedalus's `#![no_std]` `McuFleetClockDiscipline` (`unlocked |
//! acquiring | locked | holdover`, Q8.8 crystal drift `drift_ppm_q8`) and
//! synchronized trigger telemetry (`trigger_skew_max_us`, `triggers_armed`,
//! `triggers_missed`). Strictly ingests `AVG / P50 / P90 / P99 / MAX` residual
//! and RTT quantiles while rejecting any forbidden `min` / `min_*` / `*_min`
//! key anywhere in the JSON input fail-closed.
//!
//! Fails closed when any target violates:
//! - `residual_us` or `rtt_us` quantile monotonicity (`p50 <= p90 <= p99 <= max`, `avg <= max`, `rtt_us.max > 0`)
//! - `triggers_missed > triggers_armed`
//! - `require_locked && lock_state != locked`
//! - `residual_us.p99 > max_residual_p99_us` or `residual_us.max > max_residual_us` (when ceiling > 0)
//! - `rtt_us.p99 > max_rtt_p99_us` (when ceiling > 0)
//! - `drift_ppm_q8.unsigned_abs() > max_abs_drift_ppm_q8` (when ceiling > 0)
//! - `trigger_skew_max_us > max_trigger_skew_us` (when ceiling > 0)
//! - `triggers_missed > max_triggers_missed`
//!
//! Emits deterministic, host-path-free, zero-timestamp `clock-sync-gate.json`
//! and `clock-sync-gate.md`, reproducible byte-for-byte across fresh stores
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

const REPORT_NAME: &str = "gaia.report.mcu-clock-sync-gate";
const CHECK_NAME: &str = "gaia.check.mcu-clock-sync-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "clock-sync-gate.json";
const SUMMARY_FILE: &str = "clock-sync-gate.md";
const VERIFY_FILE: &str = "clock-sync-gate-verify.json";

/// Schema identifier of [`McuClockSyncGateReport`].
pub const MCU_CLOCK_SYNC_GATE_FORMAT: &str = "gaia.mcu-clock-sync-gate";
/// Schema version of [`McuClockSyncGateReport`].
pub const MCU_CLOCK_SYNC_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuClockSyncGateVerifyReport`].
pub const MCU_CLOCK_SYNC_GATE_VERIFY_FORMAT: &str = "gaia.mcu-clock-sync-gate-verify";
/// Schema version of [`McuClockSyncGateVerifyReport`].
pub const MCU_CLOCK_SYNC_GATE_VERIFY_VERSION: u32 = 1;

/// Synchronization state matching Daedalus `ClockLockState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockSyncLockState {
    Unlocked,
    Acquiring,
    Locked,
    Holdover,
}

impl ClockSyncLockState {
    /// Parses a lock state label (`unlocked`, `acquiring`, `locked`, `holdover`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "unlocked" => Ok(Self::Unlocked),
            "acquiring" => Ok(Self::Acquiring),
            "locked" => Ok(Self::Locked),
            "holdover" => Ok(Self::Holdover),
            other => Err(format!(
                "unsupported clock `lock_state` `{other}` (expected `unlocked`, `acquiring`, `locked`, or `holdover`)"
            )),
        }
    }

    /// Canonical lowercase label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unlocked => "unlocked",
            Self::Acquiring => "acquiring",
            Self::Locked => "locked",
            Self::Holdover => "holdover",
        }
    }
}

/// Hard clock-discipline & synchronized-trigger ceilings enforced by [`evaluate_mcu_clock_sync_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuClockSyncCeilings {
    /// When `true`, every target must report `lock_state == locked`.
    pub require_locked: bool,
    /// Ceiling on `residual_us.p99_us` (`0` disables).
    pub max_residual_p99_us: u64,
    /// Ceiling on `residual_us.max_us` (`0` disables).
    pub max_residual_us: u64,
    /// Ceiling on `rtt_us.p99_us` (`0` disables).
    pub max_rtt_p99_us: u64,
    /// Symmetric ceiling on `|drift_ppm_q8|` (`256 = 1.0 ppm`; `0` disables).
    pub max_abs_drift_ppm_q8: u64,
    /// Ceiling on `trigger_skew_max_us` (`0` disables).
    pub max_trigger_skew_us: u64,
    /// Maximum allowed missed triggers (`0` enforces zero missed triggers).
    pub max_triggers_missed: u64,
}

/// Microsecond distribution quantiles (`AVG / P50 / P90 / P99 / MAX` only — never `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockSyncWindowUs {
    pub avg_us: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

/// One evaluated fleet clock & trigger target row, canonically sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuClockSyncRow {
    pub label: String,
    pub lock_state: ClockSyncLockState,
    pub residual_us: ClockSyncWindowUs,
    pub rtt_us: ClockSyncWindowUs,
    pub drift_ppm_q8: i64,
    pub trigger_skew_max_us: u64,
    pub triggers_armed: u64,
    pub triggers_missed: u64,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fleet clock-discipline & trigger readiness gate report (`clock-sync-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuClockSyncGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub ceilings: McuClockSyncCeilings,
    pub all_locked: bool,
    pub worst_residual_p99_us: u64,
    pub worst_residual_max_us: u64,
    pub worst_rtt_p99_us: u64,
    pub worst_rtt_max_us: u64,
    pub worst_abs_drift_ppm_q8: u64,
    pub worst_trigger_skew_max_us: u64,
    pub total_triggers_armed: u64,
    pub total_triggers_missed: u64,
    pub targets: Vec<McuClockSyncRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`clock-sync-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuClockSyncGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub all_locked: bool,
    pub worst_residual_p99_us: u64,
    pub worst_residual_max_us: u64,
    pub worst_rtt_p99_us: u64,
    pub worst_rtt_max_us: u64,
    pub worst_abs_drift_ppm_q8: u64,
    pub worst_trigger_skew_max_us: u64,
    pub total_triggers_armed: u64,
    pub total_triggers_missed: u64,
    pub ceilings: McuClockSyncCeilings,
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
pub fn reject_clock_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)?;
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let low = k.to_ascii_lowercase();
                if low == "min" || low.starts_with("min_") || low.ends_with("_min") {
                    let loc = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    return Err(format!(
                        "forbidden `min` metric key `{loc}` (only AVG/P50/P90/P99/MAX are permitted)"
                    ));
                }
                let next = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_clock_forbidden_min_keys(v, &next)?;
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let next = format!("{path}[{idx}]");
                reject_clock_forbidden_min_keys(item, &next)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Formats signed Q8.8 PPM crystal drift deterministically to 1 decimal place (`+12.5ppm`).
pub fn fmt_drift_ppm_q8_1dp(q8: i64) -> String {
    let sign = if q8 < 0 { "-" } else { "+" };
    let tenths = (q8.unsigned_abs().saturating_mul(10).saturating_add(128)) / 256;
    format!("{sign}{}.{}ppm", tenths / 10, tenths % 10)
}

/// Formats unsigned Q8.8 PPM bound deterministically to 1 decimal place (`100.0ppm`).
pub fn fmt_abs_ppm_q8_1dp(q8: u64) -> String {
    let tenths = (q8.saturating_mul(10).saturating_add(128)) / 256;
    format!("{}.{}ppm", tenths / 10, tenths % 10)
}

fn require_u64(
    obj: &serde_json::Map<String, Value>,
    keys: &[&str],
    ctx: &str,
) -> Result<u64, String> {
    for &k in keys {
        if let Some(v) = obj.get(k) {
            return v
                .as_u64()
                .ok_or_else(|| format!("{ctx}.{k} must be a non-negative integer"));
        }
    }
    Err(format!(
        "{ctx} missing required integer field `{}`",
        keys[0]
    ))
}

fn require_i64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<i64, String> {
    obj.get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("{ctx} missing required signed integer field `{key}`"))
}

fn validate_window(
    w: &ClockSyncWindowUs,
    ctx: &str,
    require_positive_max: bool,
) -> Result<(), String> {
    if require_positive_max && w.max_us == 0 {
        return Err(format!("{ctx}.max must be > 0"));
    }
    if !(w.p50_us <= w.p90_us && w.p90_us <= w.p99_us && w.p99_us <= w.max_us) {
        return Err(format!(
            "{ctx} quantiles must be non-decreasing (p50={} <= p90={} <= p99={} <= max={})",
            w.p50_us, w.p90_us, w.p99_us, w.max_us
        ));
    }
    if w.avg_us > w.max_us {
        return Err(format!(
            "{ctx} avg ({}) must not exceed max ({})",
            w.avg_us, w.max_us
        ));
    }
    Ok(())
}

fn parse_window(
    val: &Value,
    ctx: &str,
    require_positive_max: bool,
) -> Result<ClockSyncWindowUs, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let w = ClockSyncWindowUs {
        avg_us: require_u64(obj, &["avg", "avg_us"], ctx)?,
        p50_us: require_u64(obj, &["p50", "p50_us"], ctx)?,
        p90_us: require_u64(obj, &["p90", "p90_us"], ctx)?,
        p99_us: require_u64(obj, &["p99", "p99_us"], ctx)?,
        max_us: require_u64(obj, &["max", "max_us"], ctx)?,
    };
    validate_window(&w, ctx, require_positive_max)?;
    Ok(w)
}

fn evaluate_row_violations(row: &McuClockSyncRow, ceilings: McuClockSyncCeilings) -> Vec<String> {
    let mut v = Vec::new();
    if ceilings.require_locked && row.lock_state != ClockSyncLockState::Locked {
        v.push(format!(
            "target `{}` lock_state `{}` is not `locked`",
            row.label,
            row.lock_state.as_str()
        ));
    }
    if ceilings.max_residual_p99_us > 0 && row.residual_us.p99_us > ceilings.max_residual_p99_us {
        v.push(format!(
            "target `{}` residual_us.p99 {}us exceeds ceiling {}us",
            row.label, row.residual_us.p99_us, ceilings.max_residual_p99_us
        ));
    }
    if ceilings.max_residual_us > 0 && row.residual_us.max_us > ceilings.max_residual_us {
        v.push(format!(
            "target `{}` residual_us.max {}us exceeds ceiling {}us",
            row.label, row.residual_us.max_us, ceilings.max_residual_us
        ));
    }
    if ceilings.max_rtt_p99_us > 0 && row.rtt_us.p99_us > ceilings.max_rtt_p99_us {
        v.push(format!(
            "target `{}` rtt_us.p99 {}us exceeds ceiling {}us",
            row.label, row.rtt_us.p99_us, ceilings.max_rtt_p99_us
        ));
    }
    let abs_drift = row.drift_ppm_q8.unsigned_abs();
    if ceilings.max_abs_drift_ppm_q8 > 0 && abs_drift > ceilings.max_abs_drift_ppm_q8 {
        v.push(format!(
            "target `{}` |drift_ppm_q8| {abs_drift} ({}) exceeds ceiling {} ({})",
            row.label,
            fmt_abs_ppm_q8_1dp(abs_drift),
            ceilings.max_abs_drift_ppm_q8,
            fmt_abs_ppm_q8_1dp(ceilings.max_abs_drift_ppm_q8)
        ));
    }
    if ceilings.max_trigger_skew_us > 0 && row.trigger_skew_max_us > ceilings.max_trigger_skew_us {
        v.push(format!(
            "target `{}` trigger_skew_max_us {}us exceeds ceiling {}us",
            row.label, row.trigger_skew_max_us, ceilings.max_trigger_skew_us
        ));
    }
    if row.triggers_missed > ceilings.max_triggers_missed {
        v.push(format!(
            "target `{}` triggers_missed {} exceeds ceiling {}",
            row.label, row.triggers_missed, ceilings.max_triggers_missed
        ));
    }
    v
}

/// Evaluates raw fleet clock & synchronized trigger JSON into a deterministic
/// [`McuClockSyncGateReport`] and Markdown summary.
pub fn evaluate_mcu_clock_sync_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuClockSyncCeilings,
) -> Result<(McuClockSyncGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }

    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing clock-sync input JSON: {e}"))?;
    reject_clock_forbidden_min_keys(&val, "")?;

    let raw_targets: Vec<&Value> = if let Some(arr) = val.get("targets").and_then(Value::as_array) {
        arr.iter().collect()
    } else if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if val.is_object() {
        vec![&val]
    } else {
        return Err(
            "clock-sync JSON must be an object with `targets`, a target object, or an array of targets"
                .into(),
        );
    };
    if raw_targets.is_empty() {
        return Err("clock-sync JSON must contain at least one target".into());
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

        let state_raw = obj
            .get("lock_state")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx} missing required string field `lock_state`"))?;
        let lock_state = ClockSyncLockState::parse(state_raw)?;

        let res_val = obj
            .get("residual_us")
            .ok_or_else(|| format!("{ctx} missing required object field `residual_us`"))?;
        let residual_us = parse_window(res_val, &format!("{ctx}.residual_us"), false)?;

        let rtt_val = obj
            .get("rtt_us")
            .ok_or_else(|| format!("{ctx} missing required object field `rtt_us`"))?;
        let rtt_us = parse_window(rtt_val, &format!("{ctx}.rtt_us"), true)?;

        let drift_ppm_q8 = require_i64(obj, "drift_ppm_q8", &ctx)?;
        let trigger_skew_max_us = require_u64(obj, &["trigger_skew_max_us"], &ctx)?;
        let triggers_armed = require_u64(obj, &["triggers_armed"], &ctx)?;
        let triggers_missed = require_u64(obj, &["triggers_missed"], &ctx)?;
        if triggers_missed > triggers_armed {
            return Err(format!(
                "{ctx}.triggers_missed ({triggers_missed}) must not exceed triggers_armed ({triggers_armed})"
            ));
        }

        let mut row = McuClockSyncRow {
            label,
            lock_state,
            residual_us,
            rtt_us,
            drift_ppm_q8,
            trigger_skew_max_us,
            triggers_armed,
            triggers_missed,
            passed: true,
            violations: Vec::new(),
        };
        row.violations = evaluate_row_violations(&row, ceilings);
        row.passed = row.violations.is_empty();
        rows.push(row);
    }

    rows.sort_by(|a, b| a.label.cmp(&b.label));

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut all_locked = true;
    let mut worst_residual_p99_us = 0u64;
    let mut worst_residual_max_us = 0u64;
    let mut worst_rtt_p99_us = 0u64;
    let mut worst_rtt_max_us = 0u64;
    let mut worst_abs_drift_ppm_q8 = 0u64;
    let mut worst_trigger_skew_max_us = 0u64;
    let mut total_triggers_armed = 0u64;
    let mut total_triggers_missed = 0u64;
    let mut all_violations = Vec::new();

    for r in &rows {
        if r.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
        }
        all_locked &= r.lock_state == ClockSyncLockState::Locked;
        worst_residual_p99_us = worst_residual_p99_us.max(r.residual_us.p99_us);
        worst_residual_max_us = worst_residual_max_us.max(r.residual_us.max_us);
        worst_rtt_p99_us = worst_rtt_p99_us.max(r.rtt_us.p99_us);
        worst_rtt_max_us = worst_rtt_max_us.max(r.rtt_us.max_us);
        worst_abs_drift_ppm_q8 = worst_abs_drift_ppm_q8.max(r.drift_ppm_q8.unsigned_abs());
        worst_trigger_skew_max_us = worst_trigger_skew_max_us.max(r.trigger_skew_max_us);
        total_triggers_armed = total_triggers_armed.saturating_add(r.triggers_armed);
        total_triggers_missed = total_triggers_missed.saturating_add(r.triggers_missed);
        all_violations.extend(r.violations.iter().cloned());
    }

    let ok = failed_targets == 0 && all_violations.is_empty();

    let report = McuClockSyncGateReport {
        format: MCU_CLOCK_SYNC_GATE_FORMAT.into(),
        version: MCU_CLOCK_SYNC_GATE_VERSION,
        product: product.to_string(),
        pass: ok,
        passed: ok,
        verified: ok,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        ceilings,
        all_locked,
        worst_residual_p99_us,
        worst_residual_max_us,
        worst_rtt_p99_us,
        worst_rtt_max_us,
        worst_abs_drift_ppm_q8,
        worst_trigger_skew_max_us,
        total_triggers_armed,
        total_triggers_missed,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_clock_sync_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic, host-path-free Markdown summary for [`McuClockSyncGateReport`].
pub fn render_mcu_clock_sync_gate_markdown(r: &McuClockSyncGateReport) -> String {
    let mut out = String::new();
    let badge = if r.pass && r.verified { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# Multi-MCU Fleet Clock-Discipline & Synchronized Trigger Gate (`{}`) — {badge}\n",
        r.product
    );
    let _ = writeln!(
        out,
        "- **Targets:** {}/{} passed | **All Locked:** {} | **Worst Residual:** P99 {} us / MAX {} us",
        r.passed_targets,
        r.target_count,
        r.all_locked,
        r.worst_residual_p99_us,
        r.worst_residual_max_us
    );
    let _ = writeln!(
        out,
        "- **Sync RTT:** P99 {} us / MAX {} us | **Worst |Drift|:** {} (Q8 {}) | **Trigger Skew MAX:** {} us | **Triggers Missed/Armed:** {}/{}\n",
        r.worst_rtt_p99_us,
        r.worst_rtt_max_us,
        fmt_abs_ppm_q8_1dp(r.worst_abs_drift_ppm_q8),
        r.worst_abs_drift_ppm_q8,
        r.worst_trigger_skew_max_us,
        r.total_triggers_missed,
        r.total_triggers_armed
    );
    out.push_str("| Target | Lock State | Residual P50 / P99 / MAX (us) | RTT P99 / MAX (us) | Drift | Trigger Skew (us) | Missed / Armed | Status |\n");
    out.push_str("|---|---|---|---|---|---:|---:|---|\n");
    for t in &r.targets {
        let status = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {} / {} / {} | {} / {} | {} | {} | {}/{} | {} |",
            t.label,
            t.lock_state.as_str(),
            t.residual_us.p50_us,
            t.residual_us.p99_us,
            t.residual_us.max_us,
            t.rtt_us.p99_us,
            t.rtt_us.max_us,
            fmt_drift_ppm_q8_1dp(t.drift_ppm_q8),
            t.trigger_skew_max_us,
            t.triggers_missed,
            t.triggers_armed,
            status
        );
    }
    if !r.violations.is_empty() {
        out.push_str("\n## Violations\n\n");
        for v in &r.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

/// Pure-Rust fail-closed offline verifier for `clock-sync-gate.json`.
pub fn verify_mcu_clock_sync_gate_bytes(
    receipt_bytes: &[u8],
    expected_ceilings: McuClockSyncCeilings,
) -> Result<McuClockSyncGateVerifyReport, String> {
    let val: Value =
        serde_json::from_slice(receipt_bytes).map_err(|e| format!("parsing {REPORT_FILE}: {e}"))?;
    reject_clock_forbidden_min_keys(&val, "clock-sync-gate")?;

    let r: McuClockSyncGateReport =
        serde_json::from_value(val).map_err(|e| format!("deserializing {REPORT_FILE}: {e}"))?;
    if r.format != MCU_CLOCK_SYNC_GATE_FORMAT || r.version != MCU_CLOCK_SYNC_GATE_VERSION {
        return Err(format!(
            "{REPORT_FILE} has format `{}` v{}, expected `{MCU_CLOCK_SYNC_GATE_FORMAT}` v{MCU_CLOCK_SYNC_GATE_VERSION}",
            r.format, r.version
        ));
    }
    if r.product.trim().is_empty() {
        return Err(format!("{REPORT_FILE} has empty `product`"));
    }
    if !r.pass || !r.passed || !r.verified {
        return Err(format!(
            "{REPORT_FILE} is not passing (pass={}, passed={}, verified={})",
            r.pass, r.passed, r.verified
        ));
    }
    if r.targets.is_empty() || r.target_count != r.targets.len() {
        return Err(format!(
            "{REPORT_FILE} target_count ({}) does not match targets len ({})",
            r.target_count,
            r.targets.len()
        ));
    }

    let mut seen = BTreeSet::new();
    let mut prev_label: Option<&str> = None;
    let mut all_locked = true;
    let mut worst_res_p99 = 0u64;
    let mut worst_res_max = 0u64;
    let mut worst_rtt_p99 = 0u64;
    let mut worst_rtt_max = 0u64;
    let mut worst_drift = 0u64;
    let mut worst_skew = 0u64;
    let mut total_armed = 0u64;
    let mut total_missed = 0u64;

    for row in &r.targets {
        if row.label.trim().is_empty() || !seen.insert(row.label.as_str()) {
            return Err(format!(
                "{REPORT_FILE} has invalid or duplicate target label `{}`",
                row.label
            ));
        }
        if let Some(prev) = prev_label
            && prev > row.label.as_str()
        {
            return Err(format!("{REPORT_FILE} targets are not canonically sorted"));
        }
        prev_label = Some(row.label.as_str());

        validate_window(
            &row.residual_us,
            &format!("{}.residual_us", row.label),
            false,
        )?;
        validate_window(&row.rtt_us, &format!("{}.rtt_us", row.label), true)?;
        if row.triggers_missed > row.triggers_armed {
            return Err(format!(
                "{REPORT_FILE} target `{}` triggers_missed > triggers_armed",
                row.label
            ));
        }
        if !row.passed || !row.violations.is_empty() {
            return Err(format!("{REPORT_FILE} target `{}` did not pass", row.label));
        }

        let recheck = evaluate_row_violations(row, expected_ceilings);
        if !recheck.is_empty() {
            return Err(format!(
                "{REPORT_FILE} violates verifier ceilings: {}",
                recheck.join("; ")
            ));
        }

        all_locked &= row.lock_state == ClockSyncLockState::Locked;
        worst_res_p99 = worst_res_p99.max(row.residual_us.p99_us);
        worst_res_max = worst_res_max.max(row.residual_us.max_us);
        worst_rtt_p99 = worst_rtt_p99.max(row.rtt_us.p99_us);
        worst_rtt_max = worst_rtt_max.max(row.rtt_us.max_us);
        worst_drift = worst_drift.max(row.drift_ppm_q8.unsigned_abs());
        worst_skew = worst_skew.max(row.trigger_skew_max_us);
        total_armed = total_armed.saturating_add(row.triggers_armed);
        total_missed = total_missed.saturating_add(row.triggers_missed);
    }

    if r.passed_targets != r.targets.len()
        || r.failed_targets != 0
        || r.all_locked != all_locked
        || r.worst_residual_p99_us != worst_res_p99
        || r.worst_residual_max_us != worst_res_max
        || r.worst_rtt_p99_us != worst_rtt_p99
        || r.worst_rtt_max_us != worst_rtt_max
        || r.worst_abs_drift_ppm_q8 != worst_drift
        || r.worst_trigger_skew_max_us != worst_skew
        || r.total_triggers_armed != total_armed
        || r.total_triggers_missed != total_missed
        || !r.violations.is_empty()
    {
        return Err(format!(
            "{REPORT_FILE} aggregate metrics do not match target rows"
        ));
    }

    Ok(McuClockSyncGateVerifyReport {
        format: MCU_CLOCK_SYNC_GATE_VERIFY_FORMAT.into(),
        version: MCU_CLOCK_SYNC_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: r.product,
        target_count: r.target_count,
        all_locked,
        worst_residual_p99_us: worst_res_p99,
        worst_residual_max_us: worst_res_max,
        worst_rtt_p99_us: worst_rtt_p99,
        worst_rtt_max_us: worst_rtt_max,
        worst_abs_drift_ppm_q8: worst_drift,
        worst_trigger_skew_max_us: worst_skew,
        total_triggers_armed: total_armed,
        total_triggers_missed: total_missed,
        ceilings: expected_ceilings,
        receipt_sha256: Digest::of_bytes(receipt_bytes).hex(),
    })
}

/// Pure-Rust zero-external-tool multi-MCU fleet clock-discipline & synchronized
/// trigger readiness gate.
#[node(
    id = "gaia.report.mcu-clock-sync-gate",
    inputs(
        store,
        clock_sync_json,
        product,
        require_locked,
        max_residual_p99_us,
        max_residual_us,
        max_rtt_p99_us,
        max_abs_drift_ppm_q8,
        max_trigger_skew_us,
        max_triggers_missed,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_clock_sync_gate(
    store: &str,
    clock_sync_json: Artifact,
    product: &str,
    require_locked: bool,
    max_residual_p99_us: u64,
    max_residual_us: u64,
    max_rtt_p99_us: u64,
    max_abs_drift_ppm_q8: u64,
    max_trigger_skew_us: u64,
    max_triggers_missed: u64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let ceilings = McuClockSyncCeilings {
        require_locked,
        max_residual_p99_us,
        max_residual_us,
        max_rtt_p99_us,
        max_abs_drift_ppm_q8,
        max_trigger_skew_us,
        max_triggers_missed,
    };

    let in_obj = clock_sync_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`clock_sync_json` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product.trim())
        .config("require_locked", require_locked.to_string())
        .config("max_residual_p99_us", max_residual_p99_us.to_string())
        .config("max_residual_us", max_residual_us.to_string())
        .config("max_rtt_p99_us", max_rtt_p99_us.to_string())
        .config("max_abs_drift_ppm_q8", max_abs_drift_ppm_q8.to_string())
        .config("max_trigger_skew_us", max_trigger_skew_us.to_string())
        .config("max_triggers_missed", max_triggers_missed.to_string())
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("clock_sync_json", in_obj.digest)
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let raw = std::fs::read(resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?)
                .map_err(|e| fail(format!("reading clock_sync_json: {e}")))?;
            let (report, md) =
                evaluate_mcu_clock_sync_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "fleet clock-sync gate failed for `{}`: {}",
                    report.product,
                    report.violations.join("; ")
                )));
            }
            let mut json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            json.push(b'\n');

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

/// Fail-closed verifier independently validating `clock-sync-gate.json` against
/// lock state, residual/RTT/drift/skew/missed ceilings, quantile monotonicity,
/// zero `min` keys, and aggregate consistency.
#[node(
    id = "gaia.check.mcu-clock-sync-gate",
    inputs(
        store,
        receipt,
        require_locked,
        max_residual_p99_us,
        max_residual_us,
        max_rtt_p99_us,
        max_abs_drift_ppm_q8,
        max_trigger_skew_us,
        max_triggers_missed
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_clock_sync_gate(
    store: &str,
    receipt: Artifact,
    require_locked: bool,
    max_residual_p99_us: u64,
    max_residual_us: u64,
    max_rtt_p99_us: u64,
    max_abs_drift_ppm_q8: u64,
    max_trigger_skew_us: u64,
    max_triggers_missed: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let ceilings = McuClockSyncCeilings {
        require_locked,
        max_residual_p99_us,
        max_residual_us,
        max_rtt_p99_us,
        max_abs_drift_ppm_q8,
        max_trigger_skew_us,
        max_triggers_missed,
    };

    let rec_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config("require_locked", require_locked.to_string())
        .config("max_residual_p99_us", max_residual_p99_us.to_string())
        .config("max_residual_us", max_residual_us.to_string())
        .config("max_rtt_p99_us", max_rtt_p99_us.to_string())
        .config("max_abs_drift_ppm_q8", max_abs_drift_ppm_q8.to_string())
        .config("max_trigger_skew_us", max_trigger_skew_us.to_string())
        .config("max_triggers_missed", max_triggers_missed.to_string())
        .input("receipt", rec_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw = std::fs::read(resolve_artifact_file(&store.path(&rec_obj)).map_err(fail)?)
                .map_err(|e| fail(format!("reading receipt: {e}")))?;
            let verified = verify_mcu_clock_sync_gate_bytes(&raw, ceilings).map_err(fail)?;
            let mut json = serde_json::to_vec_pretty(&verified)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            json.push(b'\n');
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

    fn sample_ceilings() -> McuClockSyncCeilings {
        McuClockSyncCeilings {
            require_locked: true,
            max_residual_p99_us: 500,
            max_residual_us: 1000,
            max_rtt_p99_us: 25_000,
            max_abs_drift_ppm_q8: 25_600,
            max_trigger_skew_us: 500,
            max_triggers_missed: 0,
        }
    }

    fn sample_input() -> Value {
        json!({
            "targets": [
                {
                    "label": "node-b",
                    "lock_state": "locked",
                    "residual_us": { "avg": 58, "p50": 52, "p90": 95, "p99": 120, "max": 165 },
                    "rtt_us": { "avg": 4100, "p50": 3900, "p90": 5200, "p99": 6100, "max": 7400 },
                    "drift_ppm_q8": -3200,
                    "trigger_skew_max_us": 180,
                    "triggers_armed": 300,
                    "triggers_missed": 0
                },
                {
                    "label": "node-a",
                    "lock_state": "locked",
                    "residual_us": { "avg": 40, "p50": 36, "p90": 70, "p99": 95, "max": 140 },
                    "rtt_us": { "avg": 2800, "p50": 2600, "p90": 3600, "p99": 4400, "max": 5200 },
                    "drift_ppm_q8": 2048,
                    "trigger_skew_max_us": 110,
                    "triggers_armed": 300,
                    "triggers_missed": 0
                }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_fleet_clock_sync_gate_reproducibly() {
        let bytes = serde_json::to_vec_pretty(&sample_input()).expect("json");
        let (rep, md) =
            evaluate_mcu_clock_sync_gate("demo-clock", &bytes, sample_ceilings()).expect("clean");
        assert!(rep.pass && rep.passed && rep.verified);
        assert_eq!(rep.target_count, 2);
        assert_eq!(rep.passed_targets, 2);
        assert_eq!(rep.failed_targets, 0);
        // Canonically sorted (`node-a` before `node-b`).
        assert_eq!(rep.targets[0].label, "node-a");
        assert_eq!(rep.targets[1].label, "node-b");
        assert!(rep.all_locked);
        assert_eq!(rep.worst_residual_p99_us, 120);
        assert_eq!(rep.worst_residual_max_us, 165);
        assert_eq!(rep.worst_rtt_p99_us, 6100);
        assert_eq!(rep.worst_rtt_max_us, 7400);
        assert_eq!(rep.worst_abs_drift_ppm_q8, 3200);
        assert_eq!(rep.worst_trigger_skew_max_us, 180);
        assert_eq!(rep.total_triggers_armed, 600);
        assert_eq!(rep.total_triggers_missed, 0);
        assert_eq!(fmt_drift_ppm_q8_1dp(-3200), "-12.5ppm");
        assert!(md.contains("PASS"));
        assert!(!md.to_ascii_lowercase().contains("min_"));

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("serialize");
        let ver = verify_mcu_clock_sync_gate_bytes(&rep_bytes, sample_ceilings()).expect("verify");
        assert!(ver.pass && ver.verified);
        assert_eq!(ver.worst_residual_p99_us, 120);
        assert_eq!(ver.worst_trigger_skew_max_us, 180);

        // Tighter verifier ceiling fails closed even on a previously passing receipt.
        let strict = McuClockSyncCeilings {
            max_trigger_skew_us: 150,
            ..sample_ceilings()
        };
        let err = verify_mcu_clock_sync_gate_bytes(&rep_bytes, strict)
            .expect_err("tighter trigger skew ceiling must fail");
        assert!(
            err.contains("trigger_skew_max_us 180us exceeds ceiling 150us"),
            "{err}"
        );
    }

    #[test]
    fn fails_closed_on_min_keys_holdover_drift_skew_missed_and_non_monotonic() {
        // Forbidden min key
        let mut bad_min = sample_input();
        bad_min["targets"][0]["residual_us"]["min"] = json!(5);
        let err = evaluate_mcu_clock_sync_gate(
            "demo",
            &serde_json::to_vec(&bad_min).expect("s"),
            sample_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // Non-monotonic residual quantiles
        let mut bad_mono = sample_input();
        bad_mono["targets"][0]["residual_us"]["p90"] = json!(200);
        let err = evaluate_mcu_clock_sync_gate(
            "demo",
            &serde_json::to_vec(&bad_mono).expect("s"),
            sample_ceilings(),
        )
        .expect_err("non-monotonic residual must fail");
        assert!(err.contains("non-decreasing"), "{err}");

        // Holdover + excess residual + excess RTT + excessive drift + excess skew + missed trigger
        let mut bad = sample_input();
        bad["targets"][0]["lock_state"] = json!("holdover");
        bad["targets"][0]["residual_us"] =
            json!({ "avg": 700, "p50": 650, "p90": 900, "p99": 1200, "max": 1800 });
        bad["targets"][0]["rtt_us"] =
            json!({ "avg": 18000, "p50": 16000, "p90": 24000, "p99": 32000, "max": 40000 });
        bad["targets"][0]["drift_ppm_q8"] = json!(-32000);
        bad["targets"][0]["trigger_skew_max_us"] = json!(900);
        bad["targets"][0]["triggers_missed"] = json!(2);
        let (rep, _) = evaluate_mcu_clock_sync_gate(
            "demo",
            &serde_json::to_vec(&bad).expect("s"),
            sample_ceilings(),
        )
        .expect("evaluates violations");
        assert!(!rep.pass);
        assert_eq!(rep.failed_targets, 1);
        assert_eq!(rep.violations.len(), 7, "{:?}", rep.violations);
    }
}
