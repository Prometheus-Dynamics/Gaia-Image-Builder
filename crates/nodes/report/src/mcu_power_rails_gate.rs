//! `gaia.report.mcu-power-rails-gate` & `gaia.check.mcu-power-rails-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe Multi-Rail Power, Brownout & PoE
//! Budget Readiness Gate (schemas `gaia.mcu-power-rails-gate` v1 /
//! `gaia.mcu-power-rails-gate-verify` v1).
//!
//! Aligns directly with Daedalus's `#![no_std]` `McuPowerRailMonitor` and
//! `write_power_rails_json` output: per-target `total_power_mw`,
//! `poe_class_budget_mw`, `faulted_rail_mask` (integer or `0x` hex),
//! `brownout_events`, optional `brownout_imminent`, and per-rail entries
//! (`name`, `nominal_mv`, `lowest_mv`, `peak_mv`, optional `undervolt_floor_mv`,
//! optional `overvolt_ceiling_mv`, monotonic `power_mw: {avg, p50, p90, p99, max}`,
//! and `health: nominal | undervolt_warn | brownout | overvolt | overcurrent`).
//!
//! Fails closed when any target or rail violates:
//! - non-monotonic `power_mw` (`p50 <= p90 <= p99 <= max`, `avg <= max`)
//! - `poe_class_budget_mw == 0`, `nominal_mv == 0`, `lowest_mv > peak_mv`,
//!   or invalid rail floor/ceiling thresholds
//! - `max_poe_utilization_permille > 0 && poe_utilization_permille > max_poe_utilization_permille`
//! - `require_zero_faulted_rails && (faulted_rail_mask != 0 || any rail health != nominal)`
//! - `require_zero_brownouts && (brownout_events > 0 || brownout_imminent || any rail health == brownout)`
//! - `undervolt_floor_mv > 0 && lowest_mv < undervolt_floor_mv`
//! - `overvolt_ceiling_mv > 0 && peak_mv > overvolt_ceiling_mv`
//! - any forbidden `min` / `min_*` / `*_min` key anywhere in the JSON input
//!
//! Emits deterministic, host-path-free, zero-timestamp `power-rails-gate.json`
//! and `power-rails-gate.md`, reproducible byte-for-byte across fresh stores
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

const REPORT_NAME: &str = "gaia.report.mcu-power-rails-gate";
const CHECK_NAME: &str = "gaia.check.mcu-power-rails-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "power-rails-gate.json";
const SUMMARY_FILE: &str = "power-rails-gate.md";
const VERIFY_FILE: &str = "power-rails-gate-verify.json";

/// Schema identifier of [`McuPowerRailsGateReport`].
pub const MCU_POWER_RAILS_GATE_FORMAT: &str = "gaia.mcu-power-rails-gate";
/// Schema version of [`McuPowerRailsGateReport`].
pub const MCU_POWER_RAILS_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuPowerRailsGateVerifyReport`].
pub const MCU_POWER_RAILS_GATE_VERIFY_FORMAT: &str = "gaia.mcu-power-rails-gate-verify";
/// Schema version of [`McuPowerRailsGateVerifyReport`].
pub const MCU_POWER_RAILS_GATE_VERIFY_VERSION: u32 = 1;

/// Electrical health state for one supervised power rail, matching Daedalus `RailHealthState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerRailHealth {
    Nominal,
    UndervoltWarn,
    Overcurrent,
    Overvolt,
    Brownout,
}

impl PowerRailHealth {
    /// Parses a rail health state (`nominal`, `undervolt_warn`, `brownout`, `overvolt`, `overcurrent`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "nominal" => Ok(Self::Nominal),
            "undervolt_warn" => Ok(Self::UndervoltWarn),
            "brownout" => Ok(Self::Brownout),
            "overvolt" => Ok(Self::Overvolt),
            "overcurrent" => Ok(Self::Overcurrent),
            other => Err(format!(
                "unsupported rail `health` `{other}` (expected `nominal`, `undervolt_warn`, `brownout`, `overvolt`, or `overcurrent`)"
            )),
        }
    }

    /// Canonical lowercase identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::UndervoltWarn => "undervolt_warn",
            Self::Overcurrent => "overcurrent",
            Self::Overvolt => "overvolt",
            Self::Brownout => "brownout",
        }
    }

    /// Returns `true` when the rail is in any non-`nominal` electrical state.
    pub const fn is_faulted(self) -> bool {
        !matches!(self, Self::Nominal)
    }
}

/// Rolling rail power quantiles in milliwatts (`AVG / P50 / P90 / P99 / MAX` only — never `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerRailWindowMw {
    pub avg: u64,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
}

/// Hard multi-rail power, brownout, and PoE budget policy enforced by [`evaluate_mcu_power_rails_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuPowerRailsCeilings {
    /// Hard ceiling on `total_power_mw * 1000 / poe_class_budget_mw` (`0..=1000`; `0` disables).
    pub max_poe_utilization_permille: u64,
    /// When `true`, `faulted_rail_mask` must be `0` and every rail must report `health == nominal`.
    pub require_zero_faulted_rails: bool,
    /// When `true`, `brownout_events` must be `0`, `brownout_imminent` must be `false`, and no rail may be in `brownout`.
    pub require_zero_brownouts: bool,
}

/// One evaluated power rail entry inside a target, canonically sorted by `name`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuPowerRailEntry {
    pub name: String,
    pub critical: bool,
    pub nominal_mv: u64,
    pub lowest_mv: u64,
    pub peak_mv: u64,
    pub undervolt_floor_mv: u64,
    pub overvolt_ceiling_mv: u64,
    pub power_mw: PowerRailWindowMw,
    pub health: PowerRailHealth,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// One evaluated multi-rail power & PoE target row, canonically sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuPowerRailsRow {
    pub label: String,
    pub total_power_mw: u64,
    pub poe_class_budget_mw: u64,
    pub poe_utilization_permille: u64,
    pub faulted_rail_mask: u64,
    pub brownout_imminent: bool,
    pub brownout_events: u64,
    pub worst_health: PowerRailHealth,
    pub rail_count: usize,
    pub faulted_rail_count: usize,
    pub rails: Vec<McuPowerRailEntry>,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic Multi-Rail Power, Brownout & PoE Budget Readiness Gate report (`power-rails-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuPowerRailsGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub total_rails: usize,
    pub total_faulted_rails: usize,
    pub ceilings: McuPowerRailsCeilings,
    pub worst_total_power_mw: u64,
    pub worst_poe_utilization_permille: u64,
    pub combined_faulted_rail_mask: u64,
    pub total_brownout_events: u64,
    pub worst_health: PowerRailHealth,
    pub targets: Vec<McuPowerRailsRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`power-rails-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuPowerRailsGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub total_rails: usize,
    pub total_faulted_rails: usize,
    pub worst_total_power_mw: u64,
    pub worst_poe_utilization_permille: u64,
    pub combined_faulted_rail_mask: u64,
    pub total_brownout_events: u64,
    pub worst_health: PowerRailHealth,
    pub ceilings: McuPowerRailsCeilings,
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
pub fn reject_power_rails_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` power-rails metric key `{loc}`: only AVG/P50/P90/P99/MAX and `lowest_mv` are permitted"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_power_rails_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let child = format!("{path}[{i}]");
                reject_power_rails_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Computes integer floor PoE utilization in permille (`total_power_mw * 1000 / poe_class_budget_mw`).
pub fn compute_poe_utilization_permille(total_power_mw: u64, poe_class_budget_mw: u64) -> u64 {
    if poe_class_budget_mw == 0 {
        return 0;
    }
    let num = (total_power_mw as u128).saturating_mul(1000);
    let den = poe_class_budget_mw as u128;
    u64::try_from(num / den).unwrap_or(u64::MAX)
}

/// Formats permille as percentage with 1 decimal place (e.g. `266` -> `"26.6%"`).
pub fn fmt_poe_permille_1dp(permille: u64) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
}

/// Formats a 32-bit rail fault bitmask in canonical lowercase hex (e.g. `0x00000000`).
pub fn fmt_rail_mask_hex(mask: u64) -> String {
    format!("0x{mask:08x}")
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

fn optional_u64(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    default: u64,
    ctx: &str,
) -> Result<u64, String> {
    match obj.get(key) {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer")),
    }
}

fn parse_power_window(val: &Value, ctx: &str) -> Result<PowerRailWindowMw, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object with avg/p50/p90/p99/max"))?;
    let pick = |short: &str, long: &str| -> Result<u64, String> {
        let raw = obj
            .get(short)
            .or_else(|| obj.get(long))
            .ok_or_else(|| format!("{ctx} missing required field `{short}` (or `{long}`)"))?;
        raw.as_u64()
            .ok_or_else(|| format!("{ctx}.{short} must be a non-negative integer"))
    };
    let w = PowerRailWindowMw {
        avg: pick("avg", "avg_mw")?,
        p50: pick("p50", "p50_mw")?,
        p90: pick("p90", "p90_mw")?,
        p99: pick("p99", "p99_mw")?,
        max: pick("max", "max_mw")?,
    };
    validate_power_window(w, ctx)?;
    Ok(w)
}

fn validate_power_window(w: PowerRailWindowMw, ctx: &str) -> Result<(), String> {
    if !(w.p50 <= w.p90 && w.p90 <= w.p99 && w.p99 <= w.max) {
        return Err(format!(
            "{ctx} quantiles are not monotonic: p50={} p90={} p99={} max={}",
            w.p50, w.p90, w.p99, w.max
        ));
    }
    if w.avg > w.max {
        return Err(format!("{ctx} avg ({}) exceeds max ({})", w.avg, w.max));
    }
    Ok(())
}

fn validate_ceilings(ceilings: McuPowerRailsCeilings) -> Result<(), String> {
    if ceilings.max_poe_utilization_permille > 1000 {
        return Err(format!(
            "`max_poe_utilization_permille` ({}) exceeds 1000 (100.0%)",
            ceilings.max_poe_utilization_permille
        ));
    }
    Ok(())
}

fn validate_rail_invariants(rail: &McuPowerRailEntry, ctx: &str) -> Result<(), String> {
    if rail.name.trim().is_empty() {
        return Err(format!("{ctx} rail `name` must be non-empty"));
    }
    if rail.nominal_mv == 0 {
        return Err(format!("{ctx}.nominal_mv must be > 0"));
    }
    if rail.lowest_mv > rail.peak_mv {
        return Err(format!(
            "{ctx}.lowest_mv ({}) exceeds peak_mv ({})",
            rail.lowest_mv, rail.peak_mv
        ));
    }
    if rail.undervolt_floor_mv > 0 && rail.undervolt_floor_mv > rail.nominal_mv {
        return Err(format!(
            "{ctx}.undervolt_floor_mv ({}) exceeds nominal_mv ({})",
            rail.undervolt_floor_mv, rail.nominal_mv
        ));
    }
    if rail.overvolt_ceiling_mv > 0 && rail.overvolt_ceiling_mv < rail.nominal_mv {
        return Err(format!(
            "{ctx}.overvolt_ceiling_mv ({}) is below nominal_mv ({})",
            rail.overvolt_ceiling_mv, rail.nominal_mv
        ));
    }
    if rail.undervolt_floor_mv > 0
        && rail.overvolt_ceiling_mv > 0
        && rail.undervolt_floor_mv > rail.overvolt_ceiling_mv
    {
        return Err(format!(
            "{ctx}.undervolt_floor_mv ({}) exceeds overvolt_ceiling_mv ({})",
            rail.undervolt_floor_mv, rail.overvolt_ceiling_mv
        ));
    }
    validate_power_window(rail.power_mw, &format!("{ctx}.power_mw"))?;
    Ok(())
}

fn evaluate_rail_violations(
    target_label: &str,
    rail: &McuPowerRailEntry,
    ceilings: McuPowerRailsCeilings,
) -> Vec<String> {
    let mut v = Vec::new();
    if rail.undervolt_floor_mv > 0 && rail.lowest_mv < rail.undervolt_floor_mv {
        v.push(format!(
            "target `{target_label}` rail `{}` lowest_mv ({} mV) below undervolt_floor_mv ({} mV)",
            rail.name, rail.lowest_mv, rail.undervolt_floor_mv
        ));
    }
    if rail.overvolt_ceiling_mv > 0 && rail.peak_mv > rail.overvolt_ceiling_mv {
        v.push(format!(
            "target `{target_label}` rail `{}` peak_mv ({} mV) exceeds overvolt_ceiling_mv ({} mV)",
            rail.name, rail.peak_mv, rail.overvolt_ceiling_mv
        ));
    }
    if ceilings.require_zero_faulted_rails && rail.health.is_faulted() {
        v.push(format!(
            "target `{target_label}` rail `{}` health is `{}` (expected `nominal`)",
            rail.name,
            rail.health.as_str()
        ));
    }
    if ceilings.require_zero_brownouts && matches!(rail.health, PowerRailHealth::Brownout) {
        v.push(format!(
            "target `{target_label}` rail `{}` is in `brownout` state",
            rail.name
        ));
    }
    v
}

fn validate_row_invariants(row: &McuPowerRailsRow, ctx: &str) -> Result<(), String> {
    if row.label.trim().is_empty() {
        return Err(format!("{ctx} `label` must be non-empty"));
    }
    if row.poe_class_budget_mw == 0 {
        return Err(format!("{ctx}.poe_class_budget_mw must be > 0"));
    }
    if row.faulted_rail_mask > u64::from(u32::MAX) {
        return Err(format!(
            "{ctx}.faulted_rail_mask ({}) exceeds 32-bit mask ceiling (0xffffffff)",
            fmt_rail_mask_hex(row.faulted_rail_mask)
        ));
    }
    if row.rails.is_empty() {
        return Err(format!("{ctx}.rails must contain at least one power rail"));
    }
    let mut seen_rails = BTreeSet::new();
    for (ridx, rail) in row.rails.iter().enumerate() {
        let rctx = format!("{ctx}.rails[{ridx}]");
        if !seen_rails.insert(rail.name.clone()) {
            return Err(format!("{ctx} duplicate power rail name `{}`", rail.name));
        }
        validate_rail_invariants(rail, &rctx)?;
    }
    Ok(())
}

fn evaluate_row_violations(row: &McuPowerRailsRow, ceilings: McuPowerRailsCeilings) -> Vec<String> {
    let mut v = Vec::new();
    if ceilings.max_poe_utilization_permille > 0
        && row.poe_utilization_permille > ceilings.max_poe_utilization_permille
    {
        v.push(format!(
            "target `{}` PoE utilization {} ({}/{} mW) exceeds ceiling {}",
            row.label,
            fmt_poe_permille_1dp(row.poe_utilization_permille),
            row.total_power_mw,
            row.poe_class_budget_mw,
            fmt_poe_permille_1dp(ceilings.max_poe_utilization_permille)
        ));
    }
    if ceilings.require_zero_faulted_rails && row.faulted_rail_mask != 0 {
        v.push(format!(
            "target `{}` faulted_rail_mask {} is non-zero",
            row.label,
            fmt_rail_mask_hex(row.faulted_rail_mask)
        ));
    }
    if ceilings.require_zero_brownouts && row.brownout_events > 0 {
        v.push(format!(
            "target `{}` recorded {} brownout event(s)",
            row.label, row.brownout_events
        ));
    }
    if ceilings.require_zero_brownouts && row.brownout_imminent {
        v.push(format!(
            "target `{}` reports brownout_imminent=true",
            row.label
        ));
    }
    for rail in &row.rails {
        v.extend(evaluate_rail_violations(&row.label, rail, ceilings));
    }
    v
}

/// Evaluates raw multi-rail power, brownout & PoE telemetry JSON (supporting both
/// explicit multi-target summaries and Daedalus `write_power_rails_json` payloads)
/// into a deterministic [`McuPowerRailsGateReport`] and Markdown summary.
pub fn evaluate_mcu_power_rails_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuPowerRailsCeilings,
) -> Result<(McuPowerRailsGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }
    validate_ceilings(ceilings)?;

    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing power-rails input JSON: {e}"))?;
    reject_power_rails_forbidden_min_keys(&val, "")?;

    let (raw_targets, single_top_level): (Vec<&Value>, bool) = if let Some(arr) =
        val.get("targets").and_then(Value::as_array)
    {
        (arr.iter().collect(), false)
    } else if let Some(arr) = val.as_array() {
        (arr.iter().collect(), false)
    } else if val.is_object() {
        (vec![&val], true)
    } else {
        return Err(
                "power-rails JSON must be an object with `targets`, a Daedalus power-rails object, or an array of targets"
                    .into(),
            );
    };
    if raw_targets.is_empty() {
        return Err("power-rails JSON must contain at least one target".into());
    }

    let mut seen_labels = BTreeSet::new();
    let mut rows = Vec::with_capacity(raw_targets.len());

    for (idx, item) in raw_targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        let obj = item
            .as_object()
            .ok_or_else(|| format!("{ctx} must be a JSON object"))?;

        let label = match obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => s.to_string(),
            None if single_top_level => "device".to_string(),
            None => {
                return Err(format!("{ctx} missing required non-empty string `label`"));
            }
        };
        if !seen_labels.insert(label.clone()) {
            return Err(format!("duplicate target label `{label}`"));
        }

        let total_power_mw = require_u64(obj, "total_power_mw", &ctx)?;
        let poe_class_budget_mw = require_u64(obj, "poe_class_budget_mw", &ctx)?;
        let faulted_rail_mask = parse_u64_or_hex(
            obj.get("faulted_rail_mask")
                .ok_or_else(|| format!("{ctx} missing required field `faulted_rail_mask`"))?,
            &format!("{ctx}.faulted_rail_mask"),
        )?;
        let brownout_events = require_u64(obj, "brownout_events", &ctx)?;
        let brownout_imminent = match obj.get("brownout_imminent") {
            None => false,
            Some(v) => v
                .as_bool()
                .ok_or_else(|| format!("{ctx}.brownout_imminent must be a boolean"))?,
        };

        let raw_rails = obj
            .get("rails")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{ctx} missing required array `rails`"))?;
        if raw_rails.is_empty() {
            return Err(format!("{ctx}.rails must contain at least one power rail"));
        }

        let mut rails = Vec::with_capacity(raw_rails.len());
        for (ridx, rval) in raw_rails.iter().enumerate() {
            let rctx = format!("{ctx}.rails[{ridx}]");
            let robj = rval
                .as_object()
                .ok_or_else(|| format!("{rctx} must be a JSON object"))?;
            let name = robj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("{rctx} missing required non-empty string `name`"))?
                .to_string();
            let critical = match robj.get("critical") {
                None => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| format!("{rctx}.critical must be a boolean"))?,
            };
            let nominal_mv = require_u64(robj, "nominal_mv", &rctx)?;
            let lowest_mv = require_u64(robj, "lowest_mv", &rctx)?;
            let peak_mv = require_u64(robj, "peak_mv", &rctx)?;
            let undervolt_floor_mv = optional_u64(robj, "undervolt_floor_mv", 0, &rctx)?;
            let overvolt_ceiling_mv = optional_u64(robj, "overvolt_ceiling_mv", 0, &rctx)?;
            let power_mw = parse_power_window(
                robj.get("power_mw")
                    .ok_or_else(|| format!("{rctx} missing required object `power_mw`"))?,
                &format!("{rctx}.power_mw"),
            )?;
            let health_raw = robj
                .get("health")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{rctx} missing required string `health`"))?;
            let health = PowerRailHealth::parse(health_raw)?;

            let mut entry = McuPowerRailEntry {
                name,
                critical,
                nominal_mv,
                lowest_mv,
                peak_mv,
                undervolt_floor_mv,
                overvolt_ceiling_mv,
                power_mw,
                health,
                passed: true,
                violations: Vec::new(),
            };
            validate_rail_invariants(&entry, &rctx)?;
            let rviols = evaluate_rail_violations(&label, &entry, ceilings);
            entry.passed = rviols.is_empty();
            entry.violations = rviols;
            rails.push(entry);
        }

        rails.sort_by(|a, b| a.name.cmp(&b.name));

        let worst_health = rails
            .iter()
            .map(|r| r.health)
            .max()
            .unwrap_or(PowerRailHealth::Nominal);
        let faulted_rail_count = rails.iter().filter(|r| r.health.is_faulted()).count();
        let poe_utilization_permille =
            compute_poe_utilization_permille(total_power_mw, poe_class_budget_mw);

        let mut row = McuPowerRailsRow {
            label,
            total_power_mw,
            poe_class_budget_mw,
            poe_utilization_permille,
            faulted_rail_mask,
            brownout_imminent,
            brownout_events,
            worst_health,
            rail_count: rails.len(),
            faulted_rail_count,
            rails,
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

    let mut total_rails = 0usize;
    let mut total_faulted_rails = 0usize;
    let mut worst_total_power_mw = 0u64;
    let mut worst_poe_utilization_permille = 0u64;
    let mut combined_faulted_rail_mask = 0u64;
    let mut total_brownout_events = 0u64;
    let mut worst_health = PowerRailHealth::Nominal;
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut all_violations = Vec::new();

    for row in &rows {
        total_rails += row.rail_count;
        total_faulted_rails += row.faulted_rail_count;
        worst_total_power_mw = worst_total_power_mw.max(row.total_power_mw);
        worst_poe_utilization_permille =
            worst_poe_utilization_permille.max(row.poe_utilization_permille);
        combined_faulted_rail_mask |= row.faulted_rail_mask;
        total_brownout_events = total_brownout_events.saturating_add(row.brownout_events);
        worst_health = worst_health.max(row.worst_health);
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            all_violations.extend(row.violations.iter().cloned());
        }
    }

    let pass = all_violations.is_empty();
    let report = McuPowerRailsGateReport {
        format: MCU_POWER_RAILS_GATE_FORMAT.to_string(),
        version: MCU_POWER_RAILS_GATE_VERSION,
        product: product.to_string(),
        pass,
        passed: pass,
        verified: pass,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        total_rails,
        total_faulted_rails,
        ceilings,
        worst_total_power_mw,
        worst_poe_utilization_permille,
        combined_faulted_rail_mask,
        total_brownout_events,
        worst_health,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_power_rails_gate_markdown(&report);
    Ok((report, md))
}

/// Renders [`McuPowerRailsGateReport`] as deterministic, zero-`min` Markdown.
pub fn render_mcu_power_rails_gate_markdown(report: &McuPowerRailsGateReport) -> String {
    let mut out = String::new();
    let badge = if report.pass { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# Multi-Rail Power, Brownout & PoE Budget Readiness Gate: `{}`",
        report.product
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- **Verdict:** `{badge}` ({}/{} targets passed, {} rails, {} faulted)",
        report.passed_targets, report.target_count, report.total_rails, report.total_faulted_rails
    );
    let _ = writeln!(
        out,
        "- **Fleet Worst:** total `{}` mW, PoE util `{}`, fault mask `{}`, brownouts `{}`, health `{}`",
        report.worst_total_power_mw,
        fmt_poe_permille_1dp(report.worst_poe_utilization_permille),
        fmt_rail_mask_hex(report.combined_faulted_rail_mask),
        report.total_brownout_events,
        report.worst_health.as_str()
    );
    let _ = writeln!(
        out,
        "- **Policy:** max_poe_util=`{}`, require_zero_faulted_rails=`{}`, require_zero_brownouts=`{}`",
        if report.ceilings.max_poe_utilization_permille == 0 {
            "disabled".to_string()
        } else {
            fmt_poe_permille_1dp(report.ceilings.max_poe_utilization_permille)
        },
        report.ceilings.require_zero_faulted_rails,
        report.ceilings.require_zero_brownouts
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Total (mW) | PoE Budget (mW) | PoE Util | Fault Mask | Brownouts | Worst Health | Status |"
    );
    let _ = writeln!(out, "| --- | ---: | ---: | ---: | --- | ---: | --- | --- |");
    for row in &report.targets {
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} | `{}` | {} | `{}` | {} |",
            row.label,
            row.total_power_mw,
            row.poe_class_budget_mw,
            fmt_poe_permille_1dp(row.poe_utilization_permille),
            fmt_rail_mask_hex(row.faulted_rail_mask),
            row.brownout_events,
            row.worst_health.as_str(),
            if row.passed { "PASS" } else { "FAIL" }
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Rail | Nom (mV) | Lowest / Peak (mV) | Floor / Ceil (mV) | Power P50 / P99 / MAX (mW) | Health | Status |"
    );
    let _ = writeln!(out, "| --- | --- | ---: | ---: | ---: | ---: | --- | --- |");
    for row in &report.targets {
        for rail in &row.rails {
            let bounds = match (rail.undervolt_floor_mv, rail.overvolt_ceiling_mv) {
                (0, 0) => "- / -".to_string(),
                (f, 0) => format!("{f} / -"),
                (0, c) => format!("- / {c}"),
                (f, c) => format!("{f} / {c}"),
            };
            let _ = writeln!(
                out,
                "| `{}` | `{}` | {} | {} / {} | {} | {} / {} / {} | `{}` | {} |",
                row.label,
                rail.name,
                rail.nominal_mv,
                rail.lowest_mv,
                rail.peak_mv,
                bounds,
                rail.power_mw.p50,
                rail.power_mw.p99,
                rail.power_mw.max,
                rail.health.as_str(),
                if rail.passed { "PASS" } else { "FAIL" }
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

/// Independently verifies a serialized `power-rails-gate.json` receipt fail-closed
/// against `ceilings`, rejecting any `min` key, tampered aggregate, invalid rail
/// bounds, non-monotonic power window, or policy violation.
pub fn verify_mcu_power_rails_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuPowerRailsCeilings,
) -> Result<McuPowerRailsGateVerifyReport, String> {
    validate_ceilings(ceilings)?;

    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing power-rails-gate receipt JSON: {e}"))?;
    reject_power_rails_forbidden_min_keys(&raw_val, "")?;

    let report: McuPowerRailsGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("decoding McuPowerRailsGateReport: {e}"))?;

    if report.format != MCU_POWER_RAILS_GATE_FORMAT {
        return Err(format!(
            "unexpected format `{}` (expected `{MCU_POWER_RAILS_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_POWER_RAILS_GATE_VERSION {
        return Err(format!(
            "unsupported version {} (expected {MCU_POWER_RAILS_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("receipt `product` must be non-empty".into());
    }
    if report.targets.is_empty() {
        return Err("receipt `targets` must not be empty".into());
    }
    if report.target_count != report.targets.len() {
        return Err(format!(
            "target_count mismatch: header={} actual={}",
            report.target_count,
            report.targets.len()
        ));
    }
    if !report.pass || !report.passed || !report.verified || report.failed_targets != 0 {
        return Err(format!(
            "receipt is not passing (pass={}, passed={}, verified={}, failed_targets={})",
            report.pass, report.passed, report.verified, report.failed_targets
        ));
    }

    let mut seen_labels = BTreeSet::new();
    let mut prev_label: Option<&str> = None;
    let mut calc_total_rails = 0usize;
    let mut calc_total_faulted_rails = 0usize;
    let mut calc_worst_total_power_mw = 0u64;
    let mut calc_worst_poe_utilization_permille = 0u64;
    let mut calc_combined_faulted_rail_mask = 0u64;
    let mut calc_total_brownout_events = 0u64;
    let mut calc_worst_health = PowerRailHealth::Nominal;

    for (idx, row) in report.targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        if !seen_labels.insert(row.label.clone()) {
            return Err(format!("duplicate target label `{}` in receipt", row.label));
        }
        if let Some(prev) = prev_label
            && row.label.as_str() < prev
        {
            return Err(format!(
                "receipt targets are not canonically sorted (`{}` after `{prev}`)",
                row.label
            ));
        }
        prev_label = Some(&row.label);
        validate_row_invariants(row, &ctx)?;

        let expected_util =
            compute_poe_utilization_permille(row.total_power_mw, row.poe_class_budget_mw);
        if row.poe_utilization_permille != expected_util {
            return Err(format!(
                "{ctx}.poe_utilization_permille ({}) does not match computed ({expected_util})",
                row.poe_utilization_permille
            ));
        }
        if row.rail_count != row.rails.len() {
            return Err(format!(
                "{ctx}.rail_count ({}) does not match rails.len() ({})",
                row.rail_count,
                row.rails.len()
            ));
        }
        let expected_faulted = row.rails.iter().filter(|r| r.health.is_faulted()).count();
        if row.faulted_rail_count != expected_faulted {
            return Err(format!(
                "{ctx}.faulted_rail_count ({}) does not match computed ({expected_faulted})",
                row.faulted_rail_count
            ));
        }
        let expected_worst_health = row
            .rails
            .iter()
            .map(|r| r.health)
            .max()
            .unwrap_or(PowerRailHealth::Nominal);
        if row.worst_health != expected_worst_health {
            return Err(format!(
                "{ctx}.worst_health (`{}`) does not match computed (`{}`)",
                row.worst_health.as_str(),
                expected_worst_health.as_str()
            ));
        }

        let mut prev_rail: Option<&str> = None;
        for rail in &row.rails {
            if let Some(pr) = prev_rail
                && rail.name.as_str() < pr
            {
                return Err(format!(
                    "{ctx} rails are not canonically sorted (`{}` after `{pr}`)",
                    rail.name
                ));
            }
            prev_rail = Some(&rail.name);
            if !rail.passed || !rail.violations.is_empty() {
                return Err(format!(
                    "{ctx} rail `{}` is marked failed or has violations",
                    rail.name
                ));
            }
        }

        let viols = evaluate_row_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "power-rails verifier policy violation: {}",
                viols.join("; ")
            ));
        }
        if !row.passed || !row.violations.is_empty() {
            return Err(format!(
                "{ctx} (`{}`) is marked failed or has violations",
                row.label
            ));
        }

        calc_total_rails += row.rail_count;
        calc_total_faulted_rails += row.faulted_rail_count;
        calc_worst_total_power_mw = calc_worst_total_power_mw.max(row.total_power_mw);
        calc_worst_poe_utilization_permille =
            calc_worst_poe_utilization_permille.max(row.poe_utilization_permille);
        calc_combined_faulted_rail_mask |= row.faulted_rail_mask;
        calc_total_brownout_events = calc_total_brownout_events.saturating_add(row.brownout_events);
        calc_worst_health = calc_worst_health.max(row.worst_health);
    }

    if report.passed_targets != report.target_count {
        return Err(format!(
            "passed_targets ({}) != target_count ({})",
            report.passed_targets, report.target_count
        ));
    }
    if report.total_rails != calc_total_rails {
        return Err(format!(
            "total_rails ({}) != computed ({calc_total_rails})",
            report.total_rails
        ));
    }
    if report.total_faulted_rails != calc_total_faulted_rails {
        return Err(format!(
            "total_faulted_rails ({}) != computed ({calc_total_faulted_rails})",
            report.total_faulted_rails
        ));
    }
    if report.worst_total_power_mw != calc_worst_total_power_mw {
        return Err(format!(
            "worst_total_power_mw ({}) != computed ({calc_worst_total_power_mw})",
            report.worst_total_power_mw
        ));
    }
    if report.worst_poe_utilization_permille != calc_worst_poe_utilization_permille {
        return Err(format!(
            "worst_poe_utilization_permille ({}) != computed ({calc_worst_poe_utilization_permille})",
            report.worst_poe_utilization_permille
        ));
    }
    if report.combined_faulted_rail_mask != calc_combined_faulted_rail_mask {
        return Err(format!(
            "combined_faulted_rail_mask ({}) != computed ({})",
            fmt_rail_mask_hex(report.combined_faulted_rail_mask),
            fmt_rail_mask_hex(calc_combined_faulted_rail_mask)
        ));
    }
    if report.total_brownout_events != calc_total_brownout_events {
        return Err(format!(
            "total_brownout_events ({}) != computed ({calc_total_brownout_events})",
            report.total_brownout_events
        ));
    }
    if report.worst_health != calc_worst_health {
        return Err(format!(
            "worst_health (`{}`) != computed (`{}`)",
            report.worst_health.as_str(),
            calc_worst_health.as_str()
        ));
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuPowerRailsGateVerifyReport {
        format: MCU_POWER_RAILS_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_POWER_RAILS_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: report.product,
        target_count: report.target_count,
        total_rails: report.total_rails,
        total_faulted_rails: report.total_faulted_rails,
        worst_total_power_mw: report.worst_total_power_mw,
        worst_poe_utilization_permille: report.worst_poe_utilization_permille,
        combined_faulted_rail_mask: report.combined_faulted_rail_mask,
        total_brownout_events: report.total_brownout_events,
        worst_health: report.worst_health,
        ceilings,
        receipt_sha256,
    })
}

/// Evaluates multi-rail power, brownout & PoE soak telemetry JSON and emits
/// deterministic `power-rails-gate.json` (`gaia.mcu-power-rails-gate` v1) and
/// `power-rails-gate.md`.
#[node(
    id = "gaia.report.mcu-power-rails-gate",
    inputs(
        store,
        power_rails_json,
        product,
        max_poe_utilization_permille,
        require_zero_faulted_rails,
        require_zero_brownouts,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_power_rails_gate(
    store: &str,
    power_rails_json: Artifact,
    product: &str,
    max_poe_utilization_permille: i64,
    require_zero_faulted_rails: bool,
    require_zero_brownouts: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    if max_poe_utilization_permille < 0 {
        return Err(fail("`max_poe_utilization_permille` must be >= 0".into()));
    }
    let ceilings = McuPowerRailsCeilings {
        max_poe_utilization_permille: max_poe_utilization_permille as u64,
        require_zero_faulted_rails,
        require_zero_brownouts,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let in_obj = power_rails_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`power_rails_json` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("power_rails_json", in_obj.digest)
        .config("product", product.trim())
        .config(
            "max_poe_utilization_permille",
            ceilings.max_poe_utilization_permille.to_string(),
        )
        .config(
            "require_zero_faulted_rails",
            require_zero_faulted_rails.to_string(),
        )
        .config("require_zero_brownouts", require_zero_brownouts.to_string())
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
                .map_err(|e| fail(format!("reading power-rails telemetry JSON: {e}")))?;
            let (report, md) =
                evaluate_mcu_power_rails_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "MCU power-rails gate failed for `{}`: {}",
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

/// Fail-closed offline verifier for `power-rails-gate.json` (`gaia.mcu-power-rails-gate` v1).
#[node(
    id = "gaia.check.mcu-power-rails-gate",
    inputs(
        store,
        receipt,
        max_poe_utilization_permille,
        require_zero_faulted_rails,
        require_zero_brownouts
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_power_rails_gate(
    store: &str,
    receipt: Artifact,
    max_poe_utilization_permille: i64,
    require_zero_faulted_rails: bool,
    require_zero_brownouts: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    if max_poe_utilization_permille < 0 {
        return Err(fail("`max_poe_utilization_permille` must be >= 0".into()));
    }
    let ceilings = McuPowerRailsCeilings {
        max_poe_utilization_permille: max_poe_utilization_permille as u64,
        require_zero_faulted_rails,
        require_zero_brownouts,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let in_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", in_obj.digest)
        .config(
            "max_poe_utilization_permille",
            ceilings.max_poe_utilization_permille.to_string(),
        )
        .config(
            "require_zero_faulted_rails",
            require_zero_faulted_rails.to_string(),
        )
        .config("require_zero_brownouts", require_zero_brownouts.to_string())
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let in_file = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let bytes = std::fs::read(&in_file)
                .map_err(|e| fail(format!("reading power-rails receipt: {e}")))?;
            let verify = verify_mcu_power_rails_gate_bytes(&bytes, ceilings).map_err(fail)?;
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

    fn default_ceilings() -> McuPowerRailsCeilings {
        McuPowerRailsCeilings {
            max_poe_utilization_permille: 850,
            require_zero_faulted_rails: true,
            require_zero_brownouts: true,
        }
    }

    fn clean_multi_target_payload() -> Value {
        json!({
            "targets": [
                {
                    "label": "node-b",
                    "total_power_mw": 4120,
                    "poe_class_budget_mw": 12950,
                    "faulted_rail_mask": "0x00000000",
                    "brownout_imminent": false,
                    "brownout_events": 0,
                    "rails": [
                        {
                            "name": "3V3_SOC",
                            "critical": true,
                            "nominal_mv": 3300,
                            "lowest_mv": 3240,
                            "peak_mv": 3330,
                            "undervolt_floor_mv": 3135,
                            "overvolt_ceiling_mv": 3465,
                            "power_mw": { "avg": 1720, "p50": 1700, "p90": 1820, "p99": 1890, "max": 1920 },
                            "health": "nominal"
                        },
                        {
                            "name": "5V_IN",
                            "critical": true,
                            "nominal_mv": 5000,
                            "lowest_mv": 4910,
                            "peak_mv": 5060,
                            "undervolt_floor_mv": 4750,
                            "overvolt_ceiling_mv": 5250,
                            "power_mw": { "avg": 2150, "p50": 2120, "p90": 2250, "p99": 2340, "max": 2400 },
                            "health": "nominal"
                        }
                    ]
                },
                {
                    "label": "node-a",
                    "total_power_mw": 3450,
                    "poe_class_budget_mw": 12950,
                    "faulted_rail_mask": 0,
                    "brownout_events": 0,
                    "rails": [
                        {
                            "name": "5V_IN",
                            "critical": true,
                            "nominal_mv": 5000,
                            "lowest_mv": 4940,
                            "peak_mv": 5040,
                            "undervolt_floor_mv": 4750,
                            "overvolt_ceiling_mv": 5250,
                            "power_mw": { "avg": 3400, "p50": 3380, "p90": 3510, "p99": 3580, "max": 3620 },
                            "health": "nominal"
                        }
                    ]
                }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_power_rails_gate_and_daedalus_json_reproducibly() {
        let bytes = serde_json::to_vec(&clean_multi_target_payload()).expect("json");
        let (rep_a, md_a) =
            evaluate_mcu_power_rails_gate("demo-product", &bytes, default_ceilings())
                .expect("eval a");
        let (rep_b, md_b) =
            evaluate_mcu_power_rails_gate("demo-product", &bytes, default_ceilings())
                .expect("eval b");
        assert_eq!(rep_a, rep_b);
        assert_eq!(md_a, md_b);
        assert!(rep_a.pass && rep_a.passed && rep_a.verified);
        assert_eq!(rep_a.target_count, 2);
        assert_eq!(rep_a.total_rails, 3);
        assert_eq!(rep_a.total_faulted_rails, 0);
        assert_eq!(rep_a.worst_total_power_mw, 4120);
        assert_eq!(rep_a.worst_poe_utilization_permille, 318);
        assert_eq!(rep_a.combined_faulted_rail_mask, 0);
        assert_eq!(rep_a.total_brownout_events, 0);
        assert_eq!(rep_a.worst_health, PowerRailHealth::Nominal);
        // Canonical sorting by target label and rail name:
        assert_eq!(rep_a.targets[0].label, "node-a");
        assert_eq!(rep_a.targets[1].label, "node-b");
        assert_eq!(rep_a.targets[1].rails[0].name, "3V3_SOC");
        assert_eq!(rep_a.targets[1].rails[1].name, "5V_IN");

        let receipt = serde_json::to_vec_pretty(&rep_a).expect("receipt");
        let receipt_val: Value = serde_json::from_slice(&receipt).expect("val");
        reject_power_rails_forbidden_min_keys(&receipt_val, "")
            .expect("emitted receipt must contain zero min keys");
        let ver = verify_mcu_power_rails_gate_bytes(&receipt, default_ceilings()).expect("verify");
        assert!(ver.pass && ver.verified);
        assert_eq!(ver.worst_poe_utilization_permille, 318);
        assert_eq!(ver.total_rails, 3);

        // Also accept raw Daedalus `write_power_rails_json` single-object format verbatim:
        let daedalus_raw = json!({
            "registered_rails": 2,
            "total_power_mw": 3500,
            "peak_total_power_mw": 3620,
            "poe_class_budget_mw": 12950,
            "budget_utilization_permille": 270,
            "faulted_rail_mask": 0,
            "brownout_imminent": false,
            "brownout_events": 0,
            "rails": [
                {
                    "slot": 0,
                    "name": "5V_IN",
                    "critical": true,
                    "health": "nominal",
                    "nominal_mv": 5000,
                    "last_mv": 4990,
                    "lowest_mv": 4920,
                    "peak_mv": 5030,
                    "last_ma": 420,
                    "last_mw": 2096,
                    "fault_events": 0,
                    "power_mw": { "avg": 2050, "p50": 2040, "p90": 2120, "p99": 2160, "max": 2200, "samples": 32 },
                    "current_ma": { "avg": 410, "p50": 408, "p90": 424, "p99": 432, "max": 440, "samples": 32 }
                },
                {
                    "slot": 1,
                    "name": "3V3_SOC",
                    "critical": true,
                    "health": "nominal",
                    "nominal_mv": 3300,
                    "last_mv": 3295,
                    "lowest_mv": 3260,
                    "peak_mv": 3315,
                    "last_ma": 425,
                    "last_mw": 1404,
                    "fault_events": 0,
                    "power_mw": { "avg": 1390, "p50": 1385, "p90": 1420, "p99": 1440, "max": 1460, "samples": 32 },
                    "current_ma": { "avg": 422, "p50": 420, "p90": 431, "p99": 436, "max": 442, "samples": 32 }
                }
            ]
        });
        let daedalus_bytes = serde_json::to_vec(&daedalus_raw).expect("daedalus json");
        let (drep, _) =
            evaluate_mcu_power_rails_gate("demo-product", &daedalus_bytes, default_ceilings())
                .expect("daedalus eval");
        assert!(drep.pass);
        assert_eq!(drep.targets[0].label, "device");
        assert_eq!(drep.targets[0].poe_utilization_permille, 270);
    }

    #[test]
    fn fails_closed_on_min_keys_non_monotonic_window_voltage_bounds_poe_faults_and_brownouts() {
        // 1. Forbidden `min` key
        let mut bad_min = clean_multi_target_payload();
        bad_min["targets"][0]["rails"][0]["min_mv"] = json!(3200);
        let err = evaluate_mcu_power_rails_gate(
            "demo",
            &serde_json::to_vec(&bad_min).expect("j"),
            default_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Non-monotonic power_mw window
        let mut bad_win = clean_multi_target_payload();
        bad_win["targets"][0]["rails"][0]["power_mw"]["p90"] = json!(1950);
        let err = evaluate_mcu_power_rails_gate(
            "demo",
            &serde_json::to_vec(&bad_win).expect("j"),
            default_ceilings(),
        )
        .expect_err("non-monotonic power_mw must fail");
        assert!(err.contains("not monotonic"), "{err}");

        // 3. lowest_mv > peak_mv invariant
        let mut bad_v = clean_multi_target_payload();
        bad_v["targets"][0]["rails"][0]["lowest_mv"] = json!(3400);
        bad_v["targets"][0]["rails"][0]["peak_mv"] = json!(3300);
        let err = evaluate_mcu_power_rails_gate(
            "demo",
            &serde_json::to_vec(&bad_v).expect("j"),
            default_ceilings(),
        )
        .expect_err("lowest_mv > peak_mv must fail");
        assert!(err.contains("exceeds peak_mv"), "{err}");

        // 4. Policy violations: PoE utilization, faulted mask, brownout, undervolt droop, overvolt spike
        let mut bad_pol = clean_multi_target_payload();
        bad_pol["targets"][0]["total_power_mw"] = json!(11500);
        bad_pol["targets"][0]["faulted_rail_mask"] = json!("0x00000003");
        bad_pol["targets"][0]["brownout_events"] = json!(2);
        bad_pol["targets"][0]["brownout_imminent"] = json!(true);
        bad_pol["targets"][0]["rails"][0]["lowest_mv"] = json!(3010);
        bad_pol["targets"][0]["rails"][0]["health"] = json!("brownout");
        bad_pol["targets"][0]["rails"][1]["peak_mv"] = json!(5310);
        bad_pol["targets"][0]["rails"][1]["health"] = json!("overvolt");
        let (rep, _) = evaluate_mcu_power_rails_gate(
            "demo",
            &serde_json::to_vec(&bad_pol).expect("j"),
            default_ceilings(),
        )
        .expect("eval returns failing report");
        assert!(!rep.pass);
        let joined = rep.violations.join(" | ");
        assert!(joined.contains("PoE utilization"), "{joined}");
        assert!(joined.contains("faulted_rail_mask"), "{joined}");
        assert!(joined.contains("brownout event"), "{joined}");
        assert!(joined.contains("brownout_imminent=true"), "{joined}");
        assert!(joined.contains("below undervolt_floor_mv"), "{joined}");
        assert!(joined.contains("exceeds overvolt_ceiling_mv"), "{joined}");
        assert!(joined.contains("health is `brownout`"), "{joined}");
        assert!(joined.contains("health is `overvolt`"), "{joined}");

        // 5. Verifier rejects tampered receipt
        let (good, _) = evaluate_mcu_power_rails_gate(
            "demo",
            &serde_json::to_vec(&clean_multi_target_payload()).expect("j"),
            default_ceilings(),
        )
        .expect("good");
        let mut tampered = good;
        tampered.worst_poe_utilization_permille = 10;
        let err = verify_mcu_power_rails_gate_bytes(
            &serde_json::to_vec(&tampered).expect("j"),
            default_ceilings(),
        )
        .expect_err("tampered aggregate must fail");
        assert!(err.contains("worst_poe_utilization_permille"), "{err}");
    }
}
