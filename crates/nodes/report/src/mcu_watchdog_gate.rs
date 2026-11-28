//! `gaia.report.mcu-watchdog-gate` & `gaia.check.mcu-watchdog-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe multi-task cooperative watchdog
//! and soak readiness gate (schemas `gaia.mcu-watchdog-gate` v1 /
//! `gaia.mcu-watchdog-gate-verify` v1).
//!
//! Aligns with Daedalus's `#![no_std]` `McuWatchdogSupervisor` (cooperative
//! per-task heartbeats, critical vs non-critical deadlines, `hung_critical_mask`,
//! hardware WDT starvation events, and rolling `AVG / P50 / P90 / P99 / MAX`
//! inter-heartbeat gap quantiles strictly omitting `min`).
//!
//! Fails closed when any target or task violates:
//! - empty `tasks`, duplicate task names, `timeout_ms == 0`, or non-monotonic
//!   `heartbeat_gap_ms` (`p50_ms <= p90_ms <= p99_ms <= max_ms`, `avg_ms <= max_ms`)
//! - `require_zero_starvations && wdt_starvation_events > 0`
//! - `require_zero_hung_critical && hung_critical_mask != 0`
//! - `max_critical_utilization_permille > 0` and any critical task's
//!   `max_ms * 1000 / timeout_ms > max_critical_utilization_permille`
//! - `required_soak_duration_ms > 0 && soak_duration_ms < required_soak_duration_ms`
//! - any forbidden `min` / `min_*` / `*_min` key anywhere in the JSON input
//!
//! Emits deterministic, host-path-free, zero-timestamp `watchdog-gate.json`
//! and `watchdog-gate.md`, reproducible byte-for-byte across fresh stores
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

const REPORT_NAME: &str = "gaia.report.mcu-watchdog-gate";
const CHECK_NAME: &str = "gaia.check.mcu-watchdog-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "watchdog-gate.json";
const SUMMARY_FILE: &str = "watchdog-gate.md";
const VERIFY_FILE: &str = "watchdog-gate-verify.json";

/// Schema identifier of [`McuWatchdogGateReport`].
pub const MCU_WATCHDOG_GATE_FORMAT: &str = "gaia.mcu-watchdog-gate";
/// Schema version of [`McuWatchdogGateReport`].
pub const MCU_WATCHDOG_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuWatchdogGateVerifyReport`].
pub const MCU_WATCHDOG_GATE_VERIFY_FORMAT: &str = "gaia.mcu-watchdog-gate-verify";
/// Schema version of [`McuWatchdogGateVerifyReport`].
pub const MCU_WATCHDOG_GATE_VERIFY_VERSION: u32 = 1;

/// Hard cooperative-watchdog & soak readiness ceilings enforced by [`evaluate_mcu_watchdog_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuWatchdogCeilings {
    /// When `true`, every target must report `wdt_starvation_events == 0`.
    pub require_zero_starvations: bool,
    /// When `true`, every target must report `hung_critical_mask == 0`.
    pub require_zero_hung_critical: bool,
    /// Hard ceiling on critical-task utilization (`max_ms * 1000 / timeout_ms`, `0..=1000`; `0` disables).
    pub max_critical_utilization_permille: u64,
    /// Floor on per-target soak duration in milliseconds (`0` disables).
    pub required_soak_duration_ms: u64,
}

/// Millisecond inter-heartbeat gap quantiles (`AVG / P50 / P90 / P99 / MAX` only — never `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogGapWindowMs {
    pub avg_ms: u64,
    pub p50_ms: u64,
    pub p90_ms: u64,
    pub p99_ms: u64,
    pub max_ms: u64,
}

/// One evaluated supervised task row, canonically sorted by `name`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuWatchdogTaskRow {
    pub name: String,
    pub critical: bool,
    pub timeout_ms: u64,
    pub heartbeat_gap_ms: WatchdogGapWindowMs,
    pub overdue_count: u64,
    pub utilization_permille: u64,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// One evaluated multi-task cooperative watchdog soak target row, canonically sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuWatchdogTargetRow {
    pub label: String,
    pub task_count: usize,
    pub critical_task_count: usize,
    pub hung_critical_mask: u32,
    pub wdt_starvation_events: u64,
    pub soak_duration_ms: u64,
    pub total_overdue_count: u64,
    pub worst_critical_utilization_permille: u64,
    pub worst_critical_gap_p99_ms: u64,
    pub worst_critical_gap_max_ms: u64,
    pub tasks: Vec<McuWatchdogTaskRow>,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic Multi-Task Cooperative Watchdog & Soak Readiness Gate report (`watchdog-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuWatchdogGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub ceilings: McuWatchdogCeilings,
    pub total_tasks: usize,
    pub total_critical_tasks: usize,
    pub total_starvation_events: u64,
    pub union_hung_critical_mask: u32,
    pub total_overdue_count: u64,
    pub worst_critical_utilization_permille: u64,
    pub worst_critical_gap_p99_ms: u64,
    pub worst_critical_gap_max_ms: u64,
    pub floor_soak_duration_ms: u64,
    pub targets: Vec<McuWatchdogTargetRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`watchdog-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuWatchdogGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub total_tasks: usize,
    pub total_critical_tasks: usize,
    pub total_starvation_events: u64,
    pub union_hung_critical_mask: u32,
    pub total_overdue_count: u64,
    pub worst_critical_utilization_permille: u64,
    pub worst_critical_gap_p99_ms: u64,
    pub worst_critical_gap_max_ms: u64,
    pub floor_soak_duration_ms: u64,
    pub ceilings: McuWatchdogCeilings,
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
pub fn reject_watchdog_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` watchdog metric key `{loc}`: only AVG/P50/P90/P99/MAX are permitted"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_watchdog_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let child = format!("{path}[{i}]");
                reject_watchdog_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Computes integer floor utilization in permille (`max_ms * 1000 / timeout_ms`).
pub fn compute_watchdog_utilization_permille(max_ms: u64, timeout_ms: u64) -> u64 {
    let Some(den) = (timeout_ms as u128).checked_mul(1).filter(|&d| d > 0) else {
        return 0;
    };
    let num = (max_ms as u128).saturating_mul(1000);
    u64::try_from(num / den).unwrap_or(u64::MAX)
}

/// Formats permille (`0..=1000+`) as a percentage with 1 decimal place (e.g. `625` -> `"62.5%"`).
pub fn fmt_watchdog_utilization_1dp(permille: u64) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
}

/// Formats a 32-bit hung-critical bitmask as lowercase 8-digit hex (`0x00000000`).
pub fn fmt_hung_mask_hex(mask: u32) -> String {
    format!("0x{mask:08x}")
}

fn require_u64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    obj.get(key)
        .ok_or_else(|| format!("{ctx} missing required integer field `{key}`"))?
        .as_u64()
        .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer"))
}

fn validate_gap_window(w: WatchdogGapWindowMs, ctx: &str) -> Result<(), String> {
    if !(w.p50_ms <= w.p90_ms && w.p90_ms <= w.p99_ms && w.p99_ms <= w.max_ms) {
        return Err(format!(
            "{ctx} heartbeat_gap_ms is non-monotonic (p50={} <= p90={} <= p99={} <= max={} required)",
            w.p50_ms, w.p90_ms, w.p99_ms, w.max_ms
        ));
    }
    if w.avg_ms > w.max_ms {
        return Err(format!(
            "{ctx} heartbeat_gap_ms avg_ms ({}) exceeds max_ms ({})",
            w.avg_ms, w.max_ms
        ));
    }
    Ok(())
}

fn parse_gap_window(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<WatchdogGapWindowMs, String> {
    let gap_ctx = format!("{ctx}.heartbeat_gap_ms");
    let gap_obj = obj
        .get("heartbeat_gap_ms")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{ctx} missing required object field `heartbeat_gap_ms`"))?;
    let w = WatchdogGapWindowMs {
        avg_ms: require_u64(gap_obj, "avg_ms", &gap_ctx)?,
        p50_ms: require_u64(gap_obj, "p50_ms", &gap_ctx)?,
        p90_ms: require_u64(gap_obj, "p90_ms", &gap_ctx)?,
        p99_ms: require_u64(gap_obj, "p99_ms", &gap_ctx)?,
        max_ms: require_u64(gap_obj, "max_ms", &gap_ctx)?,
    };
    validate_gap_window(w, ctx)?;
    Ok(w)
}

fn validate_ceilings(ceilings: McuWatchdogCeilings) -> Result<(), String> {
    if ceilings.max_critical_utilization_permille > 1000 {
        return Err(format!(
            "`max_critical_utilization_permille` ({}) must be in 0..=1000",
            ceilings.max_critical_utilization_permille
        ));
    }
    Ok(())
}

fn evaluate_task_violations(
    target_label: &str,
    task: &McuWatchdogTaskRow,
    ceilings: McuWatchdogCeilings,
) -> Vec<String> {
    let mut v = Vec::new();
    if task.critical
        && ceilings.max_critical_utilization_permille > 0
        && task.utilization_permille > ceilings.max_critical_utilization_permille
    {
        v.push(format!(
            "target `{target_label}` critical task `{}` utilization {} ({}/{} ms) exceeds ceiling {}",
            task.name,
            fmt_watchdog_utilization_1dp(task.utilization_permille),
            task.heartbeat_gap_ms.max_ms,
            task.timeout_ms,
            fmt_watchdog_utilization_1dp(ceilings.max_critical_utilization_permille)
        ));
    }
    v
}

fn evaluate_target_violations(
    row: &McuWatchdogTargetRow,
    ceilings: McuWatchdogCeilings,
) -> Vec<String> {
    let mut v = Vec::new();
    if ceilings.require_zero_starvations && row.wdt_starvation_events > 0 {
        v.push(format!(
            "target `{}` reported {} WDT starvation event(s)",
            row.label, row.wdt_starvation_events
        ));
    }
    if ceilings.require_zero_hung_critical && row.hung_critical_mask != 0 {
        v.push(format!(
            "target `{}` has non-zero hung_critical_mask {}",
            row.label,
            fmt_hung_mask_hex(row.hung_critical_mask)
        ));
    }
    if ceilings.required_soak_duration_ms > 0
        && row.soak_duration_ms < ceilings.required_soak_duration_ms
    {
        v.push(format!(
            "target `{}` soak_duration_ms {}ms below required_soak_duration_ms {}ms",
            row.label, row.soak_duration_ms, ceilings.required_soak_duration_ms
        ));
    }
    for task in &row.tasks {
        v.extend(evaluate_task_violations(&row.label, task, ceilings));
    }
    v
}

/// Evaluates raw Multi-Task Cooperative Watchdog & Soak telemetry JSON into a deterministic
/// [`McuWatchdogGateReport`] and Markdown summary.
pub fn evaluate_mcu_watchdog_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuWatchdogCeilings,
) -> Result<(McuWatchdogGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }
    validate_ceilings(ceilings)?;

    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing watchdog soak input JSON: {e}"))?;
    reject_watchdog_forbidden_min_keys(&val, "")?;

    let raw_targets: Vec<&Value> = if let Some(arr) = val.get("targets").and_then(Value::as_array) {
        arr.iter().collect()
    } else if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if val.is_object() {
        vec![&val]
    } else {
        return Err(
            "watchdog soak JSON must be an object with `targets`, a target object, or an array of targets"
                .into(),
        );
    };
    if raw_targets.is_empty() {
        return Err("watchdog soak JSON must contain at least one target".into());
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

        let raw_tasks = obj
            .get("tasks")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{ctx} missing required array field `tasks`"))?;
        if raw_tasks.is_empty() {
            return Err(format!("{ctx}.tasks must contain at least one task"));
        }

        let hung_raw = require_u64(obj, "hung_critical_mask", &ctx)?;
        let hung_critical_mask = u32::try_from(hung_raw).map_err(|_| {
            format!("{ctx}.hung_critical_mask {hung_raw} exceeds 32-bit mask range")
        })?;
        let wdt_starvation_events = require_u64(obj, "wdt_starvation_events", &ctx)?;
        let soak_duration_ms = require_u64(obj, "soak_duration_ms", &ctx)?;

        let mut seen_tasks = BTreeSet::new();
        let mut tasks = Vec::with_capacity(raw_tasks.len());
        for (tidx, tval) in raw_tasks.iter().enumerate() {
            let tctx = format!("{ctx}.tasks[{tidx}]");
            let tobj = tval
                .as_object()
                .ok_or_else(|| format!("{tctx} must be a JSON object"))?;
            let name = tobj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("{tctx} missing required non-empty string `name`"))?
                .to_string();
            if !seen_tasks.insert(name.clone()) {
                return Err(format!(
                    "target `{label}` contains duplicate task name `{name}`"
                ));
            }
            let critical = tobj
                .get("critical")
                .and_then(Value::as_bool)
                .ok_or_else(|| format!("{tctx} missing required boolean field `critical`"))?;
            let timeout_ms = require_u64(tobj, "timeout_ms", &tctx)?;
            if timeout_ms == 0 {
                return Err(format!("{tctx}.timeout_ms must be >= 1"));
            }
            let heartbeat_gap_ms = parse_gap_window(tobj, &tctx)?;
            let overdue_count = require_u64(tobj, "overdue_count", &tctx)?;
            let utilization_permille =
                compute_watchdog_utilization_permille(heartbeat_gap_ms.max_ms, timeout_ms);

            let mut trow = McuWatchdogTaskRow {
                name,
                critical,
                timeout_ms,
                heartbeat_gap_ms,
                overdue_count,
                utilization_permille,
                passed: true,
                violations: Vec::new(),
            };
            trow.violations = evaluate_task_violations(&label, &trow, ceilings);
            trow.passed = trow.violations.is_empty();
            tasks.push(trow);
        }
        tasks.sort_by(|a, b| a.name.cmp(&b.name));

        let mut critical_task_count = 0usize;
        let mut total_overdue_count = 0u64;
        let mut worst_critical_utilization_permille = 0u64;
        let mut worst_critical_gap_p99_ms = 0u64;
        let mut worst_critical_gap_max_ms = 0u64;
        for t in &tasks {
            total_overdue_count = total_overdue_count.saturating_add(t.overdue_count);
            if t.critical {
                critical_task_count += 1;
                worst_critical_utilization_permille =
                    worst_critical_utilization_permille.max(t.utilization_permille);
                worst_critical_gap_p99_ms =
                    worst_critical_gap_p99_ms.max(t.heartbeat_gap_ms.p99_ms);
                worst_critical_gap_max_ms =
                    worst_critical_gap_max_ms.max(t.heartbeat_gap_ms.max_ms);
            }
        }

        let mut row = McuWatchdogTargetRow {
            label,
            task_count: tasks.len(),
            critical_task_count,
            hung_critical_mask,
            wdt_starvation_events,
            soak_duration_ms,
            total_overdue_count,
            worst_critical_utilization_permille,
            worst_critical_gap_p99_ms,
            worst_critical_gap_max_ms,
            tasks,
            passed: true,
            violations: Vec::new(),
        };
        row.violations = evaluate_target_violations(&row, ceilings);
        row.passed = row.violations.is_empty();
        rows.push(row);
    }

    rows.sort_by(|a, b| a.label.cmp(&b.label));

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut total_tasks = 0usize;
    let mut total_critical_tasks = 0usize;
    let mut total_starvation_events = 0u64;
    let mut union_hung_critical_mask = 0u32;
    let mut total_overdue_count = 0u64;
    let mut worst_critical_utilization_permille = 0u64;
    let mut worst_critical_gap_p99_ms = 0u64;
    let mut worst_critical_gap_max_ms = 0u64;
    let mut floor_soak_duration_ms = u64::MAX;
    let mut all_violations = Vec::new();

    for r in &rows {
        if r.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
        }
        total_tasks = total_tasks.saturating_add(r.task_count);
        total_critical_tasks = total_critical_tasks.saturating_add(r.critical_task_count);
        total_starvation_events = total_starvation_events.saturating_add(r.wdt_starvation_events);
        union_hung_critical_mask |= r.hung_critical_mask;
        total_overdue_count = total_overdue_count.saturating_add(r.total_overdue_count);
        worst_critical_utilization_permille =
            worst_critical_utilization_permille.max(r.worst_critical_utilization_permille);
        worst_critical_gap_p99_ms = worst_critical_gap_p99_ms.max(r.worst_critical_gap_p99_ms);
        worst_critical_gap_max_ms = worst_critical_gap_max_ms.max(r.worst_critical_gap_max_ms);
        floor_soak_duration_ms = floor_soak_duration_ms.min(r.soak_duration_ms);
        all_violations.extend(r.violations.iter().cloned());
    }

    let passed = failed_targets == 0 && all_violations.is_empty();
    let report = McuWatchdogGateReport {
        format: MCU_WATCHDOG_GATE_FORMAT.into(),
        version: MCU_WATCHDOG_GATE_VERSION,
        product: product.into(),
        pass: passed,
        passed,
        verified: passed,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        ceilings,
        total_tasks,
        total_critical_tasks,
        total_starvation_events,
        union_hung_critical_mask,
        total_overdue_count,
        worst_critical_utilization_permille,
        worst_critical_gap_p99_ms,
        worst_critical_gap_max_ms,
        floor_soak_duration_ms,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_watchdog_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic, host-path-free PR-ready Markdown summary for [`McuWatchdogGateReport`].
pub fn render_mcu_watchdog_gate_markdown(r: &McuWatchdogGateReport) -> String {
    let mut out = String::with_capacity(1024);
    let badge = if r.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# Multi-Task Cooperative Watchdog & Soak Readiness Gate — `{}` ({badge})",
        r.product
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- **Targets:** {}/{} passed | **Tasks:** {} ({} critical) | **Starvations:** {} | **Hung Mask:** `{}`",
        r.passed_targets,
        r.target_count,
        r.total_tasks,
        r.total_critical_tasks,
        r.total_starvation_events,
        fmt_hung_mask_hex(r.union_hung_critical_mask)
    );
    let _ = writeln!(
        out,
        "- **Worst Critical Util:** {} (ceiling {}) | **Worst Critical Gap P99/MAX:** {}/{} ms | **Floor Soak:** {} ms (required {} ms) | **Overdue:** {}",
        fmt_watchdog_utilization_1dp(r.worst_critical_utilization_permille),
        fmt_watchdog_utilization_1dp(r.ceilings.max_critical_utilization_permille),
        r.worst_critical_gap_p99_ms,
        r.worst_critical_gap_max_ms,
        r.floor_soak_duration_ms,
        r.ceilings.required_soak_duration_ms,
        r.total_overdue_count
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Task | Critical | Timeout (ms) | Gap AVG/P50/P90/P99/MAX (ms) | Util | Overdue | Soak (ms) | Starve | Hung Mask | Status |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |"
    );
    for target in &r.targets {
        for t in &target.tasks {
            let g = t.heartbeat_gap_ms;
            let _ = writeln!(
                out,
                "| `{}` | `{}` | {} | {} | {}/{}/{}/{}/{} | {} | {} | {} | {} | `{}` | {} |",
                target.label,
                t.name,
                if t.critical { "yes" } else { "no" },
                t.timeout_ms,
                g.avg_ms,
                g.p50_ms,
                g.p90_ms,
                g.p99_ms,
                g.max_ms,
                fmt_watchdog_utilization_1dp(t.utilization_permille),
                t.overdue_count,
                target.soak_duration_ms,
                target.wdt_starvation_events,
                fmt_hung_mask_hex(target.hung_critical_mask),
                if target.passed && t.passed {
                    "PASS"
                } else {
                    "FAIL"
                }
            );
        }
    }
    if !r.violations.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Violations");
        for v in &r.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

/// Fail-closed offline verifier for `watchdog-gate.json` bytes.
pub fn verify_mcu_watchdog_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuWatchdogCeilings,
) -> Result<McuWatchdogGateVerifyReport, String> {
    validate_ceilings(ceilings)?;

    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing watchdog gate receipt JSON: {e}"))?;
    reject_watchdog_forbidden_min_keys(&raw_val, "")?;

    let rep: McuWatchdogGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("deserializing watchdog gate receipt: {e}"))?;

    if rep.format != MCU_WATCHDOG_GATE_FORMAT || rep.version != MCU_WATCHDOG_GATE_VERSION {
        return Err(format!(
            "unexpected format/version `{}` v{} (expected `{MCU_WATCHDOG_GATE_FORMAT}` v{MCU_WATCHDOG_GATE_VERSION})",
            rep.format, rep.version
        ));
    }
    if rep.product.trim().is_empty() {
        return Err("receipt `product` must not be empty".into());
    }
    if rep.targets.is_empty() || rep.target_count != rep.targets.len() {
        return Err(format!(
            "receipt `target_count` ({}) does not match targets len ({})",
            rep.target_count,
            rep.targets.len()
        ));
    }
    if !(rep.pass && rep.passed && rep.verified) {
        return Err(
            "watchdog gate receipt reports failure (`pass`/`passed`/`verified` not all true)"
                .into(),
        );
    }
    if !rep.violations.is_empty() || rep.failed_targets != 0 {
        return Err(format!(
            "watchdog gate receipt has {} failed target(s) / {} violation(s)",
            rep.failed_targets,
            rep.violations.len()
        ));
    }

    let mut prev_label: Option<&str> = None;
    let mut total_tasks = 0usize;
    let mut total_critical_tasks = 0usize;
    let mut total_starvation_events = 0u64;
    let mut union_hung_critical_mask = 0u32;
    let mut total_overdue_count = 0u64;
    let mut worst_critical_utilization_permille = 0u64;
    let mut worst_critical_gap_p99_ms = 0u64;
    let mut worst_critical_gap_max_ms = 0u64;
    let mut floor_soak_duration_ms = u64::MAX;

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

        if row.tasks.is_empty() || row.task_count != row.tasks.len() {
            return Err(format!(
                "target `{}` task_count ({}) does not match tasks len ({})",
                row.label,
                row.task_count,
                row.tasks.len()
            ));
        }

        let mut prev_task: Option<&str> = None;
        let mut row_crit = 0usize;
        let mut row_overdue = 0u64;
        let mut row_worst_util = 0u64;
        let mut row_worst_p99 = 0u64;
        let mut row_worst_max = 0u64;

        for t in &row.tasks {
            if t.name.trim().is_empty() {
                return Err(format!("target `{}` contains empty task name", row.label));
            }
            if let Some(prev) = prev_task
                && t.name.as_str() <= prev
            {
                return Err(format!(
                    "target `{}` tasks are not strictly sorted/unique (`{}` after `{prev}`)",
                    row.label, t.name
                ));
            }
            prev_task = Some(&t.name);

            if t.timeout_ms == 0 {
                return Err(format!(
                    "target `{}` task `{}` has timeout_ms == 0",
                    row.label, t.name
                ));
            }
            validate_gap_window(
                t.heartbeat_gap_ms,
                &format!("target `{}` task `{}`", row.label, t.name),
            )?;
            let expected_util =
                compute_watchdog_utilization_permille(t.heartbeat_gap_ms.max_ms, t.timeout_ms);
            if t.utilization_permille != expected_util {
                return Err(format!(
                    "target `{}` task `{}` utilization_permille ({}) does not match computed ({expected_util})",
                    row.label, t.name, t.utilization_permille
                ));
            }

            row_overdue = row_overdue.saturating_add(t.overdue_count);
            if t.critical {
                row_crit += 1;
                row_worst_util = row_worst_util.max(t.utilization_permille);
                row_worst_p99 = row_worst_p99.max(t.heartbeat_gap_ms.p99_ms);
                row_worst_max = row_worst_max.max(t.heartbeat_gap_ms.max_ms);
            }
        }

        if row.critical_task_count != row_crit
            || row.total_overdue_count != row_overdue
            || row.worst_critical_utilization_permille != row_worst_util
            || row.worst_critical_gap_p99_ms != row_worst_p99
            || row.worst_critical_gap_max_ms != row_worst_max
        {
            return Err(format!(
                "target `{}` summary fields do not match its task rows",
                row.label
            ));
        }

        let viols = evaluate_target_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "watchdog gate ceiling check failed: {}",
                viols.join("; ")
            ));
        }

        total_tasks = total_tasks.saturating_add(row.task_count);
        total_critical_tasks = total_critical_tasks.saturating_add(row_crit);
        total_starvation_events = total_starvation_events.saturating_add(row.wdt_starvation_events);
        union_hung_critical_mask |= row.hung_critical_mask;
        total_overdue_count = total_overdue_count.saturating_add(row_overdue);
        worst_critical_utilization_permille =
            worst_critical_utilization_permille.max(row_worst_util);
        worst_critical_gap_p99_ms = worst_critical_gap_p99_ms.max(row_worst_p99);
        worst_critical_gap_max_ms = worst_critical_gap_max_ms.max(row_worst_max);
        floor_soak_duration_ms = floor_soak_duration_ms.min(row.soak_duration_ms);
    }

    if rep.total_tasks != total_tasks
        || rep.total_critical_tasks != total_critical_tasks
        || rep.total_starvation_events != total_starvation_events
        || rep.union_hung_critical_mask != union_hung_critical_mask
        || rep.total_overdue_count != total_overdue_count
        || rep.worst_critical_utilization_permille != worst_critical_utilization_permille
        || rep.worst_critical_gap_p99_ms != worst_critical_gap_p99_ms
        || rep.worst_critical_gap_max_ms != worst_critical_gap_max_ms
        || rep.floor_soak_duration_ms != floor_soak_duration_ms
    {
        return Err("watchdog gate receipt summary fields do not match target rows".into());
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuWatchdogGateVerifyReport {
        format: MCU_WATCHDOG_GATE_VERIFY_FORMAT.into(),
        version: MCU_WATCHDOG_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: rep.product,
        target_count: rep.target_count,
        total_tasks,
        total_critical_tasks,
        total_starvation_events,
        union_hung_critical_mask,
        total_overdue_count,
        worst_critical_utilization_permille,
        worst_critical_gap_p99_ms,
        worst_critical_gap_max_ms,
        floor_soak_duration_ms,
        ceilings,
        receipt_sha256,
    })
}

/// Evaluates Multi-Task Cooperative Watchdog & Soak telemetry JSON and emits
/// deterministic `watchdog-gate.json` (`gaia.mcu-watchdog-gate` v1)
/// + `watchdog-gate.md`.
#[node(
    id = "gaia.report.mcu-watchdog-gate",
    inputs(
        store,
        watchdog_json,
        product,
        require_zero_starvations,
        require_zero_hung_critical,
        max_critical_utilization_permille,
        required_soak_duration_ms,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_watchdog_gate(
    store: &str,
    watchdog_json: Artifact,
    product: &str,
    require_zero_starvations: bool,
    require_zero_hung_critical: bool,
    max_critical_utilization_permille: i64,
    required_soak_duration_ms: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let in_obj = watchdog_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`watchdog_json` artifact is not in the store".into()))?;
    let ceilings = McuWatchdogCeilings {
        require_zero_starvations,
        require_zero_hung_critical,
        max_critical_utilization_permille: u64::try_from(max_critical_utilization_permille)
            .map_err(|_| fail("`max_critical_utilization_permille` must be >= 0".into()))?,
        required_soak_duration_ms: u64::try_from(required_soak_duration_ms)
            .map_err(|_| fail("`required_soak_duration_ms` must be >= 0".into()))?,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("watchdog_json", in_obj.digest)
        .config("product", product.trim())
        .config(
            "require_zero_starvations",
            require_zero_starvations.to_string(),
        )
        .config(
            "require_zero_hung_critical",
            require_zero_hung_critical.to_string(),
        )
        .config(
            "max_critical_utilization_permille",
            ceilings.max_critical_utilization_permille.to_string(),
        )
        .config(
            "required_soak_duration_ms",
            ceilings.required_soak_duration_ms.to_string(),
        )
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
                .map_err(|e| fail(format!("reading watchdog_json: {e}")))?;
            let (report, md) = evaluate_mcu_watchdog_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "watchdog soak gate failed for `{}`: {}",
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

/// Fail-closed offline verifier for `watchdog-gate.json` (`gaia.mcu-watchdog-gate-verify` v1).
#[node(
    id = "gaia.check.mcu-watchdog-gate",
    inputs(
        store,
        receipt,
        require_zero_starvations,
        require_zero_hung_critical,
        max_critical_utilization_permille,
        required_soak_duration_ms
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_watchdog_gate(
    store: &str,
    receipt: Artifact,
    require_zero_starvations: bool,
    require_zero_hung_critical: bool,
    max_critical_utilization_permille: i64,
    required_soak_duration_ms: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let rep_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;
    let ceilings = McuWatchdogCeilings {
        require_zero_starvations,
        require_zero_hung_critical,
        max_critical_utilization_permille: u64::try_from(max_critical_utilization_permille)
            .map_err(|_| fail("`max_critical_utilization_permille` must be >= 0".into()))?,
        required_soak_duration_ms: u64::try_from(required_soak_duration_ms)
            .map_err(|_| fail("`required_soak_duration_ms` must be >= 0".into()))?,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", rep_obj.digest)
        .config(
            "require_zero_starvations",
            require_zero_starvations.to_string(),
        )
        .config(
            "require_zero_hung_critical",
            require_zero_hung_critical.to_string(),
        )
        .config(
            "max_critical_utilization_permille",
            ceilings.max_critical_utilization_permille.to_string(),
        )
        .config(
            "required_soak_duration_ms",
            ceilings.required_soak_duration_ms.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let input_file = resolve_artifact_file(&store.path(&rep_obj)).map_err(fail)?;
            let raw = std::fs::read(&input_file)
                .map_err(|e| fail(format!("reading watchdog gate report: {e}")))?;
            let verify = verify_mcu_watchdog_gate_bytes(&raw, ceilings).map_err(fail)?;
            let json_bytes = serde_json::to_vec_pretty(&verify)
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
    use serde_json::json;

    fn strict_ceilings() -> McuWatchdogCeilings {
        McuWatchdogCeilings {
            require_zero_starvations: true,
            require_zero_hung_critical: true,
            max_critical_utilization_permille: 800,
            required_soak_duration_ms: 60_000,
        }
    }

    fn clean_payload() -> Value {
        json!({
            "targets": [
                {
                    "label": "node-b",
                    "hung_critical_mask": 0,
                    "wdt_starvation_events": 0,
                    "soak_duration_ms": 120_000,
                    "tasks": [
                        {
                            "name": "telemetry",
                            "critical": false,
                            "timeout_ms": 2000,
                            "heartbeat_gap_ms": {
                                "avg_ms": 480,
                                "p50_ms": 470,
                                "p90_ms": 620,
                                "p99_ms": 840,
                                "max_ms": 960
                            },
                            "overdue_count": 0
                        },
                        {
                            "name": "capture",
                            "critical": true,
                            "timeout_ms": 500,
                            "heartbeat_gap_ms": {
                                "avg_ms": 110,
                                "p50_ms": 100,
                                "p90_ms": 180,
                                "p99_ms": 250,
                                "max_ms": 310
                            },
                            "overdue_count": 0
                        }
                    ]
                },
                {
                    "label": "node-a",
                    "hung_critical_mask": 0,
                    "wdt_starvation_events": 0,
                    "soak_duration_ms": 90_000,
                    "tasks": [
                        {
                            "name": "detect",
                            "critical": true,
                            "timeout_ms": 400,
                            "heartbeat_gap_ms": {
                                "avg_ms": 90,
                                "p50_ms": 85,
                                "p90_ms": 160,
                                "p99_ms": 210,
                                "max_ms": 260
                            },
                            "overdue_count": 0
                        },
                        {
                            "name": "link",
                            "critical": true,
                            "timeout_ms": 1000,
                            "heartbeat_gap_ms": {
                                "avg_ms": 200,
                                "p50_ms": 190,
                                "p90_ms": 320,
                                "p99_ms": 440,
                                "max_ms": 520
                            },
                            "overdue_count": 0
                        }
                    ]
                }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_watchdog_gate_reproducibly() {
        let raw_a = serde_json::to_vec_pretty(&clean_payload()).expect("json a");
        let (rep_a, md_a) =
            evaluate_mcu_watchdog_gate("mcu-fleet", &raw_a, strict_ceilings()).expect("eval a");

        // Reversed target order + reversed task order must produce identical canonical bytes.
        let mut swapped = clean_payload();
        let arr = swapped["targets"].as_array_mut().expect("targets array");
        arr.reverse();
        for t in arr.iter_mut() {
            t["tasks"].as_array_mut().expect("tasks array").reverse();
        }
        let raw_b = serde_json::to_vec_pretty(&swapped).expect("json b");
        let (rep_b, md_b) =
            evaluate_mcu_watchdog_gate("mcu-fleet", &raw_b, strict_ceilings()).expect("eval b");

        let json_a = serde_json::to_vec_pretty(&rep_a).expect("ser a");
        let json_b = serde_json::to_vec_pretty(&rep_b).expect("ser b");
        assert_eq!(json_a, json_b, "canonical JSON must be order-independent");
        assert_eq!(md_a, md_b, "canonical Markdown must be order-independent");

        assert!(rep_a.pass && rep_a.passed && rep_a.verified);
        assert_eq!(rep_a.target_count, 2);
        assert_eq!(rep_a.total_tasks, 4);
        assert_eq!(rep_a.total_critical_tasks, 3);
        assert_eq!(rep_a.total_starvation_events, 0);
        assert_eq!(rep_a.union_hung_critical_mask, 0);
        // node-a detect: 260*1000/400 = 650 permille (65.0%), node-b capture: 310*1000/500 = 620 permille
        assert_eq!(rep_a.worst_critical_utilization_permille, 650);
        assert_eq!(rep_a.worst_critical_gap_p99_ms, 440);
        assert_eq!(rep_a.worst_critical_gap_max_ms, 520);
        assert_eq!(rep_a.floor_soak_duration_ms, 90_000);
        assert_eq!(rep_a.targets[0].label, "node-a");
        assert_eq!(rep_a.targets[0].tasks[0].name, "detect");
        assert_eq!(rep_a.targets[1].label, "node-b");
        assert_eq!(rep_a.targets[1].tasks[0].name, "capture");

        let json_str = std::str::from_utf8(&json_a).expect("utf8");
        assert!(!json_str.contains("\"min\""), "no min key allowed");
        assert!(!json_str.contains("\"min_"), "no min_* key allowed");
        assert!(!json_str.contains("_min\""), "no *_min key allowed");

        let ver = verify_mcu_watchdog_gate_bytes(&json_a, strict_ceilings()).expect("verify");
        assert!(ver.pass && ver.verified);
        assert_eq!(ver.worst_critical_utilization_permille, 650);
        assert_eq!(ver.floor_soak_duration_ms, 90_000);
        assert_eq!(ver.receipt_sha256, Digest::of_bytes(&json_a).hex());
    }

    #[test]
    fn fails_closed_on_min_keys_non_monotonic_starvation_hung_util_and_short_soak() {
        // 1. Forbidden min key inside heartbeat_gap_ms
        let mut with_min = clean_payload();
        with_min["targets"][0]["tasks"][0]["heartbeat_gap_ms"]["min_ms"] = json!(10);
        let err = evaluate_mcu_watchdog_gate(
            "mcu-fleet",
            &serde_json::to_vec(&with_min).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("must reject min_ms");
        assert!(err.contains("forbidden `min`"), "unexpected: {err}");

        // 2. Non-monotonic heartbeat_gap_ms (p99 > max)
        let mut non_mono = clean_payload();
        non_mono["targets"][0]["tasks"][0]["heartbeat_gap_ms"]["p99_ms"] = json!(1200);
        let err = evaluate_mcu_watchdog_gate(
            "mcu-fleet",
            &serde_json::to_vec(&non_mono).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("must reject non-monotonic gap");
        assert!(err.contains("non-monotonic"), "unexpected: {err}");

        // 3. Zero timeout_ms
        let mut zero_to = clean_payload();
        zero_to["targets"][0]["tasks"][0]["timeout_ms"] = json!(0);
        let err = evaluate_mcu_watchdog_gate(
            "mcu-fleet",
            &serde_json::to_vec(&zero_to).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("must reject zero timeout_ms");
        assert!(err.contains("timeout_ms must be >= 1"), "unexpected: {err}");

        // 4. Policy violations: starvation + hung critical mask + over-utilized critical task + short soak
        let mut bad = clean_payload();
        bad["targets"][0]["wdt_starvation_events"] = json!(2);
        bad["targets"][0]["hung_critical_mask"] = json!(0x0000_0002);
        bad["targets"][0]["soak_duration_ms"] = json!(15_000);
        bad["targets"][0]["tasks"][1]["heartbeat_gap_ms"]["max_ms"] = json!(450); // 450/500 = 900 > 800
        let (rep, _) = evaluate_mcu_watchdog_gate(
            "mcu-fleet",
            &serde_json::to_vec(&bad).expect("ser"),
            strict_ceilings(),
        )
        .expect("eval produces structured fail report");
        assert!(!rep.passed && !rep.pass && !rep.verified);
        let joined = rep.violations.join(" | ");
        assert!(
            joined.contains("WDT starvation event"),
            "missing starve: {joined}"
        );
        assert!(
            joined.contains("hung_critical_mask 0x00000002"),
            "missing hung: {joined}"
        );
        assert!(
            joined.contains("soak_duration_ms 15000ms"),
            "missing soak: {joined}"
        );
        assert!(
            joined.contains("utilization 90.0%"),
            "missing util: {joined}"
        );

        // 5. Offline verifier rejects stricter ceiling and tampered summary
        let (clean_rep, _) = evaluate_mcu_watchdog_gate(
            "mcu-fleet",
            &serde_json::to_vec(&clean_payload()).expect("ser"),
            strict_ceilings(),
        )
        .expect("clean eval");
        let clean_bytes = serde_json::to_vec_pretty(&clean_rep).expect("ser clean");
        let stricter = McuWatchdogCeilings {
            max_critical_utilization_permille: 600,
            ..strict_ceilings()
        };
        let err = verify_mcu_watchdog_gate_bytes(&clean_bytes, stricter)
            .expect_err("stricter ceiling must fail closed");
        assert!(err.contains("exceeds ceiling 60.0%"), "unexpected: {err}");

        let mut tampered = clean_rep;
        tampered.total_starvation_events = 9;
        let err = verify_mcu_watchdog_gate_bytes(
            &serde_json::to_vec(&tampered).expect("ser tampered"),
            strict_ceilings(),
        )
        .expect_err("tampered summary must fail closed");
        assert!(
            err.contains("summary fields do not match"),
            "unexpected: {err}"
        );
    }
}
