//! `gaia.report.mcu-ops-health-gate` and `gaia.check.mcu-ops-health-gate`:
//! deterministic, fail-closed release-gate evaluator and offline verifier for
//! MCU 4-monitor operations health receipts (`McuOpsHealthReceipt` /
//! `/v1/ops/health`, Daedalus commit `874af7ba`).
//!
//! Ingests verbatim `/v1/ops/health` JSON (`ops-health.json`) emitted by
//! `write_ops_health_receipt_json` (single-object, `{ "targets": [...] }`, or
//! `[...]` array shapes), verifies 4-monitor parity (`calib`, `timesync`,
//! `netstack`, `pwrtherm`), `active_monitor_mask <= 0x0F`, count and score
//! invariants, `overall` and `worst_monitor` parity, and enforces configurable
//! policy ceilings (with strictly zero `min` / `min_*` / `*_min` keys).

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

/// Report format identifier for `gaia.report.mcu-ops-health-gate`.
pub const MCU_OPS_HEALTH_GATE_FORMAT: &str = "gaia.mcu-ops-health-gate";
/// Report schema version for `gaia.report.mcu-ops-health-gate`.
pub const MCU_OPS_HEALTH_GATE_VERSION: u32 = 1;
/// Verify receipt format identifier for `gaia.check.mcu-ops-health-gate`.
pub const MCU_OPS_HEALTH_GATE_VERIFY_FORMAT: &str = "gaia.mcu-ops-health-gate-verify";
/// Verify receipt schema version for `gaia.check.mcu-ops-health-gate`.
pub const MCU_OPS_HEALTH_GATE_VERIFY_VERSION: u32 = 1;

/// Canonical operations monitors in bitmask order (`0..=3`).
pub const OPS_HEALTH_MONITOR_NAMES: [&str; 4] = ["calib", "timesync", "netstack", "pwrtherm"];

const REPORT_NAME: &str = "gaia.report.mcu-ops-health-gate";
const CHECK_NAME: &str = "gaia.check.mcu-ops-health-gate";
const RECIPE_VERSION: u32 = 1;

/// Configurable policy thresholds for `gaia.report.mcu-ops-health-gate` and
/// `gaia.check.mcu-ops-health-gate` (strictly zero `min_*` field names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOpsHealthPolicy {
    /// Required floor on `ops_score_permille` (`0..=1000`; `0` disables).
    pub required_ops_score_permille: u16,
    /// Required floor on active monitor count (`0..=4`; `0` disables).
    pub required_active_monitors: u8,
    /// Maximum permitted `degraded_count` per target (`0..=4`).
    pub max_degraded_count: u8,
    /// When `true`, any `critical_count > 0` or `overall == "critical"` fails.
    pub require_zero_critical_count: bool,
    /// Maximum permitted `max_throttle_level` across targets.
    pub max_throttle_level: u8,
    /// Maximum permitted `total_brownouts` per target.
    pub max_total_brownouts: u32,
    /// Maximum permitted `total_net_conflicts` per target.
    pub max_total_net_conflicts: u32,
}

impl Default for McuOpsHealthPolicy {
    fn default() -> Self {
        Self {
            required_ops_score_permille: 800,
            required_active_monitors: 4,
            max_degraded_count: 0,
            require_zero_critical_count: true,
            max_throttle_level: 0,
            max_total_brownouts: 0,
            max_total_net_conflicts: 0,
        }
    }
}

/// Per-monitor evaluated entry inside one operations health receipt target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpsHealthMonitorReport {
    pub name: String,
    pub present: bool,
    pub verdict: String,
    pub detail: u32,
}

/// Evaluated operations health receipt for one target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOpsHealthTargetReport {
    pub label: String,
    pub overall: String,
    pub worst_monitor: String,
    pub active_monitor_mask: u8,
    pub active_monitor_count: u8,
    pub ready_count: u8,
    pub degraded_count: u8,
    pub critical_count: u8,
    pub ops_score_permille: u16,
    pub max_throttle_level: u8,
    pub total_brownouts: u32,
    pub total_net_conflicts: u32,
    pub monitors: Vec<OpsHealthMonitorReport>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Complete report emitted by `gaia.report.mcu-ops-health-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOpsHealthGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub telemetry_sha256: String,
    pub policy: McuOpsHealthPolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_overall: String,
    pub worst_monitor: String,
    pub floor_ops_score_permille: u16,
    pub floor_active_monitors: u8,
    pub total_active_monitors: u64,
    pub total_ready_monitors: u64,
    pub total_degraded_monitors: u64,
    pub total_critical_monitors: u64,
    pub worst_degraded_count: u8,
    pub worst_critical_count: u8,
    pub worst_throttle_level: u8,
    pub total_brownouts: u64,
    pub total_net_conflicts: u64,
    pub targets: Vec<McuOpsHealthTargetReport>,
    pub violations: Vec<String>,
}

/// Fail-closed verification receipt emitted by `gaia.check.mcu-ops-health-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOpsHealthGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub product: String,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub policy: McuOpsHealthPolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_overall: String,
    pub worst_monitor: String,
    pub floor_ops_score_permille: u16,
    pub floor_active_monitors: u8,
    pub total_active_monitors: u64,
    pub total_ready_monitors: u64,
    pub total_degraded_monitors: u64,
    pub total_critical_monitors: u64,
    pub worst_degraded_count: u8,
    pub worst_critical_count: u8,
    pub worst_throttle_level: u8,
    pub total_brownouts: u64,
    pub total_net_conflicts: u64,
    pub violations: Vec<String>,
}

fn is_forbidden_min_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower == "min" || lower.starts_with("min_") || lower.ends_with("_min")
}

/// Recursively rejects any `min`, `min_*`, or `*_min` key anywhere in a JSON payload.
pub fn reject_ops_health_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if is_forbidden_min_key(k) {
                    return Err(format!(
                        "forbidden `min` metric key `{child}` in MCU ops health payload"
                    ));
                }
                reject_ops_health_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                let child = if path.is_empty() {
                    format!("[{i}]")
                } else {
                    format!("{path}[{i}]")
                };
                reject_ops_health_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn verdict_rank(verdict: &str) -> Result<u8, String> {
    match verdict {
        "ready" => Ok(0),
        "degraded" => Ok(1),
        "critical" => Ok(2),
        other => Err(format!(
            "invalid ops health verdict `{other}` (expected `ready`, `degraded`, or `critical`)"
        )),
    }
}

fn monitor_index(name: &str) -> Result<usize, String> {
    match name {
        "calib" => Ok(0),
        "timesync" => Ok(1),
        "netstack" => Ok(2),
        "pwrtherm" => Ok(3),
        other => Err(format!(
            "unknown ops health monitor `{other}` (expected one of `calib`, `timesync`, `netstack`, `pwrtherm`)"
        )),
    }
}

fn validate_policy(policy: &McuOpsHealthPolicy) -> Result<(), String> {
    if policy.required_ops_score_permille > 1_000 {
        return Err(format!(
            "`required_ops_score_permille` ({}) exceeds 1000",
            policy.required_ops_score_permille
        ));
    }
    if policy.required_active_monitors > 4 {
        return Err(format!(
            "`required_active_monitors` ({}) exceeds 4",
            policy.required_active_monitors
        ));
    }
    if policy.max_degraded_count > 4 {
        return Err(format!(
            "`max_degraded_count` ({}) exceeds 4",
            policy.max_degraded_count
        ));
    }
    Ok(())
}

fn req_str<'a>(
    obj: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a str, String> {
    obj.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}: missing or non-string `{key}`"))
}

fn req_bool(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<bool, String> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{ctx}: missing or non-bool `{key}`"))
}

fn req_u8(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u8, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u64 `{key}`"))?;
    u8::try_from(raw).map_err(|_| format!("{ctx}: `{key}` ({raw}) exceeds u8::MAX"))
}

fn req_u16(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u16, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u64 `{key}`"))?;
    u16::try_from(raw).map_err(|_| format!("{ctx}: `{key}` ({raw}) exceeds u16::MAX"))
}

fn req_u32(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u32, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u64 `{key}`"))?;
    u32::try_from(raw).map_err(|_| format!("{ctx}: `{key}` ({raw}) exceeds u32::MAX"))
}

#[allow(clippy::too_many_arguments)]
fn validate_target_invariants(
    label: &str,
    overall: &str,
    worst_monitor: &str,
    active_monitor_mask: u8,
    active_monitor_count: u8,
    ready_count: u8,
    degraded_count: u8,
    critical_count: u8,
    ops_score_permille: u16,
    max_throttle_level: u8,
    total_brownouts: u32,
    total_net_conflicts: u32,
    monitors: &[OpsHealthMonitorReport],
) -> Result<(), String> {
    let _ = verdict_rank(overall)?;
    if worst_monitor != "none" {
        let _ = monitor_index(worst_monitor)?;
    }
    if active_monitor_mask > 0x0F {
        return Err(format!(
            "{label}: `active_monitor_mask` (0x{active_monitor_mask:02x}) exceeds 0x0f"
        ));
    }
    let mask_ones = active_monitor_mask.count_ones() as u8;
    if active_monitor_count != mask_ones {
        return Err(format!(
            "{label}: `active_monitor_count` ({active_monitor_count}) != active_monitor_mask.count_ones() ({mask_ones})"
        ));
    }
    let sum_counts = ready_count
        .saturating_add(degraded_count)
        .saturating_add(critical_count);
    if sum_counts != mask_ones {
        return Err(format!(
            "{label}: ready ({ready_count}) + degraded ({degraded_count}) + critical ({critical_count}) = {sum_counts} != active_monitor_mask.count_ones() ({mask_ones})"
        ));
    }
    if ops_score_permille > 1_000 {
        return Err(format!(
            "{label}: `ops_score_permille` ({ops_score_permille}) exceeds 1000"
        ));
    }
    if degraded_count == 0 && critical_count == 0 && ops_score_permille != 1_000 {
        return Err(format!(
            "{label}: `ops_score_permille` ({ops_score_permille}) must be 1000 when degraded_count == 0 and critical_count == 0"
        ));
    }
    if monitors.len() != OPS_HEALTH_MONITOR_NAMES.len() {
        return Err(format!(
            "{label}: `monitors` length ({}) != {} (expected `calib`, `timesync`, `netstack`, `pwrtherm`)",
            monitors.len(),
            OPS_HEALTH_MONITOR_NAMES.len()
        ));
    }

    let mut ordered: [Option<&OpsHealthMonitorReport>; 4] = [None; 4];
    for m in monitors {
        let idx = monitor_index(&m.name)?;
        if ordered[idx].is_some() {
            return Err(format!(
                "{label}: duplicate monitor `{}` in `monitors`",
                m.name
            ));
        }
        let _ = verdict_rank(&m.verdict)?;
        ordered[idx] = Some(m);
    }

    let mut recomputed_mask: u8 = 0;
    let mut recomputed_ready: u8 = 0;
    let mut recomputed_degraded: u8 = 0;
    let mut recomputed_critical: u8 = 0;
    let mut worst_rank: u8 = 0;
    let mut worst_detail: u32 = 0;
    let mut expected_worst: Option<&str> = None;

    for (idx, slot) in ordered.iter().enumerate() {
        let m = slot.ok_or_else(|| {
            format!(
                "{label}: missing required monitor `{}`",
                OPS_HEALTH_MONITOR_NAMES[idx]
            )
        })?;
        let r = verdict_rank(&m.verdict)?;
        if !m.present {
            if r != 0 || m.detail != 0 {
                return Err(format!(
                    "{label}: absent monitor `{}` must have verdict=`ready` and detail=0 (got verdict=`{}`, detail={})",
                    m.name, m.verdict, m.detail
                ));
            }
            continue;
        }
        recomputed_mask |= 1u8 << (idx as u8);
        match r {
            0 => recomputed_ready = recomputed_ready.saturating_add(1),
            1 => recomputed_degraded = recomputed_degraded.saturating_add(1),
            2 => recomputed_critical = recomputed_critical.saturating_add(1),
            _ => unreachable!(),
        }
        if r > 0
            && (r > worst_rank
                || (r == worst_rank && (expected_worst.is_none() || m.detail > worst_detail)))
        {
            worst_rank = r;
            worst_detail = m.detail;
            expected_worst = Some(OPS_HEALTH_MONITOR_NAMES[idx]);
        }
    }

    if recomputed_mask != active_monitor_mask {
        return Err(format!(
            "{label}: `active_monitor_mask` (0x{active_monitor_mask:02x}) != monitor presence bitmask (0x{recomputed_mask:02x})"
        ));
    }
    if recomputed_ready != ready_count
        || recomputed_degraded != degraded_count
        || recomputed_critical != critical_count
    {
        return Err(format!(
            "{label}: counts ({ready_count}R/{degraded_count}D/{critical_count}C) != monitor verdicts ({recomputed_ready}R/{recomputed_degraded}D/{recomputed_critical}C)"
        ));
    }

    let expected_overall = if critical_count > 0 {
        "critical"
    } else if degraded_count > 0 {
        "degraded"
    } else {
        "ready"
    };
    if overall != expected_overall {
        return Err(format!(
            "{label}: `overall` (`{overall}`) != expected `{expected_overall}` for {ready_count}R/{degraded_count}D/{critical_count}C"
        ));
    }

    let expected_worst_str = expected_worst.unwrap_or("none");
    if worst_monitor != expected_worst_str {
        return Err(format!(
            "{label}: `worst_monitor` (`{worst_monitor}`) != expected `{expected_worst_str}`"
        ));
    }

    let netstack_present = ordered[2].map(|m| m.present).unwrap_or(false);
    if !netstack_present && total_net_conflicts != 0 {
        return Err(format!(
            "{label}: `total_net_conflicts` ({total_net_conflicts}) must be 0 when `netstack` monitor is absent"
        ));
    }
    let pwrtherm_present = ordered[3].map(|m| m.present).unwrap_or(false);
    if !pwrtherm_present && (max_throttle_level != 0 || total_brownouts != 0) {
        return Err(format!(
            "{label}: `max_throttle_level` ({max_throttle_level}) and `total_brownouts` ({total_brownouts}) must be 0 when `pwrtherm` monitor is absent"
        ));
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn evaluate_target_policy(
    label: &str,
    overall: &str,
    active_monitor_count: u8,
    degraded_count: u8,
    critical_count: u8,
    ops_score_permille: u16,
    max_throttle_level: u8,
    total_brownouts: u32,
    total_net_conflicts: u32,
    policy: &McuOpsHealthPolicy,
) -> Vec<String> {
    let mut violations = Vec::new();
    if policy.required_ops_score_permille > 0
        && ops_score_permille < policy.required_ops_score_permille
    {
        violations.push(format!(
            "{label}: ops_score_permille {ops_score_permille} < required_ops_score_permille {}",
            policy.required_ops_score_permille
        ));
    }
    if policy.required_active_monitors > 0 && active_monitor_count < policy.required_active_monitors
    {
        violations.push(format!(
            "{label}: active_monitor_count {active_monitor_count} < required_active_monitors {}",
            policy.required_active_monitors
        ));
    }
    if degraded_count > policy.max_degraded_count {
        violations.push(format!(
            "{label}: degraded_count {degraded_count} > max_degraded_count {}",
            policy.max_degraded_count
        ));
    }
    if policy.require_zero_critical_count && (critical_count > 0 || overall == "critical") {
        violations.push(format!(
            "{label}: critical_count {critical_count} (overall=`{overall}`) violates require_zero_critical_count=true"
        ));
    }
    if max_throttle_level > policy.max_throttle_level {
        violations.push(format!(
            "{label}: max_throttle_level {max_throttle_level} > policy max_throttle_level {}",
            policy.max_throttle_level
        ));
    }
    if total_brownouts > policy.max_total_brownouts {
        violations.push(format!(
            "{label}: total_brownouts {total_brownouts} > max_total_brownouts {}",
            policy.max_total_brownouts
        ));
    }
    if total_net_conflicts > policy.max_total_net_conflicts {
        violations.push(format!(
            "{label}: total_net_conflicts {total_net_conflicts} > max_total_net_conflicts {}",
            policy.max_total_net_conflicts
        ));
    }
    violations
}

fn parse_one_target(
    val: &Value,
    fallback_label: &str,
    policy: &McuOpsHealthPolicy,
) -> Result<McuOpsHealthTargetReport, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{fallback_label}: expected JSON object"))?;
    let label = obj
        .get("target")
        .or_else(|| obj.get("node"))
        .or_else(|| obj.get("label"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_label)
        .to_string();

    let overall = req_str(obj, "overall", &label)?.to_string();
    let worst_monitor = req_str(obj, "worst_monitor", &label)?.to_string();
    let active_monitor_mask = req_u8(obj, "active_monitor_mask", &label)?;
    let ready_count = req_u8(obj, "ready_count", &label)?;
    let degraded_count = req_u8(obj, "degraded_count", &label)?;
    let critical_count = req_u8(obj, "critical_count", &label)?;
    let ops_score_permille = req_u16(obj, "ops_score_permille", &label)?;
    let max_throttle_level = req_u8(obj, "max_throttle_level", &label)?;
    let total_brownouts = req_u32(obj, "total_brownouts", &label)?;
    let total_net_conflicts = req_u32(obj, "total_net_conflicts", &label)?;

    let raw_monitors = obj
        .get("monitors")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{label}: missing or non-array `monitors`"))?;
    if raw_monitors.len() != OPS_HEALTH_MONITOR_NAMES.len() {
        return Err(format!(
            "{label}: `monitors` length ({}) != {} (expected `calib`, `timesync`, `netstack`, `pwrtherm`)",
            raw_monitors.len(),
            OPS_HEALTH_MONITOR_NAMES.len()
        ));
    }

    let mut canonical: [Option<OpsHealthMonitorReport>; 4] = [None, None, None, None];
    for (i, item) in raw_monitors.iter().enumerate() {
        let mctx = format!("{label}.monitors[{i}]");
        let mobj = item
            .as_object()
            .ok_or_else(|| format!("{mctx}: expected JSON object"))?;
        let name = req_str(mobj, "name", &mctx)?.to_string();
        let idx = monitor_index(&name)?;
        if canonical[idx].is_some() {
            return Err(format!("{label}: duplicate monitor `{name}` in `monitors`"));
        }
        let present = req_bool(mobj, "present", &mctx)?;
        let verdict = req_str(mobj, "verdict", &mctx)?.to_string();
        let detail = req_u32(mobj, "detail", &mctx)?;
        canonical[idx] = Some(OpsHealthMonitorReport {
            name,
            present,
            verdict,
            detail,
        });
    }

    let mut monitors = Vec::with_capacity(4);
    for (idx, slot) in canonical.into_iter().enumerate() {
        monitors.push(slot.ok_or_else(|| {
            format!(
                "{label}: missing required monitor `{}`",
                OPS_HEALTH_MONITOR_NAMES[idx]
            )
        })?);
    }

    let active_monitor_count = active_monitor_mask.count_ones() as u8;
    validate_target_invariants(
        &label,
        &overall,
        &worst_monitor,
        active_monitor_mask,
        active_monitor_count,
        ready_count,
        degraded_count,
        critical_count,
        ops_score_permille,
        max_throttle_level,
        total_brownouts,
        total_net_conflicts,
        &monitors,
    )?;

    let violations = evaluate_target_policy(
        &label,
        &overall,
        active_monitor_count,
        degraded_count,
        critical_count,
        ops_score_permille,
        max_throttle_level,
        total_brownouts,
        total_net_conflicts,
        policy,
    );

    Ok(McuOpsHealthTargetReport {
        label,
        overall,
        worst_monitor,
        active_monitor_mask,
        active_monitor_count,
        ready_count,
        degraded_count,
        critical_count,
        ops_score_permille,
        max_throttle_level,
        total_brownouts,
        total_net_conflicts,
        monitors,
        passed: violations.is_empty(),
        violations,
    })
}

/// Evaluates raw `/v1/ops/health` JSON bytes (single object, `{ "targets": [...] }`, or array)
/// against `policy` and returns a deterministic [`McuOpsHealthGateReport`].
pub fn evaluate_mcu_ops_health_payload(
    raw: &[u8],
    product: &str,
    policy: McuOpsHealthPolicy,
) -> Result<McuOpsHealthGateReport, String> {
    if product.trim().is_empty() {
        return Err("`product` must be non-empty".to_string());
    }
    validate_policy(&policy)?;

    let root: Value =
        serde_json::from_slice(raw).map_err(|e| format!("parsing ops health JSON: {e}"))?;
    reject_ops_health_forbidden_min_keys(&root, "")?;

    let mut targets = Vec::new();
    match &root {
        Value::Object(map) => {
            if let Some(arr) = map.get("targets") {
                let items = arr
                    .as_array()
                    .ok_or_else(|| "`targets` must be a JSON array".to_string())?;
                if items.is_empty() {
                    return Err("`targets` array must not be empty".to_string());
                }
                for (i, item) in items.iter().enumerate() {
                    targets.push(parse_one_target(item, &format!("target-{i}"), &policy)?);
                }
            } else {
                targets.push(parse_one_target(&root, "default", &policy)?);
            }
        }
        Value::Array(items) => {
            if items.is_empty() {
                return Err("ops health target array must not be empty".to_string());
            }
            for (i, item) in items.iter().enumerate() {
                targets.push(parse_one_target(item, &format!("target-{i}"), &policy)?);
            }
        }
        _ => {
            return Err(
                "ops health payload must be a JSON object, `{ \"targets\": [...] }`, or array"
                    .to_string(),
            );
        }
    }

    targets.sort_by(|a, b| a.label.cmp(&b.label));
    let mut seen_labels = BTreeSet::new();
    for t in &targets {
        if !seen_labels.insert(t.label.clone()) {
            return Err(format!("duplicate ops health target label `{}`", t.label));
        }
    }

    let target_count = targets.len();
    let passing_targets = targets.iter().filter(|t| t.passed).count();
    let failing_targets = target_count - passing_targets;

    let mut worst_rank: u8 = 0;
    let mut worst_overall = "ready".to_string();
    let mut worst_monitor = "none".to_string();
    let mut floor_ops_score_permille = u16::MAX;
    let mut floor_active_monitors = u8::MAX;
    let mut total_active_monitors: u64 = 0;
    let mut total_ready_monitors: u64 = 0;
    let mut total_degraded_monitors: u64 = 0;
    let mut total_critical_monitors: u64 = 0;
    let mut worst_degraded_count: u8 = 0;
    let mut worst_critical_count: u8 = 0;
    let mut worst_throttle_level: u8 = 0;
    let mut total_brownouts: u64 = 0;
    let mut total_net_conflicts: u64 = 0;
    let mut violations = Vec::new();

    for t in &targets {
        let r = verdict_rank(&t.overall)?;
        if r > worst_rank {
            worst_rank = r;
            worst_overall = t.overall.clone();
            worst_monitor = t.worst_monitor.clone();
        } else if r == worst_rank && worst_monitor == "none" && t.worst_monitor != "none" {
            worst_monitor = t.worst_monitor.clone();
        }
        floor_ops_score_permille = floor_ops_score_permille.min(t.ops_score_permille);
        floor_active_monitors = floor_active_monitors.min(t.active_monitor_count);
        total_active_monitors =
            total_active_monitors.saturating_add(u64::from(t.active_monitor_count));
        total_ready_monitors = total_ready_monitors.saturating_add(u64::from(t.ready_count));
        total_degraded_monitors =
            total_degraded_monitors.saturating_add(u64::from(t.degraded_count));
        total_critical_monitors =
            total_critical_monitors.saturating_add(u64::from(t.critical_count));
        worst_degraded_count = worst_degraded_count.max(t.degraded_count);
        worst_critical_count = worst_critical_count.max(t.critical_count);
        worst_throttle_level = worst_throttle_level.max(t.max_throttle_level);
        total_brownouts = total_brownouts.saturating_add(u64::from(t.total_brownouts));
        total_net_conflicts = total_net_conflicts.saturating_add(u64::from(t.total_net_conflicts));
        violations.extend(t.violations.iter().cloned());
    }

    let report = McuOpsHealthGateReport {
        format: MCU_OPS_HEALTH_GATE_FORMAT.to_string(),
        version: MCU_OPS_HEALTH_GATE_VERSION,
        product: product.to_string(),
        passed: failing_targets == 0 && violations.is_empty(),
        telemetry_sha256: Digest::of_bytes(raw).hex(),
        policy,
        target_count,
        passing_targets,
        failing_targets,
        worst_overall,
        worst_monitor,
        floor_ops_score_permille,
        floor_active_monitors,
        total_active_monitors,
        total_ready_monitors,
        total_degraded_monitors,
        total_critical_monitors,
        worst_degraded_count,
        worst_critical_count,
        worst_throttle_level,
        total_brownouts,
        total_net_conflicts,
        targets,
        violations,
    };

    let rep_val =
        serde_json::to_value(&report).map_err(|e| format!("serializing ops health report: {e}"))?;
    reject_ops_health_forbidden_min_keys(&rep_val, "")?;

    Ok(report)
}

/// Offline fail-closed verifier for `mcu-ops-health-gate.json`.
pub fn verify_mcu_ops_health_gate_report(
    raw: &[u8],
    policy: McuOpsHealthPolicy,
) -> Result<McuOpsHealthGateVerifyReceipt, String> {
    validate_policy(&policy)?;

    let raw_val: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing ops health gate report JSON: {e}"))?;
    reject_ops_health_forbidden_min_keys(&raw_val, "")?;

    let report: McuOpsHealthGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("deserializing ops health gate report: {e}"))?;

    if report.format != MCU_OPS_HEALTH_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_OPS_HEALTH_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_OPS_HEALTH_GATE_VERSION {
        return Err(format!(
            "unexpected report version {} (expected {MCU_OPS_HEALTH_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("report `product` must be non-empty".to_string());
    }
    if report.targets.is_empty() {
        return Err("report `targets` must not be empty".to_string());
    }
    if report.target_count != report.targets.len() {
        return Err(format!(
            "report `target_count` ({}) != targets.len() ({})",
            report.target_count,
            report.targets.len()
        ));
    }
    validate_policy(&report.policy)?;

    let mut seen_labels = BTreeSet::new();
    let mut embedded_passing = 0usize;
    let mut verify_passing = 0usize;
    let mut verify_violations = Vec::new();

    let mut worst_rank: u8 = 0;
    let mut worst_overall = "ready".to_string();
    let mut worst_monitor = "none".to_string();
    let mut floor_ops_score_permille = u16::MAX;
    let mut floor_active_monitors = u8::MAX;
    let mut total_active_monitors: u64 = 0;
    let mut total_ready_monitors: u64 = 0;
    let mut total_degraded_monitors: u64 = 0;
    let mut total_critical_monitors: u64 = 0;
    let mut worst_degraded_count: u8 = 0;
    let mut worst_critical_count: u8 = 0;
    let mut worst_throttle_level: u8 = 0;
    let mut total_brownouts: u64 = 0;
    let mut total_net_conflicts: u64 = 0;

    for t in &report.targets {
        if !seen_labels.insert(t.label.clone()) {
            return Err(format!("duplicate target label `{}` in report", t.label));
        }
        validate_target_invariants(
            &t.label,
            &t.overall,
            &t.worst_monitor,
            t.active_monitor_mask,
            t.active_monitor_count,
            t.ready_count,
            t.degraded_count,
            t.critical_count,
            t.ops_score_permille,
            t.max_throttle_level,
            t.total_brownouts,
            t.total_net_conflicts,
            &t.monitors,
        )?;

        let embedded_viols = evaluate_target_policy(
            &t.label,
            &t.overall,
            t.active_monitor_count,
            t.degraded_count,
            t.critical_count,
            t.ops_score_permille,
            t.max_throttle_level,
            t.total_brownouts,
            t.total_net_conflicts,
            &report.policy,
        );
        let embedded_ok = embedded_viols.is_empty();
        if t.passed != embedded_ok {
            return Err(format!(
                "report target `{}` `passed` ({}) does not match embedded policy evaluation ({embedded_ok})",
                t.label, t.passed
            ));
        }
        if embedded_ok {
            embedded_passing += 1;
        }

        let target_verify_viols = evaluate_target_policy(
            &t.label,
            &t.overall,
            t.active_monitor_count,
            t.degraded_count,
            t.critical_count,
            t.ops_score_permille,
            t.max_throttle_level,
            t.total_brownouts,
            t.total_net_conflicts,
            &policy,
        );
        if target_verify_viols.is_empty() {
            verify_passing += 1;
        } else {
            verify_violations.extend(target_verify_viols);
        }

        let r = verdict_rank(&t.overall)?;
        if r > worst_rank {
            worst_rank = r;
            worst_overall = t.overall.clone();
            worst_monitor = t.worst_monitor.clone();
        } else if r == worst_rank && worst_monitor == "none" && t.worst_monitor != "none" {
            worst_monitor = t.worst_monitor.clone();
        }
        floor_ops_score_permille = floor_ops_score_permille.min(t.ops_score_permille);
        floor_active_monitors = floor_active_monitors.min(t.active_monitor_count);
        total_active_monitors =
            total_active_monitors.saturating_add(u64::from(t.active_monitor_count));
        total_ready_monitors = total_ready_monitors.saturating_add(u64::from(t.ready_count));
        total_degraded_monitors =
            total_degraded_monitors.saturating_add(u64::from(t.degraded_count));
        total_critical_monitors =
            total_critical_monitors.saturating_add(u64::from(t.critical_count));
        worst_degraded_count = worst_degraded_count.max(t.degraded_count);
        worst_critical_count = worst_critical_count.max(t.critical_count);
        worst_throttle_level = worst_throttle_level.max(t.max_throttle_level);
        total_brownouts = total_brownouts.saturating_add(u64::from(t.total_brownouts));
        total_net_conflicts = total_net_conflicts.saturating_add(u64::from(t.total_net_conflicts));
    }

    let embedded_failing = report.target_count - embedded_passing;
    if report.passing_targets != embedded_passing
        || report.failing_targets != embedded_failing
        || report.passed != (embedded_failing == 0)
    {
        return Err(format!(
            "report summary counts/passed mismatch (reported {}/{} passed={}, expected {}/{} passed={})",
            report.passing_targets,
            report.failing_targets,
            report.passed,
            embedded_passing,
            embedded_failing,
            embedded_failing == 0
        ));
    }
    if report.worst_overall != worst_overall
        || report.worst_monitor != worst_monitor
        || report.floor_ops_score_permille != floor_ops_score_permille
        || report.floor_active_monitors != floor_active_monitors
        || report.total_active_monitors != total_active_monitors
        || report.total_ready_monitors != total_ready_monitors
        || report.total_degraded_monitors != total_degraded_monitors
        || report.total_critical_monitors != total_critical_monitors
        || report.worst_degraded_count != worst_degraded_count
        || report.worst_critical_count != worst_critical_count
        || report.worst_throttle_level != worst_throttle_level
        || report.total_brownouts != total_brownouts
        || report.total_net_conflicts != total_net_conflicts
    {
        return Err("report aggregate summary does not match per-target data".to_string());
    }

    let verify_failing = report.target_count - verify_passing;
    let verified = report.passed && verify_failing == 0 && verify_violations.is_empty();
    let mut final_violations = verify_violations;
    if !report.passed && final_violations.is_empty() {
        final_violations.push("upstream ops health report recorded passed=false".to_string());
    }

    let receipt = McuOpsHealthGateVerifyReceipt {
        format: MCU_OPS_HEALTH_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_OPS_HEALTH_GATE_VERIFY_VERSION,
        verified,
        product: report.product,
        report_sha256: Digest::of_bytes(raw).hex(),
        telemetry_sha256: report.telemetry_sha256,
        policy,
        target_count: report.target_count,
        passing_targets: verify_passing,
        failing_targets: verify_failing,
        worst_overall,
        worst_monitor,
        floor_ops_score_permille,
        floor_active_monitors,
        total_active_monitors,
        total_ready_monitors,
        total_degraded_monitors,
        total_critical_monitors,
        worst_degraded_count,
        worst_critical_count,
        worst_throttle_level,
        total_brownouts,
        total_net_conflicts,
        violations: final_violations,
    };

    let val = serde_json::to_value(&receipt)
        .map_err(|e| format!("serializing ops health verify receipt: {e}"))?;
    reject_ops_health_forbidden_min_keys(&val, "")?;

    Ok(receipt)
}

/// Renders deterministic Markdown summary for `mcu-ops-health-gate.md`.
pub fn render_mcu_ops_health_markdown(report: &McuOpsHealthGateReport) -> String {
    let mut out = String::new();
    let status = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(out, "# MCU 4-Monitor Operations Health Gate: {status}");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- Product: `{}` | Targets: `{}/{}` passing | Worst overall: `{}` (worst monitor: `{}`)",
        report.product,
        report.passing_targets,
        report.target_count,
        report.worst_overall,
        report.worst_monitor
    );
    let _ = writeln!(
        out,
        "- Ops score floor: `{}.{}%` (`{}` permille) | Active monitors floor: `{}/4` | Totals: `{}A / {}R / {}D / {}C`",
        report.floor_ops_score_permille / 10,
        report.floor_ops_score_permille % 10,
        report.floor_ops_score_permille,
        report.floor_active_monitors,
        report.total_active_monitors,
        report.total_ready_monitors,
        report.total_degraded_monitors,
        report.total_critical_monitors
    );
    let _ = writeln!(
        out,
        "- Max throttle level: `{}` | Total brownouts: `{}` | Total net conflicts: `{}`",
        report.worst_throttle_level, report.total_brownouts, report.total_net_conflicts
    );
    let _ = writeln!(
        out,
        "- Policy: `required_ops_score_permille={}`, `required_active_monitors={}`, `max_degraded_count={}`, `require_zero_critical_count={}`, `max_throttle_level={}`, `max_total_brownouts={}`, `max_total_net_conflicts={}`",
        report.policy.required_ops_score_permille,
        report.policy.required_active_monitors,
        report.policy.max_degraded_count,
        report.policy.require_zero_critical_count,
        report.policy.max_throttle_level,
        report.policy.max_total_brownouts,
        report.policy.max_total_net_conflicts
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Overall | Score | Mask | R/D/C | Worst Monitor | Throttle | Brownouts | Net Conflicts | Monitors (calib/timesync/netstack/pwrtherm) | Status |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | ---: | --- | --- | --- | ---: | ---: | ---: | --- | --- |"
    );
    for t in &report.targets {
        let row_status = if t.passed { "PASS" } else { "FAIL" };
        let mon_str = t
            .monitors
            .iter()
            .map(|m| {
                if m.present {
                    format!("{}:{}({})", m.name, m.verdict, m.detail)
                } else {
                    format!("{}:absent", m.name)
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {}.{}% | `0x{:02x}` ({}/4) | {}/{}/{} | `{}` | {} | {} | {} | {} | {} |",
            t.label,
            t.overall,
            t.ops_score_permille / 10,
            t.ops_score_permille % 10,
            t.active_monitor_mask,
            t.active_monitor_count,
            t.ready_count,
            t.degraded_count,
            t.critical_count,
            t.worst_monitor,
            t.max_throttle_level,
            t.total_brownouts,
            t.total_net_conflicts,
            mon_str,
            row_status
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

fn resolve_artifact_file(
    store: &Store,
    artifact: &Artifact,
    label: &str,
) -> Result<(gaia_store::ObjectRef, std::path::PathBuf), String> {
    let obj = artifact
        .object
        .object_ref()
        .ok_or_else(|| format!("`{label}` artifact is not in the store"))?;
    let path = store.path(&obj);
    if path.is_file() {
        return Ok((obj, path));
    }
    if path.is_dir() {
        let mut files = Vec::new();
        let mut stack = vec![path];
        while let Some(dir) = stack.pop() {
            let mut entries = Vec::new();
            for ent in std::fs::read_dir(&dir)
                .map_err(|e| format!("reading `{label}` artifact dir: {e}"))?
            {
                let ent = ent.map_err(|e| format!("`{label}` dir entry: {e}"))?;
                entries.push(ent.path());
            }
            entries.sort();
            for ep in entries {
                if ep.is_dir() {
                    stack.push(ep);
                } else if ep.is_file() {
                    files.push(ep);
                }
            }
        }
        if files.len() == 1 {
            return Ok((obj, files.remove(0)));
        }
        return Err(format!(
            "`{label}` artifact directory expected 1 file, found {}",
            files.len()
        ));
    }
    Err(format!("`{label}` artifact path does not exist"))
}

#[allow(clippy::too_many_arguments)]
fn parse_policy_inputs(
    required_ops_score_permille: i64,
    required_active_monitors: i64,
    max_degraded_count: i64,
    require_zero_critical_count: bool,
    max_throttle_level: i64,
    max_total_brownouts: i64,
    max_total_net_conflicts: i64,
) -> Result<McuOpsHealthPolicy, String> {
    let req_score = u16::try_from(required_ops_score_permille).map_err(|_| {
        format!("`required_ops_score_permille` {required_ops_score_permille} out of range 0..=1000")
    })?;
    let req_active = u8::try_from(required_active_monitors).map_err(|_| {
        format!("`required_active_monitors` {required_active_monitors} out of range 0..=4")
    })?;
    let max_deg = u8::try_from(max_degraded_count)
        .map_err(|_| format!("`max_degraded_count` {max_degraded_count} out of range 0..=4"))?;
    let max_thr = u8::try_from(max_throttle_level)
        .map_err(|_| format!("`max_throttle_level` {max_throttle_level} out of range 0..=255"))?;
    let max_brown = u32::try_from(max_total_brownouts).map_err(|_| {
        format!("`max_total_brownouts` {max_total_brownouts} must be in 0..=u32::MAX")
    })?;
    let max_conf = u32::try_from(max_total_net_conflicts).map_err(|_| {
        format!("`max_total_net_conflicts` {max_total_net_conflicts} must be in 0..=u32::MAX")
    })?;
    let policy = McuOpsHealthPolicy {
        required_ops_score_permille: req_score,
        required_active_monitors: req_active,
        max_degraded_count: max_deg,
        require_zero_critical_count,
        max_throttle_level: max_thr,
        max_total_brownouts: max_brown,
        max_total_net_conflicts: max_conf,
    };
    validate_policy(&policy)?;
    Ok(policy)
}

/// Evaluates an MCU 4-monitor operations health receipt JSON artifact (`/v1/ops/health`)
/// against configurable policy ceilings and emits `mcu-ops-health-gate.json` and
/// `mcu-ops-health-gate.md`.
#[allow(clippy::too_many_arguments)]
#[node(
    id = "gaia.report.mcu-ops-health-gate",
    inputs(
        store,
        product,
        ops_health,
        required_ops_score_permille,
        required_active_monitors,
        max_degraded_count,
        require_zero_critical_count,
        max_throttle_level,
        max_total_brownouts,
        max_total_net_conflicts,
        fail_on_violation
    ),
    outputs(report, summary)
)]
pub fn report_mcu_ops_health_gate(
    store: &str,
    product: &str,
    ops_health: Artifact,
    required_ops_score_permille: i64,
    required_active_monitors: i64,
    max_degraded_count: i64,
    require_zero_critical_count: bool,
    max_throttle_level: i64,
    max_total_brownouts: i64,
    max_total_net_conflicts: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let policy = parse_policy_inputs(
        required_ops_score_permille,
        required_active_monitors,
        max_degraded_count,
        require_zero_critical_count,
        max_throttle_level,
        max_total_brownouts,
        max_total_net_conflicts,
    )
    .map_err(|e| StepError::body(REPORT_NAME, e))?;

    let (src_obj, src_path) = resolve_artifact_file(&store, &ops_health, "ops_health")
        .map_err(|e| StepError::body(REPORT_NAME, e))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product)
        .config(
            "required_ops_score_permille",
            policy.required_ops_score_permille.to_string(),
        )
        .config(
            "required_active_monitors",
            policy.required_active_monitors.to_string(),
        )
        .config("max_degraded_count", policy.max_degraded_count.to_string())
        .config(
            "require_zero_critical_count",
            policy.require_zero_critical_count.to_string(),
        )
        .config("max_throttle_level", policy.max_throttle_level.to_string())
        .config(
            "max_total_brownouts",
            policy.max_total_brownouts.to_string(),
        )
        .config(
            "max_total_net_conflicts",
            policy.max_total_net_conflicts.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("ops_health", src_obj.digest)
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new("mcu-ops-health-gate.json")),
            ("summary", Path::new("mcu-ops-health-gate.md")),
        ],
        |work| {
            let raw = std::fs::read(&src_path).map_err(|e| {
                StepError::body(REPORT_NAME, format!("reading ops_health artifact: {e}"))
            })?;
            let report = evaluate_mcu_ops_health_payload(&raw, product, policy)
                .map_err(|e| StepError::body(REPORT_NAME, e))?;
            if fail_on_violation && !report.passed {
                return Err(StepError::body(
                    REPORT_NAME,
                    format!(
                        "MCU ops health gate FAILED ({}/{} targets): {}",
                        report.failing_targets,
                        report.target_count,
                        report.violations.join("; ")
                    ),
                ));
            }
            let json =
                serde_json::to_vec_pretty(&report).map_err(|e| StepError::body(REPORT_NAME, e))?;
            let md = render_mcu_ops_health_markdown(&report);
            std::fs::write(work.dir().join("mcu-ops-health-gate.json"), json)
                .map_err(|e| StepError::body(REPORT_NAME, e))?;
            std::fs::write(work.dir().join("mcu-ops-health-gate.md"), md)
                .map_err(|e| StepError::body(REPORT_NAME, e))
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["report"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("summary"),
            object: made.outputs["summary"].into(),
        },
    ))
}

/// Offline fail-closed verifier node for `mcu-ops-health-gate.json`.
#[allow(clippy::too_many_arguments)]
#[node(
    id = "gaia.check.mcu-ops-health-gate",
    inputs(
        store,
        report,
        required_ops_score_permille,
        required_active_monitors,
        max_degraded_count,
        require_zero_critical_count,
        max_throttle_level,
        max_total_brownouts,
        max_total_net_conflicts
    ),
    outputs(report)
)]
pub fn check_mcu_ops_health_gate(
    store: &str,
    report: Artifact,
    required_ops_score_permille: i64,
    required_active_monitors: i64,
    max_degraded_count: i64,
    require_zero_critical_count: bool,
    max_throttle_level: i64,
    max_total_brownouts: i64,
    max_total_net_conflicts: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let policy = parse_policy_inputs(
        required_ops_score_permille,
        required_active_monitors,
        max_degraded_count,
        require_zero_critical_count,
        max_throttle_level,
        max_total_brownouts,
        max_total_net_conflicts,
    )
    .map_err(|e| StepError::body(CHECK_NAME, e))?;

    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report")
        .map_err(|e| StepError::body(CHECK_NAME, e))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config(
            "required_ops_score_permille",
            policy.required_ops_score_permille.to_string(),
        )
        .config(
            "required_active_monitors",
            policy.required_active_monitors.to_string(),
        )
        .config("max_degraded_count", policy.max_degraded_count.to_string())
        .config(
            "require_zero_critical_count",
            policy.require_zero_critical_count.to_string(),
        )
        .config("max_throttle_level", policy.max_throttle_level.to_string())
        .config(
            "max_total_brownouts",
            policy.max_total_brownouts.to_string(),
        )
        .config(
            "max_total_net_conflicts",
            policy.max_total_net_conflicts.to_string(),
        )
        .input("report", rep_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("receipt", Path::new("mcu-ops-health-gate-verify.json"))],
        |work| {
            let raw = std::fs::read(&rep_path).map_err(|e| {
                StepError::body(CHECK_NAME, format!("reading ops health report: {e}"))
            })?;
            let receipt = verify_mcu_ops_health_gate_report(&raw, policy)
                .map_err(|e| StepError::body(CHECK_NAME, e))?;
            if !receipt.verified {
                return Err(StepError::body(
                    CHECK_NAME,
                    format!(
                        "MCU ops health gate verification FAILED: {}",
                        receipt.violations.join("; ")
                    ),
                ));
            }
            let json =
                serde_json::to_vec_pretty(&receipt).map_err(|e| StepError::body(CHECK_NAME, e))?;
            std::fs::write(work.dir().join("mcu-ops-health-gate-verify.json"), json)
                .map_err(|e| StepError::body(CHECK_NAME, e))
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("report"),
        object: made.outputs["receipt"].into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nominal_verbatim_ops_health_json() -> serde_json::Value {
        serde_json::json!({
            "overall": "ready",
            "worst_monitor": "none",
            "active_monitor_mask": 15,
            "ready_count": 4,
            "degraded_count": 0,
            "critical_count": 0,
            "ops_score_permille": 1000,
            "max_throttle_level": 0,
            "total_brownouts": 0,
            "total_net_conflicts": 0,
            "monitors": [
                { "name": "calib", "present": true, "verdict": "ready", "detail": 4 },
                { "name": "timesync", "present": true, "verdict": "ready", "detail": 18 },
                { "name": "netstack", "present": true, "verdict": "ready", "detail": 42 },
                { "name": "pwrtherm", "present": true, "verdict": "ready", "detail": 2150 }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_ops_health_reproducibly() {
        let single_raw =
            serde_json::to_vec(&nominal_verbatim_ops_health_json()).expect("serialize");
        let policy = McuOpsHealthPolicy::default();

        let rep1 = evaluate_mcu_ops_health_payload(&single_raw, "mcu-node", policy)
            .expect("nominal single-object passes");
        let rep2 = evaluate_mcu_ops_health_payload(&single_raw, "mcu-node", policy)
            .expect("second pass reproduces");
        assert!(rep1.passed);
        assert_eq!(rep1.target_count, 1);
        assert_eq!(rep1.passing_targets, 1);
        assert_eq!(rep1.worst_overall, "ready");
        assert_eq!(rep1.worst_monitor, "none");
        assert_eq!(rep1.floor_ops_score_permille, 1000);
        assert_eq!(rep1.floor_active_monitors, 4);
        assert_eq!(rep1.total_ready_monitors, 4);
        assert_eq!(
            serde_json::to_vec_pretty(&rep1).expect("json1"),
            serde_json::to_vec_pretty(&rep2).expect("json2")
        );
        assert_eq!(
            render_mcu_ops_health_markdown(&rep1),
            render_mcu_ops_health_markdown(&rep2)
        );

        let rep_bytes = serde_json::to_vec_pretty(&rep1).expect("report json");
        let receipt = verify_mcu_ops_health_gate_report(&rep_bytes, policy).expect("verify ok");
        assert!(receipt.verified);
        assert_eq!(receipt.format, MCU_OPS_HEALTH_GATE_VERIFY_FORMAT);
        assert_eq!(receipt.floor_ops_score_permille, 1000);
        assert_eq!(receipt.floor_active_monitors, 4);

        // Multi-target `{ "targets": [...] }` with one degraded monitor and one absent monitor
        let mut node_b = nominal_verbatim_ops_health_json();
        node_b["target"] = serde_json::json!("node-b");
        node_b["overall"] = serde_json::json!("degraded");
        node_b["worst_monitor"] = serde_json::json!("timesync");
        node_b["active_monitor_mask"] = serde_json::json!(7); // calib + timesync + netstack
        node_b["ready_count"] = serde_json::json!(2);
        node_b["degraded_count"] = serde_json::json!(1);
        node_b["ops_score_permille"] = serde_json::json!(800);
        node_b["monitors"][1]["verdict"] = serde_json::json!("degraded");
        node_b["monitors"][1]["detail"] = serde_json::json!(450);
        node_b["monitors"][3]["present"] = serde_json::json!(false);
        node_b["monitors"][3]["verdict"] = serde_json::json!("ready");
        node_b["monitors"][3]["detail"] = serde_json::json!(0);

        let mut node_a = nominal_verbatim_ops_health_json();
        node_a["target"] = serde_json::json!("node-a");

        let wrapped =
            serde_json::to_vec(&serde_json::json!({ "targets": [node_b.clone(), node_a.clone()] }))
                .expect("wrapped");
        let array_raw = serde_json::to_vec(&serde_json::json!([node_b, node_a])).expect("array");
        let relaxed = McuOpsHealthPolicy {
            required_ops_score_permille: 800,
            required_active_monitors: 3,
            max_degraded_count: 1,
            require_zero_critical_count: true,
            max_throttle_level: 0,
            max_total_brownouts: 0,
            max_total_net_conflicts: 0,
        };
        let multi_rep = evaluate_mcu_ops_health_payload(&wrapped, "mcu-node", relaxed)
            .expect("wrapped multi passes");
        let array_rep = evaluate_mcu_ops_health_payload(&array_raw, "mcu-node", relaxed)
            .expect("array multi passes");
        assert!(multi_rep.passed);
        assert_eq!(multi_rep.targets[0].label, "node-a");
        assert_eq!(multi_rep.targets[1].label, "node-b");
        assert_eq!(multi_rep.worst_overall, "degraded");
        assert_eq!(multi_rep.worst_monitor, "timesync");
        assert_eq!(multi_rep.floor_ops_score_permille, 800);
        assert_eq!(multi_rep.floor_active_monitors, 3);
        assert_eq!(multi_rep.targets, array_rep.targets);

        let multi_bytes = serde_json::to_vec_pretty(&multi_rep).expect("multi bytes");
        let multi_verify =
            verify_mcu_ops_health_gate_report(&multi_bytes, relaxed).expect("multi verify");
        assert!(multi_verify.verified);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_all_seven_policy_thresholds() {
        let policy = McuOpsHealthPolicy::default();

        // 1. Forbidden nested `min` key
        let mut with_min = nominal_verbatim_ops_health_json();
        with_min["monitors"][0]["min_detail"] = serde_json::json!(1);
        let err = evaluate_mcu_ops_health_payload(
            &serde_json::to_vec(&with_min).expect("json"),
            "mcu-node",
            policy,
        )
        .expect_err("must reject min_ key");
        assert!(err.contains("forbidden `min` metric key"), "{err}");

        // 2. active_monitor_mask > 0x0F
        let mut bad_mask = nominal_verbatim_ops_health_json();
        bad_mask["active_monitor_mask"] = serde_json::json!(0x1F);
        let err = evaluate_mcu_ops_health_payload(
            &serde_json::to_vec(&bad_mask).expect("json"),
            "mcu-node",
            policy,
        )
        .expect_err("must reject mask > 0x0f");
        assert!(err.contains("exceeds 0x0f"), "{err}");

        // 3. ready + degraded + critical != mask.count_ones()
        let mut bad_counts = nominal_verbatim_ops_health_json();
        bad_counts["ready_count"] = serde_json::json!(3);
        let err = evaluate_mcu_ops_health_payload(
            &serde_json::to_vec(&bad_counts).expect("json"),
            "mcu-node",
            policy,
        )
        .expect_err("must reject count mismatch");
        assert!(err.contains("active_monitor_mask.count_ones()"), "{err}");

        // 4. 4-monitor parity mismatch (duplicate/missing monitor)
        let mut bad_mons = nominal_verbatim_ops_health_json();
        bad_mons["monitors"][3]["name"] = serde_json::json!("calib");
        let err = evaluate_mcu_ops_health_payload(
            &serde_json::to_vec(&bad_mons).expect("json"),
            "mcu-node",
            policy,
        )
        .expect_err("must reject duplicate monitor");
        assert!(err.contains("duplicate monitor"), "{err}");

        // 5. worst_monitor mismatch
        let mut bad_worst = nominal_verbatim_ops_health_json();
        bad_worst["worst_monitor"] = serde_json::json!("calib");
        let err = evaluate_mcu_ops_health_payload(
            &serde_json::to_vec(&bad_worst).expect("json"),
            "mcu-node",
            policy,
        )
        .expect_err("must reject wrong worst_monitor");
        assert!(err.contains("worst_monitor"), "{err}");

        // 6. All 7 policy violations
        // 6a: required_ops_score_permille
        let mut low_score = nominal_verbatim_ops_health_json();
        low_score["overall"] = serde_json::json!("degraded");
        low_score["worst_monitor"] = serde_json::json!("calib");
        low_score["ready_count"] = serde_json::json!(3);
        low_score["degraded_count"] = serde_json::json!(1);
        low_score["ops_score_permille"] = serde_json::json!(750);
        low_score["monitors"][0]["verdict"] = serde_json::json!("degraded");
        let rep = evaluate_mcu_ops_health_payload(
            &serde_json::to_vec(&low_score).expect("json"),
            "mcu-node",
            McuOpsHealthPolicy {
                required_ops_score_permille: 800,
                max_degraded_count: 1,
                ..policy
            },
        )
        .expect("evaluates");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("required_ops_score_permille")),
            "{:?}",
            rep.violations
        );

        // 6b: required_active_monitors
        let mut missing_mon = nominal_verbatim_ops_health_json();
        missing_mon["active_monitor_mask"] = serde_json::json!(7);
        missing_mon["ready_count"] = serde_json::json!(3);
        missing_mon["monitors"][3]["present"] = serde_json::json!(false);
        missing_mon["monitors"][3]["detail"] = serde_json::json!(0);
        let rep = evaluate_mcu_ops_health_payload(
            &serde_json::to_vec(&missing_mon).expect("json"),
            "mcu-node",
            policy,
        )
        .expect("evaluates");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("required_active_monitors")),
            "{:?}",
            rep.violations
        );

        // 6c: max_degraded_count
        let rep = evaluate_mcu_ops_health_payload(
            &serde_json::to_vec(&low_score).expect("json"),
            "mcu-node",
            McuOpsHealthPolicy {
                required_ops_score_permille: 700,
                max_degraded_count: 0,
                ..policy
            },
        )
        .expect("evaluates");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_degraded_count")),
            "{:?}",
            rep.violations
        );

        // 6d: require_zero_critical_count
        let mut crit = nominal_verbatim_ops_health_json();
        crit["overall"] = serde_json::json!("critical");
        crit["worst_monitor"] = serde_json::json!("pwrtherm");
        crit["ready_count"] = serde_json::json!(3);
        crit["critical_count"] = serde_json::json!(1);
        crit["ops_score_permille"] = serde_json::json!(550);
        crit["monitors"][3]["verdict"] = serde_json::json!("critical");
        let rep = evaluate_mcu_ops_health_payload(
            &serde_json::to_vec(&crit).expect("json"),
            "mcu-node",
            McuOpsHealthPolicy {
                required_ops_score_permille: 0,
                require_zero_critical_count: true,
                ..policy
            },
        )
        .expect("evaluates");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("require_zero_critical_count")),
            "{:?}",
            rep.violations
        );

        // 6e: max_throttle_level
        let mut thr = nominal_verbatim_ops_health_json();
        thr["max_throttle_level"] = serde_json::json!(2);
        let rep = evaluate_mcu_ops_health_payload(
            &serde_json::to_vec(&thr).expect("json"),
            "mcu-node",
            policy,
        )
        .expect("evaluates");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_throttle_level")),
            "{:?}",
            rep.violations
        );

        // 6f: max_total_brownouts
        let mut brown = nominal_verbatim_ops_health_json();
        brown["total_brownouts"] = serde_json::json!(1);
        let rep = evaluate_mcu_ops_health_payload(
            &serde_json::to_vec(&brown).expect("json"),
            "mcu-node",
            policy,
        )
        .expect("evaluates");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_total_brownouts")),
            "{:?}",
            rep.violations
        );

        // 6g: max_total_net_conflicts
        let mut conf = nominal_verbatim_ops_health_json();
        conf["total_net_conflicts"] = serde_json::json!(1);
        let rep = evaluate_mcu_ops_health_payload(
            &serde_json::to_vec(&conf).expect("json"),
            "mcu-node",
            policy,
        )
        .expect("evaluates");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_total_net_conflicts")),
            "{:?}",
            rep.violations
        );
    }
}
