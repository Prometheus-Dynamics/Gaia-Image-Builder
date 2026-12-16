//! `gaia.report.mcu-peripherals-health-gate` and `gaia.check.mcu-peripherals-health-gate`:
//! deterministic, fail-closed release-gate evaluator and offline verifier for
//! MCU 3-monitor peripherals health receipts (`McuPeripheralsHealthReceipt` /
//! `/v1/peripherals/health`, Daedalus commit `0ca854ba`).
//!
//! Ingests verbatim `/v1/peripherals/health` JSON (`peripherals-health.json`)
//! emitted by `write_peripherals_health_receipt_json` (single-object,
//! `{ "targets": [...] }`, or `[...]` array shapes), verifies 3-monitor parity
//! (`imu`, `touch`, `i2c`), `active_monitor_mask <= 0x07`, count, IMU motion-blur
//! risk, touch p99, I2C error, and score invariants, `overall` and `worst_monitor`
//! parity, and enforces configurable policy ceilings (with strictly zero
//! `min` / `min_*` / `*_min` keys).

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

/// Report format identifier for `gaia.report.mcu-peripherals-health-gate`.
pub const MCU_PERIPHERALS_HEALTH_GATE_FORMAT: &str = "gaia.mcu-peripherals-health-gate";
/// Report schema version for `gaia.report.mcu-peripherals-health-gate`.
pub const MCU_PERIPHERALS_HEALTH_GATE_VERSION: u32 = 1;
/// Verify receipt format identifier for `gaia.check.mcu-peripherals-health-gate`.
pub const MCU_PERIPHERALS_HEALTH_GATE_VERIFY_FORMAT: &str =
    "gaia.mcu-peripherals-health-gate-verify";
/// Verify receipt schema version for `gaia.check.mcu-peripherals-health-gate`.
pub const MCU_PERIPHERALS_HEALTH_GATE_VERIFY_VERSION: u32 = 1;

/// Canonical peripheral monitors in bitmask order (`0..=2`).
pub const PERIPHERALS_MONITOR_NAMES: [&str; 3] = ["imu", "touch", "i2c"];

const REPORT_NAME: &str = "gaia.report.mcu-peripherals-health-gate";
const CHECK_NAME: &str = "gaia.check.mcu-peripherals-health-gate";
const RECIPE_VERSION: u32 = 1;

/// Configurable policy thresholds for `gaia.report.mcu-peripherals-health-gate`
/// and `gaia.check.mcu-peripherals-health-gate` (strictly zero `min_*` field names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuPeripheralsHealthPolicy {
    /// Required floor on `peripherals_score_permille` (`0..=1000`; `0` disables).
    pub required_peripherals_score_permille: u16,
    /// Required floor on active monitor count (`0..=3`; `0` disables).
    pub required_active_monitors: u8,
    /// Maximum permitted `degraded_count` per target (`0..=3`).
    pub max_degraded_count: u8,
    /// When `true`, any `faulted_count > 0` or `overall == "faulted"` fails.
    pub require_zero_faulted_count: bool,
    /// Maximum permitted `motion_blur_risk_permille` (`0..=1000`).
    pub max_motion_blur_risk_permille: u16,
    /// Maximum permitted `total_i2c_errors` per target.
    pub max_total_i2c_errors: u32,
    /// Maximum permitted `worst_touch_p99_us` per target.
    pub max_worst_touch_p99_us: u32,
}

impl Default for McuPeripheralsHealthPolicy {
    fn default() -> Self {
        Self {
            required_peripherals_score_permille: 850,
            required_active_monitors: 3,
            max_degraded_count: 0,
            require_zero_faulted_count: true,
            max_motion_blur_risk_permille: 250,
            max_total_i2c_errors: 0,
            max_worst_touch_p99_us: 15_000,
        }
    }
}

/// Per-monitor evaluated entry inside one peripherals health receipt target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeripheralsMonitorReport {
    pub name: String,
    pub present: bool,
    pub verdict: String,
    pub detail: u32,
}

/// Evaluated peripherals health receipt for one target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuPeripheralsHealthTargetReport {
    pub label: String,
    pub overall: String,
    pub worst_monitor: String,
    pub active_monitor_mask: u8,
    pub active_monitor_count: u8,
    pub nominal_count: u8,
    pub degraded_count: u8,
    pub faulted_count: u8,
    pub peripherals_score_permille: u16,
    pub motion_blur_risk_permille: u16,
    pub total_i2c_errors: u32,
    pub worst_touch_p99_us: u32,
    pub monitors: Vec<PeripheralsMonitorReport>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Complete report emitted by `gaia.report.mcu-peripherals-health-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuPeripheralsHealthGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub telemetry_sha256: String,
    pub policy: McuPeripheralsHealthPolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_overall: String,
    pub worst_monitor: String,
    pub floor_peripherals_score_permille: u16,
    pub floor_active_monitors: u8,
    pub total_active_monitors: u64,
    pub total_nominal_monitors: u64,
    pub total_degraded_monitors: u64,
    pub total_faulted_monitors: u64,
    pub worst_degraded_count: u8,
    pub worst_faulted_count: u8,
    pub worst_motion_blur_risk_permille: u16,
    pub total_i2c_errors: u64,
    pub worst_touch_p99_us: u32,
    pub targets: Vec<McuPeripheralsHealthTargetReport>,
    pub violations: Vec<String>,
}

/// Fail-closed verification receipt emitted by `gaia.check.mcu-peripherals-health-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuPeripheralsHealthGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub product: String,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub policy: McuPeripheralsHealthPolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_overall: String,
    pub worst_monitor: String,
    pub floor_peripherals_score_permille: u16,
    pub floor_active_monitors: u8,
    pub total_active_monitors: u64,
    pub total_nominal_monitors: u64,
    pub total_degraded_monitors: u64,
    pub total_faulted_monitors: u64,
    pub worst_degraded_count: u8,
    pub worst_faulted_count: u8,
    pub worst_motion_blur_risk_permille: u16,
    pub total_i2c_errors: u64,
    pub worst_touch_p99_us: u32,
    pub violations: Vec<String>,
}

fn is_forbidden_min_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower == "min" || lower.starts_with("min_") || lower.ends_with("_min")
}

/// Recursively rejects any `min`, `min_*`, or `*_min` key anywhere in a JSON payload.
pub fn reject_peripherals_health_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` metric key `{child}` in MCU peripherals health payload"
                    ));
                }
                reject_peripherals_health_forbidden_min_keys(v, &child)?;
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
                reject_peripherals_health_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_policy(policy: McuPeripheralsHealthPolicy) -> Result<(), String> {
    if policy.required_peripherals_score_permille > 1000 {
        return Err(format!(
            "required_peripherals_score_permille {} exceeds 1000",
            policy.required_peripherals_score_permille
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
    if policy.max_motion_blur_risk_permille > 1000 {
        return Err(format!(
            "max_motion_blur_risk_permille {} exceeds 1000",
            policy.max_motion_blur_risk_permille
        ));
    }
    Ok(())
}

fn verdict_rank(v: &str) -> Option<u8> {
    match v {
        "nominal" => Some(0),
        "degraded" => Some(1),
        "faulted" => Some(2),
        _ => None,
    }
}

fn monitor_index(name: &str) -> Option<usize> {
    PERIPHERALS_MONITOR_NAMES.iter().position(|&n| n == name)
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
    policy: McuPeripheralsHealthPolicy,
) -> Result<McuPeripheralsHealthTargetReport, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "MCU peripherals health entry must be a JSON object".to_string())?;

    let raw_label = obj
        .get("target")
        .or_else(|| obj.get("label"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .unwrap_or(default_label);
    let label = validate_label(raw_label)?;

    let overall = req_str(obj, "overall")?;
    let _overall_rank = verdict_rank(overall).ok_or_else(|| {
        format!("target `{label}`: invalid overall `{overall}` (expected nominal|degraded|faulted)")
    })?;

    let worst_monitor = req_str(obj, "worst_monitor")?;
    if worst_monitor != "none" && monitor_index(worst_monitor).is_none() {
        return Err(format!(
            "target `{label}`: invalid worst_monitor `{worst_monitor}` (expected none|imu|touch|i2c)"
        ));
    }

    let active_monitor_mask = req_mask_u8(obj, "active_monitor_mask")?;
    if active_monitor_mask > 0x07 {
        return Err(format!(
            "target `{label}`: active_monitor_mask 0x{active_monitor_mask:02x} exceeds 3-monitor range 0x07"
        ));
    }
    let active_monitor_count = active_monitor_mask.count_ones() as u8;

    let nominal_count = req_u8(obj, "nominal_count")?;
    let degraded_count = req_u8(obj, "degraded_count")?;
    let faulted_count = req_u8(obj, "faulted_count")?;

    let count_sum = u16::from(nominal_count)
        .saturating_add(u16::from(degraded_count))
        .saturating_add(u16::from(faulted_count));
    if count_sum != u16::from(active_monitor_count) {
        return Err(format!(
            "target `{label}`: nominal_count ({nominal_count}) + degraded_count ({degraded_count}) + faulted_count ({faulted_count}) = {count_sum} does not equal active_monitor_mask popcount ({active_monitor_count})"
        ));
    }

    let peripherals_score_permille = req_u16(obj, "peripherals_score_permille")?;
    if peripherals_score_permille > 1000 {
        return Err(format!(
            "target `{label}`: peripherals_score_permille {peripherals_score_permille} exceeds 1000"
        ));
    }
    if degraded_count == 0 && faulted_count == 0 && peripherals_score_permille != 1000 {
        return Err(format!(
            "target `{label}`: peripherals_score_permille must be 1000 when degraded_count=0 and faulted_count=0, got {peripherals_score_permille}"
        ));
    }

    let motion_blur_risk_permille = req_u16(obj, "motion_blur_risk_permille")?;
    if motion_blur_risk_permille > 1000 {
        return Err(format!(
            "target `{label}`: motion_blur_risk_permille {motion_blur_risk_permille} exceeds 1000"
        ));
    }
    let total_i2c_errors = req_u32(obj, "total_i2c_errors")?;
    let worst_touch_p99_us = req_u32(obj, "worst_touch_p99_us")?;

    let monitors_arr = obj
        .get("monitors")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("target `{label}`: missing or non-array field `monitors`"))?;
    if monitors_arr.len() != PERIPHERALS_MONITOR_NAMES.len() {
        return Err(format!(
            "target `{label}`: expected {} monitors (imu, touch, i2c), found {}",
            PERIPHERALS_MONITOR_NAMES.len(),
            monitors_arr.len()
        ));
    }

    let mut parsed_slots: [Option<PeripheralsMonitorReport>; 3] = [None, None, None];
    for (idx, item) in monitors_arr.iter().enumerate() {
        let m_obj = item
            .as_object()
            .ok_or_else(|| format!("target `{label}`: monitors[{idx}] must be a JSON object"))?;
        let m_name = req_str(m_obj, "name")?;
        let slot = monitor_index(m_name).ok_or_else(|| {
            format!(
                "target `{label}`: monitors[{idx}] has unknown monitor name `{m_name}` (expected imu|touch|i2c)"
            )
        })?;
        if parsed_slots[slot].is_some() {
            return Err(format!(
                "target `{label}`: duplicate peripheral monitor `{m_name}`"
            ));
        }
        let present = req_bool(m_obj, "present")?;
        let verdict = req_str(m_obj, "verdict")?;
        let _v_rank = verdict_rank(verdict).ok_or_else(|| {
            format!(
                "target `{label}`: monitor `{m_name}` has invalid verdict `{verdict}` (expected nominal|degraded|faulted)"
            )
        })?;
        let detail = req_u32(m_obj, "detail")?;

        let mask_bit = (active_monitor_mask & (1u8 << (slot as u8))) != 0;
        if present != mask_bit {
            return Err(format!(
                "target `{label}`: monitor `{m_name}` present={present} does not match active_monitor_mask 0x{active_monitor_mask:02x}"
            ));
        }
        if !present && (verdict != "nominal" || detail != 0) {
            return Err(format!(
                "target `{label}`: absent monitor `{m_name}` must have verdict=`nominal` and detail=0 (got verdict=`{verdict}`, detail={detail})"
            ));
        }

        parsed_slots[slot] = Some(PeripheralsMonitorReport {
            name: m_name.to_string(),
            present,
            verdict: verdict.to_string(),
            detail,
        });
    }

    let monitors: Vec<PeripheralsMonitorReport> = parsed_slots
        .into_iter()
        .enumerate()
        .map(|(i, slot)| {
            slot.ok_or_else(|| {
                format!(
                    "target `{label}`: missing required monitor `{}`",
                    PERIPHERALS_MONITOR_NAMES[i]
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    // Presence parity with Daedalus McuPeripheralsHealthReceipt::compose()
    if monitors[0].present {
        if u32::from(motion_blur_risk_permille) != monitors[0].detail {
            return Err(format!(
                "target `{label}`: motion_blur_risk_permille ({motion_blur_risk_permille}) does not match present imu monitor detail ({})",
                monitors[0].detail
            ));
        }
    } else if motion_blur_risk_permille != 0 {
        return Err(format!(
            "target `{label}`: motion_blur_risk_permille must be 0 when `imu` monitor is absent (got {motion_blur_risk_permille})"
        ));
    }

    if monitors[1].present {
        if worst_touch_p99_us != monitors[1].detail {
            return Err(format!(
                "target `{label}`: worst_touch_p99_us ({worst_touch_p99_us}) does not match present touch monitor detail ({})",
                monitors[1].detail
            ));
        }
    } else if worst_touch_p99_us != 0 {
        return Err(format!(
            "target `{label}`: worst_touch_p99_us must be 0 when `touch` monitor is absent (got {worst_touch_p99_us})"
        ));
    }

    if !monitors[2].present && total_i2c_errors != 0 {
        return Err(format!(
            "target `{label}`: total_i2c_errors must be 0 when `i2c` monitor is absent (got {total_i2c_errors})"
        ));
    }

    // Recompute counts, overall, and worst_monitor from canonical monitor array.
    let mut calc_nominal = 0u8;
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
            0 => calc_nominal = calc_nominal.saturating_add(1),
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

    if calc_nominal != nominal_count
        || calc_degraded != degraded_count
        || calc_faulted != faulted_count
    {
        return Err(format!(
            "target `{label}`: monitor verdict counts ({calc_nominal}N/{calc_degraded}D/{calc_faulted}F) do not match header counts ({nominal_count}N/{degraded_count}D/{faulted_count}F)"
        ));
    }

    let expected_overall = if calc_faulted > 0 {
        "faulted"
    } else if calc_degraded > 0 {
        "degraded"
    } else {
        "nominal"
    };
    if overall != expected_overall {
        return Err(format!(
            "target `{label}`: overall `{overall}` does not match computed verdict `{expected_overall}` from monitor counts ({calc_nominal}N/{calc_degraded}D/{calc_faulted}F)"
        ));
    }
    if worst_monitor != calc_worst_monitor {
        return Err(format!(
            "target `{label}`: worst_monitor `{worst_monitor}` does not match computed `{calc_worst_monitor}`"
        ));
    }

    // Enforce configurable policy thresholds.
    let mut violations = Vec::new();
    if policy.required_peripherals_score_permille > 0
        && peripherals_score_permille < policy.required_peripherals_score_permille
    {
        violations.push(format!(
            "{label}: peripherals_score_permille {peripherals_score_permille} below required_peripherals_score_permille {}",
            policy.required_peripherals_score_permille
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
    if motion_blur_risk_permille > policy.max_motion_blur_risk_permille {
        violations.push(format!(
            "{label}: motion_blur_risk_permille {motion_blur_risk_permille} exceeds max_motion_blur_risk_permille {}",
            policy.max_motion_blur_risk_permille
        ));
    }
    if total_i2c_errors > policy.max_total_i2c_errors {
        violations.push(format!(
            "{label}: total_i2c_errors {total_i2c_errors} exceeds max_total_i2c_errors {}",
            policy.max_total_i2c_errors
        ));
    }
    if worst_touch_p99_us > policy.max_worst_touch_p99_us {
        violations.push(format!(
            "{label}: worst_touch_p99_us {worst_touch_p99_us} exceeds max_worst_touch_p99_us {}",
            policy.max_worst_touch_p99_us
        ));
    }

    Ok(McuPeripheralsHealthTargetReport {
        label,
        overall: overall.to_string(),
        worst_monitor: worst_monitor.to_string(),
        active_monitor_mask,
        active_monitor_count,
        nominal_count,
        degraded_count,
        faulted_count,
        peripherals_score_permille,
        motion_blur_risk_permille,
        total_i2c_errors,
        worst_touch_p99_us,
        monitors,
        passed: violations.is_empty(),
        violations,
    })
}

/// Evaluates raw `/v1/peripherals/health` JSON bytes into a deterministic
/// [`McuPeripheralsHealthGateReport`].
pub fn evaluate_mcu_peripherals_health_payload(
    raw: &[u8],
    product: &str,
    policy: McuPeripheralsHealthPolicy,
) -> Result<McuPeripheralsHealthGateReport, String> {
    validate_policy(policy)?;
    let product = product.trim();
    if product.is_empty() {
        return Err("product name must be non-empty".into());
    }

    let telemetry_sha256 = Digest::of_bytes(raw).hex();
    let parsed: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("MCU peripherals health payload is not valid JSON: {e}"))?;
    reject_peripherals_health_forbidden_min_keys(&parsed, "")?;

    let entries: Vec<&Value> = match &parsed {
        Value::Array(arr) => {
            if arr.is_empty() {
                return Err("MCU peripherals health array must contain at least one target".into());
            }
            arr.iter().collect()
        }
        Value::Object(map) => {
            if let Some(targets_val) = map.get("targets") {
                let arr = targets_val.as_array().ok_or_else(|| {
                    "`targets` field in MCU peripherals health payload must be an array".to_string()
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
                "MCU peripherals health payload must be a JSON object, `{ \"targets\": [...] }`, or `[...]` array"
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
            return Err(format!(
                "duplicate MCU peripherals health target `{}`",
                t.label
            ));
        }
        targets.push(t);
    }

    // Order-independent canonical sort by target label.
    targets.sort_by(|a, b| a.label.cmp(&b.label));

    let target_count = targets.len();
    let passing_targets = targets.iter().filter(|t| t.passed).count();
    let failing_targets = target_count - passing_targets;

    let mut worst_overall = "nominal";
    let mut worst_overall_rank = 0u8;
    let mut worst_monitor = "none".to_string();
    let mut worst_monitor_rank = 0u8;
    let mut floor_peripherals_score_permille = u16::MAX;
    let mut floor_active_monitors = u8::MAX;
    let mut total_active_monitors = 0u64;
    let mut total_nominal_monitors = 0u64;
    let mut total_degraded_monitors = 0u64;
    let mut total_faulted_monitors = 0u64;
    let mut worst_degraded_count = 0u8;
    let mut worst_faulted_count = 0u8;
    let mut worst_motion_blur_risk_permille = 0u16;
    let mut total_i2c_errors = 0u64;
    let mut worst_touch_p99_us = 0u32;
    let mut violations = Vec::new();

    for t in &targets {
        let r = verdict_rank(&t.overall).unwrap_or(0);
        if r > worst_overall_rank {
            worst_overall_rank = r;
            worst_overall = match r {
                2 => "faulted",
                1 => "degraded",
                _ => "nominal",
            };
        }
        if t.worst_monitor != "none" && r > worst_monitor_rank {
            worst_monitor_rank = r;
            worst_monitor = t.worst_monitor.clone();
        }
        floor_peripherals_score_permille =
            floor_peripherals_score_permille.min(t.peripherals_score_permille);
        floor_active_monitors = floor_active_monitors.min(t.active_monitor_count);
        total_active_monitors =
            total_active_monitors.saturating_add(u64::from(t.active_monitor_count));
        total_nominal_monitors = total_nominal_monitors.saturating_add(u64::from(t.nominal_count));
        total_degraded_monitors =
            total_degraded_monitors.saturating_add(u64::from(t.degraded_count));
        total_faulted_monitors = total_faulted_monitors.saturating_add(u64::from(t.faulted_count));
        worst_degraded_count = worst_degraded_count.max(t.degraded_count);
        worst_faulted_count = worst_faulted_count.max(t.faulted_count);
        worst_motion_blur_risk_permille =
            worst_motion_blur_risk_permille.max(t.motion_blur_risk_permille);
        total_i2c_errors = total_i2c_errors.saturating_add(u64::from(t.total_i2c_errors));
        worst_touch_p99_us = worst_touch_p99_us.max(t.worst_touch_p99_us);
        violations.extend(t.violations.iter().cloned());
    }

    Ok(McuPeripheralsHealthGateReport {
        format: MCU_PERIPHERALS_HEALTH_GATE_FORMAT.into(),
        version: MCU_PERIPHERALS_HEALTH_GATE_VERSION,
        product: product.to_string(),
        passed: violations.is_empty(),
        telemetry_sha256,
        policy,
        target_count,
        passing_targets,
        failing_targets,
        worst_overall: worst_overall.to_string(),
        worst_monitor,
        floor_peripherals_score_permille,
        floor_active_monitors,
        total_active_monitors,
        total_nominal_monitors,
        total_degraded_monitors,
        total_faulted_monitors,
        worst_degraded_count,
        worst_faulted_count,
        worst_motion_blur_risk_permille,
        total_i2c_errors,
        worst_touch_p99_us,
        targets,
        violations,
    })
}

/// Offline fail-closed verifier for a `gaia.mcu-peripherals-health-gate` report JSON.
pub fn verify_mcu_peripherals_health_gate_report(
    raw: &[u8],
    policy: McuPeripheralsHealthPolicy,
) -> Result<McuPeripheralsHealthGateVerifyReceipt, String> {
    validate_policy(policy)?;
    let report_sha256 = Digest::of_bytes(raw).hex();
    let val: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("MCU peripherals health gate report is not valid JSON: {e}"))?;
    reject_peripherals_health_forbidden_min_keys(&val, "")?;

    let report: McuPeripheralsHealthGateReport = serde_json::from_value(val)
        .map_err(|e| format!("MCU peripherals health gate report failed schema decode: {e}"))?;

    if report.format != MCU_PERIPHERALS_HEALTH_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_PERIPHERALS_HEALTH_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_PERIPHERALS_HEALTH_GATE_VERSION {
        return Err(format!(
            "unsupported report version {} (expected {MCU_PERIPHERALS_HEALTH_GATE_VERSION})",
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
            "nominal_count": t.nominal_count,
            "degraded_count": t.degraded_count,
            "faulted_count": t.faulted_count,
            "peripherals_score_permille": t.peripherals_score_permille,
            "motion_blur_risk_permille": t.motion_blur_risk_permille,
            "total_i2c_errors": t.total_i2c_errors,
            "worst_touch_p99_us": t.worst_touch_p99_us,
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

    let mut worst_overall = "nominal";
    let mut worst_overall_rank = 0u8;
    let mut worst_monitor = "none".to_string();
    let mut worst_monitor_rank = 0u8;
    let mut floor_peripherals_score_permille = u16::MAX;
    let mut floor_active_monitors = u8::MAX;
    let mut total_active_monitors = 0u64;
    let mut total_nominal_monitors = 0u64;
    let mut total_degraded_monitors = 0u64;
    let mut total_faulted_monitors = 0u64;
    let mut worst_degraded_count = 0u8;
    let mut worst_faulted_count = 0u8;
    let mut worst_motion_blur_risk_permille = 0u16;
    let mut total_i2c_errors = 0u64;
    let mut worst_touch_p99_us = 0u32;
    let mut violations = Vec::new();

    for t in &reeval_targets {
        let r = verdict_rank(&t.overall).unwrap_or(0);
        if r > worst_overall_rank {
            worst_overall_rank = r;
            worst_overall = match r {
                2 => "faulted",
                1 => "degraded",
                _ => "nominal",
            };
        }
        if t.worst_monitor != "none" && r > worst_monitor_rank {
            worst_monitor_rank = r;
            worst_monitor = t.worst_monitor.clone();
        }
        floor_peripherals_score_permille =
            floor_peripherals_score_permille.min(t.peripherals_score_permille);
        floor_active_monitors = floor_active_monitors.min(t.active_monitor_count);
        total_active_monitors =
            total_active_monitors.saturating_add(u64::from(t.active_monitor_count));
        total_nominal_monitors = total_nominal_monitors.saturating_add(u64::from(t.nominal_count));
        total_degraded_monitors =
            total_degraded_monitors.saturating_add(u64::from(t.degraded_count));
        total_faulted_monitors = total_faulted_monitors.saturating_add(u64::from(t.faulted_count));
        worst_degraded_count = worst_degraded_count.max(t.degraded_count);
        worst_faulted_count = worst_faulted_count.max(t.faulted_count);
        worst_motion_blur_risk_permille =
            worst_motion_blur_risk_permille.max(t.motion_blur_risk_permille);
        total_i2c_errors = total_i2c_errors.saturating_add(u64::from(t.total_i2c_errors));
        worst_touch_p99_us = worst_touch_p99_us.max(t.worst_touch_p99_us);
        violations.extend(t.violations.iter().cloned());
    }

    if report.worst_overall != worst_overall
        || report.worst_monitor != worst_monitor
        || report.floor_peripherals_score_permille != floor_peripherals_score_permille
        || report.floor_active_monitors != floor_active_monitors
        || report.total_active_monitors != total_active_monitors
        || report.total_nominal_monitors != total_nominal_monitors
        || report.total_degraded_monitors != total_degraded_monitors
        || report.total_faulted_monitors != total_faulted_monitors
        || report.worst_degraded_count != worst_degraded_count
        || report.worst_faulted_count != worst_faulted_count
        || report.worst_motion_blur_risk_permille != worst_motion_blur_risk_permille
        || report.total_i2c_errors != total_i2c_errors
        || report.worst_touch_p99_us != worst_touch_p99_us
    {
        return Err(
            "MCU peripherals health gate report summary fields do not match target data".into(),
        );
    }
    if !report.passed {
        return Err(format!(
            "MCU peripherals health gate report is marked failed ({} violation(s))",
            report.violations.len()
        ));
    }
    if !violations.is_empty() {
        return Err(format!(
            "MCU peripherals health policy violation(s): {}",
            violations.join("; ")
        ));
    }

    Ok(McuPeripheralsHealthGateVerifyReceipt {
        format: MCU_PERIPHERALS_HEALTH_GATE_VERIFY_FORMAT.into(),
        version: MCU_PERIPHERALS_HEALTH_GATE_VERIFY_VERSION,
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
        floor_peripherals_score_permille,
        floor_active_monitors,
        total_active_monitors,
        total_nominal_monitors,
        total_degraded_monitors,
        total_faulted_monitors,
        worst_degraded_count,
        worst_faulted_count,
        worst_motion_blur_risk_permille,
        total_i2c_errors,
        worst_touch_p99_us,
        violations,
    })
}

/// Renders a deterministic Markdown summary of an [`McuPeripheralsHealthGateReport`].
pub fn render_mcu_peripherals_health_markdown(report: &McuPeripheralsHealthGateReport) -> String {
    let mut out = String::new();
    let badge = if report.passed { "PASS" } else { "FAIL" };
    let score_pct = format!(
        "{}.{}%",
        report.floor_peripherals_score_permille / 10,
        report.floor_peripherals_score_permille % 10
    );
    let blur_pct = format!(
        "{}.{}%",
        report.worst_motion_blur_risk_permille / 10,
        report.worst_motion_blur_risk_permille % 10
    );
    let _ = writeln!(
        out,
        "# MCU 3-Monitor Peripherals Health Gate: {} ({badge})\n",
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
        "- **Floor Peripherals Score**: {score_pct} ({} permille, required >= {})",
        report.floor_peripherals_score_permille, report.policy.required_peripherals_score_permille
    );
    let _ = writeln!(
        out,
        "- **Active Monitors**: floor {}/3 (totals: {}N / {}D / {}F, required >= {})",
        report.floor_active_monitors,
        report.total_nominal_monitors,
        report.total_degraded_monitors,
        report.total_faulted_monitors,
        report.policy.required_active_monitors
    );
    let _ = writeln!(
        out,
        "- **Blur Risk / I2C Errors / Touch P99**: worst blur {blur_pct} ({} permille, max {}), I2C errs {} (max {}), touch p99 {} us (max {})\n",
        report.worst_motion_blur_risk_permille,
        report.policy.max_motion_blur_risk_permille,
        report.total_i2c_errors,
        report.policy.max_total_i2c_errors,
        report.worst_touch_p99_us,
        report.policy.max_worst_touch_p99_us
    );

    let _ = writeln!(
        out,
        "| Target | Overall | Score | Mask | N/D/F | Worst Monitor | Blur Risk | I2C Errs | Touch P99 (us) | Monitors | Status |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | ---: | --- | --- | --- | ---: | ---: | ---: | --- | --- |"
    );
    for t in &report.targets {
        let t_score = format!(
            "{}.{}%",
            t.peripherals_score_permille / 10,
            t.peripherals_score_permille % 10
        );
        let t_blur = format!(
            "{}.{}%",
            t.motion_blur_risk_permille / 10,
            t.motion_blur_risk_permille % 10
        );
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
            t.nominal_count,
            t.degraded_count,
            t.faulted_count,
            t.worst_monitor,
            t_blur,
            t.total_i2c_errors,
            t.worst_touch_p99_us,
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
    required_peripherals_score_permille: i64,
    required_active_monitors: i64,
    max_degraded_count: i64,
    require_zero_faulted_count: bool,
    max_motion_blur_risk_permille: i64,
    max_total_i2c_errors: i64,
    max_worst_touch_p99_us: i64,
) -> Result<McuPeripheralsHealthPolicy, String> {
    let req_score = u16::try_from(required_peripherals_score_permille).map_err(|_| {
        format!(
            "`required_peripherals_score_permille` {required_peripherals_score_permille} out of range 0..=1000"
        )
    })?;
    let req_active = u8::try_from(required_active_monitors).map_err(|_| {
        format!("`required_active_monitors` {required_active_monitors} out of range 0..=3")
    })?;
    let max_deg = u8::try_from(max_degraded_count)
        .map_err(|_| format!("`max_degraded_count` {max_degraded_count} out of range 0..=3"))?;
    let max_blur = u16::try_from(max_motion_blur_risk_permille).map_err(|_| {
        format!(
            "`max_motion_blur_risk_permille` {max_motion_blur_risk_permille} out of range 0..=1000"
        )
    })?;
    let max_i2c = u32::try_from(max_total_i2c_errors).map_err(|_| {
        format!("`max_total_i2c_errors` {max_total_i2c_errors} must be in 0..=u32::MAX")
    })?;
    let max_touch = u32::try_from(max_worst_touch_p99_us).map_err(|_| {
        format!("`max_worst_touch_p99_us` {max_worst_touch_p99_us} must be in 0..=u32::MAX")
    })?;
    let policy = McuPeripheralsHealthPolicy {
        required_peripherals_score_permille: req_score,
        required_active_monitors: req_active,
        max_degraded_count: max_deg,
        require_zero_faulted_count,
        max_motion_blur_risk_permille: max_blur,
        max_total_i2c_errors: max_i2c,
        max_worst_touch_p99_us: max_touch,
    };
    validate_policy(policy)?;
    Ok(policy)
}

/// Evaluates an MCU 3-monitor peripherals health receipt JSON artifact
/// (`/v1/peripherals/health`) against configurable policy ceilings and emits
/// `mcu-peripherals-health-gate.json` and `mcu-peripherals-health-gate.md`.
#[allow(clippy::too_many_arguments)]
#[node(
    id = "gaia.report.mcu-peripherals-health-gate",
    inputs(
        store,
        product,
        peripherals_health,
        required_peripherals_score_permille,
        required_active_monitors,
        max_degraded_count,
        require_zero_faulted_count,
        max_motion_blur_risk_permille,
        max_total_i2c_errors,
        max_worst_touch_p99_us,
        fail_on_violation
    ),
    outputs(report, summary)
)]
pub fn report_mcu_peripherals_health_gate(
    store: &str,
    product: &str,
    peripherals_health: Artifact,
    required_peripherals_score_permille: i64,
    required_active_monitors: i64,
    max_degraded_count: i64,
    require_zero_faulted_count: bool,
    max_motion_blur_risk_permille: i64,
    max_total_i2c_errors: i64,
    max_worst_touch_p99_us: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let policy = parse_policy_inputs(
        required_peripherals_score_permille,
        required_active_monitors,
        max_degraded_count,
        require_zero_faulted_count,
        max_motion_blur_risk_permille,
        max_total_i2c_errors,
        max_worst_touch_p99_us,
    )
    .map_err(|e| StepError::body(REPORT_NAME, e))?;

    let (src_obj, src_path) =
        resolve_artifact_file(&store, &peripherals_health, "peripherals_health")
            .map_err(|e| StepError::body(REPORT_NAME, e))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product)
        .config(
            "required_peripherals_score_permille",
            policy.required_peripherals_score_permille.to_string(),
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
        .config(
            "max_motion_blur_risk_permille",
            policy.max_motion_blur_risk_permille.to_string(),
        )
        .config(
            "max_total_i2c_errors",
            policy.max_total_i2c_errors.to_string(),
        )
        .config(
            "max_worst_touch_p99_us",
            policy.max_worst_touch_p99_us.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("peripherals_health", src_obj.digest)
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new("mcu-peripherals-health-gate.json")),
            ("summary", Path::new("mcu-peripherals-health-gate.md")),
        ],
        |work| {
            let raw = std::fs::read(&src_path).map_err(|e| {
                StepError::body(
                    REPORT_NAME,
                    format!("reading peripherals_health artifact: {e}"),
                )
            })?;
            let report = evaluate_mcu_peripherals_health_payload(&raw, product, policy)
                .map_err(|e| StepError::body(REPORT_NAME, e))?;
            if fail_on_violation && !report.passed {
                return Err(StepError::body(
                    REPORT_NAME,
                    format!(
                        "MCU peripherals health gate FAILED ({}/{} targets): {}",
                        report.failing_targets,
                        report.target_count,
                        report.violations.join("; ")
                    ),
                ));
            }
            let json =
                serde_json::to_vec_pretty(&report).map_err(|e| StepError::body(REPORT_NAME, e))?;
            let md = render_mcu_peripherals_health_markdown(&report);
            std::fs::write(work.dir().join("mcu-peripherals-health-gate.json"), json)
                .map_err(|e| StepError::body(REPORT_NAME, e))?;
            std::fs::write(work.dir().join("mcu-peripherals-health-gate.md"), md)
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

/// Offline fail-closed verifier node for `mcu-peripherals-health-gate.json`.
#[allow(clippy::too_many_arguments)]
#[node(
    id = "gaia.check.mcu-peripherals-health-gate",
    inputs(
        store,
        report,
        required_peripherals_score_permille,
        required_active_monitors,
        max_degraded_count,
        require_zero_faulted_count,
        max_motion_blur_risk_permille,
        max_total_i2c_errors,
        max_worst_touch_p99_us
    ),
    outputs(report)
)]
pub fn check_mcu_peripherals_health_gate(
    store: &str,
    report: Artifact,
    required_peripherals_score_permille: i64,
    required_active_monitors: i64,
    max_degraded_count: i64,
    require_zero_faulted_count: bool,
    max_motion_blur_risk_permille: i64,
    max_total_i2c_errors: i64,
    max_worst_touch_p99_us: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let policy = parse_policy_inputs(
        required_peripherals_score_permille,
        required_active_monitors,
        max_degraded_count,
        require_zero_faulted_count,
        max_motion_blur_risk_permille,
        max_total_i2c_errors,
        max_worst_touch_p99_us,
    )
    .map_err(|e| StepError::body(CHECK_NAME, e))?;

    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report")
        .map_err(|e| StepError::body(CHECK_NAME, e))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config(
            "required_peripherals_score_permille",
            policy.required_peripherals_score_permille.to_string(),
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
        .config(
            "max_motion_blur_risk_permille",
            policy.max_motion_blur_risk_permille.to_string(),
        )
        .config(
            "max_total_i2c_errors",
            policy.max_total_i2c_errors.to_string(),
        )
        .config(
            "max_worst_touch_p99_us",
            policy.max_worst_touch_p99_us.to_string(),
        )
        .input("report", rep_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[(
            "receipt",
            Path::new("mcu-peripherals-health-gate-verify.json"),
        )],
        |work| {
            let raw = std::fs::read(&rep_path).map_err(|e| {
                StepError::body(
                    CHECK_NAME,
                    format!("reading peripherals health report: {e}"),
                )
            })?;
            let receipt = verify_mcu_peripherals_health_gate_report(&raw, policy)
                .map_err(|e| StepError::body(CHECK_NAME, e))?;
            if !receipt.verified {
                return Err(StepError::body(
                    CHECK_NAME,
                    format!(
                        "MCU peripherals health gate verification FAILED: {}",
                        receipt.violations.join("; ")
                    ),
                ));
            }
            let json =
                serde_json::to_vec_pretty(&receipt).map_err(|e| StepError::body(CHECK_NAME, e))?;
            std::fs::write(
                work.dir().join("mcu-peripherals-health-gate-verify.json"),
                json,
            )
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

    fn verbatim_nominal_json() -> Value {
        serde_json::json!({
            "overall": "nominal",
            "worst_monitor": "none",
            "active_monitor_mask": 7,
            "nominal_count": 3,
            "degraded_count": 0,
            "faulted_count": 0,
            "peripherals_score_permille": 1000,
            "motion_blur_risk_permille": 35,
            "total_i2c_errors": 0,
            "worst_touch_p99_us": 4200,
            "monitors": [
                { "name": "imu", "present": true, "verdict": "nominal", "detail": 35 },
                { "name": "touch", "present": true, "verdict": "nominal", "detail": 4200 },
                { "name": "i2c", "present": true, "verdict": "nominal", "detail": 0 }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_peripherals_health_reproducibly() {
        let policy = McuPeripheralsHealthPolicy::default();
        let single_bytes =
            serde_json::to_vec(&verbatim_nominal_json()).expect("serialize nominal json");
        let rep_a = evaluate_mcu_peripherals_health_payload(&single_bytes, "demo-fw", policy)
            .expect("eval a");
        let rep_b = evaluate_mcu_peripherals_health_payload(&single_bytes, "demo-fw", policy)
            .expect("eval b");
        assert_eq!(rep_a, rep_b);
        assert!(rep_a.passed);
        assert_eq!(rep_a.worst_overall, "nominal");
        assert_eq!(rep_a.worst_monitor, "none");
        assert_eq!(rep_a.floor_peripherals_score_permille, 1000);
        assert_eq!(rep_a.floor_active_monitors, 3);
        assert_eq!(rep_a.worst_motion_blur_risk_permille, 35);
        assert_eq!(rep_a.total_i2c_errors, 0);
        assert_eq!(rep_a.worst_touch_p99_us, 4200);

        let rep_json = serde_json::to_vec_pretty(&rep_a).expect("serialize report");
        let receipt =
            verify_mcu_peripherals_health_gate_report(&rep_json, policy).expect("verify report");
        assert!(receipt.verified);
        assert_eq!(receipt.format, MCU_PERIPHERALS_HEALTH_GATE_VERIFY_FORMAT);
        assert_eq!(receipt.floor_peripherals_score_permille, 1000);
        assert_eq!(receipt.worst_motion_blur_risk_permille, 35);
        assert_eq!(receipt.worst_touch_p99_us, 4200);

        let md = render_mcu_peripherals_health_markdown(&rep_a);
        assert!(md.contains("MCU 3-Monitor Peripherals Health Gate: demo-fw (PASS)"));
        assert!(md.contains("imu:nominal(35), touch:nominal(4200), i2c:nominal(0)"));
        assert!(!md.to_ascii_lowercase().contains("min_"));

        // Multi-target `{ "targets": [...] }` and `[...]` with hex mask, partial monitors, and reversed order
        let mut t1 = verbatim_nominal_json();
        t1["target"] = serde_json::json!("node-b");
        t1["active_monitor_mask"] = serde_json::json!("0x07");

        let t2 = serde_json::json!({
            "target": "node-a",
            "overall": "degraded",
            "worst_monitor": "touch",
            "active_monitor_mask": "0x03",
            "nominal_count": 1,
            "degraded_count": 1,
            "faulted_count": 0,
            "peripherals_score_permille": 800,
            "motion_blur_risk_permille": 90,
            "total_i2c_errors": 0,
            "worst_touch_p99_us": 18500,
            "monitors": [
                { "name": "i2c", "present": false, "verdict": "nominal", "detail": 0 },
                { "name": "touch", "present": true, "verdict": "degraded", "detail": 18500 },
                { "name": "imu", "present": true, "verdict": "nominal", "detail": 90 }
            ]
        });

        let relaxed = McuPeripheralsHealthPolicy {
            required_peripherals_score_permille: 750,
            required_active_monitors: 2,
            max_degraded_count: 1,
            require_zero_faulted_count: true,
            max_motion_blur_risk_permille: 200,
            max_total_i2c_errors: 0,
            max_worst_touch_p99_us: 20_000,
        };
        let multi_1 = serde_json::to_vec(&serde_json::json!({ "targets": [t1, t2] }))
            .expect("serialize multi_1");
        let multi_2 = serde_json::to_vec(&serde_json::json!([t2, t1])).expect("serialize multi_2");
        let r1 =
            evaluate_mcu_peripherals_health_payload(&multi_1, "demo-fw", relaxed).expect("eval r1");
        let r2 =
            evaluate_mcu_peripherals_health_payload(&multi_2, "demo-fw", relaxed).expect("eval r2");
        assert_eq!(r1.targets, r2.targets);
        assert!(r1.passed);
        assert_eq!(r1.targets[0].label, "node-a");
        assert_eq!(r1.targets[1].label, "node-b");
        assert_eq!(r1.worst_overall, "degraded");
        assert_eq!(r1.worst_monitor, "touch");
        assert_eq!(r1.floor_peripherals_score_permille, 800);
        assert_eq!(r1.floor_active_monitors, 2);
        assert_eq!(r1.worst_motion_blur_risk_permille, 90);
        assert_eq!(r1.worst_touch_p99_us, 18_500);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_all_seven_policy_thresholds() {
        let policy = McuPeripheralsHealthPolicy::default();

        // 1. Forbidden min keys (top-level & nested)
        let mut bad_min = verbatim_nominal_json();
        bad_min["min_score"] = serde_json::json!(900);
        let err = evaluate_mcu_peripherals_health_payload(
            &serde_json::to_vec(&bad_min).expect("ser bad_min"),
            "demo",
            policy,
        )
        .expect_err("bad_min must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        let mut nested_min = verbatim_nominal_json();
        nested_min["monitors"][1]["touch_min"] = serde_json::json!(100);
        let err = evaluate_mcu_peripherals_health_payload(
            &serde_json::to_vec(&nested_min).expect("ser nested_min"),
            "demo",
            policy,
        )
        .expect_err("nested_min must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. active_monitor_mask > 0x07
        let mut bad_mask = verbatim_nominal_json();
        bad_mask["active_monitor_mask"] = serde_json::json!(0x08);
        let err = evaluate_mcu_peripherals_health_payload(
            &serde_json::to_vec(&bad_mask).expect("ser bad_mask"),
            "demo",
            policy,
        )
        .expect_err("bad_mask must fail");
        assert!(err.contains("exceeds 3-monitor range 0x07"), "{err}");

        // 3. Count sum mismatch vs popcount
        let mut bad_counts = verbatim_nominal_json();
        bad_counts["nominal_count"] = serde_json::json!(2);
        let err = evaluate_mcu_peripherals_health_payload(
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
        let mut bad_bit = verbatim_nominal_json();
        bad_bit["active_monitor_mask"] = serde_json::json!(0x03);
        bad_bit["nominal_count"] = serde_json::json!(2);
        let err = evaluate_mcu_peripherals_health_payload(
            &serde_json::to_vec(&bad_bit).expect("ser bad_bit"),
            "demo",
            policy,
        )
        .expect_err("bad_bit must fail");
        assert!(err.contains("does not match active_monitor_mask"), "{err}");

        // 5. Absent monitor with non-zero detail
        let mut bad_absent = verbatim_nominal_json();
        bad_absent["active_monitor_mask"] = serde_json::json!(0x05);
        bad_absent["nominal_count"] = serde_json::json!(2);
        bad_absent["monitors"][1]["present"] = serde_json::json!(false);
        let err = evaluate_mcu_peripherals_health_payload(
            &serde_json::to_vec(&bad_absent).expect("ser bad_absent"),
            "demo",
            policy,
        )
        .expect_err("bad_absent must fail");
        assert!(err.contains("absent monitor `touch`"), "{err}");

        // 6. IMU motion blur risk parity mismatch
        let mut bad_blur = verbatim_nominal_json();
        bad_blur["motion_blur_risk_permille"] = serde_json::json!(36);
        let err = evaluate_mcu_peripherals_health_payload(
            &serde_json::to_vec(&bad_blur).expect("ser bad_blur"),
            "demo",
            policy,
        )
        .expect_err("bad_blur must fail");
        assert!(
            err.contains("motion_blur_risk_permille (36) does not match"),
            "{err}"
        );

        // 7. Touch p99 parity mismatch
        let mut bad_touch = verbatim_nominal_json();
        bad_touch["worst_touch_p99_us"] = serde_json::json!(4201);
        let err = evaluate_mcu_peripherals_health_payload(
            &serde_json::to_vec(&bad_touch).expect("ser bad_touch"),
            "demo",
            policy,
        )
        .expect_err("bad_touch must fail");
        assert!(
            err.contains("worst_touch_p99_us (4201) does not match"),
            "{err}"
        );

        // 8. Absent I2C monitor with total_i2c_errors > 0
        let mut bad_absent_i2c = verbatim_nominal_json();
        bad_absent_i2c["active_monitor_mask"] = serde_json::json!(0x03);
        bad_absent_i2c["nominal_count"] = serde_json::json!(2);
        bad_absent_i2c["monitors"][2]["present"] = serde_json::json!(false);
        bad_absent_i2c["total_i2c_errors"] = serde_json::json!(2);
        let err = evaluate_mcu_peripherals_health_payload(
            &serde_json::to_vec(&bad_absent_i2c).expect("ser bad_absent_i2c"),
            "demo",
            policy,
        )
        .expect_err("bad_absent_i2c must fail");
        assert!(err.contains("total_i2c_errors must be 0"), "{err}");

        // 9. overall & worst_monitor parity + tie-breaking
        let mut bad_worst = verbatim_nominal_json();
        bad_worst["overall"] = serde_json::json!("degraded");
        bad_worst["worst_monitor"] = serde_json::json!("imu");
        bad_worst["nominal_count"] = serde_json::json!(1);
        bad_worst["degraded_count"] = serde_json::json!(2);
        bad_worst["peripherals_score_permille"] = serde_json::json!(600);
        bad_worst["monitors"][0]["verdict"] = serde_json::json!("degraded");
        bad_worst["monitors"][1]["verdict"] = serde_json::json!("degraded");
        let err = evaluate_mcu_peripherals_health_payload(
            &serde_json::to_vec(&bad_worst).expect("ser bad_worst"),
            "demo",
            policy,
        )
        .expect_err("bad_worst must fail");
        assert!(err.contains("does not match computed `touch`"), "{err}");

        // 10. All 7 policy violations
        let cases: Vec<(&str, Value, &str)> = vec![
            (
                "low-score",
                {
                    let mut v = verbatim_nominal_json();
                    v["overall"] = serde_json::json!("degraded");
                    v["worst_monitor"] = serde_json::json!("imu");
                    v["nominal_count"] = serde_json::json!(2);
                    v["degraded_count"] = serde_json::json!(1);
                    v["peripherals_score_permille"] = serde_json::json!(800);
                    v["monitors"][0]["verdict"] = serde_json::json!("degraded");
                    v
                },
                "required_peripherals_score_permille",
            ),
            (
                "active-monitors",
                {
                    let mut v = verbatim_nominal_json();
                    v["active_monitor_mask"] = serde_json::json!(0x03);
                    v["nominal_count"] = serde_json::json!(2);
                    v["monitors"][2]["present"] = serde_json::json!(false);
                    v
                },
                "required_active_monitors",
            ),
            (
                "degraded",
                {
                    let mut v = verbatim_nominal_json();
                    v["overall"] = serde_json::json!("degraded");
                    v["worst_monitor"] = serde_json::json!("touch");
                    v["nominal_count"] = serde_json::json!(2);
                    v["degraded_count"] = serde_json::json!(1);
                    v["peripherals_score_permille"] = serde_json::json!(900);
                    v["monitors"][1]["verdict"] = serde_json::json!("degraded");
                    v
                },
                "max_degraded_count",
            ),
            (
                "faulted",
                {
                    let mut v = verbatim_nominal_json();
                    v["overall"] = serde_json::json!("faulted");
                    v["worst_monitor"] = serde_json::json!("i2c");
                    v["nominal_count"] = serde_json::json!(2);
                    v["faulted_count"] = serde_json::json!(1);
                    v["peripherals_score_permille"] = serde_json::json!(550);
                    v["monitors"][2]["verdict"] = serde_json::json!("faulted");
                    v
                },
                "require_zero_faulted_count",
            ),
            (
                "blur-risk",
                {
                    let mut v = verbatim_nominal_json();
                    v["motion_blur_risk_permille"] = serde_json::json!(320);
                    v["monitors"][0]["detail"] = serde_json::json!(320);
                    v
                },
                "max_motion_blur_risk_permille",
            ),
            (
                "i2c-errors",
                {
                    let mut v = verbatim_nominal_json();
                    v["total_i2c_errors"] = serde_json::json!(3);
                    v
                },
                "max_total_i2c_errors",
            ),
            (
                "touch-p99",
                {
                    let mut v = verbatim_nominal_json();
                    v["worst_touch_p99_us"] = serde_json::json!(22_000);
                    v["monitors"][1]["detail"] = serde_json::json!(22_000);
                    v
                },
                "max_worst_touch_p99_us",
            ),
        ];

        for (tag, payload, needle) in cases {
            let rep = evaluate_mcu_peripherals_health_payload(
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

        // 11. Tampered report fails offline verification
        let good_rep = evaluate_mcu_peripherals_health_payload(
            &serde_json::to_vec(&verbatim_nominal_json()).expect("ser good"),
            "demo",
            policy,
        )
        .expect("eval good");
        let mut tampered = serde_json::to_value(&good_rep).expect("to_value");
        tampered["worst_touch_p99_us"] = serde_json::json!(99_999);
        let err = verify_mcu_peripherals_health_gate_report(
            &serde_json::to_vec(&tampered).expect("ser tampered"),
            policy,
        )
        .expect_err("tampered must fail");
        assert!(err.contains("do not match target data"), "{err}");
    }
}
