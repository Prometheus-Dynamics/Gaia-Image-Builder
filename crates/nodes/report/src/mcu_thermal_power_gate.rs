//! `gaia.report.mcu-thermal-power-gate` & `gaia.check.mcu-thermal-power-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe SoC thermal & power-envelope
//! readiness gate (schemas `gaia.mcu-thermal-power-gate` v1 /
//! `gaia.mcu-thermal-power-gate-verify` v1).
//!
//! Aligns with Daedalus's `#![no_std]` `McuThermalPowerBudget` multi-zone
//! throttling governor (`nominal | warm | hot | critical`, signed `temp_c_x10`
//! and unsigned `power_mw` rolling `AVG / P50 / P90 / P99 / MAX` windows
//! strictly omitting `min`, ambient rise, and time-in-throttle counters).
//!
//! Fails closed when any target violates:
//! - non-monotonic signed `temp_c_x10` (`p50 <= p90 <= p99 <= max`, `avg <= max`)
//!   or non-monotonic `power_mw` (`p50 <= p90 <= p99 <= max`, `avg <= max`)
//! - `time_in_throttle_ms > soak_duration_ms` or invalid `zone`
//! - `max_temp_c_x10 > 0 && temp_c_x10.max > max_temp_c_x10`
//! - `max_power_mw > 0 && power_mw.max > max_power_mw`
//! - `throttle_permille > max_throttle_permille`
//! - `require_zero_critical_entries && (critical_entries > 0 || zone == critical)`
//! - `required_soak_duration_ms > 0 && soak_duration_ms < required_soak_duration_ms`
//! - any forbidden `min` / `min_*` / `*_min` key anywhere in the JSON input
//!
//! Emits deterministic, host-path-free, zero-timestamp `thermal-power-gate.json`
//! and `thermal-power-gate.md`, reproducible byte-for-byte across fresh stores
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

const REPORT_NAME: &str = "gaia.report.mcu-thermal-power-gate";
const CHECK_NAME: &str = "gaia.check.mcu-thermal-power-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "thermal-power-gate.json";
const SUMMARY_FILE: &str = "thermal-power-gate.md";
const VERIFY_FILE: &str = "thermal-power-gate-verify.json";

/// Schema identifier of [`McuThermalPowerGateReport`].
pub const MCU_THERMAL_POWER_GATE_FORMAT: &str = "gaia.mcu-thermal-power-gate";
/// Schema version of [`McuThermalPowerGateReport`].
pub const MCU_THERMAL_POWER_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuThermalPowerGateVerifyReport`].
pub const MCU_THERMAL_POWER_GATE_VERIFY_FORMAT: &str = "gaia.mcu-thermal-power-gate-verify";
/// Schema version of [`McuThermalPowerGateVerifyReport`].
pub const MCU_THERMAL_POWER_GATE_VERIFY_VERSION: u32 = 1;

/// Multi-zone thermal/power throttling state matching Daedalus `ThermalZone`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThermalZone {
    Nominal,
    Warm,
    Hot,
    Critical,
}

impl ThermalZone {
    /// Parses a thermal zone label (`nominal`, `warm`, `hot`, or `critical`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "nominal" => Ok(Self::Nominal),
            "warm" => Ok(Self::Warm),
            "hot" => Ok(Self::Hot),
            "critical" => Ok(Self::Critical),
            other => Err(format!(
                "unsupported thermal `zone` `{other}` (expected `nominal`, `warm`, `hot`, or `critical`)"
            )),
        }
    }

    /// Canonical lowercase label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::Warm => "warm",
            Self::Hot => "hot",
            Self::Critical => "critical",
        }
    }
}

/// Hard SoC thermal & power-envelope ceilings enforced by [`evaluate_mcu_thermal_power_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuThermalPowerCeilings {
    /// Hard ceiling on signed `temp_c_x10.max` in tenths of °C (`0` disables; e.g. `780` = `78.0 °C`).
    pub max_temp_c_x10: i64,
    /// Hard ceiling on `power_mw.max` in milliwatts (`0` disables; e.g. `4500` = `4.5 W`).
    pub max_power_mw: u64,
    /// Maximum allowed throttled-time ratio in permille (`0..=1000`; `0` enforces zero throttling).
    pub max_throttle_permille: u64,
    /// When `true`, no target may enter `critical` zone or record `critical_entries > 0`.
    pub require_zero_critical_entries: bool,
    /// Required floor soak duration per target in milliseconds (`0` disables).
    pub required_soak_duration_ms: u64,
}

/// Signed temperature quantiles in tenths of °C (`AVG / P50 / P90 / P99 / MAX` only — never `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThermalTempWindowCx10 {
    pub avg: i64,
    pub p50: i64,
    pub p90: i64,
    pub p99: i64,
    pub max: i64,
}

/// Unsigned board rail power quantiles in mW (`AVG / P50 / P90 / P99 / MAX` only — never `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThermalPowerWindowMw {
    pub avg: u64,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
}

/// One evaluated SoC thermal & power-envelope target row, canonically sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuThermalPowerRow {
    pub label: String,
    pub zone: ThermalZone,
    pub temp_c_x10: ThermalTempWindowCx10,
    pub power_mw: ThermalPowerWindowMw,
    pub ambient_c_x10: i64,
    pub thermal_rise_c_x10: i64,
    pub time_in_throttle_ms: u64,
    pub soak_duration_ms: u64,
    pub throttle_permille: u64,
    pub critical_entries: u64,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic SoC Thermal & Power-Envelope Readiness Gate report (`thermal-power-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuThermalPowerGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub ceilings: McuThermalPowerCeilings,
    pub worst_zone: ThermalZone,
    pub worst_temp_p99_c_x10: i64,
    pub worst_temp_max_c_x10: i64,
    pub worst_thermal_rise_c_x10: i64,
    pub worst_power_p99_mw: u64,
    pub worst_power_max_mw: u64,
    pub worst_throttle_permille: u64,
    pub total_time_in_throttle_ms: u64,
    pub total_critical_entries: u64,
    pub floor_soak_duration_ms: u64,
    pub targets: Vec<McuThermalPowerRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`thermal-power-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuThermalPowerGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub worst_zone: ThermalZone,
    pub worst_temp_p99_c_x10: i64,
    pub worst_temp_max_c_x10: i64,
    pub worst_thermal_rise_c_x10: i64,
    pub worst_power_p99_mw: u64,
    pub worst_power_max_mw: u64,
    pub worst_throttle_permille: u64,
    pub total_time_in_throttle_ms: u64,
    pub total_critical_entries: u64,
    pub floor_soak_duration_ms: u64,
    pub ceilings: McuThermalPowerCeilings,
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
pub fn reject_thermal_power_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` thermal/power metric key `{loc}`: only AVG/P50/P90/P99/MAX are permitted"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_thermal_power_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let child = format!("{path}[{i}]");
                reject_thermal_power_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Computes integer floor throttle ratio in permille (`time_in_throttle_ms * 1000 / soak_duration_ms`).
pub fn compute_throttle_permille(time_in_throttle_ms: u64, soak_duration_ms: u64) -> u64 {
    let Some(den) = (soak_duration_ms as u128).checked_mul(1).filter(|&d| d > 0) else {
        return 0;
    };
    let num = (time_in_throttle_ms as u128).saturating_mul(1000);
    u64::try_from(num / den).unwrap_or(u64::MAX)
}

/// Formats signed tenths of °C with 1 decimal place (e.g. `645` -> `"64.5C"`, `-125` -> `"-12.5C"`).
pub fn fmt_temp_c_x10_1dp(c_x10: i64) -> String {
    let neg = c_x10 < 0;
    let abs = c_x10.unsigned_abs();
    if neg {
        format!("-{}.{}C", abs / 10, abs % 10)
    } else {
        format!("{}.{}C", abs / 10, abs % 10)
    }
}

/// Formats permille (`0..=1000`) as a percentage with 1 decimal place (e.g. `25` -> `"2.5%"`).
pub fn fmt_throttle_permille_1dp(permille: u64) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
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

fn require_i64_alias(
    obj: &serde_json::Map<String, Value>,
    primary: &str,
    alias: &str,
    ctx: &str,
) -> Result<i64, String> {
    let val = obj
        .get(primary)
        .or_else(|| obj.get(alias))
        .ok_or_else(|| format!("{ctx} missing required signed integer field `{primary}`"))?;
    val.as_i64()
        .ok_or_else(|| format!("{ctx}.{primary} must be a signed integer"))
}

fn require_u64_alias(
    obj: &serde_json::Map<String, Value>,
    primary: &str,
    alias: &str,
    ctx: &str,
) -> Result<u64, String> {
    let val = obj
        .get(primary)
        .or_else(|| obj.get(alias))
        .ok_or_else(|| format!("{ctx} missing required integer field `{primary}`"))?;
    val.as_u64()
        .ok_or_else(|| format!("{ctx}.{primary} must be a non-negative integer"))
}

fn validate_temp_window(w: ThermalTempWindowCx10, ctx: &str) -> Result<(), String> {
    if !(w.p50 <= w.p90 && w.p90 <= w.p99 && w.p99 <= w.max) {
        return Err(format!(
            "{ctx} temp_c_x10 is non-monotonic (p50={} <= p90={} <= p99={} <= max={} required)",
            w.p50, w.p90, w.p99, w.max
        ));
    }
    if w.avg > w.max {
        return Err(format!(
            "{ctx} temp_c_x10 avg ({}) exceeds max ({})",
            w.avg, w.max
        ));
    }
    Ok(())
}

fn validate_power_window(w: ThermalPowerWindowMw, ctx: &str) -> Result<(), String> {
    if !(w.p50 <= w.p90 && w.p90 <= w.p99 && w.p99 <= w.max) {
        return Err(format!(
            "{ctx} power_mw is non-monotonic (p50={} <= p90={} <= p99={} <= max={} required)",
            w.p50, w.p90, w.p99, w.max
        ));
    }
    if w.avg > w.max {
        return Err(format!(
            "{ctx} power_mw avg ({}) exceeds max ({})",
            w.avg, w.max
        ));
    }
    Ok(())
}

fn parse_temp_window(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<ThermalTempWindowCx10, String> {
    let wctx = format!("{ctx}.temp_c_x10");
    let wobj = obj
        .get("temp_c_x10")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{ctx} missing required object field `temp_c_x10`"))?;
    let w = ThermalTempWindowCx10 {
        avg: require_i64_alias(wobj, "avg", "avg_c_x10", &wctx)?,
        p50: require_i64_alias(wobj, "p50", "p50_c_x10", &wctx)?,
        p90: require_i64_alias(wobj, "p90", "p90_c_x10", &wctx)?,
        p99: require_i64_alias(wobj, "p99", "p99_c_x10", &wctx)?,
        max: require_i64_alias(wobj, "max", "max_c_x10", &wctx)?,
    };
    validate_temp_window(w, ctx)?;
    Ok(w)
}

fn parse_power_window(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<ThermalPowerWindowMw, String> {
    let wctx = format!("{ctx}.power_mw");
    let wobj = obj
        .get("power_mw")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{ctx} missing required object field `power_mw`"))?;
    let w = ThermalPowerWindowMw {
        avg: require_u64_alias(wobj, "avg", "avg_mw", &wctx)?,
        p50: require_u64_alias(wobj, "p50", "p50_mw", &wctx)?,
        p90: require_u64_alias(wobj, "p90", "p90_mw", &wctx)?,
        p99: require_u64_alias(wobj, "p99", "p99_mw", &wctx)?,
        max: require_u64_alias(wobj, "max", "max_mw", &wctx)?,
    };
    validate_power_window(w, ctx)?;
    Ok(w)
}

fn validate_ceilings(ceilings: McuThermalPowerCeilings) -> Result<(), String> {
    if ceilings.max_throttle_permille > 1000 {
        return Err(format!(
            "`max_throttle_permille` ({}) must be in 0..=1000",
            ceilings.max_throttle_permille
        ));
    }
    Ok(())
}

fn evaluate_row_violations(
    row: &McuThermalPowerRow,
    ceilings: McuThermalPowerCeilings,
) -> Vec<String> {
    let mut v = Vec::new();
    if ceilings.max_temp_c_x10 > 0 && row.temp_c_x10.max > ceilings.max_temp_c_x10 {
        v.push(format!(
            "target `{}` max temp {} exceeds ceiling {}",
            row.label,
            fmt_temp_c_x10_1dp(row.temp_c_x10.max),
            fmt_temp_c_x10_1dp(ceilings.max_temp_c_x10)
        ));
    }
    if ceilings.max_power_mw > 0 && row.power_mw.max > ceilings.max_power_mw {
        v.push(format!(
            "target `{}` max power {}mW exceeds ceiling {}mW",
            row.label, row.power_mw.max, ceilings.max_power_mw
        ));
    }
    if row.throttle_permille > ceilings.max_throttle_permille {
        v.push(format!(
            "target `{}` throttle ratio {} ({}/{} ms) exceeds ceiling {}",
            row.label,
            fmt_throttle_permille_1dp(row.throttle_permille),
            row.time_in_throttle_ms,
            row.soak_duration_ms,
            fmt_throttle_permille_1dp(ceilings.max_throttle_permille)
        ));
    }
    if ceilings.require_zero_critical_entries
        && (row.critical_entries > 0 || row.zone == ThermalZone::Critical)
    {
        v.push(format!(
            "target `{}` entered critical thermal zone (zone=`{}`, critical_entries={})",
            row.label,
            row.zone.as_str(),
            row.critical_entries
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
    v
}

/// Evaluates raw SoC thermal & power-envelope soak telemetry JSON into a deterministic
/// [`McuThermalPowerGateReport`] and Markdown summary.
pub fn evaluate_mcu_thermal_power_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuThermalPowerCeilings,
) -> Result<(McuThermalPowerGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }
    validate_ceilings(ceilings)?;

    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing thermal/power soak input JSON: {e}"))?;
    reject_thermal_power_forbidden_min_keys(&val, "")?;

    let raw_targets: Vec<&Value> = if let Some(arr) = val.get("targets").and_then(Value::as_array) {
        arr.iter().collect()
    } else if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if val.is_object() {
        vec![&val]
    } else {
        return Err(
            "thermal/power JSON must be an object with `targets`, a target object, or an array of targets"
                .into(),
        );
    };
    if raw_targets.is_empty() {
        return Err("thermal/power JSON must contain at least one target".into());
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

        let zone_raw = obj
            .get("zone")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx} missing required string field `zone`"))?;
        let zone = ThermalZone::parse(zone_raw)?;

        let temp_c_x10 = parse_temp_window(obj, &ctx)?;
        let power_mw = parse_power_window(obj, &ctx)?;
        let ambient_c_x10 = require_i64(obj, "ambient_c_x10", &ctx)?;
        let time_in_throttle_ms = require_u64(obj, "time_in_throttle_ms", &ctx)?;
        let soak_duration_ms = require_u64(obj, "soak_duration_ms", &ctx)?;
        let critical_entries = require_u64(obj, "critical_entries", &ctx)?;

        if time_in_throttle_ms > soak_duration_ms {
            return Err(format!(
                "{ctx}.time_in_throttle_ms ({time_in_throttle_ms}) exceeds soak_duration_ms ({soak_duration_ms})"
            ));
        }

        let thermal_rise_c_x10 = temp_c_x10.max.saturating_sub(ambient_c_x10);
        let throttle_permille = compute_throttle_permille(time_in_throttle_ms, soak_duration_ms);

        let mut row = McuThermalPowerRow {
            label,
            zone,
            temp_c_x10,
            power_mw,
            ambient_c_x10,
            thermal_rise_c_x10,
            time_in_throttle_ms,
            soak_duration_ms,
            throttle_permille,
            critical_entries,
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
    let mut worst_zone = ThermalZone::Nominal;
    let mut worst_temp_p99_c_x10 = i64::MIN;
    let mut worst_temp_max_c_x10 = i64::MIN;
    let mut worst_thermal_rise_c_x10 = i64::MIN;
    let mut worst_power_p99_mw = 0u64;
    let mut worst_power_max_mw = 0u64;
    let mut worst_throttle_permille = 0u64;
    let mut total_time_in_throttle_ms = 0u64;
    let mut total_critical_entries = 0u64;
    let mut floor_soak_duration_ms = u64::MAX;
    let mut all_violations = Vec::new();

    for r in &rows {
        if r.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
        }
        if r.zone > worst_zone {
            worst_zone = r.zone;
        }
        worst_temp_p99_c_x10 = worst_temp_p99_c_x10.max(r.temp_c_x10.p99);
        worst_temp_max_c_x10 = worst_temp_max_c_x10.max(r.temp_c_x10.max);
        worst_thermal_rise_c_x10 = worst_thermal_rise_c_x10.max(r.thermal_rise_c_x10);
        worst_power_p99_mw = worst_power_p99_mw.max(r.power_mw.p99);
        worst_power_max_mw = worst_power_max_mw.max(r.power_mw.max);
        worst_throttle_permille = worst_throttle_permille.max(r.throttle_permille);
        total_time_in_throttle_ms = total_time_in_throttle_ms.saturating_add(r.time_in_throttle_ms);
        total_critical_entries = total_critical_entries.saturating_add(r.critical_entries);
        floor_soak_duration_ms = floor_soak_duration_ms.min(r.soak_duration_ms);
        all_violations.extend(r.violations.iter().cloned());
    }

    let passed = failed_targets == 0 && all_violations.is_empty();
    let report = McuThermalPowerGateReport {
        format: MCU_THERMAL_POWER_GATE_FORMAT.into(),
        version: MCU_THERMAL_POWER_GATE_VERSION,
        product: product.into(),
        pass: passed,
        passed,
        verified: passed,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        ceilings,
        worst_zone,
        worst_temp_p99_c_x10,
        worst_temp_max_c_x10,
        worst_thermal_rise_c_x10,
        worst_power_p99_mw,
        worst_power_max_mw,
        worst_throttle_permille,
        total_time_in_throttle_ms,
        total_critical_entries,
        floor_soak_duration_ms,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_thermal_power_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic, host-path-free PR-ready Markdown summary for [`McuThermalPowerGateReport`].
pub fn render_mcu_thermal_power_gate_markdown(r: &McuThermalPowerGateReport) -> String {
    let mut out = String::with_capacity(1024);
    let badge = if r.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# SoC Thermal & Power-Envelope Readiness Gate — `{}` ({badge})",
        r.product
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- **Targets:** {}/{} passed | **Worst Zone:** `{}` | **Worst Temp P99/MAX:** {}/{} | **Worst Rise:** {}",
        r.passed_targets,
        r.target_count,
        r.worst_zone.as_str(),
        fmt_temp_c_x10_1dp(r.worst_temp_p99_c_x10),
        fmt_temp_c_x10_1dp(r.worst_temp_max_c_x10),
        fmt_temp_c_x10_1dp(r.worst_thermal_rise_c_x10)
    );
    let _ = writeln!(
        out,
        "- **Worst Power P99/MAX:** {}/{} mW | **Worst Throttle:** {} ({} ms) | **Critical Entries:** {} | **Floor Soak:** {} ms",
        r.worst_power_p99_mw,
        r.worst_power_max_mw,
        fmt_throttle_permille_1dp(r.worst_throttle_permille),
        r.total_time_in_throttle_ms,
        r.total_critical_entries,
        r.floor_soak_duration_ms
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Zone | Temp AVG/P50/P90/P99/MAX | Ambient | Rise | Power AVG/P50/P90/P99/MAX (mW) | Throttle | Critical | Soak (ms) | Status |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |"
    );
    for t in &r.targets {
        let tc = t.temp_c_x10;
        let pw = t.power_mw;
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {}/{}/{}/{}/{} | {} | {} | {}/{}/{}/{}/{} | {} ({}ms) | {} | {} | {} |",
            t.label,
            t.zone.as_str(),
            fmt_temp_c_x10_1dp(tc.avg),
            fmt_temp_c_x10_1dp(tc.p50),
            fmt_temp_c_x10_1dp(tc.p90),
            fmt_temp_c_x10_1dp(tc.p99),
            fmt_temp_c_x10_1dp(tc.max),
            fmt_temp_c_x10_1dp(t.ambient_c_x10),
            fmt_temp_c_x10_1dp(t.thermal_rise_c_x10),
            pw.avg,
            pw.p50,
            pw.p90,
            pw.p99,
            pw.max,
            fmt_throttle_permille_1dp(t.throttle_permille),
            t.time_in_throttle_ms,
            t.critical_entries,
            t.soak_duration_ms,
            if t.passed { "PASS" } else { "FAIL" }
        );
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

/// Fail-closed offline verifier for `thermal-power-gate.json` bytes.
pub fn verify_mcu_thermal_power_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuThermalPowerCeilings,
) -> Result<McuThermalPowerGateVerifyReport, String> {
    validate_ceilings(ceilings)?;

    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing thermal/power gate receipt JSON: {e}"))?;
    reject_thermal_power_forbidden_min_keys(&raw_val, "")?;

    let rep: McuThermalPowerGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("deserializing thermal/power gate receipt: {e}"))?;

    if rep.format != MCU_THERMAL_POWER_GATE_FORMAT || rep.version != MCU_THERMAL_POWER_GATE_VERSION
    {
        return Err(format!(
            "unexpected format/version `{}` v{} (expected `{MCU_THERMAL_POWER_GATE_FORMAT}` v{MCU_THERMAL_POWER_GATE_VERSION})",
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
            "thermal/power gate receipt reports failure (`pass`/`passed`/`verified` not all true)"
                .into(),
        );
    }
    if !rep.violations.is_empty() || rep.failed_targets != 0 {
        return Err(format!(
            "thermal/power gate receipt has {} failed target(s) / {} violation(s)",
            rep.failed_targets,
            rep.violations.len()
        ));
    }

    let mut prev_label: Option<&str> = None;
    let mut worst_zone = ThermalZone::Nominal;
    let mut worst_temp_p99_c_x10 = i64::MIN;
    let mut worst_temp_max_c_x10 = i64::MIN;
    let mut worst_thermal_rise_c_x10 = i64::MIN;
    let mut worst_power_p99_mw = 0u64;
    let mut worst_power_max_mw = 0u64;
    let mut worst_throttle_permille = 0u64;
    let mut total_time_in_throttle_ms = 0u64;
    let mut total_critical_entries = 0u64;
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

        let rctx = format!("target `{}`", row.label);
        validate_temp_window(row.temp_c_x10, &rctx)?;
        validate_power_window(row.power_mw, &rctx)?;

        if row.time_in_throttle_ms > row.soak_duration_ms {
            return Err(format!(
                "{rctx} time_in_throttle_ms ({}) exceeds soak_duration_ms ({})",
                row.time_in_throttle_ms, row.soak_duration_ms
            ));
        }
        let expected_rise = row.temp_c_x10.max.saturating_sub(row.ambient_c_x10);
        if row.thermal_rise_c_x10 != expected_rise {
            return Err(format!(
                "{rctx} thermal_rise_c_x10 ({}) does not match computed ({expected_rise})",
                row.thermal_rise_c_x10
            ));
        }
        let expected_throttle =
            compute_throttle_permille(row.time_in_throttle_ms, row.soak_duration_ms);
        if row.throttle_permille != expected_throttle {
            return Err(format!(
                "{rctx} throttle_permille ({}) does not match computed ({expected_throttle})",
                row.throttle_permille
            ));
        }

        let viols = evaluate_row_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "thermal/power gate ceiling check failed: {}",
                viols.join("; ")
            ));
        }

        if row.zone > worst_zone {
            worst_zone = row.zone;
        }
        worst_temp_p99_c_x10 = worst_temp_p99_c_x10.max(row.temp_c_x10.p99);
        worst_temp_max_c_x10 = worst_temp_max_c_x10.max(row.temp_c_x10.max);
        worst_thermal_rise_c_x10 = worst_thermal_rise_c_x10.max(row.thermal_rise_c_x10);
        worst_power_p99_mw = worst_power_p99_mw.max(row.power_mw.p99);
        worst_power_max_mw = worst_power_max_mw.max(row.power_mw.max);
        worst_throttle_permille = worst_throttle_permille.max(row.throttle_permille);
        total_time_in_throttle_ms =
            total_time_in_throttle_ms.saturating_add(row.time_in_throttle_ms);
        total_critical_entries = total_critical_entries.saturating_add(row.critical_entries);
        floor_soak_duration_ms = floor_soak_duration_ms.min(row.soak_duration_ms);
    }

    if rep.worst_zone != worst_zone
        || rep.worst_temp_p99_c_x10 != worst_temp_p99_c_x10
        || rep.worst_temp_max_c_x10 != worst_temp_max_c_x10
        || rep.worst_thermal_rise_c_x10 != worst_thermal_rise_c_x10
        || rep.worst_power_p99_mw != worst_power_p99_mw
        || rep.worst_power_max_mw != worst_power_max_mw
        || rep.worst_throttle_permille != worst_throttle_permille
        || rep.total_time_in_throttle_ms != total_time_in_throttle_ms
        || rep.total_critical_entries != total_critical_entries
        || rep.floor_soak_duration_ms != floor_soak_duration_ms
    {
        return Err("thermal/power gate receipt summary fields do not match target rows".into());
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuThermalPowerGateVerifyReport {
        format: MCU_THERMAL_POWER_GATE_VERIFY_FORMAT.into(),
        version: MCU_THERMAL_POWER_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: rep.product,
        target_count: rep.target_count,
        worst_zone,
        worst_temp_p99_c_x10,
        worst_temp_max_c_x10,
        worst_thermal_rise_c_x10,
        worst_power_p99_mw,
        worst_power_max_mw,
        worst_throttle_permille,
        total_time_in_throttle_ms,
        total_critical_entries,
        floor_soak_duration_ms,
        ceilings,
        receipt_sha256,
    })
}

/// Evaluates SoC thermal & power-envelope soak telemetry JSON and emits
/// deterministic `thermal-power-gate.json` (`gaia.mcu-thermal-power-gate` v1)
/// + `thermal-power-gate.md`.
#[node(
    id = "gaia.report.mcu-thermal-power-gate",
    inputs(
        store,
        thermal_power_json,
        product,
        max_temp_c_x10,
        max_power_mw,
        max_throttle_permille,
        require_zero_critical_entries,
        required_soak_duration_ms,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_thermal_power_gate(
    store: &str,
    thermal_power_json: Artifact,
    product: &str,
    max_temp_c_x10: i64,
    max_power_mw: i64,
    max_throttle_permille: i64,
    require_zero_critical_entries: bool,
    required_soak_duration_ms: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let in_obj = thermal_power_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`thermal_power_json` artifact is not in the store".into()))?;
    let ceilings = McuThermalPowerCeilings {
        max_temp_c_x10,
        max_power_mw: u64::try_from(max_power_mw)
            .map_err(|_| fail("`max_power_mw` must be >= 0".into()))?,
        max_throttle_permille: u64::try_from(max_throttle_permille)
            .map_err(|_| fail("`max_throttle_permille` must be >= 0".into()))?,
        require_zero_critical_entries,
        required_soak_duration_ms: u64::try_from(required_soak_duration_ms)
            .map_err(|_| fail("`required_soak_duration_ms` must be >= 0".into()))?,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("thermal_power_json", in_obj.digest)
        .config("product", product.trim())
        .config("max_temp_c_x10", ceilings.max_temp_c_x10.to_string())
        .config("max_power_mw", ceilings.max_power_mw.to_string())
        .config(
            "max_throttle_permille",
            ceilings.max_throttle_permille.to_string(),
        )
        .config(
            "require_zero_critical_entries",
            require_zero_critical_entries.to_string(),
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
                .map_err(|e| fail(format!("reading thermal_power_json: {e}")))?;
            let (report, md) =
                evaluate_mcu_thermal_power_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "thermal/power gate failed for `{}`: {}",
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

/// Fail-closed offline verifier for `thermal-power-gate.json` (`gaia.mcu-thermal-power-gate-verify` v1).
#[node(
    id = "gaia.check.mcu-thermal-power-gate",
    inputs(
        store,
        receipt,
        max_temp_c_x10,
        max_power_mw,
        max_throttle_permille,
        require_zero_critical_entries,
        required_soak_duration_ms
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_thermal_power_gate(
    store: &str,
    receipt: Artifact,
    max_temp_c_x10: i64,
    max_power_mw: i64,
    max_throttle_permille: i64,
    require_zero_critical_entries: bool,
    required_soak_duration_ms: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let rep_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;
    let ceilings = McuThermalPowerCeilings {
        max_temp_c_x10,
        max_power_mw: u64::try_from(max_power_mw)
            .map_err(|_| fail("`max_power_mw` must be >= 0".into()))?,
        max_throttle_permille: u64::try_from(max_throttle_permille)
            .map_err(|_| fail("`max_throttle_permille` must be >= 0".into()))?,
        require_zero_critical_entries,
        required_soak_duration_ms: u64::try_from(required_soak_duration_ms)
            .map_err(|_| fail("`required_soak_duration_ms` must be >= 0".into()))?,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", rep_obj.digest)
        .config("max_temp_c_x10", ceilings.max_temp_c_x10.to_string())
        .config("max_power_mw", ceilings.max_power_mw.to_string())
        .config(
            "max_throttle_permille",
            ceilings.max_throttle_permille.to_string(),
        )
        .config(
            "require_zero_critical_entries",
            require_zero_critical_entries.to_string(),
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
                .map_err(|e| fail(format!("reading thermal/power gate report: {e}")))?;
            let verify = verify_mcu_thermal_power_gate_bytes(&raw, ceilings).map_err(fail)?;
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

    fn strict_ceilings() -> McuThermalPowerCeilings {
        McuThermalPowerCeilings {
            max_temp_c_x10: 780,
            max_power_mw: 4_500,
            max_throttle_permille: 100,
            require_zero_critical_entries: true,
            required_soak_duration_ms: 60_000,
        }
    }

    fn clean_payload() -> Value {
        json!({
            "targets": [
                {
                    "label": "node-b",
                    "zone": "warm",
                    "temp_c_x10": { "avg": 595, "p50": 590, "p90": 620, "p99": 635, "max": 645 },
                    "power_mw": { "avg": 2600, "p50": 2550, "p90": 2800, "p99": 2950, "max": 3100 },
                    "ambient_c_x10": 240,
                    "time_in_throttle_ms": 3000,
                    "soak_duration_ms": 120_000,
                    "critical_entries": 0
                },
                {
                    "label": "node-a",
                    "zone": "nominal",
                    "temp_c_x10": { "avg": 510, "p50": 505, "p90": 530, "p99": 545, "max": 560 },
                    "power_mw": { "avg": 2100, "p50": 2050, "p90": 2300, "p99": 2400, "max": 2500 },
                    "ambient_c_x10": 235,
                    "time_in_throttle_ms": 0,
                    "soak_duration_ms": 90_000,
                    "critical_entries": 0
                }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_thermal_power_gate_reproducibly_and_handles_subzero() {
        let raw_a = serde_json::to_vec_pretty(&clean_payload()).expect("json a");
        let (rep_a, md_a) =
            evaluate_mcu_thermal_power_gate("mcu-fleet", &raw_a, strict_ceilings()).expect("a");

        let mut swapped = clean_payload();
        swapped["targets"]
            .as_array_mut()
            .expect("targets")
            .reverse();
        let raw_b = serde_json::to_vec_pretty(&swapped).expect("json b");
        let (rep_b, md_b) =
            evaluate_mcu_thermal_power_gate("mcu-fleet", &raw_b, strict_ceilings()).expect("b");

        let json_a = serde_json::to_vec_pretty(&rep_a).expect("ser a");
        let json_b = serde_json::to_vec_pretty(&rep_b).expect("ser b");
        assert_eq!(json_a, json_b, "canonical JSON must be order-independent");
        assert_eq!(md_a, md_b, "canonical Markdown must be order-independent");

        assert!(rep_a.pass && rep_a.passed && rep_a.verified);
        assert_eq!(rep_a.target_count, 2);
        assert_eq!(rep_a.worst_zone, ThermalZone::Warm);
        assert_eq!(rep_a.worst_temp_p99_c_x10, 635);
        assert_eq!(rep_a.worst_temp_max_c_x10, 645);
        assert_eq!(rep_a.worst_thermal_rise_c_x10, 405);
        assert_eq!(rep_a.worst_power_p99_mw, 2950);
        assert_eq!(rep_a.worst_power_max_mw, 3100);
        // 3000 * 1000 / 120000 = 25 permille (2.5%)
        assert_eq!(rep_a.worst_throttle_permille, 25);
        assert_eq!(rep_a.total_time_in_throttle_ms, 3000);
        assert_eq!(rep_a.total_critical_entries, 0);
        assert_eq!(rep_a.floor_soak_duration_ms, 90_000);
        assert_eq!(rep_a.targets[0].label, "node-a");
        assert_eq!(rep_a.targets[1].label, "node-b");

        let json_str = std::str::from_utf8(&json_a).expect("utf8");
        assert!(!json_str.contains("\"min\""), "no min key allowed");
        assert!(!json_str.contains("\"min_"), "no min_* key allowed");
        assert!(!json_str.contains("_min\""), "no *_min key allowed");

        let ver = verify_mcu_thermal_power_gate_bytes(&json_a, strict_ceilings()).expect("verify");
        assert!(ver.pass && ver.verified);
        assert_eq!(ver.worst_temp_max_c_x10, 645);
        assert_eq!(ver.worst_power_max_mw, 3100);
        assert_eq!(ver.receipt_sha256, Digest::of_bytes(&json_a).hex());

        // Signed negative sub-zero temperature handling (e.g. cold-chamber soak)
        let cold = json!({
            "label": "cold-node",
            "zone": "nominal",
            "temp_c_x10": { "avg": -125, "p50": -130, "p90": -110, "p99": -95, "max": -80 },
            "power_mw": { "avg": 1800, "p50": 1750, "p90": 1900, "p99": 1950, "max": 2000 },
            "ambient_c_x10": -250,
            "time_in_throttle_ms": 0,
            "soak_duration_ms": 60_000,
            "critical_entries": 0
        });
        let (cold_rep, _) = evaluate_mcu_thermal_power_gate(
            "cold-fleet",
            &serde_json::to_vec(&cold).expect("ser cold"),
            strict_ceilings(),
        )
        .expect("cold eval");
        assert!(cold_rep.passed);
        assert_eq!(cold_rep.worst_temp_max_c_x10, -80);
        assert_eq!(cold_rep.worst_thermal_rise_c_x10, 170);
        assert_eq!(fmt_temp_c_x10_1dp(-80), "-8.0C");
        assert_eq!(fmt_temp_c_x10_1dp(-5), "-0.5C");
    }

    #[test]
    fn fails_closed_on_min_keys_non_monotonic_temp_power_throttle_critical_and_soak() {
        // 1. Forbidden min key
        let mut with_min = clean_payload();
        with_min["targets"][0]["temp_c_x10"]["min"] = json!(400);
        let err = evaluate_mcu_thermal_power_gate(
            "mcu-fleet",
            &serde_json::to_vec(&with_min).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("must reject min");
        assert!(err.contains("forbidden `min`"), "unexpected: {err}");

        // 2. Non-monotonic signed temp_c_x10 (p99 > max)
        let mut bad_temp_mono = clean_payload();
        bad_temp_mono["targets"][0]["temp_c_x10"]["p99"] = json!(700);
        let err = evaluate_mcu_thermal_power_gate(
            "mcu-fleet",
            &serde_json::to_vec(&bad_temp_mono).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("must reject non-monotonic temp");
        assert!(
            err.contains("temp_c_x10 is non-monotonic"),
            "unexpected: {err}"
        );

        // 3. Non-monotonic power_mw (avg > max)
        let mut bad_pwr_mono = clean_payload();
        bad_pwr_mono["targets"][0]["power_mw"]["avg"] = json!(3500);
        let err = evaluate_mcu_thermal_power_gate(
            "mcu-fleet",
            &serde_json::to_vec(&bad_pwr_mono).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("must reject avg > max power");
        assert!(err.contains("power_mw avg"), "unexpected: {err}");

        // 4. Policy violations: over-temp, over-power, over-throttle, critical entry, short soak
        let mut bad = clean_payload();
        bad["targets"][0]["zone"] = json!("critical");
        bad["targets"][0]["temp_c_x10"]["max"] = json!(835);
        bad["targets"][0]["power_mw"]["max"] = json!(5200);
        bad["targets"][0]["time_in_throttle_ms"] = json!(15_000);
        bad["targets"][0]["soak_duration_ms"] = json!(30_000);
        bad["targets"][0]["critical_entries"] = json!(2);
        let (rep, _) = evaluate_mcu_thermal_power_gate(
            "mcu-fleet",
            &serde_json::to_vec(&bad).expect("ser"),
            strict_ceilings(),
        )
        .expect("structured fail report");
        assert!(!rep.passed && !rep.pass && !rep.verified);
        let joined = rep.violations.join(" | ");
        assert!(
            joined.contains("max temp 83.5C exceeds ceiling 78.0C"),
            "{joined}"
        );
        assert!(
            joined.contains("max power 5200mW exceeds ceiling 4500mW"),
            "{joined}"
        );
        assert!(joined.contains("throttle ratio 50.0%"), "{joined}");
        assert!(joined.contains("entered critical thermal zone"), "{joined}");
        assert!(joined.contains("soak_duration_ms 30000ms"), "{joined}");

        // 5. Offline verifier rejects stricter ceiling and tampered summary
        let (clean_rep, _) = evaluate_mcu_thermal_power_gate(
            "mcu-fleet",
            &serde_json::to_vec(&clean_payload()).expect("ser"),
            strict_ceilings(),
        )
        .expect("clean eval");
        let clean_bytes = serde_json::to_vec_pretty(&clean_rep).expect("ser clean");
        let stricter = McuThermalPowerCeilings {
            max_throttle_permille: 0,
            ..strict_ceilings()
        };
        let err = verify_mcu_thermal_power_gate_bytes(&clean_bytes, stricter)
            .expect_err("stricter throttle ceiling must fail closed");
        assert!(err.contains("throttle ratio 2.5%"), "unexpected: {err}");

        let mut tampered = clean_rep;
        tampered.worst_power_max_mw = 9999;
        let err = verify_mcu_thermal_power_gate_bytes(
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
