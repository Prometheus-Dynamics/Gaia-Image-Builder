//! `gaia.report.mcu-alert-gate` & `gaia.check.mcu-alert-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe Active Diagnostic Alert Readiness
//! Gate (schemas `gaia.mcu-alert-gate` v1 / `gaia.mcu-alert-gate-verify` v1).
//!
//! Aligns directly with Daedalus's `#![no_std]` `McuDiagnosticAlertEngine`
//! (`write_alerts_json` / `AlertSummary` with `highest_severity`,
//! `alert_bitmask`, `healthy_for_production`, and prioritized `alerts` array)
//! as well as explicit per-target diagnostic alert summary telemetry.
//!
//! Fails closed when any target violates:
//! - invalid `highest_severity` or contradiction between `highest_severity` and
//!   `fatal_count` / `critical_count` / `warning_count`
//! - `require_healthy_for_production && !healthy_for_production`
//! - `require_zero_fatal && (fatal_count > 0 || highest_severity == fatal)`
//! - `require_zero_critical && (critical_count > 0 || highest_severity == critical)`
//! - `warning_count > max_warning_count`
//! - `(alert_bitmask & forbidden_alert_mask) != 0`
//! - any forbidden `min` / `min_*` / `*_min` key anywhere in the JSON input
//!
//! Emits deterministic, host-path-free, zero-timestamp `alert-gate.json` and
//! `alert-gate.md`, reproducible byte-for-byte across fresh stores under
//! `PATH=""`.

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

const REPORT_NAME: &str = "gaia.report.mcu-alert-gate";
const CHECK_NAME: &str = "gaia.check.mcu-alert-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "alert-gate.json";
const SUMMARY_FILE: &str = "alert-gate.md";
const VERIFY_FILE: &str = "alert-gate-verify.json";

/// Schema identifier of [`McuAlertGateReport`].
pub const MCU_ALERT_GATE_FORMAT: &str = "gaia.mcu-alert-gate";
/// Schema version of [`McuAlertGateReport`].
pub const MCU_ALERT_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuAlertGateVerifyReport`].
pub const MCU_ALERT_GATE_VERIFY_FORMAT: &str = "gaia.mcu-alert-gate-verify";
/// Schema version of [`McuAlertGateVerifyReport`].
pub const MCU_ALERT_GATE_VERIFY_VERSION: u32 = 1;

/// Ordered diagnostic alert severity matching Daedalus `AlertSeverity` plus `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertSeverityLevel {
    None,
    Info,
    Warning,
    Critical,
    Fatal,
}

impl AlertSeverityLevel {
    /// Parses a severity label (`none`, `info`, `warning`, `critical`, or `fatal`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "info" => Ok(Self::Info),
            "warning" => Ok(Self::Warning),
            "critical" => Ok(Self::Critical),
            "fatal" => Ok(Self::Fatal),
            other => Err(format!(
                "unsupported alert severity `{other}` (expected `none`, `info`, `warning`, `critical`, or `fatal`)"
            )),
        }
    }

    /// Parses an active alert item's severity (`info`, `warning`, `critical`, or `fatal`).
    pub fn parse_active(raw: &str) -> Result<Self, String> {
        let level = Self::parse(raw)?;
        if level == Self::None {
            return Err("active alert item severity must not be `none`".into());
        }
        Ok(level)
    }

    /// Canonical lowercase label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Critical => "critical",
            Self::Fatal => "fatal",
        }
    }
}

/// One prioritized active diagnostic alert entry matching Daedalus `ActiveAlert`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuActiveAlertEntry {
    pub code: String,
    pub severity: AlertSeverityLevel,
    pub subsystem: String,
    pub value_u32: u32,
}

/// Hard active diagnostic alert ceilings enforced by [`evaluate_mcu_alert_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuAlertCeilings {
    /// When `true`, every target must report `healthy_for_production == true`.
    pub require_healthy_for_production: bool,
    /// When `true`, every target must report `fatal_count == 0` and `highest_severity != fatal`.
    pub require_zero_fatal: bool,
    /// When `true`, every target must report `critical_count == 0` and `highest_severity != critical`.
    pub require_zero_critical: bool,
    /// Hard ceiling on per-target `warning_count` (`0` enforces zero warnings).
    pub max_warning_count: u64,
    /// Bitmask of forbidden `AlertCode` bits (`0` disables; non-zero fails any target with
    /// `(alert_bitmask & forbidden_alert_mask) != 0`).
    pub forbidden_alert_mask: u32,
}

/// One evaluated diagnostic alert target row, canonically sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuAlertRow {
    pub label: String,
    pub highest_severity: AlertSeverityLevel,
    pub alert_bitmask: u32,
    pub fatal_count: u64,
    pub critical_count: u64,
    pub warning_count: u64,
    pub healthy_for_production: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alerts: Vec<McuActiveAlertEntry>,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic Active Diagnostic Alert Readiness Gate report (`alert-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuAlertGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub healthy_targets: usize,
    pub unhealthy_targets: usize,
    pub ceilings: McuAlertCeilings,
    pub worst_severity: AlertSeverityLevel,
    pub combined_alert_bitmask: u32,
    pub total_fatal_count: u64,
    pub total_critical_count: u64,
    pub total_warning_count: u64,
    pub total_active_alerts: usize,
    pub targets: Vec<McuAlertRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`alert-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuAlertGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub healthy_targets: usize,
    pub unhealthy_targets: usize,
    pub worst_severity: AlertSeverityLevel,
    pub combined_alert_bitmask: u32,
    pub total_fatal_count: u64,
    pub total_critical_count: u64,
    pub total_warning_count: u64,
    pub total_active_alerts: usize,
    pub ceilings: McuAlertCeilings,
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
pub fn reject_alert_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` alert metric key `{loc}`: `min` metrics are prohibited"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_alert_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let child = format!("{path}[{i}]");
                reject_alert_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Formats a 32-bit diagnostic alert bitmask as lowercase 8-digit hex (e.g. `"0x00000100"`).
pub fn fmt_alert_mask_hex(mask: u32) -> String {
    format!("0x{mask:08x}")
}

fn parse_u32_or_hex(val: &Value, ctx: &str) -> Result<u32, String> {
    if let Some(n) = val.as_u64() {
        return u32::try_from(n).map_err(|_| format!("{ctx} ({n}) exceeds u32::MAX"));
    }
    if let Some(s) = val.as_str() {
        let t = s.trim();
        let hex = t
            .strip_prefix("0x")
            .or_else(|| t.strip_prefix("0X"))
            .ok_or_else(|| format!("{ctx} string `{t}` must be 0x-prefixed hex"))?;
        return u32::from_str_radix(hex, 16).map_err(|e| format!("{ctx} invalid hex `{t}`: {e}"));
    }
    Err(format!(
        "{ctx} must be a non-negative u32 integer or 0x hex string"
    ))
}

fn alert_sort_key(
    a: &McuActiveAlertEntry,
) -> (std::cmp::Reverse<AlertSeverityLevel>, &str, &str, u32) {
    (
        std::cmp::Reverse(a.severity),
        a.code.as_str(),
        a.subsystem.as_str(),
        a.value_u32,
    )
}

#[derive(Default)]
struct TalliedAlerts {
    entries: Vec<McuActiveAlertEntry>,
    fatal_count: u64,
    critical_count: u64,
    warning_count: u64,
}

fn parse_alerts_array(arr: &[Value], ctx: &str) -> Result<TalliedAlerts, String> {
    let mut out = TalliedAlerts::default();
    for (idx, item) in arr.iter().enumerate() {
        let actx = format!("{ctx}.alerts[{idx}]");
        let aobj = item
            .as_object()
            .ok_or_else(|| format!("{actx} must be a JSON object"))?;
        let code = aobj
            .get("code")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{actx} missing required non-empty string `code`"))?
            .to_string();
        let sev_raw = aobj
            .get("severity")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{actx} missing required string `severity`"))?;
        let severity = AlertSeverityLevel::parse_active(sev_raw)?;
        let subsystem = aobj
            .get("subsystem")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{actx} missing required non-empty string `subsystem`"))?
            .to_string();
        let val_raw = aobj
            .get("value_u32")
            .or_else(|| aobj.get("value"))
            .ok_or_else(|| format!("{actx} missing required integer `value_u32`"))?;
        let value_u32 = val_raw
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| format!("{actx}.value_u32 must be a u32 integer"))?;

        match severity {
            AlertSeverityLevel::Fatal => out.fatal_count = out.fatal_count.saturating_add(1),
            AlertSeverityLevel::Critical => {
                out.critical_count = out.critical_count.saturating_add(1)
            }
            AlertSeverityLevel::Warning => out.warning_count = out.warning_count.saturating_add(1),
            AlertSeverityLevel::Info | AlertSeverityLevel::None => {}
        }
        out.entries.push(McuActiveAlertEntry {
            code,
            severity,
            subsystem,
            value_u32,
        });
    }
    out.entries
        .sort_by(|a, b| alert_sort_key(a).cmp(&alert_sort_key(b)));
    Ok(out)
}

fn resolve_count(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    tallied: Option<u64>,
    ctx: &str,
) -> Result<u64, String> {
    if let Some(val) = obj.get(key) {
        val.as_u64()
            .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer"))
    } else if let Some(n) = tallied {
        Ok(n)
    } else {
        Err(format!("{ctx} missing required integer field `{key}`"))
    }
}

fn validate_severity_consistency(
    highest: AlertSeverityLevel,
    fatal_count: u64,
    critical_count: u64,
    warning_count: u64,
    ctx: &str,
) -> Result<(), String> {
    if fatal_count > 0 && highest < AlertSeverityLevel::Fatal {
        return Err(format!(
            "{ctx} has fatal_count={fatal_count} but highest_severity=`{}`",
            highest.as_str()
        ));
    }
    if critical_count > 0 && highest < AlertSeverityLevel::Critical {
        return Err(format!(
            "{ctx} has critical_count={critical_count} but highest_severity=`{}`",
            highest.as_str()
        ));
    }
    if warning_count > 0 && highest < AlertSeverityLevel::Warning {
        return Err(format!(
            "{ctx} has warning_count={warning_count} but highest_severity=`{}`",
            highest.as_str()
        ));
    }
    Ok(())
}

fn evaluate_row_violations(row: &McuAlertRow, ceilings: McuAlertCeilings) -> Vec<String> {
    let mut v = Vec::new();
    if ceilings.require_healthy_for_production && !row.healthy_for_production {
        v.push(format!(
            "target `{}` healthy_for_production is false (highest_severity=`{}`, mask={})",
            row.label,
            row.highest_severity.as_str(),
            fmt_alert_mask_hex(row.alert_bitmask)
        ));
    }
    if ceilings.require_zero_fatal
        && (row.fatal_count > 0 || row.highest_severity == AlertSeverityLevel::Fatal)
    {
        v.push(format!(
            "target `{}` reported fatal diagnostic alert(s) (fatal_count={}, highest_severity=`{}`)",
            row.label,
            row.fatal_count,
            row.highest_severity.as_str()
        ));
    }
    if ceilings.require_zero_critical
        && (row.critical_count > 0 || row.highest_severity == AlertSeverityLevel::Critical)
    {
        v.push(format!(
            "target `{}` reported critical diagnostic alert(s) (critical_count={}, highest_severity=`{}`)",
            row.label,
            row.critical_count,
            row.highest_severity.as_str()
        ));
    }
    if row.warning_count > ceilings.max_warning_count {
        v.push(format!(
            "target `{}` warning_count ({}) exceeds ceiling ({})",
            row.label, row.warning_count, ceilings.max_warning_count
        ));
    }
    let matched = row.alert_bitmask & ceilings.forbidden_alert_mask;
    if matched != 0 {
        v.push(format!(
            "target `{}` alert_bitmask {} matches forbidden_alert_mask {} (overlap {})",
            row.label,
            fmt_alert_mask_hex(row.alert_bitmask),
            fmt_alert_mask_hex(ceilings.forbidden_alert_mask),
            fmt_alert_mask_hex(matched)
        ));
    }
    v
}

/// Evaluates raw diagnostic alert telemetry JSON into a deterministic
/// [`McuAlertGateReport`] and Markdown summary.
pub fn evaluate_mcu_alert_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuAlertCeilings,
) -> Result<(McuAlertGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }

    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing diagnostic alert input JSON: {e}"))?;
    reject_alert_forbidden_min_keys(&val, "")?;

    let raw_targets: Vec<&Value> = if let Some(arr) = val.get("targets").and_then(Value::as_array) {
        arr.iter().collect()
    } else if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if val.is_object() {
        vec![&val]
    } else {
        return Err(
            "diagnostic alert JSON must be an object with `targets`, a target object, or an array of targets"
                .into(),
        );
    };
    if raw_targets.is_empty() {
        return Err("diagnostic alert JSON must contain at least one target".into());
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

        let highest_severity = match obj.get("highest_severity") {
            Some(Value::Null) => AlertSeverityLevel::None,
            Some(Value::String(s)) => AlertSeverityLevel::parse(s)?,
            Some(_) => {
                return Err(format!(
                    "{ctx}.highest_severity must be a severity string or null"
                ));
            }
            None => {
                return Err(format!("{ctx} missing required field `highest_severity`"));
            }
        };

        let alert_bitmask = parse_u32_or_hex(
            obj.get("alert_bitmask")
                .ok_or_else(|| format!("{ctx} missing required field `alert_bitmask`"))?,
            &format!("{ctx}.alert_bitmask"),
        )?;

        let healthy_for_production = obj
            .get("healthy_for_production")
            .and_then(Value::as_bool)
            .ok_or_else(|| format!("{ctx} missing required boolean `healthy_for_production`"))?;

        let tallied = match obj.get("alerts") {
            Some(Value::Array(arr)) => Some(parse_alerts_array(arr, &ctx)?),
            Some(_) => return Err(format!("{ctx}.alerts must be a JSON array")),
            None => None,
        };

        let fatal_count = resolve_count(
            obj,
            "fatal_count",
            tallied.as_ref().map(|t| t.fatal_count),
            &ctx,
        )?;
        let critical_count = resolve_count(
            obj,
            "critical_count",
            tallied.as_ref().map(|t| t.critical_count),
            &ctx,
        )?;
        let warning_count = resolve_count(
            obj,
            "warning_count",
            tallied.as_ref().map(|t| t.warning_count),
            &ctx,
        )?;

        validate_severity_consistency(
            highest_severity,
            fatal_count,
            critical_count,
            warning_count,
            &ctx,
        )?;

        let mut row = McuAlertRow {
            label,
            highest_severity,
            alert_bitmask,
            fatal_count,
            critical_count,
            warning_count,
            healthy_for_production,
            alerts: tallied.map(|t| t.entries).unwrap_or_default(),
            passed: true,
            violations: Vec::new(),
        };
        let viols = evaluate_row_violations(&row, ceilings);
        row.passed = viols.is_empty();
        row.violations = viols;
        rows.push(row);
    }

    rows.sort_by(|a, b| a.label.cmp(&b.label));

    let mut worst_severity = AlertSeverityLevel::None;
    let mut combined_alert_bitmask = 0u32;
    let mut healthy_targets = 0usize;
    let mut unhealthy_targets = 0usize;
    let mut total_fatal_count = 0u64;
    let mut total_critical_count = 0u64;
    let mut total_warning_count = 0u64;
    let mut total_active_alerts = 0usize;
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut all_violations = Vec::new();

    for row in &rows {
        if row.highest_severity > worst_severity {
            worst_severity = row.highest_severity;
        }
        combined_alert_bitmask |= row.alert_bitmask;
        if row.healthy_for_production {
            healthy_targets += 1;
        } else {
            unhealthy_targets += 1;
        }
        total_fatal_count = total_fatal_count.saturating_add(row.fatal_count);
        total_critical_count = total_critical_count.saturating_add(row.critical_count);
        total_warning_count = total_warning_count.saturating_add(row.warning_count);
        total_active_alerts = total_active_alerts.saturating_add(row.alerts.len());
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            all_violations.extend(row.violations.iter().cloned());
        }
    }

    let ok = failed_targets == 0 && all_violations.is_empty();
    let report = McuAlertGateReport {
        format: MCU_ALERT_GATE_FORMAT.into(),
        version: MCU_ALERT_GATE_VERSION,
        product: product.to_string(),
        pass: ok,
        passed: ok,
        verified: ok,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        healthy_targets,
        unhealthy_targets,
        ceilings,
        worst_severity,
        combined_alert_bitmask,
        total_fatal_count,
        total_critical_count,
        total_warning_count,
        total_active_alerts,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_alert_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic, zero-timestamp Markdown summary of [`McuAlertGateReport`].
pub fn render_mcu_alert_gate_markdown(report: &McuAlertGateReport) -> String {
    let mut out = String::new();
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# MCU Active Diagnostic Alert Readiness Gate: {verdict}"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "- Product: `{}`", report.product);
    let _ = writeln!(
        out,
        "- Targets: `{}/{}` passed (`{}/{}` healthy for production)",
        report.passed_targets, report.target_count, report.healthy_targets, report.target_count
    );
    let _ = writeln!(
        out,
        "- Severity & Mask: worst `{}`, combined mask `{}`, fatal `{}`, critical `{}`, warning `{}`, active alerts `{}`",
        report.worst_severity.as_str(),
        fmt_alert_mask_hex(report.combined_alert_bitmask),
        report.total_fatal_count,
        report.total_critical_count,
        report.total_warning_count,
        report.total_active_alerts
    );
    let _ = writeln!(
        out,
        "- Ceilings: require_healthy_for_production `{}`, require_zero_fatal `{}`, require_zero_critical `{}`, max_warning_count `{}`, forbidden_alert_mask `{}`",
        report.ceilings.require_healthy_for_production,
        report.ceilings.require_zero_fatal,
        report.ceilings.require_zero_critical,
        report.ceilings.max_warning_count,
        fmt_alert_mask_hex(report.ceilings.forbidden_alert_mask)
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Severity | Mask | Fatal | Critical | Warning | Healthy | Active | Status |"
    );
    let _ = writeln!(out, "|---|---|---|---:|---:|---:|---|---:|---|");
    for row in &report.targets {
        let status = if row.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | **{}** |",
            row.label,
            row.highest_severity.as_str(),
            fmt_alert_mask_hex(row.alert_bitmask),
            row.fatal_count,
            row.critical_count,
            row.warning_count,
            row.healthy_for_production,
            row.alerts.len(),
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

/// Fail-closed offline verifier for `alert-gate.json`.
pub fn verify_mcu_alert_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuAlertCeilings,
) -> Result<McuAlertGateVerifyReport, String> {
    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing alert gate receipt JSON: {e}"))?;
    reject_alert_forbidden_min_keys(&raw_val, "")?;

    let rep: McuAlertGateReport =
        serde_json::from_value(raw_val).map_err(|e| format!("decoding alert gate receipt: {e}"))?;

    if rep.format != MCU_ALERT_GATE_FORMAT {
        return Err(format!(
            "unexpected receipt format `{}` (expected `{MCU_ALERT_GATE_FORMAT}`)",
            rep.format
        ));
    }
    if rep.version != MCU_ALERT_GATE_VERSION {
        return Err(format!(
            "unsupported receipt version {} (expected {MCU_ALERT_GATE_VERSION})",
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
            "alert gate receipt did not pass (pass={}, passed={}, verified={})",
            rep.pass, rep.passed, rep.verified
        ));
    }
    if !rep.violations.is_empty() || rep.failed_targets != 0 {
        return Err(format!(
            "alert gate receipt has {} failed target(s) / {} violation(s)",
            rep.failed_targets,
            rep.violations.len()
        ));
    }

    let mut prev_label: Option<&str> = None;
    let mut worst_severity = AlertSeverityLevel::None;
    let mut combined_alert_bitmask = 0u32;
    let mut healthy_targets = 0usize;
    let mut unhealthy_targets = 0usize;
    let mut total_fatal_count = 0u64;
    let mut total_critical_count = 0u64;
    let mut total_warning_count = 0u64;
    let mut total_active_alerts = 0usize;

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
        validate_severity_consistency(
            row.highest_severity,
            row.fatal_count,
            row.critical_count,
            row.warning_count,
            &rctx,
        )?;

        for pair in row.alerts.windows(2) {
            if alert_sort_key(&pair[0]) > alert_sort_key(&pair[1]) {
                return Err(format!(
                    "{rctx} active alerts are not canonically prioritized"
                ));
            }
        }
        for a in &row.alerts {
            if a.code.trim().is_empty() || a.subsystem.trim().is_empty() {
                return Err(format!(
                    "{rctx} contains active alert with empty code/subsystem"
                ));
            }
            if a.severity == AlertSeverityLevel::None {
                return Err(format!("{rctx} contains active alert with severity `none`"));
            }
        }

        let viols = evaluate_row_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "alert gate ceiling check failed: {}",
                viols.join("; ")
            ));
        }

        if row.highest_severity > worst_severity {
            worst_severity = row.highest_severity;
        }
        combined_alert_bitmask |= row.alert_bitmask;
        if row.healthy_for_production {
            healthy_targets += 1;
        } else {
            unhealthy_targets += 1;
        }
        total_fatal_count = total_fatal_count.saturating_add(row.fatal_count);
        total_critical_count = total_critical_count.saturating_add(row.critical_count);
        total_warning_count = total_warning_count.saturating_add(row.warning_count);
        total_active_alerts = total_active_alerts.saturating_add(row.alerts.len());
    }

    if rep.worst_severity != worst_severity
        || rep.combined_alert_bitmask != combined_alert_bitmask
        || rep.healthy_targets != healthy_targets
        || rep.unhealthy_targets != unhealthy_targets
        || rep.total_fatal_count != total_fatal_count
        || rep.total_critical_count != total_critical_count
        || rep.total_warning_count != total_warning_count
        || rep.total_active_alerts != total_active_alerts
    {
        return Err("alert gate receipt summary fields do not match target rows".into());
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuAlertGateVerifyReport {
        format: MCU_ALERT_GATE_VERIFY_FORMAT.into(),
        version: MCU_ALERT_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: rep.product,
        target_count: rep.target_count,
        healthy_targets,
        unhealthy_targets,
        worst_severity,
        combined_alert_bitmask,
        total_fatal_count,
        total_critical_count,
        total_warning_count,
        total_active_alerts,
        ceilings,
        receipt_sha256,
    })
}

/// Evaluates active diagnostic alert telemetry JSON and emits deterministic
/// `alert-gate.json` (`gaia.mcu-alert-gate` v1) + `alert-gate.md`.
#[node(
    id = "gaia.report.mcu-alert-gate",
    inputs(
        store,
        alerts_json,
        product,
        require_healthy_for_production,
        require_zero_fatal,
        require_zero_critical,
        max_warning_count,
        forbidden_alert_mask,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_alert_gate(
    store: &str,
    alerts_json: Artifact,
    product: &str,
    require_healthy_for_production: bool,
    require_zero_fatal: bool,
    require_zero_critical: bool,
    max_warning_count: i64,
    forbidden_alert_mask: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let in_obj = alerts_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`alerts_json` artifact is not in the store".into()))?;
    let ceilings = McuAlertCeilings {
        require_healthy_for_production,
        require_zero_fatal,
        require_zero_critical,
        max_warning_count: u64::try_from(max_warning_count)
            .map_err(|_| fail("`max_warning_count` must be >= 0".into()))?,
        forbidden_alert_mask: u32::try_from(forbidden_alert_mask)
            .map_err(|_| fail("`forbidden_alert_mask` must be in 0..=u32::MAX".into()))?,
    };

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("alerts_json", in_obj.digest)
        .config("product", product.trim())
        .config(
            "require_healthy_for_production",
            require_healthy_for_production.to_string(),
        )
        .config("require_zero_fatal", require_zero_fatal.to_string())
        .config("require_zero_critical", require_zero_critical.to_string())
        .config("max_warning_count", ceilings.max_warning_count.to_string())
        .config(
            "forbidden_alert_mask",
            ceilings.forbidden_alert_mask.to_string(),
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
                .map_err(|e| fail(format!("reading alerts_json: {e}")))?;
            let (report, md) = evaluate_mcu_alert_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "diagnostic alert gate failed for `{}`: {}",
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

/// Fail-closed offline verifier for `alert-gate.json` (`gaia.mcu-alert-gate-verify` v1).
#[node(
    id = "gaia.check.mcu-alert-gate",
    inputs(
        store,
        receipt,
        require_healthy_for_production,
        require_zero_fatal,
        require_zero_critical,
        max_warning_count,
        forbidden_alert_mask
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_alert_gate(
    store: &str,
    receipt: Artifact,
    require_healthy_for_production: bool,
    require_zero_fatal: bool,
    require_zero_critical: bool,
    max_warning_count: i64,
    forbidden_alert_mask: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let in_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;
    let ceilings = McuAlertCeilings {
        require_healthy_for_production,
        require_zero_fatal,
        require_zero_critical,
        max_warning_count: u64::try_from(max_warning_count)
            .map_err(|_| fail("`max_warning_count` must be >= 0".into()))?,
        forbidden_alert_mask: u32::try_from(forbidden_alert_mask)
            .map_err(|_| fail("`forbidden_alert_mask` must be in 0..=u32::MAX".into()))?,
    };

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", in_obj.digest)
        .config(
            "require_healthy_for_production",
            require_healthy_for_production.to_string(),
        )
        .config("require_zero_fatal", require_zero_fatal.to_string())
        .config("require_zero_critical", require_zero_critical.to_string())
        .config("max_warning_count", ceilings.max_warning_count.to_string())
        .config(
            "forbidden_alert_mask",
            ceilings.forbidden_alert_mask.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let receipt_file = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let raw =
                std::fs::read(&receipt_file).map_err(|e| fail(format!("reading receipt: {e}")))?;
            let verified = verify_mcu_alert_gate_bytes(&raw, ceilings).map_err(fail)?;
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

    fn default_ceilings() -> McuAlertCeilings {
        McuAlertCeilings {
            require_healthy_for_production: true,
            require_zero_fatal: true,
            require_zero_critical: true,
            max_warning_count: 1,
            forbidden_alert_mask: 0x0000_000f, // WatchdogStarved|CameraLatchedFault|OtaRollbackRequired|ThermalCritical
        }
    }

    #[test]
    fn evaluates_and_verifies_alert_gate_reproducibly_including_daedalus_write_alerts_json() {
        // node-b uses Daedalus `write_alerts_json` shape (`highest_severity: "warning"`, `value` key,
        // implicit counts tallied from `alerts`); node-a uses explicit counters + `highest_severity: null`.
        let input_a = br#"{
  "targets": [
    {
      "label": "node-b",
      "healthy_for_production": true,
      "highest_severity": "warning",
      "alert_bitmask": 2304,
      "alerts": [
        {"code": "awb_unsettled", "severity": "info", "subsystem": "awb", "value": 5200},
        {"code": "clock_unlocked", "severity": "warning", "subsystem": "clock", "value": 1}
      ]
    },
    {
      "label": "node-a",
      "healthy_for_production": true,
      "highest_severity": null,
      "alert_bitmask": 0,
      "fatal_count": 0,
      "critical_count": 0,
      "warning_count": 0,
      "alerts": []
    }
  ]
}"#;
        let input_b = br#"{
  "targets": [
    {
      "label": "node-a",
      "healthy_for_production": true,
      "highest_severity": "none",
      "alert_bitmask": "0x00000000",
      "fatal_count": 0,
      "critical_count": 0,
      "warning_count": 0
    },
    {
      "label": "node-b",
      "healthy_for_production": true,
      "highest_severity": "warning",
      "alert_bitmask": "0x00000900",
      "fatal_count": 0,
      "critical_count": 0,
      "warning_count": 1,
      "alerts": [
        {"code": "clock_unlocked", "severity": "warning", "subsystem": "clock", "value_u32": 1},
        {"code": "awb_unsettled", "severity": "info", "subsystem": "awb", "value_u32": 5200}
      ]
    }
  ]
}"#;

        let ceilings = default_ceilings();
        let (rep_a, md_a) =
            evaluate_mcu_alert_gate("demo-product", input_a, ceilings).expect("eval A");
        let (rep_b, md_b) =
            evaluate_mcu_alert_gate("demo-product", input_b, ceilings).expect("eval B");
        assert_eq!(rep_a, rep_b);
        assert_eq!(md_a, md_b);
        assert!(rep_a.pass && rep_a.passed && rep_a.verified);
        assert_eq!(rep_a.target_count, 2);
        assert_eq!(rep_a.healthy_targets, 2);
        assert_eq!(rep_a.unhealthy_targets, 0);
        assert_eq!(rep_a.worst_severity, AlertSeverityLevel::Warning);
        assert_eq!(rep_a.combined_alert_bitmask, 0x0000_0900);
        assert_eq!(rep_a.total_warning_count, 1);
        assert_eq!(rep_a.total_active_alerts, 2);
        // Active alerts sorted highest-severity-first (`warning` before `info`).
        assert_eq!(rep_a.targets[1].alerts[0].code, "clock_unlocked");
        assert_eq!(rep_a.targets[1].alerts[1].code, "awb_unsettled");

        let bytes = serde_json::to_vec_pretty(&rep_a).expect("serialize");
        let text = String::from_utf8(bytes.clone()).expect("utf8");
        assert!(!text.contains("\"min\""));
        assert!(!text.contains("min_"));
        assert!(!text.contains("_min"));

        let verified = verify_mcu_alert_gate_bytes(&bytes, ceilings).expect("verify");
        assert!(verified.pass && verified.verified);
        assert_eq!(verified.combined_alert_bitmask, 0x0000_0900);

        // Stricter ceiling (`max_warning_count: 0`) must fail offline verification.
        let strict = McuAlertCeilings {
            max_warning_count: 0,
            ..ceilings
        };
        let err =
            verify_mcu_alert_gate_bytes(&bytes, strict).expect_err("strict warning ceiling error");
        assert!(err.contains("warning_count"), "unexpected err: {err}");

        // Stricter `forbidden_alert_mask` matching bit 8 (`0x100`) must fail offline verification.
        let strict_mask = McuAlertCeilings {
            forbidden_alert_mask: 0x0000_0100,
            ..ceilings
        };
        let err =
            verify_mcu_alert_gate_bytes(&bytes, strict_mask).expect_err("forbidden mask error");
        assert!(
            err.contains("forbidden_alert_mask"),
            "unexpected err: {err}"
        );

        // Tampered summary field must fail offline verification.
        let mut tampered: Value = serde_json::from_slice(&bytes).expect("parse");
        tampered["combined_alert_bitmask"] = Value::from(0);
        let tampered_bytes = serde_json::to_vec(&tampered).expect("ser");
        let err = verify_mcu_alert_gate_bytes(&tampered_bytes, ceilings)
            .expect_err("tampered summary error");
        assert!(err.contains("summary fields do not match"), "err: {err}");
    }

    #[test]
    fn fails_closed_on_min_keys_inconsistent_severity_unhealthy_fatal_critical_warnings_and_forbidden_mask()
     {
        let ceilings = default_ceilings();

        // Forbidden `min` key
        let with_min = br#"{
  "targets": [{
    "label": "node-a",
    "highest_severity": "none",
    "alert_bitmask": 0,
    "fatal_count": 0,
    "critical_count": 0,
    "warning_count": 0,
    "healthy_for_production": true,
    "min_alerts": 0
  }]
}"#;
        let err = evaluate_mcu_alert_gate("demo", with_min, ceilings)
            .expect_err("forbidden min key error");
        assert!(err.contains("forbidden `min`"), "unexpected err: {err}");

        // Inconsistent highest_severity vs fatal_count
        let inconsistent = br#"{
  "targets": [{
    "label": "node-a",
    "highest_severity": "warning",
    "alert_bitmask": 1,
    "fatal_count": 1,
    "critical_count": 0,
    "warning_count": 0,
    "healthy_for_production": false
  }]
}"#;
        let err = evaluate_mcu_alert_gate("demo", inconsistent, ceilings)
            .expect_err("inconsistent severity error");
        assert!(err.contains("fatal_count=1"), "unexpected err: {err}");

        // Trigger all 5 policy violations on one target
        let violating = br#"{
  "targets": [{
    "label": "node-bad",
    "highest_severity": "fatal",
    "alert_bitmask": 9,
    "fatal_count": 1,
    "critical_count": 1,
    "warning_count": 3,
    "healthy_for_production": false
  }]
}"#;
        let (rep, md) = evaluate_mcu_alert_gate("demo", violating, ceilings).expect("eval");
        assert!(!rep.pass && !rep.passed && !rep.verified);
        assert_eq!(rep.failed_targets, 1);
        assert_eq!(rep.unhealthy_targets, 1);
        assert_eq!(rep.violations.len(), 5);
        assert!(md.contains("FAIL"));
        assert!(md.contains("## Violations"));

        let bytes = serde_json::to_vec(&rep).expect("ser");
        let err =
            verify_mcu_alert_gate_bytes(&bytes, ceilings).expect_err("failed receipt verify error");
        assert!(err.contains("did not pass"), "unexpected err: {err}");
    }
}
