//! `gaia.report.mcu-nvram-health-gate` & `gaia.check.mcu-nvram-health-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe Retention-RAM / NVRAM crash &
//! event ring readiness gate (schemas `gaia.mcu-nvram-health-gate` v1 /
//! `gaia.mcu-nvram-health-gate-verify` v1).
//!
//! Aligns directly with Daedalus's `#![no_std]` `McuNvramRingLog` CRC-32C
//! retention ring (`write_nvram_ring_json` / `NvramRingSnapshot` and explicit
//! per-target NVRAM soak summary telemetry).
//!
//! Fails closed when any target violates:
//! - `slot_capacity == 0` or `valid_records > slot_capacity`
//! - `require_zero_corrupt && corrupt_discarded > 0`
//! - `require_zero_wdt_starves && wdt_starve_events > 0`
//! - `require_zero_thermal_critical && thermal_critical_events > 0`
//! - `require_zero_ota_rollbacks && ota_rollback_events > 0`
//! - `camera_fault_events > max_camera_fault_events`
//! - `link_failover_events > max_link_failover_events`
//! - any forbidden `min` / `min_*` / `*_min` key anywhere in the JSON input
//!
//! Emits deterministic, host-path-free, zero-timestamp `nvram-health-gate.json`
//! and `nvram-health-gate.md`, reproducible byte-for-byte across fresh stores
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

const REPORT_NAME: &str = "gaia.report.mcu-nvram-health-gate";
const CHECK_NAME: &str = "gaia.check.mcu-nvram-health-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "nvram-health-gate.json";
const SUMMARY_FILE: &str = "nvram-health-gate.md";
const VERIFY_FILE: &str = "nvram-health-gate-verify.json";

/// Schema identifier of [`McuNvramHealthGateReport`].
pub const MCU_NVRAM_HEALTH_GATE_FORMAT: &str = "gaia.mcu-nvram-health-gate";
/// Schema version of [`McuNvramHealthGateReport`].
pub const MCU_NVRAM_HEALTH_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuNvramHealthGateVerifyReport`].
pub const MCU_NVRAM_HEALTH_GATE_VERIFY_FORMAT: &str = "gaia.mcu-nvram-health-gate-verify";
/// Schema version of [`McuNvramHealthGateVerifyReport`].
pub const MCU_NVRAM_HEALTH_GATE_VERIFY_VERSION: u32 = 1;

/// Hard Retention-RAM / NVRAM event ring readiness ceilings enforced by
/// [`evaluate_mcu_nvram_health_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuNvramHealthCeilings {
    /// When `true`, every target must report `corrupt_discarded == 0`.
    pub require_zero_corrupt: bool,
    /// When `true`, every target must report `wdt_starve_events == 0`.
    pub require_zero_wdt_starves: bool,
    /// When `true`, every target must report `thermal_critical_events == 0`.
    pub require_zero_thermal_critical: bool,
    /// When `true`, every target must report `ota_rollback_events == 0`.
    pub require_zero_ota_rollbacks: bool,
    /// Hard ceiling on per-target `camera_fault_events` (`0` enforces zero faults).
    pub max_camera_fault_events: u64,
    /// Hard ceiling on per-target `link_failover_events` (`0` enforces zero failovers).
    pub max_link_failover_events: u64,
}

/// One evaluated Retention-RAM / NVRAM event ring target row, canonically sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuNvramHealthRow {
    pub label: String,
    pub slot_capacity: u64,
    pub valid_records: u64,
    pub occupancy_permille: u64,
    pub corrupt_discarded: u64,
    pub wraps: u64,
    pub boot_events: u64,
    pub wdt_starve_events: u64,
    pub camera_fault_events: u64,
    pub thermal_critical_events: u64,
    pub ota_rollback_events: u64,
    pub link_failover_events: u64,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic Retention-RAM / NVRAM Crash & Event Ring Readiness Gate report
/// (`nvram-health-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuNvramHealthGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub ceilings: McuNvramHealthCeilings,
    pub total_slot_capacity: u64,
    pub total_valid_records: u64,
    pub worst_occupancy_permille: u64,
    pub total_corrupt_discarded: u64,
    pub total_wraps: u64,
    pub total_boot_events: u64,
    pub total_wdt_starve_events: u64,
    pub total_camera_fault_events: u64,
    pub total_thermal_critical_events: u64,
    pub total_ota_rollback_events: u64,
    pub total_link_failover_events: u64,
    pub targets: Vec<McuNvramHealthRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`nvram-health-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuNvramHealthGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub total_slot_capacity: u64,
    pub total_valid_records: u64,
    pub worst_occupancy_permille: u64,
    pub total_corrupt_discarded: u64,
    pub total_wraps: u64,
    pub total_boot_events: u64,
    pub total_wdt_starve_events: u64,
    pub total_camera_fault_events: u64,
    pub total_thermal_critical_events: u64,
    pub total_ota_rollback_events: u64,
    pub total_link_failover_events: u64,
    pub ceilings: McuNvramHealthCeilings,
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
pub fn reject_nvram_health_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` NVRAM health metric key `{loc}`: `min` metrics are prohibited"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_nvram_health_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let child = format!("{path}[{i}]");
                reject_nvram_health_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Computes integer floor ring occupancy ratio in permille
/// (`valid_records * 1000 / slot_capacity`).
pub fn compute_occupancy_permille(valid_records: u64, slot_capacity: u64) -> u64 {
    if slot_capacity == 0 {
        return 0;
    }
    let num = (valid_records as u128).saturating_mul(1000);
    let den = slot_capacity as u128;
    u64::try_from(num / den).unwrap_or(u64::MAX)
}

/// Formats occupancy permille (`0..=1000`) as a percentage with 1 decimal place
/// (e.g. `375` -> `"37.5%"`).
pub fn fmt_occupancy_permille_1dp(permille: u64) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
}

fn require_u64_aliases(
    obj: &serde_json::Map<String, Value>,
    keys: &[&str],
    ctx: &str,
) -> Result<u64, String> {
    let primary = keys[0];
    for &k in keys {
        if let Some(val) = obj.get(k) {
            return val
                .as_u64()
                .ok_or_else(|| format!("{ctx}.{k} must be a non-negative integer"));
        }
    }
    Err(format!("{ctx} missing required integer field `{primary}`"))
}

#[derive(Default)]
struct TalliedEventCounts {
    boot_events: u64,
    wdt_starve_events: u64,
    camera_fault_events: u64,
    thermal_critical_events: u64,
    ota_rollback_events: u64,
    link_failover_events: u64,
}

fn tally_events_array(arr: &[Value], ctx: &str) -> Result<TalliedEventCounts, String> {
    let mut counts = TalliedEventCounts::default();
    for (idx, item) in arr.iter().enumerate() {
        let ectx = format!("{ctx}.events[{idx}]");
        let eobj = item
            .as_object()
            .ok_or_else(|| format!("{ectx} must be a JSON object"))?;
        let kind = eobj
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{ectx} missing required non-empty string `kind`"))?;
        match kind.to_ascii_lowercase().as_str() {
            "boot" => counts.boot_events = counts.boot_events.saturating_add(1),
            "wdt_starve" => counts.wdt_starve_events = counts.wdt_starve_events.saturating_add(1),
            "camera_fault" => {
                counts.camera_fault_events = counts.camera_fault_events.saturating_add(1)
            }
            "thermal_critical" => {
                counts.thermal_critical_events = counts.thermal_critical_events.saturating_add(1)
            }
            "ota_rollback" => {
                counts.ota_rollback_events = counts.ota_rollback_events.saturating_add(1)
            }
            "link_failover" => {
                counts.link_failover_events = counts.link_failover_events.saturating_add(1)
            }
            "ota_confirm" | "calib_saved" | "custom" => {}
            other => {
                return Err(format!("{ectx} has unsupported NVRAM event kind `{other}`"));
            }
        }
    }
    Ok(counts)
}

fn resolve_event_counter(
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

fn evaluate_row_violations(
    row: &McuNvramHealthRow,
    ceilings: McuNvramHealthCeilings,
) -> Vec<String> {
    let mut v = Vec::new();
    if row.slot_capacity == 0 {
        v.push(format!("target `{}` slot_capacity must be > 0", row.label));
    }
    if row.valid_records > row.slot_capacity {
        v.push(format!(
            "target `{}` valid_records ({}) exceeds slot_capacity ({})",
            row.label, row.valid_records, row.slot_capacity
        ));
    }
    if ceilings.require_zero_corrupt && row.corrupt_discarded > 0 {
        v.push(format!(
            "target `{}` recorded {} corrupt_discarded NVRAM slot(s)",
            row.label, row.corrupt_discarded
        ));
    }
    if ceilings.require_zero_wdt_starves && row.wdt_starve_events > 0 {
        v.push(format!(
            "target `{}` recorded {} wdt_starve_events in NVRAM ring",
            row.label, row.wdt_starve_events
        ));
    }
    if ceilings.require_zero_thermal_critical && row.thermal_critical_events > 0 {
        v.push(format!(
            "target `{}` recorded {} thermal_critical_events in NVRAM ring",
            row.label, row.thermal_critical_events
        ));
    }
    if ceilings.require_zero_ota_rollbacks && row.ota_rollback_events > 0 {
        v.push(format!(
            "target `{}` recorded {} ota_rollback_events in NVRAM ring",
            row.label, row.ota_rollback_events
        ));
    }
    if row.camera_fault_events > ceilings.max_camera_fault_events {
        v.push(format!(
            "target `{}` camera_fault_events ({}) exceeds ceiling ({})",
            row.label, row.camera_fault_events, ceilings.max_camera_fault_events
        ));
    }
    if row.link_failover_events > ceilings.max_link_failover_events {
        v.push(format!(
            "target `{}` link_failover_events ({}) exceeds ceiling ({})",
            row.label, row.link_failover_events, ceilings.max_link_failover_events
        ));
    }
    v
}

/// Evaluates raw Retention-RAM / NVRAM crash & event ring telemetry JSON into a
/// deterministic [`McuNvramHealthGateReport`] and Markdown summary.
pub fn evaluate_mcu_nvram_health_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuNvramHealthCeilings,
) -> Result<(McuNvramHealthGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }

    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing NVRAM health input JSON: {e}"))?;
    reject_nvram_health_forbidden_min_keys(&val, "")?;

    let raw_targets: Vec<&Value> = if let Some(arr) = val.get("targets").and_then(Value::as_array) {
        arr.iter().collect()
    } else if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if val.is_object() {
        vec![&val]
    } else {
        return Err(
            "NVRAM health JSON must be an object with `targets`, a target object, or an array of targets"
                .into(),
        );
    };
    if raw_targets.is_empty() {
        return Err("NVRAM health JSON must contain at least one target".into());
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

        let slot_capacity = require_u64_aliases(obj, &["slot_capacity", "capacity"], &ctx)?;
        if slot_capacity == 0 {
            return Err(format!("{ctx}.slot_capacity must be > 0"));
        }
        let valid_records =
            require_u64_aliases(obj, &["valid_records", "valid", "valid_count"], &ctx)?;
        if valid_records > slot_capacity {
            return Err(format!(
                "{ctx}.valid_records ({valid_records}) exceeds slot_capacity ({slot_capacity})"
            ));
        }
        let corrupt_discarded = require_u64_aliases(obj, &["corrupt_discarded"], &ctx)?;
        let wraps = require_u64_aliases(obj, &["wraps", "wrap_count"], &ctx)?;

        let tallied = match obj.get("events") {
            Some(Value::Array(arr)) => Some(tally_events_array(arr, &ctx)?),
            Some(_) => return Err(format!("{ctx}.events must be a JSON array")),
            None => None,
        };

        let boot_events = resolve_event_counter(
            obj,
            "boot_events",
            tallied.as_ref().map(|t| t.boot_events),
            &ctx,
        )?;
        let wdt_starve_events = resolve_event_counter(
            obj,
            "wdt_starve_events",
            tallied.as_ref().map(|t| t.wdt_starve_events),
            &ctx,
        )?;
        let camera_fault_events = resolve_event_counter(
            obj,
            "camera_fault_events",
            tallied.as_ref().map(|t| t.camera_fault_events),
            &ctx,
        )?;
        let thermal_critical_events = resolve_event_counter(
            obj,
            "thermal_critical_events",
            tallied.as_ref().map(|t| t.thermal_critical_events),
            &ctx,
        )?;
        let ota_rollback_events = resolve_event_counter(
            obj,
            "ota_rollback_events",
            tallied.as_ref().map(|t| t.ota_rollback_events),
            &ctx,
        )?;
        let link_failover_events = resolve_event_counter(
            obj,
            "link_failover_events",
            tallied.as_ref().map(|t| t.link_failover_events),
            &ctx,
        )?;

        let occupancy_permille = compute_occupancy_permille(valid_records, slot_capacity);
        let mut row = McuNvramHealthRow {
            label,
            slot_capacity,
            valid_records,
            occupancy_permille,
            corrupt_discarded,
            wraps,
            boot_events,
            wdt_starve_events,
            camera_fault_events,
            thermal_critical_events,
            ota_rollback_events,
            link_failover_events,
            passed: true,
            violations: Vec::new(),
        };
        let viols = evaluate_row_violations(&row, ceilings);
        row.passed = viols.is_empty();
        row.violations = viols;
        rows.push(row);
    }

    rows.sort_by(|a, b| a.label.cmp(&b.label));

    let mut total_slot_capacity = 0u64;
    let mut total_valid_records = 0u64;
    let mut worst_occupancy_permille = 0u64;
    let mut total_corrupt_discarded = 0u64;
    let mut total_wraps = 0u64;
    let mut total_boot_events = 0u64;
    let mut total_wdt_starve_events = 0u64;
    let mut total_camera_fault_events = 0u64;
    let mut total_thermal_critical_events = 0u64;
    let mut total_ota_rollback_events = 0u64;
    let mut total_link_failover_events = 0u64;
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut all_violations = Vec::new();

    for row in &rows {
        total_slot_capacity = total_slot_capacity.saturating_add(row.slot_capacity);
        total_valid_records = total_valid_records.saturating_add(row.valid_records);
        worst_occupancy_permille = worst_occupancy_permille.max(row.occupancy_permille);
        total_corrupt_discarded = total_corrupt_discarded.saturating_add(row.corrupt_discarded);
        total_wraps = total_wraps.saturating_add(row.wraps);
        total_boot_events = total_boot_events.saturating_add(row.boot_events);
        total_wdt_starve_events = total_wdt_starve_events.saturating_add(row.wdt_starve_events);
        total_camera_fault_events =
            total_camera_fault_events.saturating_add(row.camera_fault_events);
        total_thermal_critical_events =
            total_thermal_critical_events.saturating_add(row.thermal_critical_events);
        total_ota_rollback_events =
            total_ota_rollback_events.saturating_add(row.ota_rollback_events);
        total_link_failover_events =
            total_link_failover_events.saturating_add(row.link_failover_events);
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            all_violations.extend(row.violations.iter().cloned());
        }
    }

    let ok = failed_targets == 0 && all_violations.is_empty();
    let report = McuNvramHealthGateReport {
        format: MCU_NVRAM_HEALTH_GATE_FORMAT.into(),
        version: MCU_NVRAM_HEALTH_GATE_VERSION,
        product: product.to_string(),
        pass: ok,
        passed: ok,
        verified: ok,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        ceilings,
        total_slot_capacity,
        total_valid_records,
        worst_occupancy_permille,
        total_corrupt_discarded,
        total_wraps,
        total_boot_events,
        total_wdt_starve_events,
        total_camera_fault_events,
        total_thermal_critical_events,
        total_ota_rollback_events,
        total_link_failover_events,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_nvram_health_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic, zero-timestamp Markdown summary of [`McuNvramHealthGateReport`].
pub fn render_mcu_nvram_health_gate_markdown(report: &McuNvramHealthGateReport) -> String {
    let mut out = String::new();
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# MCU NVRAM Crash & Event Ring Readiness Gate: {verdict}"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "- Product: `{}`", report.product);
    let _ = writeln!(
        out,
        "- Targets: `{}/{}` passed",
        report.passed_targets, report.target_count
    );
    let _ = writeln!(
        out,
        "- Slots: `{}/{}` valid (worst occupancy `{}`), corrupt `{}` , wraps `{}`",
        report.total_valid_records,
        report.total_slot_capacity,
        fmt_occupancy_permille_1dp(report.worst_occupancy_permille),
        report.total_corrupt_discarded,
        report.total_wraps
    );
    let _ = writeln!(
        out,
        "- Events: boot `{}`, wdt_starve `{}`, camera_fault `{}`, thermal_critical `{}`, ota_rollback `{}`, link_failover `{}`",
        report.total_boot_events,
        report.total_wdt_starve_events,
        report.total_camera_fault_events,
        report.total_thermal_critical_events,
        report.total_ota_rollback_events,
        report.total_link_failover_events
    );
    let _ = writeln!(
        out,
        "- Ceilings: require_zero_corrupt `{}`, require_zero_wdt_starves `{}`, require_zero_thermal_critical `{}`, require_zero_ota_rollbacks `{}`, max_camera_fault_events `{}`, max_link_failover_events `{}`",
        report.ceilings.require_zero_corrupt,
        report.ceilings.require_zero_wdt_starves,
        report.ceilings.require_zero_thermal_critical,
        report.ceilings.require_zero_ota_rollbacks,
        report.ceilings.max_camera_fault_events,
        report.ceilings.max_link_failover_events
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Valid / Cap | Occ | Corrupt | Wraps | Boot | WDT | CamFault | ThermCrit | OtaRb | Failover | Status |"
    );
    let _ = writeln!(
        out,
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|"
    );
    for row in &report.targets {
        let status = if row.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | `{}/{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | **{}** |",
            row.label,
            row.valid_records,
            row.slot_capacity,
            fmt_occupancy_permille_1dp(row.occupancy_permille),
            row.corrupt_discarded,
            row.wraps,
            row.boot_events,
            row.wdt_starve_events,
            row.camera_fault_events,
            row.thermal_critical_events,
            row.ota_rollback_events,
            row.link_failover_events,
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

/// Fail-closed offline verifier for `nvram-health-gate.json`.
pub fn verify_mcu_nvram_health_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuNvramHealthCeilings,
) -> Result<McuNvramHealthGateVerifyReport, String> {
    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing NVRAM health gate receipt JSON: {e}"))?;
    reject_nvram_health_forbidden_min_keys(&raw_val, "")?;

    let rep: McuNvramHealthGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("decoding NVRAM health gate receipt: {e}"))?;

    if rep.format != MCU_NVRAM_HEALTH_GATE_FORMAT {
        return Err(format!(
            "unexpected receipt format `{}` (expected `{MCU_NVRAM_HEALTH_GATE_FORMAT}`)",
            rep.format
        ));
    }
    if rep.version != MCU_NVRAM_HEALTH_GATE_VERSION {
        return Err(format!(
            "unsupported receipt version {} (expected {MCU_NVRAM_HEALTH_GATE_VERSION})",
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
            "NVRAM health gate receipt did not pass (pass={}, passed={}, verified={})",
            rep.pass, rep.passed, rep.verified
        ));
    }
    if !rep.violations.is_empty() || rep.failed_targets != 0 {
        return Err(format!(
            "NVRAM health gate receipt has {} failed target(s) / {} violation(s)",
            rep.failed_targets,
            rep.violations.len()
        ));
    }

    let mut prev_label: Option<&str> = None;
    let mut total_slot_capacity = 0u64;
    let mut total_valid_records = 0u64;
    let mut worst_occupancy_permille = 0u64;
    let mut total_corrupt_discarded = 0u64;
    let mut total_wraps = 0u64;
    let mut total_boot_events = 0u64;
    let mut total_wdt_starve_events = 0u64;
    let mut total_camera_fault_events = 0u64;
    let mut total_thermal_critical_events = 0u64;
    let mut total_ota_rollback_events = 0u64;
    let mut total_link_failover_events = 0u64;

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
        if row.slot_capacity == 0 {
            return Err(format!(
                "receipt target `{}` slot_capacity must be > 0",
                row.label
            ));
        }
        if row.valid_records > row.slot_capacity {
            return Err(format!(
                "receipt target `{}` valid_records ({}) exceeds slot_capacity ({})",
                row.label, row.valid_records, row.slot_capacity
            ));
        }
        let expected_occ = compute_occupancy_permille(row.valid_records, row.slot_capacity);
        if row.occupancy_permille != expected_occ {
            return Err(format!(
                "receipt target `{}` occupancy_permille ({}) does not match computed ({expected_occ})",
                row.label, row.occupancy_permille
            ));
        }

        let viols = evaluate_row_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "NVRAM health gate ceiling check failed: {}",
                viols.join("; ")
            ));
        }

        total_slot_capacity = total_slot_capacity.saturating_add(row.slot_capacity);
        total_valid_records = total_valid_records.saturating_add(row.valid_records);
        worst_occupancy_permille = worst_occupancy_permille.max(row.occupancy_permille);
        total_corrupt_discarded = total_corrupt_discarded.saturating_add(row.corrupt_discarded);
        total_wraps = total_wraps.saturating_add(row.wraps);
        total_boot_events = total_boot_events.saturating_add(row.boot_events);
        total_wdt_starve_events = total_wdt_starve_events.saturating_add(row.wdt_starve_events);
        total_camera_fault_events =
            total_camera_fault_events.saturating_add(row.camera_fault_events);
        total_thermal_critical_events =
            total_thermal_critical_events.saturating_add(row.thermal_critical_events);
        total_ota_rollback_events =
            total_ota_rollback_events.saturating_add(row.ota_rollback_events);
        total_link_failover_events =
            total_link_failover_events.saturating_add(row.link_failover_events);
    }

    if rep.total_slot_capacity != total_slot_capacity
        || rep.total_valid_records != total_valid_records
        || rep.worst_occupancy_permille != worst_occupancy_permille
        || rep.total_corrupt_discarded != total_corrupt_discarded
        || rep.total_wraps != total_wraps
        || rep.total_boot_events != total_boot_events
        || rep.total_wdt_starve_events != total_wdt_starve_events
        || rep.total_camera_fault_events != total_camera_fault_events
        || rep.total_thermal_critical_events != total_thermal_critical_events
        || rep.total_ota_rollback_events != total_ota_rollback_events
        || rep.total_link_failover_events != total_link_failover_events
    {
        return Err("NVRAM health gate receipt summary fields do not match target rows".into());
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuNvramHealthGateVerifyReport {
        format: MCU_NVRAM_HEALTH_GATE_VERIFY_FORMAT.into(),
        version: MCU_NVRAM_HEALTH_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: rep.product,
        target_count: rep.target_count,
        total_slot_capacity,
        total_valid_records,
        worst_occupancy_permille,
        total_corrupt_discarded,
        total_wraps,
        total_boot_events,
        total_wdt_starve_events,
        total_camera_fault_events,
        total_thermal_critical_events,
        total_ota_rollback_events,
        total_link_failover_events,
        ceilings,
        receipt_sha256,
    })
}

/// Evaluates Retention-RAM / NVRAM crash & event ring telemetry JSON and emits
/// deterministic `nvram-health-gate.json` (`gaia.mcu-nvram-health-gate` v1)
/// + `nvram-health-gate.md`.
#[node(
    id = "gaia.report.mcu-nvram-health-gate",
    inputs(
        store,
        nvram_health_json,
        product,
        require_zero_corrupt,
        require_zero_wdt_starves,
        require_zero_thermal_critical,
        require_zero_ota_rollbacks,
        max_camera_fault_events,
        max_link_failover_events,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_nvram_health_gate(
    store: &str,
    nvram_health_json: Artifact,
    product: &str,
    require_zero_corrupt: bool,
    require_zero_wdt_starves: bool,
    require_zero_thermal_critical: bool,
    require_zero_ota_rollbacks: bool,
    max_camera_fault_events: i64,
    max_link_failover_events: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let in_obj = nvram_health_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`nvram_health_json` artifact is not in the store".into()))?;
    let ceilings = McuNvramHealthCeilings {
        require_zero_corrupt,
        require_zero_wdt_starves,
        require_zero_thermal_critical,
        require_zero_ota_rollbacks,
        max_camera_fault_events: u64::try_from(max_camera_fault_events)
            .map_err(|_| fail("`max_camera_fault_events` must be >= 0".into()))?,
        max_link_failover_events: u64::try_from(max_link_failover_events)
            .map_err(|_| fail("`max_link_failover_events` must be >= 0".into()))?,
    };

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("nvram_health_json", in_obj.digest)
        .config("product", product.trim())
        .config("require_zero_corrupt", require_zero_corrupt.to_string())
        .config(
            "require_zero_wdt_starves",
            require_zero_wdt_starves.to_string(),
        )
        .config(
            "require_zero_thermal_critical",
            require_zero_thermal_critical.to_string(),
        )
        .config(
            "require_zero_ota_rollbacks",
            require_zero_ota_rollbacks.to_string(),
        )
        .config(
            "max_camera_fault_events",
            ceilings.max_camera_fault_events.to_string(),
        )
        .config(
            "max_link_failover_events",
            ceilings.max_link_failover_events.to_string(),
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
                .map_err(|e| fail(format!("reading nvram_health_json: {e}")))?;
            let (report, md) =
                evaluate_mcu_nvram_health_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "NVRAM health gate failed for `{}`: {}",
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

/// Fail-closed offline verifier for `nvram-health-gate.json`
/// (`gaia.mcu-nvram-health-gate-verify` v1).
#[node(
    id = "gaia.check.mcu-nvram-health-gate",
    inputs(
        store,
        receipt,
        require_zero_corrupt,
        require_zero_wdt_starves,
        require_zero_thermal_critical,
        require_zero_ota_rollbacks,
        max_camera_fault_events,
        max_link_failover_events
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_nvram_health_gate(
    store: &str,
    receipt: Artifact,
    require_zero_corrupt: bool,
    require_zero_wdt_starves: bool,
    require_zero_thermal_critical: bool,
    require_zero_ota_rollbacks: bool,
    max_camera_fault_events: i64,
    max_link_failover_events: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let in_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;
    let ceilings = McuNvramHealthCeilings {
        require_zero_corrupt,
        require_zero_wdt_starves,
        require_zero_thermal_critical,
        require_zero_ota_rollbacks,
        max_camera_fault_events: u64::try_from(max_camera_fault_events)
            .map_err(|_| fail("`max_camera_fault_events` must be >= 0".into()))?,
        max_link_failover_events: u64::try_from(max_link_failover_events)
            .map_err(|_| fail("`max_link_failover_events` must be >= 0".into()))?,
    };

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", in_obj.digest)
        .config("require_zero_corrupt", require_zero_corrupt.to_string())
        .config(
            "require_zero_wdt_starves",
            require_zero_wdt_starves.to_string(),
        )
        .config(
            "require_zero_thermal_critical",
            require_zero_thermal_critical.to_string(),
        )
        .config(
            "require_zero_ota_rollbacks",
            require_zero_ota_rollbacks.to_string(),
        )
        .config(
            "max_camera_fault_events",
            ceilings.max_camera_fault_events.to_string(),
        )
        .config(
            "max_link_failover_events",
            ceilings.max_link_failover_events.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let receipt_file = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let raw =
                std::fs::read(&receipt_file).map_err(|e| fail(format!("reading receipt: {e}")))?;
            let verified = verify_mcu_nvram_health_gate_bytes(&raw, ceilings).map_err(fail)?;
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

    fn default_ceilings() -> McuNvramHealthCeilings {
        McuNvramHealthCeilings {
            require_zero_corrupt: true,
            require_zero_wdt_starves: true,
            require_zero_thermal_critical: true,
            require_zero_ota_rollbacks: true,
            max_camera_fault_events: 1,
            max_link_failover_events: 2,
        }
    }

    #[test]
    fn evaluates_and_verifies_nvram_health_gate_reproducibly_including_daedalus_events_array() {
        let input_a = br#"{
  "targets": [
    {
      "label": "node-b",
      "capacity": 32,
      "valid": 5,
      "corrupt_discarded": 0,
      "wrap_count": 0,
      "events": [
        {"seq": 1, "kind": "boot", "code": 0, "flags": 0, "uptime_ms": 40, "arg0": 0, "arg1": 0},
        {"seq": 2, "kind": "ota_confirm", "code": 0, "flags": 0, "uptime_ms": 100, "arg0": 0, "arg1": 0},
        {"seq": 3, "kind": "calib_saved", "code": 0, "flags": 0, "uptime_ms": 200, "arg0": 0, "arg1": 0},
        {"seq": 4, "kind": "link_failover", "code": 1, "flags": 0, "uptime_ms": 500, "arg0": 0, "arg1": 0},
        {"seq": 5, "kind": "custom", "code": 7, "flags": 0, "uptime_ms": 900, "arg0": 0, "arg1": 0}
      ]
    },
    {
      "label": "node-a",
      "slot_capacity": 32,
      "valid_records": 12,
      "corrupt_discarded": 0,
      "wraps": 1,
      "boot_events": 3,
      "wdt_starve_events": 0,
      "camera_fault_events": 1,
      "thermal_critical_events": 0,
      "ota_rollback_events": 0,
      "link_failover_events": 0
    }
  ]
}"#;
        let input_b = br#"{
  "targets": [
    {
      "label": "node-a",
      "slot_capacity": 32,
      "valid_records": 12,
      "corrupt_discarded": 0,
      "wraps": 1,
      "boot_events": 3,
      "wdt_starve_events": 0,
      "camera_fault_events": 1,
      "thermal_critical_events": 0,
      "ota_rollback_events": 0,
      "link_failover_events": 0
    },
    {
      "label": "node-b",
      "slot_capacity": 32,
      "valid_records": 5,
      "corrupt_discarded": 0,
      "wraps": 0,
      "boot_events": 1,
      "wdt_starve_events": 0,
      "camera_fault_events": 0,
      "thermal_critical_events": 0,
      "ota_rollback_events": 0,
      "link_failover_events": 1
    }
  ]
}"#;

        let ceilings = default_ceilings();
        let (rep_a, md_a) =
            evaluate_mcu_nvram_health_gate("demo-product", input_a, ceilings).expect("eval A");
        let (rep_b, md_b) =
            evaluate_mcu_nvram_health_gate("demo-product", input_b, ceilings).expect("eval B");
        assert_eq!(rep_a, rep_b);
        assert_eq!(md_a, md_b);
        assert!(rep_a.pass && rep_a.passed && rep_a.verified);
        assert_eq!(rep_a.target_count, 2);
        assert_eq!(rep_a.targets[0].label, "node-a");
        assert_eq!(rep_a.targets[1].label, "node-b");
        assert_eq!(rep_a.total_slot_capacity, 64);
        assert_eq!(rep_a.total_valid_records, 17);
        assert_eq!(rep_a.worst_occupancy_permille, 375);
        assert_eq!(rep_a.total_corrupt_discarded, 0);
        assert_eq!(rep_a.total_wraps, 1);
        assert_eq!(rep_a.total_boot_events, 4);
        assert_eq!(rep_a.total_camera_fault_events, 1);
        assert_eq!(rep_a.total_link_failover_events, 1);

        let bytes = serde_json::to_vec_pretty(&rep_a).expect("serialize");
        let text = String::from_utf8(bytes.clone()).expect("utf8");
        assert!(!text.contains("\"min\""));
        assert!(!text.contains("min_"));
        assert!(!text.contains("_min"));

        let verified = verify_mcu_nvram_health_gate_bytes(&bytes, ceilings).expect("verify");
        assert!(verified.pass && verified.verified);
        assert_eq!(verified.total_valid_records, 17);
        assert_eq!(verified.worst_occupancy_permille, 375);

        // Stricter ceiling must fail offline verification.
        let strict = McuNvramHealthCeilings {
            max_camera_fault_events: 0,
            ..ceilings
        };
        let err =
            verify_mcu_nvram_health_gate_bytes(&bytes, strict).expect_err("strict ceiling error");
        assert!(err.contains("camera_fault_events"), "unexpected err: {err}");

        // Tampered summary count must fail offline verification.
        let mut tampered: Value = serde_json::from_slice(&bytes).expect("parse");
        tampered["total_wraps"] = Value::from(99);
        let tampered_bytes = serde_json::to_vec(&tampered).expect("ser");
        let err = verify_mcu_nvram_health_gate_bytes(&tampered_bytes, ceilings)
            .expect_err("tampered summary error");
        assert!(err.contains("summary fields do not match"), "err: {err}");
    }

    #[test]
    fn fails_closed_on_min_keys_capacity_overflow_corrupt_wdt_thermal_ota_camera_and_failover() {
        let ceilings = default_ceilings();

        // Forbidden `min` key
        let with_min = br#"{
  "targets": [{
    "label": "node-a",
    "slot_capacity": 32,
    "valid_records": 4,
    "corrupt_discarded": 0,
    "wraps": 0,
    "boot_events": 1,
    "wdt_starve_events": 0,
    "camera_fault_events": 0,
    "thermal_critical_events": 0,
    "ota_rollback_events": 0,
    "link_failover_events": 0,
    "min_slot": 0
  }]
}"#;
        let err = evaluate_mcu_nvram_health_gate("demo", with_min, ceilings)
            .expect_err("forbidden min key error");
        assert!(err.contains("forbidden `min`"), "unexpected err: {err}");

        // valid_records > slot_capacity
        let overflow = br#"{
  "targets": [{
    "label": "node-a",
    "slot_capacity": 16,
    "valid_records": 17,
    "corrupt_discarded": 0,
    "wraps": 0,
    "boot_events": 1,
    "wdt_starve_events": 0,
    "camera_fault_events": 0,
    "thermal_critical_events": 0,
    "ota_rollback_events": 0,
    "link_failover_events": 0
  }]
}"#;
        let err = evaluate_mcu_nvram_health_gate("demo", overflow, ceilings)
            .expect_err("capacity overflow error");
        assert!(
            err.contains("exceeds slot_capacity"),
            "unexpected err: {err}"
        );

        // slot_capacity == 0
        let zero_cap = br#"{
  "targets": [{
    "label": "node-a",
    "slot_capacity": 0,
    "valid_records": 0,
    "corrupt_discarded": 0,
    "wraps": 0,
    "boot_events": 0,
    "wdt_starve_events": 0,
    "camera_fault_events": 0,
    "thermal_critical_events": 0,
    "ota_rollback_events": 0,
    "link_failover_events": 0
  }]
}"#;
        let err = evaluate_mcu_nvram_health_gate("demo", zero_cap, ceilings)
            .expect_err("zero slot_capacity error");
        assert!(err.contains("slot_capacity must be > 0"), "err: {err}");

        // All 6 policy violations triggered at once
        let violating = br#"{
  "targets": [{
    "label": "node-bad",
    "slot_capacity": 32,
    "valid_records": 10,
    "corrupt_discarded": 2,
    "wraps": 3,
    "boot_events": 4,
    "wdt_starve_events": 1,
    "camera_fault_events": 2,
    "thermal_critical_events": 1,
    "ota_rollback_events": 1,
    "link_failover_events": 3
  }]
}"#;
        let (rep, md) = evaluate_mcu_nvram_health_gate("demo", violating, ceilings).expect("eval");
        assert!(!rep.pass && !rep.passed && !rep.verified);
        assert_eq!(rep.failed_targets, 1);
        assert_eq!(rep.violations.len(), 6);
        assert!(md.contains("FAIL"));
        assert!(md.contains("## Violations"));

        let bytes = serde_json::to_vec(&rep).expect("ser");
        let err = verify_mcu_nvram_health_gate_bytes(&bytes, ceilings)
            .expect_err("failed receipt verify error");
        assert!(err.contains("did not pass"), "unexpected err: {err}");
    }
}
