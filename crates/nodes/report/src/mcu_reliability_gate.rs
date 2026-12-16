//! `gaia.report.mcu-reliability-gate` and `gaia.check.mcu-reliability-gate`:
//! deterministic, fail-closed release-gate evaluator and offline verifier for
//! MCU 3-monitor persistence & reliability health receipts
//! (`McuReliabilityReceipt` / `/v1/reliability/health`).
//!
//! Ingests verbatim `/v1/reliability/health` JSON (`reliability-health.json`)
//! emitted by `write_reliability_receipt_json` (single-object,
//! `{ "targets": [...] }`, or `[...]` array shapes), verifies 3-monitor parity
//! (`storage`, `ota`, `watchdog`), `active_monitor_mask <= 0x07`, count, wear,
//! and score invariants, `overall` and `worst_monitor` parity, and enforces
//! configurable policy ceilings (with strictly zero `min` / `min_*` / `*_min`
//! keys).

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

/// Report format identifier for `gaia.report.mcu-reliability-gate`.
pub const MCU_RELIABILITY_GATE_FORMAT: &str = "gaia.mcu-reliability-gate";
/// Report schema version for `gaia.report.mcu-reliability-gate`.
pub const MCU_RELIABILITY_GATE_VERSION: u32 = 1;
/// Verify receipt format identifier for `gaia.check.mcu-reliability-gate`.
pub const MCU_RELIABILITY_GATE_VERIFY_FORMAT: &str = "gaia.mcu-reliability-gate-verify";
/// Verify receipt schema version for `gaia.check.mcu-reliability-gate`.
pub const MCU_RELIABILITY_GATE_VERIFY_VERSION: u32 = 1;

/// Canonical reliability monitors in bitmask order (`0..=2`).
pub const RELIABILITY_MONITOR_NAMES: [&str; 3] = ["storage", "ota", "watchdog"];

const REPORT_NAME: &str = "gaia.report.mcu-reliability-gate";
const CHECK_NAME: &str = "gaia.check.mcu-reliability-gate";
const RECIPE_VERSION: u32 = 1;

/// Configurable policy thresholds for `gaia.report.mcu-reliability-gate` and
/// `gaia.check.mcu-reliability-gate` (strictly zero `min_*` field names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuReliabilityPolicy {
    /// Required floor on `reliability_score_permille` (`0..=1000`; `0` disables).
    pub required_reliability_score_permille: u16,
    /// Required floor on active monitor count (`0..=3`; `0` disables).
    pub required_active_monitors: u8,
    /// Maximum permitted `degraded_count` per target (`0..=3`).
    pub max_degraded_count: u8,
    /// When `true`, any `faulted_count > 0` or `overall == "faulted"` fails.
    pub require_zero_faulted_count: bool,
    /// Maximum permitted `max_wear_permille` (`0..=1000`).
    pub max_wear_permille: u16,
    /// Maximum permitted `total_rollbacks` per target.
    pub max_total_rollbacks: u32,
    /// Maximum permitted `total_unexpected_resets` per target.
    pub max_total_unexpected_resets: u32,
}

impl Default for McuReliabilityPolicy {
    fn default() -> Self {
        Self {
            required_reliability_score_permille: 850,
            required_active_monitors: 3,
            max_degraded_count: 0,
            require_zero_faulted_count: true,
            max_wear_permille: 800,
            max_total_rollbacks: 0,
            max_total_unexpected_resets: 0,
        }
    }
}

/// Per-monitor evaluated entry inside one reliability health receipt target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReliabilityMonitorReport {
    pub name: String,
    pub present: bool,
    pub verdict: String,
    pub detail: u32,
}

/// Evaluated reliability health receipt for one target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuReliabilityTargetReport {
    pub label: String,
    pub overall: String,
    pub worst_monitor: String,
    pub active_monitor_mask: u8,
    pub active_monitor_count: u8,
    pub healthy_count: u8,
    pub degraded_count: u8,
    pub faulted_count: u8,
    pub reliability_score_permille: u16,
    pub max_wear_permille: u16,
    pub total_rollbacks: u32,
    pub total_unexpected_resets: u32,
    pub monitors: Vec<ReliabilityMonitorReport>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Complete report emitted by `gaia.report.mcu-reliability-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuReliabilityGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub telemetry_sha256: String,
    pub policy: McuReliabilityPolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_overall: String,
    pub worst_monitor: String,
    pub floor_reliability_score_permille: u16,
    pub floor_active_monitors: u8,
    pub total_active_monitors: u64,
    pub total_healthy_monitors: u64,
    pub total_degraded_monitors: u64,
    pub total_faulted_monitors: u64,
    pub worst_degraded_count: u8,
    pub worst_faulted_count: u8,
    pub worst_wear_permille: u16,
    pub total_rollbacks: u64,
    pub total_unexpected_resets: u64,
    pub targets: Vec<McuReliabilityTargetReport>,
    pub violations: Vec<String>,
}

/// Fail-closed verification receipt emitted by `gaia.check.mcu-reliability-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuReliabilityGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub product: String,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub policy: McuReliabilityPolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_overall: String,
    pub worst_monitor: String,
    pub floor_reliability_score_permille: u16,
    pub floor_active_monitors: u8,
    pub total_active_monitors: u64,
    pub total_healthy_monitors: u64,
    pub total_degraded_monitors: u64,
    pub total_faulted_monitors: u64,
    pub worst_degraded_count: u8,
    pub worst_faulted_count: u8,
    pub worst_wear_permille: u16,
    pub total_rollbacks: u64,
    pub total_unexpected_resets: u64,
    pub violations: Vec<String>,
}

fn is_forbidden_min_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower == "min" || lower.starts_with("min_") || lower.ends_with("_min")
}

/// Recursively rejects any `min`, `min_*`, or `*_min` key anywhere in a JSON payload.
pub fn reject_reliability_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` metric key `{child}` in MCU reliability payload"
                    ));
                }
                reject_reliability_forbidden_min_keys(v, &child)?;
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
                reject_reliability_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_policy(policy: McuReliabilityPolicy) -> Result<(), String> {
    if policy.required_reliability_score_permille > 1000 {
        return Err(format!(
            "required_reliability_score_permille {} exceeds 1000",
            policy.required_reliability_score_permille
        ));
    }
    if policy.required_active_monitors > 3 {
        return Err(format!(
            "required_active_monitors {} exceeds 3",
            policy.required_active_monitors
        ));
    }
    if policy.max_degraded_count > 3 {
        return Err(format!(
            "max_degraded_count {} exceeds 3",
            policy.max_degraded_count
        ));
    }
    if policy.max_wear_permille > 1000 {
        return Err(format!(
            "max_wear_permille {} exceeds 1000",
            policy.max_wear_permille
        ));
    }
    Ok(())
}

fn verdict_rank(v: &str) -> Option<u8> {
    match v {
        "healthy" => Some(0),
        "degraded" => Some(1),
        "faulted" => Some(2),
        _ => None,
    }
}

fn monitor_index(name: &str) -> Option<usize> {
    RELIABILITY_MONITOR_NAMES.iter().position(|&n| n == name)
}

fn req_str<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> Result<&'a str, String> {
    obj.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing or non-string field `{key}`"))
}

fn req_bool(obj: &serde_json::Map<String, Value>, key: &str) -> Result<bool, String> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("missing or non-boolean field `{key}`"))
}

fn req_u32(obj: &serde_json::Map<String, Value>, key: &str) -> Result<u32, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing or non-unsigned-integer field `{key}`"))?;
    u32::try_from(raw).map_err(|_| format!("field `{key}` value {raw} exceeds u32::MAX"))
}

fn req_u16(obj: &serde_json::Map<String, Value>, key: &str) -> Result<u16, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing or non-unsigned-integer field `{key}`"))?;
    u16::try_from(raw).map_err(|_| format!("field `{key}` value {raw} exceeds u16::MAX"))
}

fn req_u8(obj: &serde_json::Map<String, Value>, key: &str) -> Result<u8, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing or non-unsigned-integer field `{key}`"))?;
    u8::try_from(raw).map_err(|_| format!("field `{key}` value {raw} exceeds u8::MAX"))
}

fn req_mask_u8(obj: &serde_json::Map<String, Value>, key: &str) -> Result<u8, String> {
    match obj.get(key) {
        Some(Value::Number(n)) => {
            let raw = n
                .as_u64()
                .ok_or_else(|| format!("field `{key}` must be an unsigned integer"))?;
            u8::try_from(raw).map_err(|_| format!("field `{key}` value {raw} exceeds u8::MAX"))
        }
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            let hex = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
                .ok_or_else(|| format!("field `{key}` hex string `{s}` must start with 0x"))?;
            u8::from_str_radix(hex, 16)
                .map_err(|_| format!("field `{key}` has invalid hex mask `{s}`"))
        }
        _ => Err(format!(
            "missing or invalid field `{key}` (expected u8 or 0x.. hex string)"
        )),
    }
}

fn validate_label(label: &str) -> Result<String, String> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Err("target label must be non-empty".into());
    }
    if trimmed.len() > 64 {
        return Err(format!("target label `{trimmed}` exceeds 64 bytes"));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return Err(format!(
            "target label `{trimmed}` contains invalid characters"
        ));
    }
    Ok(trimmed.to_string())
}

fn evaluate_target(
    val: &Value,
    default_label: &str,
    policy: McuReliabilityPolicy,
) -> Result<McuReliabilityTargetReport, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "MCU reliability entry must be a JSON object".to_string())?;

    let raw_label = obj
        .get("target")
        .or_else(|| obj.get("label"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .unwrap_or(default_label);
    let label = validate_label(raw_label)?;

    let overall = req_str(obj, "overall")?;
    let _overall_rank = verdict_rank(overall).ok_or_else(|| {
        format!("target `{label}`: invalid overall `{overall}` (expected healthy|degraded|faulted)")
    })?;

    let worst_monitor = req_str(obj, "worst_monitor")?;
    if worst_monitor != "none" && monitor_index(worst_monitor).is_none() {
        return Err(format!(
            "target `{label}`: invalid worst_monitor `{worst_monitor}` (expected none|storage|ota|watchdog)"
        ));
    }

    let active_monitor_mask = req_mask_u8(obj, "active_monitor_mask")?;
    if active_monitor_mask > 0x07 {
        return Err(format!(
            "target `{label}`: active_monitor_mask 0x{active_monitor_mask:02x} exceeds 3-monitor range 0x07"
        ));
    }
    let active_monitor_count = active_monitor_mask.count_ones() as u8;

    let healthy_count = req_u8(obj, "healthy_count")?;
    let degraded_count = req_u8(obj, "degraded_count")?;
    let faulted_count = req_u8(obj, "faulted_count")?;

    let count_sum = u16::from(healthy_count)
        .saturating_add(u16::from(degraded_count))
        .saturating_add(u16::from(faulted_count));
    if count_sum != u16::from(active_monitor_count) {
        return Err(format!(
            "target `{label}`: healthy_count ({healthy_count}) + degraded_count ({degraded_count}) + faulted_count ({faulted_count}) = {count_sum} does not equal active_monitor_mask popcount ({active_monitor_count})"
        ));
    }

    let reliability_score_permille = req_u16(obj, "reliability_score_permille")?;
    if reliability_score_permille > 1000 {
        return Err(format!(
            "target `{label}`: reliability_score_permille {reliability_score_permille} exceeds 1000"
        ));
    }
    if degraded_count == 0 && faulted_count == 0 && reliability_score_permille != 1000 {
        return Err(format!(
            "target `{label}`: reliability_score_permille must be 1000 when degraded_count=0 and faulted_count=0, got {reliability_score_permille}"
        ));
    }

    let max_wear_permille = req_u16(obj, "max_wear_permille")?;
    if max_wear_permille > 1000 {
        return Err(format!(
            "target `{label}`: max_wear_permille {max_wear_permille} exceeds 1000"
        ));
    }
    let total_rollbacks = req_u32(obj, "total_rollbacks")?;
    let total_unexpected_resets = req_u32(obj, "total_unexpected_resets")?;

    let monitors_arr = obj
        .get("monitors")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("target `{label}`: missing or non-array field `monitors`"))?;
    if monitors_arr.len() != RELIABILITY_MONITOR_NAMES.len() {
        return Err(format!(
            "target `{label}`: expected {} monitors (storage, ota, watchdog), found {}",
            RELIABILITY_MONITOR_NAMES.len(),
            monitors_arr.len()
        ));
    }

    let mut parsed_slots: [Option<ReliabilityMonitorReport>; 3] = [None, None, None];
    for (idx, item) in monitors_arr.iter().enumerate() {
        let m_obj = item
            .as_object()
            .ok_or_else(|| format!("target `{label}`: monitors[{idx}] must be a JSON object"))?;
        let m_name = req_str(m_obj, "name")?;
        let slot = monitor_index(m_name).ok_or_else(|| {
            format!(
                "target `{label}`: monitors[{idx}] has unknown monitor name `{m_name}` (expected storage|ota|watchdog)"
            )
        })?;
        if parsed_slots[slot].is_some() {
            return Err(format!(
                "target `{label}`: duplicate reliability monitor `{m_name}`"
            ));
        }
        let present = req_bool(m_obj, "present")?;
        let verdict = req_str(m_obj, "verdict")?;
        let _v_rank = verdict_rank(verdict).ok_or_else(|| {
            format!(
                "target `{label}`: monitor `{m_name}` has invalid verdict `{verdict}` (expected healthy|degraded|faulted)"
            )
        })?;
        let detail = req_u32(m_obj, "detail")?;

        let mask_bit = (active_monitor_mask & (1u8 << (slot as u8))) != 0;
        if present != mask_bit {
            return Err(format!(
                "target `{label}`: monitor `{m_name}` present={present} does not match active_monitor_mask 0x{active_monitor_mask:02x}"
            ));
        }
        if !present && (verdict != "healthy" || detail != 0) {
            return Err(format!(
                "target `{label}`: absent monitor `{m_name}` must have verdict=`healthy` and detail=0 (got verdict=`{verdict}`, detail={detail})"
            ));
        }

        parsed_slots[slot] = Some(ReliabilityMonitorReport {
            name: m_name.to_string(),
            present,
            verdict: verdict.to_string(),
            detail,
        });
    }

    let monitors: Vec<ReliabilityMonitorReport> = parsed_slots
        .into_iter()
        .enumerate()
        .map(|(i, slot)| {
            slot.ok_or_else(|| {
                format!(
                    "target `{label}`: missing required monitor `{}`",
                    RELIABILITY_MONITOR_NAMES[i]
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    // Storage wear / rollback / unexpected-reset presence parity with Daedalus compose()
    if monitors[0].present {
        if u32::from(max_wear_permille) != monitors[0].detail {
            return Err(format!(
                "target `{label}`: max_wear_permille ({max_wear_permille}) does not match present storage monitor detail ({})",
                monitors[0].detail
            ));
        }
    } else if max_wear_permille != 0 {
        return Err(format!(
            "target `{label}`: max_wear_permille must be 0 when `storage` monitor is absent (got {max_wear_permille})"
        ));
    }

    if !monitors[0].present && !monitors[1].present && total_rollbacks != 0 {
        return Err(format!(
            "target `{label}`: total_rollbacks must be 0 when both `storage` and `ota` monitors are absent (got {total_rollbacks})"
        ));
    }
    if !monitors[2].present && total_unexpected_resets != 0 {
        return Err(format!(
            "target `{label}`: total_unexpected_resets must be 0 when `watchdog` monitor is absent (got {total_unexpected_resets})"
        ));
    }

    // Recompute counts, overall, and worst_monitor from canonical monitor array.
    let mut calc_healthy = 0u8;
    let mut calc_degraded = 0u8;
    let mut calc_faulted = 0u8;
    let mut worst_rank = 0u8;
    let mut worst_detail = 0u32;
    let mut calc_worst_monitor = "none";

    for m in &monitors {
        if !m.present {
            continue;
        }
        let rank = verdict_rank(&m.verdict).expect("validated verdict");
        match rank {
            0 => calc_healthy = calc_healthy.saturating_add(1),
            1 => calc_degraded = calc_degraded.saturating_add(1),
            2 => calc_faulted = calc_faulted.saturating_add(1),
            _ => unreachable!(),
        }
        if rank > 0
            && (rank > worst_rank
                || (rank == worst_rank
                    && (calc_worst_monitor == "none" || m.detail > worst_detail)))
        {
            worst_rank = rank;
            worst_detail = m.detail;
            calc_worst_monitor = m.name.as_str();
        }
    }

    if calc_healthy != healthy_count
        || calc_degraded != degraded_count
        || calc_faulted != faulted_count
    {
        return Err(format!(
            "target `{label}`: monitor verdict counts ({calc_healthy}H/{calc_degraded}D/{calc_faulted}F) do not match header counts ({healthy_count}H/{degraded_count}D/{faulted_count}F)"
        ));
    }

    let expected_overall = if calc_faulted > 0 {
        "faulted"
    } else if calc_degraded > 0 {
        "degraded"
    } else {
        "healthy"
    };
    if overall != expected_overall {
        return Err(format!(
            "target `{label}`: overall `{overall}` does not match computed verdict `{expected_overall}` from monitor counts ({calc_healthy}H/{calc_degraded}D/{calc_faulted}F)"
        ));
    }
    if worst_monitor != calc_worst_monitor {
        return Err(format!(
            "target `{label}`: worst_monitor `{worst_monitor}` does not match computed `{calc_worst_monitor}`"
        ));
    }

    // Enforce configurable policy thresholds.
    let mut violations = Vec::new();
    if policy.required_reliability_score_permille > 0
        && reliability_score_permille < policy.required_reliability_score_permille
    {
        violations.push(format!(
            "{label}: reliability_score_permille {reliability_score_permille} below required_reliability_score_permille {}",
            policy.required_reliability_score_permille
        ));
    }
    if policy.required_active_monitors > 0 && active_monitor_count < policy.required_active_monitors
    {
        violations.push(format!(
            "{label}: active_monitor_count {active_monitor_count} (mask 0x{active_monitor_mask:02x}) below required_active_monitors {}",
            policy.required_active_monitors
        ));
    }
    if degraded_count > policy.max_degraded_count {
        violations.push(format!(
            "{label}: degraded_count {degraded_count} exceeds max_degraded_count {}",
            policy.max_degraded_count
        ));
    }
    if policy.require_zero_faulted_count && (faulted_count > 0 || overall == "faulted") {
        violations.push(format!(
            "{label}: faulted_count {faulted_count} (overall `{overall}`, worst_monitor `{worst_monitor}`) violates require_zero_faulted_count"
        ));
    }
    if max_wear_permille > policy.max_wear_permille {
        violations.push(format!(
            "{label}: max_wear_permille {max_wear_permille} exceeds max_wear_permille {}",
            policy.max_wear_permille
        ));
    }
    if total_rollbacks > policy.max_total_rollbacks {
        violations.push(format!(
            "{label}: total_rollbacks {total_rollbacks} exceeds max_total_rollbacks {}",
            policy.max_total_rollbacks
        ));
    }
    if total_unexpected_resets > policy.max_total_unexpected_resets {
        violations.push(format!(
            "{label}: total_unexpected_resets {total_unexpected_resets} exceeds max_total_unexpected_resets {}",
            policy.max_total_unexpected_resets
        ));
    }

    Ok(McuReliabilityTargetReport {
        label,
        overall: overall.to_string(),
        worst_monitor: worst_monitor.to_string(),
        active_monitor_mask,
        active_monitor_count,
        healthy_count,
        degraded_count,
        faulted_count,
        reliability_score_permille,
        max_wear_permille,
        total_rollbacks,
        total_unexpected_resets,
        monitors,
        passed: violations.is_empty(),
        violations,
    })
}

/// Evaluates raw `/v1/reliability/health` JSON bytes into a deterministic
/// [`McuReliabilityGateReport`].
pub fn evaluate_mcu_reliability_payload(
    raw: &[u8],
    product: &str,
    policy: McuReliabilityPolicy,
) -> Result<McuReliabilityGateReport, String> {
    validate_policy(policy)?;
    let product = product.trim();
    if product.is_empty() {
        return Err("product name must be non-empty".into());
    }

    let telemetry_sha256 = Digest::of_bytes(raw).hex();
    let parsed: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("MCU reliability payload is not valid JSON: {e}"))?;
    reject_reliability_forbidden_min_keys(&parsed, "")?;

    let entries: Vec<&Value> = match &parsed {
        Value::Array(arr) => {
            if arr.is_empty() {
                return Err("MCU reliability array must contain at least one target".into());
            }
            arr.iter().collect()
        }
        Value::Object(map) => {
            if let Some(targets_val) = map.get("targets") {
                let arr = targets_val.as_array().ok_or_else(|| {
                    "`targets` field in MCU reliability payload must be an array".to_string()
                })?;
                if arr.is_empty() {
                    return Err("`targets` array must contain at least one target".into());
                }
                arr.iter().collect()
            } else {
                vec![&parsed]
            }
        }
        _ => {
            return Err(
                "MCU reliability payload must be a JSON object, `{ \"targets\": [...] }`, or `[...]` array"
                    .into(),
            );
        }
    };

    let mut targets = Vec::with_capacity(entries.len());
    let mut seen_labels = BTreeSet::new();
    for (idx, entry) in entries.iter().enumerate() {
        let default_label = if entries.len() == 1 {
            "default".to_string()
        } else {
            format!("target-{idx}")
        };
        let t = evaluate_target(entry, &default_label, policy)?;
        if !seen_labels.insert(t.label.clone()) {
            return Err(format!("duplicate MCU reliability target `{}`", t.label));
        }
        targets.push(t);
    }

    // Order-independent canonical sort by target label.
    targets.sort_by(|a, b| a.label.cmp(&b.label));

    let target_count = targets.len();
    let passing_targets = targets.iter().filter(|t| t.passed).count();
    let failing_targets = target_count - passing_targets;

    let mut worst_overall = "healthy";
    let mut worst_overall_rank = 0u8;
    let mut worst_monitor = "none".to_string();
    let mut worst_monitor_rank = 0u8;
    let mut floor_reliability_score_permille = u16::MAX;
    let mut floor_active_monitors = u8::MAX;
    let mut total_active_monitors = 0u64;
    let mut total_healthy_monitors = 0u64;
    let mut total_degraded_monitors = 0u64;
    let mut total_faulted_monitors = 0u64;
    let mut worst_degraded_count = 0u8;
    let mut worst_faulted_count = 0u8;
    let mut worst_wear_permille = 0u16;
    let mut total_rollbacks = 0u64;
    let mut total_unexpected_resets = 0u64;
    let mut violations = Vec::new();

    for t in &targets {
        let r = verdict_rank(&t.overall).unwrap_or(0);
        if r > worst_overall_rank {
            worst_overall_rank = r;
            worst_overall = match r {
                2 => "faulted",
                1 => "degraded",
                _ => "healthy",
            };
        }
        if t.worst_monitor != "none" && r > worst_monitor_rank {
            worst_monitor_rank = r;
            worst_monitor = t.worst_monitor.clone();
        }
        floor_reliability_score_permille =
            floor_reliability_score_permille.min(t.reliability_score_permille);
        floor_active_monitors = floor_active_monitors.min(t.active_monitor_count);
        total_active_monitors =
            total_active_monitors.saturating_add(u64::from(t.active_monitor_count));
        total_healthy_monitors = total_healthy_monitors.saturating_add(u64::from(t.healthy_count));
        total_degraded_monitors =
            total_degraded_monitors.saturating_add(u64::from(t.degraded_count));
        total_faulted_monitors = total_faulted_monitors.saturating_add(u64::from(t.faulted_count));
        worst_degraded_count = worst_degraded_count.max(t.degraded_count);
        worst_faulted_count = worst_faulted_count.max(t.faulted_count);
        worst_wear_permille = worst_wear_permille.max(t.max_wear_permille);
        total_rollbacks = total_rollbacks.saturating_add(u64::from(t.total_rollbacks));
        total_unexpected_resets =
            total_unexpected_resets.saturating_add(u64::from(t.total_unexpected_resets));
        violations.extend(t.violations.iter().cloned());
    }

    Ok(McuReliabilityGateReport {
        format: MCU_RELIABILITY_GATE_FORMAT.into(),
        version: MCU_RELIABILITY_GATE_VERSION,
        product: product.to_string(),
        passed: violations.is_empty(),
        telemetry_sha256,
        policy,
        target_count,
        passing_targets,
        failing_targets,
        worst_overall: worst_overall.to_string(),
        worst_monitor,
        floor_reliability_score_permille,
        floor_active_monitors,
        total_active_monitors,
        total_healthy_monitors,
        total_degraded_monitors,
        total_faulted_monitors,
        worst_degraded_count,
        worst_faulted_count,
        worst_wear_permille,
        total_rollbacks,
        total_unexpected_resets,
        targets,
        violations,
    })
}

/// Offline fail-closed verifier for a `gaia.mcu-reliability-gate` report JSON.
pub fn verify_mcu_reliability_gate_report(
    raw: &[u8],
    policy: McuReliabilityPolicy,
) -> Result<McuReliabilityGateVerifyReceipt, String> {
    validate_policy(policy)?;
    let report_sha256 = Digest::of_bytes(raw).hex();
    let val: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("MCU reliability gate report is not valid JSON: {e}"))?;
    reject_reliability_forbidden_min_keys(&val, "")?;

    let report: McuReliabilityGateReport = serde_json::from_value(val)
        .map_err(|e| format!("MCU reliability gate report failed schema decode: {e}"))?;

    if report.format != MCU_RELIABILITY_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_RELIABILITY_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_RELIABILITY_GATE_VERSION {
        return Err(format!(
            "unsupported report version {} (expected {MCU_RELIABILITY_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("report product must be non-empty".into());
    }
    if report.telemetry_sha256.len() != 64
        || !report
            .telemetry_sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("report telemetry_sha256 must be 64 lowercase hex characters".into());
    }
    if report.targets.is_empty() {
        return Err("report contains zero targets".into());
    }
    if report.target_count != report.targets.len() {
        return Err(format!(
            "report target_count {} does not match targets.len() {}",
            report.target_count,
            report.targets.len()
        ));
    }

    // Re-evaluate every target from its raw fields to catch tampering.
    let mut reeval_targets = Vec::with_capacity(report.targets.len());
    let mut seen = BTreeSet::new();
    for t in &report.targets {
        if !seen.insert(t.label.clone()) {
            return Err(format!("duplicate target `{}` in report", t.label));
        }
        let reconstructed = serde_json::json!({
            "target": t.label,
            "overall": t.overall,
            "worst_monitor": t.worst_monitor,
            "active_monitor_mask": t.active_monitor_mask,
            "healthy_count": t.healthy_count,
            "degraded_count": t.degraded_count,
            "faulted_count": t.faulted_count,
            "reliability_score_permille": t.reliability_score_permille,
            "max_wear_permille": t.max_wear_permille,
            "total_rollbacks": t.total_rollbacks,
            "total_unexpected_resets": t.total_unexpected_resets,
            "monitors": t.monitors,
        });
        let re = evaluate_target(&reconstructed, &t.label, policy)?;
        if re.active_monitor_count != t.active_monitor_count {
            return Err(format!(
                "target `{}`: active_monitor_count {} tampered (expected {})",
                t.label, t.active_monitor_count, re.active_monitor_count
            ));
        }
        if re.monitors != t.monitors {
            return Err(format!(
                "target `{}`: monitors array is not in canonical order or tampered",
                t.label
            ));
        }
        reeval_targets.push(re);
    }

    let passing_targets = reeval_targets.iter().filter(|t| t.passed).count();
    let failing_targets = reeval_targets.len() - passing_targets;

    let mut worst_overall = "healthy";
    let mut worst_overall_rank = 0u8;
    let mut worst_monitor = "none".to_string();
    let mut worst_monitor_rank = 0u8;
    let mut floor_reliability_score_permille = u16::MAX;
    let mut floor_active_monitors = u8::MAX;
    let mut total_active_monitors = 0u64;
    let mut total_healthy_monitors = 0u64;
    let mut total_degraded_monitors = 0u64;
    let mut total_faulted_monitors = 0u64;
    let mut worst_degraded_count = 0u8;
    let mut worst_faulted_count = 0u8;
    let mut worst_wear_permille = 0u16;
    let mut total_rollbacks = 0u64;
    let mut total_unexpected_resets = 0u64;
    let mut violations = Vec::new();

    for t in &reeval_targets {
        let r = verdict_rank(&t.overall).unwrap_or(0);
        if r > worst_overall_rank {
            worst_overall_rank = r;
            worst_overall = match r {
                2 => "faulted",
                1 => "degraded",
                _ => "healthy",
            };
        }
        if t.worst_monitor != "none" && r > worst_monitor_rank {
            worst_monitor_rank = r;
            worst_monitor = t.worst_monitor.clone();
        }
        floor_reliability_score_permille =
            floor_reliability_score_permille.min(t.reliability_score_permille);
        floor_active_monitors = floor_active_monitors.min(t.active_monitor_count);
        total_active_monitors =
            total_active_monitors.saturating_add(u64::from(t.active_monitor_count));
        total_healthy_monitors = total_healthy_monitors.saturating_add(u64::from(t.healthy_count));
        total_degraded_monitors =
            total_degraded_monitors.saturating_add(u64::from(t.degraded_count));
        total_faulted_monitors = total_faulted_monitors.saturating_add(u64::from(t.faulted_count));
        worst_degraded_count = worst_degraded_count.max(t.degraded_count);
        worst_faulted_count = worst_faulted_count.max(t.faulted_count);
        worst_wear_permille = worst_wear_permille.max(t.max_wear_permille);
        total_rollbacks = total_rollbacks.saturating_add(u64::from(t.total_rollbacks));
        total_unexpected_resets =
            total_unexpected_resets.saturating_add(u64::from(t.total_unexpected_resets));
        violations.extend(t.violations.iter().cloned());
    }

    // Catch forged rollup fields on the report itself.
    if report.worst_overall != worst_overall
        || report.worst_monitor != worst_monitor
        || report.floor_reliability_score_permille != floor_reliability_score_permille
        || report.floor_active_monitors != floor_active_monitors
        || report.total_active_monitors != total_active_monitors
        || report.total_healthy_monitors != total_healthy_monitors
        || report.total_degraded_monitors != total_degraded_monitors
        || report.total_faulted_monitors != total_faulted_monitors
        || report.worst_degraded_count != worst_degraded_count
        || report.worst_faulted_count != worst_faulted_count
        || report.worst_wear_permille != worst_wear_permille
        || report.total_rollbacks != total_rollbacks
        || report.total_unexpected_resets != total_unexpected_resets
    {
        return Err("MCU reliability gate report summary fields do not match target data".into());
    }
    if !report.passed {
        return Err(format!(
            "MCU reliability gate report is marked failed ({} violation(s))",
            report.violations.len()
        ));
    }
    if !violations.is_empty() {
        return Err(format!(
            "MCU reliability policy violation(s): {}",
            violations.join("; ")
        ));
    }

    Ok(McuReliabilityGateVerifyReceipt {
        format: MCU_RELIABILITY_GATE_VERIFY_FORMAT.into(),
        version: MCU_RELIABILITY_GATE_VERIFY_VERSION,
        verified: true,
        product: report.product,
        report_sha256,
        telemetry_sha256: report.telemetry_sha256,
        policy,
        target_count: report.target_count,
        passing_targets,
        failing_targets,
        worst_overall: worst_overall.to_string(),
        worst_monitor,
        floor_reliability_score_permille,
        floor_active_monitors,
        total_active_monitors,
        total_healthy_monitors,
        total_degraded_monitors,
        total_faulted_monitors,
        worst_degraded_count,
        worst_faulted_count,
        worst_wear_permille,
        total_rollbacks,
        total_unexpected_resets,
        violations,
    })
}

/// Renders a deterministic Markdown summary of an [`McuReliabilityGateReport`].
pub fn render_mcu_reliability_markdown(report: &McuReliabilityGateReport) -> String {
    let mut out = String::new();
    let badge = if report.passed { "PASS" } else { "FAIL" };
    let score_pct = format!(
        "{}.{}%",
        report.floor_reliability_score_permille / 10,
        report.floor_reliability_score_permille % 10
    );
    let wear_pct = format!(
        "{}.{}%",
        report.worst_wear_permille / 10,
        report.worst_wear_permille % 10
    );
    let _ = writeln!(
        out,
        "# MCU 3-Monitor Persistence & Reliability Gate: {} ({badge})\n",
        report.product
    );
    let _ = writeln!(
        out,
        "- **Overall**: `{}` (worst monitor: `{}`)",
        report.worst_overall, report.worst_monitor
    );
    let _ = writeln!(
        out,
        "- **Targets**: {}/{} passing",
        report.passing_targets, report.target_count
    );
    let _ = writeln!(
        out,
        "- **Floor Reliability Score**: {score_pct} ({} permille, required >= {})",
        report.floor_reliability_score_permille, report.policy.required_reliability_score_permille
    );
    let _ = writeln!(
        out,
        "- **Active Monitors**: floor {}/3 (totals: {}H / {}D / {}F, required >= {})",
        report.floor_active_monitors,
        report.total_healthy_monitors,
        report.total_degraded_monitors,
        report.total_faulted_monitors,
        report.policy.required_active_monitors
    );
    let _ = writeln!(
        out,
        "- **Wear / Rollbacks / Unexpected Resets**: worst wear {wear_pct} ({} permille, max {}), rollbacks {} (max {}), resets {} (max {})\n",
        report.worst_wear_permille,
        report.policy.max_wear_permille,
        report.total_rollbacks,
        report.policy.max_total_rollbacks,
        report.total_unexpected_resets,
        report.policy.max_total_unexpected_resets
    );

    let _ = writeln!(
        out,
        "| Target | Overall | Score | Mask | H/D/F | Worst Monitor | Wear | Rollbacks | Resets | Monitors | Status |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | ---: | --- | --- | --- | ---: | ---: | ---: | --- | --- |"
    );
    for t in &report.targets {
        let t_score = format!(
            "{}.{}%",
            t.reliability_score_permille / 10,
            t.reliability_score_permille % 10
        );
        let t_wear = format!("{}.{}%", t.max_wear_permille / 10, t.max_wear_permille % 10);
        let mon_summary = t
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
        let st = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {} | `0x{:02x}` ({}/3) | {}/{}/{} | `{}` | {} | {} | {} | {} | {} |",
            t.label,
            t.overall,
            t_score,
            t.active_monitor_mask,
            t.active_monitor_count,
            t.healthy_count,
            t.degraded_count,
            t.faulted_count,
            t.worst_monitor,
            t_wear,
            t.total_rollbacks,
            t.total_unexpected_resets,
            mon_summary,
            st
        );
    }

    if !report.violations.is_empty() {
        let _ = writeln!(out, "\n## Violations\n");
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
    required_reliability_score_permille: i64,
    required_active_monitors: i64,
    max_degraded_count: i64,
    require_zero_faulted_count: bool,
    max_wear_permille: i64,
    max_total_rollbacks: i64,
    max_total_unexpected_resets: i64,
) -> Result<McuReliabilityPolicy, String> {
    let req_score = u16::try_from(required_reliability_score_permille).map_err(|_| {
        format!(
            "`required_reliability_score_permille` {required_reliability_score_permille} out of range 0..=1000"
        )
    })?;
    let req_active = u8::try_from(required_active_monitors).map_err(|_| {
        format!("`required_active_monitors` {required_active_monitors} out of range 0..=3")
    })?;
    let max_deg = u8::try_from(max_degraded_count)
        .map_err(|_| format!("`max_degraded_count` {max_degraded_count} out of range 0..=3"))?;
    let max_wear = u16::try_from(max_wear_permille)
        .map_err(|_| format!("`max_wear_permille` {max_wear_permille} out of range 0..=1000"))?;
    let max_rb = u32::try_from(max_total_rollbacks).map_err(|_| {
        format!("`max_total_rollbacks` {max_total_rollbacks} must be in 0..=u32::MAX")
    })?;
    let max_rst = u32::try_from(max_total_unexpected_resets).map_err(|_| {
        format!(
            "`max_total_unexpected_resets` {max_total_unexpected_resets} must be in 0..=u32::MAX"
        )
    })?;
    let policy = McuReliabilityPolicy {
        required_reliability_score_permille: req_score,
        required_active_monitors: req_active,
        max_degraded_count: max_deg,
        require_zero_faulted_count,
        max_wear_permille: max_wear,
        max_total_rollbacks: max_rb,
        max_total_unexpected_resets: max_rst,
    };
    validate_policy(policy)?;
    Ok(policy)
}

/// Evaluates an MCU 3-monitor persistence & reliability receipt JSON artifact
/// (`/v1/reliability/health`) against configurable policy ceilings and emits
/// `mcu-reliability-gate.json` and `mcu-reliability-gate.md`.
#[allow(clippy::too_many_arguments)]
#[node(
    id = "gaia.report.mcu-reliability-gate",
    inputs(
        store,
        product,
        reliability,
        required_reliability_score_permille,
        required_active_monitors,
        max_degraded_count,
        require_zero_faulted_count,
        max_wear_permille,
        max_total_rollbacks,
        max_total_unexpected_resets,
        fail_on_violation
    ),
    outputs(report, summary)
)]
pub fn report_mcu_reliability_gate(
    store: &str,
    product: &str,
    reliability: Artifact,
    required_reliability_score_permille: i64,
    required_active_monitors: i64,
    max_degraded_count: i64,
    require_zero_faulted_count: bool,
    max_wear_permille: i64,
    max_total_rollbacks: i64,
    max_total_unexpected_resets: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let policy = parse_policy_inputs(
        required_reliability_score_permille,
        required_active_monitors,
        max_degraded_count,
        require_zero_faulted_count,
        max_wear_permille,
        max_total_rollbacks,
        max_total_unexpected_resets,
    )
    .map_err(|e| StepError::body(REPORT_NAME, e))?;

    let (src_obj, src_path) = resolve_artifact_file(&store, &reliability, "reliability")
        .map_err(|e| StepError::body(REPORT_NAME, e))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product)
        .config(
            "required_reliability_score_permille",
            policy.required_reliability_score_permille.to_string(),
        )
        .config(
            "required_active_monitors",
            policy.required_active_monitors.to_string(),
        )
        .config("max_degraded_count", policy.max_degraded_count.to_string())
        .config(
            "require_zero_faulted_count",
            policy.require_zero_faulted_count.to_string(),
        )
        .config("max_wear_permille", policy.max_wear_permille.to_string())
        .config(
            "max_total_rollbacks",
            policy.max_total_rollbacks.to_string(),
        )
        .config(
            "max_total_unexpected_resets",
            policy.max_total_unexpected_resets.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("reliability", src_obj.digest)
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new("mcu-reliability-gate.json")),
            ("summary", Path::new("mcu-reliability-gate.md")),
        ],
        |work| {
            let raw = std::fs::read(&src_path).map_err(|e| {
                StepError::body(REPORT_NAME, format!("reading reliability artifact: {e}"))
            })?;
            let report = evaluate_mcu_reliability_payload(&raw, product, policy)
                .map_err(|e| StepError::body(REPORT_NAME, e))?;
            if fail_on_violation && !report.passed {
                return Err(StepError::body(
                    REPORT_NAME,
                    format!(
                        "MCU reliability gate FAILED ({}/{} targets): {}",
                        report.failing_targets,
                        report.target_count,
                        report.violations.join("; ")
                    ),
                ));
            }
            let json =
                serde_json::to_vec_pretty(&report).map_err(|e| StepError::body(REPORT_NAME, e))?;
            let md = render_mcu_reliability_markdown(&report);
            std::fs::write(work.dir().join("mcu-reliability-gate.json"), json)
                .map_err(|e| StepError::body(REPORT_NAME, e))?;
            std::fs::write(work.dir().join("mcu-reliability-gate.md"), md)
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

/// Offline fail-closed verifier node for `mcu-reliability-gate.json`.
#[allow(clippy::too_many_arguments)]
#[node(
    id = "gaia.check.mcu-reliability-gate",
    inputs(
        store,
        report,
        required_reliability_score_permille,
        required_active_monitors,
        max_degraded_count,
        require_zero_faulted_count,
        max_wear_permille,
        max_total_rollbacks,
        max_total_unexpected_resets
    ),
    outputs(report)
)]
pub fn check_mcu_reliability_gate(
    store: &str,
    report: Artifact,
    required_reliability_score_permille: i64,
    required_active_monitors: i64,
    max_degraded_count: i64,
    require_zero_faulted_count: bool,
    max_wear_permille: i64,
    max_total_rollbacks: i64,
    max_total_unexpected_resets: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let policy = parse_policy_inputs(
        required_reliability_score_permille,
        required_active_monitors,
        max_degraded_count,
        require_zero_faulted_count,
        max_wear_permille,
        max_total_rollbacks,
        max_total_unexpected_resets,
    )
    .map_err(|e| StepError::body(CHECK_NAME, e))?;

    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report")
        .map_err(|e| StepError::body(CHECK_NAME, e))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config(
            "required_reliability_score_permille",
            policy.required_reliability_score_permille.to_string(),
        )
        .config(
            "required_active_monitors",
            policy.required_active_monitors.to_string(),
        )
        .config("max_degraded_count", policy.max_degraded_count.to_string())
        .config(
            "require_zero_faulted_count",
            policy.require_zero_faulted_count.to_string(),
        )
        .config("max_wear_permille", policy.max_wear_permille.to_string())
        .config(
            "max_total_rollbacks",
            policy.max_total_rollbacks.to_string(),
        )
        .config(
            "max_total_unexpected_resets",
            policy.max_total_unexpected_resets.to_string(),
        )
        .input("report", rep_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("receipt", Path::new("mcu-reliability-gate-verify.json"))],
        |work| {
            let raw = std::fs::read(&rep_path).map_err(|e| {
                StepError::body(CHECK_NAME, format!("reading reliability report: {e}"))
            })?;
            let receipt = verify_mcu_reliability_gate_report(&raw, policy)
                .map_err(|e| StepError::body(CHECK_NAME, e))?;
            if !receipt.verified {
                return Err(StepError::body(
                    CHECK_NAME,
                    format!(
                        "MCU reliability gate verification FAILED: {}",
                        receipt.violations.join("; ")
                    ),
                ));
            }
            let json =
                serde_json::to_vec_pretty(&receipt).map_err(|e| StepError::body(CHECK_NAME, e))?;
            std::fs::write(work.dir().join("mcu-reliability-gate-verify.json"), json)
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

    fn verbatim_healthy_json() -> Value {
        serde_json::json!({
            "overall": "healthy",
            "worst_monitor": "none",
            "active_monitor_mask": 7,
            "healthy_count": 3,
            "degraded_count": 0,
            "faulted_count": 0,
            "reliability_score_permille": 1000,
            "max_wear_permille": 120,
            "total_rollbacks": 0,
            "total_unexpected_resets": 0,
            "monitors": [
                { "name": "storage", "present": true, "verdict": "healthy", "detail": 120 },
                { "name": "ota", "present": true, "verdict": "healthy", "detail": 0 },
                { "name": "watchdog", "present": true, "verdict": "healthy", "detail": 45 }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_reliability_reproducibly() {
        let policy = McuReliabilityPolicy::default();
        let single_bytes =
            serde_json::to_vec(&verbatim_healthy_json()).expect("serialize healthy json");
        let rep_a =
            evaluate_mcu_reliability_payload(&single_bytes, "demo-fw", policy).expect("eval a");
        let rep_b =
            evaluate_mcu_reliability_payload(&single_bytes, "demo-fw", policy).expect("eval b");
        assert_eq!(rep_a, rep_b);
        assert!(rep_a.passed);
        assert_eq!(rep_a.worst_overall, "healthy");
        assert_eq!(rep_a.worst_monitor, "none");
        assert_eq!(rep_a.floor_reliability_score_permille, 1000);
        assert_eq!(rep_a.floor_active_monitors, 3);
        assert_eq!(rep_a.worst_wear_permille, 120);
        assert_eq!(rep_a.total_rollbacks, 0);
        assert_eq!(rep_a.total_unexpected_resets, 0);

        let rep_json = serde_json::to_vec_pretty(&rep_a).expect("serialize report");
        let receipt = verify_mcu_reliability_gate_report(&rep_json, policy).expect("verify report");
        assert!(receipt.verified);
        assert_eq!(receipt.format, MCU_RELIABILITY_GATE_VERIFY_FORMAT);
        assert_eq!(receipt.floor_reliability_score_permille, 1000);
        assert_eq!(receipt.worst_wear_permille, 120);

        let md = render_mcu_reliability_markdown(&rep_a);
        assert!(md.contains("MCU 3-Monitor Persistence & Reliability Gate: demo-fw (PASS)"));
        assert!(md.contains("storage:healthy(120), ota:healthy(0), watchdog:healthy(45)"));
        assert!(!md.to_ascii_lowercase().contains("min_"));

        // Multi-target `{ "targets": [...] }` with hex mask, partial monitors, and reversed order
        let mut t1 = verbatim_healthy_json();
        t1["target"] = serde_json::json!("node-b");
        t1["active_monitor_mask"] = serde_json::json!("0x07");

        let t2 = serde_json::json!({
            "target": "node-a",
            "overall": "degraded",
            "worst_monitor": "ota",
            "active_monitor_mask": "0x03",
            "healthy_count": 1,
            "degraded_count": 1,
            "faulted_count": 0,
            "reliability_score_permille": 800,
            "max_wear_permille": 250,
            "total_rollbacks": 1,
            "total_unexpected_resets": 0,
            "monitors": [
                { "name": "watchdog", "present": false, "verdict": "healthy", "detail": 0 },
                { "name": "ota", "present": true, "verdict": "degraded", "detail": 640 },
                { "name": "storage", "present": true, "verdict": "healthy", "detail": 250 }
            ]
        });

        let relaxed = McuReliabilityPolicy {
            required_reliability_score_permille: 750,
            required_active_monitors: 2,
            max_degraded_count: 1,
            require_zero_faulted_count: true,
            max_wear_permille: 500,
            max_total_rollbacks: 1,
            max_total_unexpected_resets: 0,
        };
        let multi_1 = serde_json::to_vec(&serde_json::json!({ "targets": [t1, t2] }))
            .expect("serialize multi_1");
        let multi_2 = serde_json::to_vec(&serde_json::json!([t2, t1])).expect("serialize multi_2");
        let r1 = evaluate_mcu_reliability_payload(&multi_1, "demo-fw", relaxed).expect("eval r1");
        let r2 = evaluate_mcu_reliability_payload(&multi_2, "demo-fw", relaxed).expect("eval r2");
        assert_eq!(r1.targets, r2.targets);
        assert!(r1.passed);
        assert_eq!(r1.targets[0].label, "node-a");
        assert_eq!(r1.targets[1].label, "node-b");
        assert_eq!(r1.worst_overall, "degraded");
        assert_eq!(r1.worst_monitor, "ota");
        assert_eq!(r1.floor_reliability_score_permille, 800);
        assert_eq!(r1.floor_active_monitors, 2);
        assert_eq!(r1.worst_wear_permille, 250);
        assert_eq!(r1.total_rollbacks, 1);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_all_seven_policy_thresholds() {
        let policy = McuReliabilityPolicy::default();

        // 1. Forbidden min keys (top-level & nested)
        let mut bad_min = verbatim_healthy_json();
        bad_min["min_score"] = serde_json::json!(900);
        let err = evaluate_mcu_reliability_payload(
            &serde_json::to_vec(&bad_min).expect("ser bad_min"),
            "demo",
            policy,
        )
        .expect_err("bad_min must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        let mut nested_min = verbatim_healthy_json();
        nested_min["monitors"][0]["detail_min"] = serde_json::json!(10);
        let err = evaluate_mcu_reliability_payload(
            &serde_json::to_vec(&nested_min).expect("ser nested_min"),
            "demo",
            policy,
        )
        .expect_err("nested_min must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. active_monitor_mask > 0x07
        let mut bad_mask = verbatim_healthy_json();
        bad_mask["active_monitor_mask"] = serde_json::json!(0x08);
        let err = evaluate_mcu_reliability_payload(
            &serde_json::to_vec(&bad_mask).expect("ser bad_mask"),
            "demo",
            policy,
        )
        .expect_err("bad_mask must fail");
        assert!(err.contains("exceeds 3-monitor range 0x07"), "{err}");

        // 3. Count sum mismatch vs popcount
        let mut bad_counts = verbatim_healthy_json();
        bad_counts["healthy_count"] = serde_json::json!(2);
        let err = evaluate_mcu_reliability_payload(
            &serde_json::to_vec(&bad_counts).expect("ser bad_counts"),
            "demo",
            policy,
        )
        .expect_err("bad_counts must fail");
        assert!(
            err.contains("does not equal active_monitor_mask popcount"),
            "{err}"
        );

        // 4. Present bit mismatch
        let mut bad_bit = verbatim_healthy_json();
        bad_bit["active_monitor_mask"] = serde_json::json!(0x03);
        bad_bit["healthy_count"] = serde_json::json!(2);
        let err = evaluate_mcu_reliability_payload(
            &serde_json::to_vec(&bad_bit).expect("ser bad_bit"),
            "demo",
            policy,
        )
        .expect_err("bad_bit must fail");
        assert!(err.contains("does not match active_monitor_mask"), "{err}");

        // 5. Absent monitor with non-zero detail
        let mut bad_absent = verbatim_healthy_json();
        bad_absent["active_monitor_mask"] = serde_json::json!(0x03);
        bad_absent["healthy_count"] = serde_json::json!(2);
        bad_absent["monitors"][2]["present"] = serde_json::json!(false);
        let err = evaluate_mcu_reliability_payload(
            &serde_json::to_vec(&bad_absent).expect("ser bad_absent"),
            "demo",
            policy,
        )
        .expect_err("bad_absent must fail");
        assert!(err.contains("absent monitor `watchdog`"), "{err}");

        // 6. Storage wear parity mismatch
        let mut bad_wear = verbatim_healthy_json();
        bad_wear["max_wear_permille"] = serde_json::json!(121);
        let err = evaluate_mcu_reliability_payload(
            &serde_json::to_vec(&bad_wear).expect("ser bad_wear"),
            "demo",
            policy,
        )
        .expect_err("bad_wear must fail");
        assert!(
            err.contains("max_wear_permille (121) does not match"),
            "{err}"
        );

        // 7. Absent watchdog with unexpected resets > 0
        let mut bad_absent_wdt = verbatim_healthy_json();
        bad_absent_wdt["active_monitor_mask"] = serde_json::json!(0x03);
        bad_absent_wdt["healthy_count"] = serde_json::json!(2);
        bad_absent_wdt["monitors"][2]["present"] = serde_json::json!(false);
        bad_absent_wdt["monitors"][2]["detail"] = serde_json::json!(0);
        bad_absent_wdt["total_unexpected_resets"] = serde_json::json!(1);
        let err = evaluate_mcu_reliability_payload(
            &serde_json::to_vec(&bad_absent_wdt).expect("ser bad_absent_wdt"),
            "demo",
            policy,
        )
        .expect_err("bad_absent_wdt must fail");
        assert!(err.contains("total_unexpected_resets must be 0"), "{err}");

        // 8. overall & worst_monitor parity + tie-breaking
        let mut bad_worst = verbatim_healthy_json();
        bad_worst["overall"] = serde_json::json!("degraded");
        bad_worst["worst_monitor"] = serde_json::json!("storage");
        bad_worst["healthy_count"] = serde_json::json!(1);
        bad_worst["degraded_count"] = serde_json::json!(2);
        bad_worst["reliability_score_permille"] = serde_json::json!(600);
        bad_worst["monitors"][0]["verdict"] = serde_json::json!("degraded");
        bad_worst["monitors"][1]["verdict"] = serde_json::json!("degraded");
        bad_worst["monitors"][1]["detail"] = serde_json::json!(500);
        let err = evaluate_mcu_reliability_payload(
            &serde_json::to_vec(&bad_worst).expect("ser bad_worst"),
            "demo",
            policy,
        )
        .expect_err("bad_worst must fail");
        assert!(err.contains("does not match computed `ota`"), "{err}");

        // 9. All 7 policy violations
        let cases: Vec<(&str, Value, &str)> = vec![
            (
                "low-score",
                {
                    let mut v = verbatim_healthy_json();
                    v["overall"] = serde_json::json!("degraded");
                    v["worst_monitor"] = serde_json::json!("storage");
                    v["healthy_count"] = serde_json::json!(2);
                    v["degraded_count"] = serde_json::json!(1);
                    v["reliability_score_permille"] = serde_json::json!(800);
                    v["monitors"][0]["verdict"] = serde_json::json!("degraded");
                    v
                },
                "required_reliability_score_permille",
            ),
            (
                "active-monitors",
                {
                    let mut v = verbatim_healthy_json();
                    v["active_monitor_mask"] = serde_json::json!(0x03);
                    v["healthy_count"] = serde_json::json!(2);
                    v["monitors"][2]["present"] = serde_json::json!(false);
                    v["monitors"][2]["detail"] = serde_json::json!(0);
                    v
                },
                "required_active_monitors",
            ),
            (
                "degraded",
                {
                    let mut v = verbatim_healthy_json();
                    v["overall"] = serde_json::json!("degraded");
                    v["worst_monitor"] = serde_json::json!("ota");
                    v["healthy_count"] = serde_json::json!(2);
                    v["degraded_count"] = serde_json::json!(1);
                    v["reliability_score_permille"] = serde_json::json!(900);
                    v["monitors"][1]["verdict"] = serde_json::json!("degraded");
                    v
                },
                "max_degraded_count",
            ),
            (
                "faulted",
                {
                    let mut v = verbatim_healthy_json();
                    v["overall"] = serde_json::json!("faulted");
                    v["worst_monitor"] = serde_json::json!("watchdog");
                    v["healthy_count"] = serde_json::json!(2);
                    v["faulted_count"] = serde_json::json!(1);
                    v["reliability_score_permille"] = serde_json::json!(550);
                    v["monitors"][2]["verdict"] = serde_json::json!("faulted");
                    v
                },
                "require_zero_faulted_count",
            ),
            (
                "wear",
                {
                    let mut v = verbatim_healthy_json();
                    v["max_wear_permille"] = serde_json::json!(850);
                    v["monitors"][0]["detail"] = serde_json::json!(850);
                    v
                },
                "max_wear_permille",
            ),
            (
                "rollbacks",
                {
                    let mut v = verbatim_healthy_json();
                    v["total_rollbacks"] = serde_json::json!(1);
                    v
                },
                "max_total_rollbacks",
            ),
            (
                "unexpected-resets",
                {
                    let mut v = verbatim_healthy_json();
                    v["total_unexpected_resets"] = serde_json::json!(2);
                    v
                },
                "max_total_unexpected_resets",
            ),
        ];

        for (tag, payload, needle) in cases {
            let rep = evaluate_mcu_reliability_payload(
                &serde_json::to_vec(&payload).expect("ser case"),
                "demo",
                policy,
            )
            .unwrap_or_else(|e| panic!("{tag}: unexpected parse error {e}"));
            assert!(!rep.passed, "{tag}: expected policy failure");
            assert!(
                rep.violations.iter().any(|s| s.contains(needle)),
                "{tag}: expected `{needle}` in {:?}",
                rep.violations
            );
        }

        // 10. Tampered report fails offline verification
        let good_rep = evaluate_mcu_reliability_payload(
            &serde_json::to_vec(&verbatim_healthy_json()).expect("ser good"),
            "demo",
            policy,
        )
        .expect("eval good");
        let mut tampered = serde_json::to_value(&good_rep).expect("to_value");
        tampered["worst_wear_permille"] = serde_json::json!(999);
        let err = verify_mcu_reliability_gate_report(
            &serde_json::to_vec(&tampered).expect("ser tampered"),
            policy,
        )
        .expect_err("tampered must fail");
        assert!(err.contains("do not match target data"), "{err}");
    }
}
