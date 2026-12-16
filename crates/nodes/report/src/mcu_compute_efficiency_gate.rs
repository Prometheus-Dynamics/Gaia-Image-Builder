//! Zero-external-tool MCU `/v1/runtime/compute-efficiency` gate + offline
//! verifier (`gaia.report.mcu-compute-efficiency-gate` and
//! `gaia.check.mcu-compute-efficiency-gate`).
//!
//! Ingests verbatim Daedalus `/v1/runtime/compute-efficiency` JSON receipts
//! (`single object`, `{ "targets": [...] }`, or `[...]`) composed from Flash
//! XIP memory-bus benchmark and dual-core barrier monitors, enforces bus-mode
//! width & clock floors (catching `dual @ 40 MHz` regressions automatically in
//! CI), score floor, monotonic `xip_stall_p99_us <= xip_stall_max_us`, per-core
//! utilization, imbalance, and barrier-wait ceilings, validates canonical
//! `primary_bottleneck_tag` values, strictly rejects any `min` / `min_*` /
//! `*_min` key, and emits deterministic JSON + Markdown reports plus a
//! fail-closed verifier receipt.

use std::collections::BTreeSet;
use std::path::Path;

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError};
use gaia_store::Store;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const REPORT_NAME: &str = "gaia.report.mcu-compute-efficiency-gate";
const CHECK_NAME: &str = "gaia.check.mcu-compute-efficiency-gate";
const RECIPE_VERSION: u32 = 1;

/// JSON schema identifier for `gaia.report.mcu-compute-efficiency-gate`.
pub const MCU_COMPUTE_EFFICIENCY_GATE_FORMAT: &str = "gaia.mcu-compute-efficiency-gate";
/// JSON schema identifier for `gaia.check.mcu-compute-efficiency-gate`.
pub const MCU_COMPUTE_EFFICIENCY_GATE_VERIFY_FORMAT: &str =
    "gaia.mcu-compute-efficiency-gate-verify";
/// Current schema version.
pub const MCU_COMPUTE_EFFICIENCY_GATE_VERSION: u32 = 1;

/// Expected verbatim endpoint path when `"endpoint"` is present in telemetry.
const EXPECTED_ENDPOINT: &str = "/v1/runtime/compute-efficiency";
/// 2-monitor mask ceiling (`0b11`: bit 0 = flash XIP, bit 1 = dual-core barrier).
const COMPUTE_EFF_MASK_ALL: u8 = 0x03;

/// Configurable policy thresholds for `gaia.report.mcu-compute-efficiency-gate`
/// and `gaia.check.mcu-compute-efficiency-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuComputeEfficiencyPolicy {
    /// When true, `overall` must be `optimal` (neither `bottlenecked` nor
    /// `saturated`). `saturated` always fails regardless of this flag.
    pub require_optimal: bool,
    /// Required floor on active monitor count per target (`0..=2`; `0` disables).
    pub required_active_monitors: u8,
    /// Required floor on `compute_efficiency_score_permille` (`0..=1000`; `0` disables).
    pub required_score_permille: u16,
    /// Required floor on physical Flash XIP bus mode (`""` disables; otherwise
    /// one of `spi|dual|quad|octal`, enforced by data-line width `1|2|4|8`).
    pub required_bus_mode: String,
    /// Required floor on `actual_flash_mhz` (`0` disables; e.g. `80` catches 40 MHz regressions).
    pub required_flash_mhz: u16,
    /// Maximum permitted worst-case `xip_stall_max_us` (`0` disables).
    pub max_xip_stall_us: u32,
    /// Maximum permitted per-core P99 utilization permille (`0..=1000`; `0` disables).
    pub max_core_util_p99_permille: u16,
    /// Maximum permitted `imbalance_max_permille` (`0..=1000`; `0` disables).
    pub max_imbalance_permille: u16,
    /// Maximum permitted `barrier_wait_p99_us` (`0` disables).
    pub max_barrier_wait_p99_us: u32,
}

impl Default for McuComputeEfficiencyPolicy {
    fn default() -> Self {
        Self {
            require_optimal: true,
            required_active_monitors: 2,
            required_score_permille: 850,
            required_bus_mode: "quad".into(),
            required_flash_mhz: 80,
            max_xip_stall_us: 500,
            max_core_util_p99_permille: 850,
            max_imbalance_permille: 250,
            max_barrier_wait_p99_us: 1000,
        }
    }
}

/// Per-target evaluated compute-efficiency receipt summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuComputeEfficiencyTargetSummary {
    pub target: String,
    pub passed: bool,
    pub overall: String,
    pub active_mask: u8,
    pub active_monitors: u8,
    pub compute_efficiency_score_permille: u16,
    pub actual_bus_mode: String,
    pub actual_bus_width_bits: u8,
    pub actual_flash_mhz: u16,
    pub theoretical_xip_peak_kb_s: u32,
    pub xip_stall_p99_us: u32,
    pub xip_stall_max_us: u32,
    pub core0_util_p99_permille: u16,
    pub core1_util_p99_permille: u16,
    pub imbalance_max_permille: u16,
    pub barrier_wait_p99_us: u32,
    pub primary_bottleneck_tag: String,
    pub violations: Vec<String>,
}

/// Deterministic `gaia.mcu-compute-efficiency-gate` v1 report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuComputeEfficiencyGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub telemetry_sha256: String,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_overall: String,
    pub floor_active_monitors: u8,
    pub floor_score_permille: u16,
    pub floor_bus_mode: String,
    pub floor_bus_width_bits: u8,
    pub floor_flash_mhz: u16,
    pub worst_xip_stall_p99_us: u32,
    pub worst_xip_stall_max_us: u32,
    pub worst_core_util_p99_permille: u16,
    pub worst_imbalance_max_permille: u16,
    pub worst_barrier_wait_p99_us: u32,
    pub primary_bottleneck_tag: String,
    pub policy: McuComputeEfficiencyPolicy,
    pub targets: Vec<McuComputeEfficiencyTargetSummary>,
    pub violations: Vec<String>,
}

/// Deterministic `gaia.mcu-compute-efficiency-gate-verify` v1 receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuComputeEfficiencyGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub verified: bool,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub target_count: usize,
    pub worst_overall: String,
    pub floor_active_monitors: u8,
    pub floor_score_permille: u16,
    pub floor_bus_mode: String,
    pub floor_flash_mhz: u16,
    pub worst_xip_stall_max_us: u32,
    pub worst_core_util_p99_permille: u16,
    pub worst_imbalance_max_permille: u16,
    pub worst_barrier_wait_p99_us: u32,
    pub primary_bottleneck_tag: String,
    pub policy: McuComputeEfficiencyPolicy,
    pub violations: Vec<String>,
}

/// Recursively refuses any JSON object key named `min`, starting with `min_`,
/// or ending with `_min` (case-insensitive).
pub fn reject_compute_efficiency_forbidden_min_keys(
    value: &Value,
    path: &str,
) -> Result<(), String> {
    match value {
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
                        "forbidden `min` telemetry key `{loc}` (only worst-case/MAX/P99/floor metrics are permitted)"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_compute_efficiency_forbidden_min_keys(v, &child)?;
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                reject_compute_efficiency_forbidden_min_keys(item, &format!("{path}[{i}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn verdict_rank(v: &str) -> Option<u8> {
    match v {
        "optimal" => Some(0),
        "bottlenecked" => Some(1),
        "saturated" => Some(2),
        _ => None,
    }
}

fn bus_mode_width(mode: &str) -> Option<u8> {
    match mode {
        "spi" => Some(1),
        "dual" => Some(2),
        "quad" => Some(4),
        "octal" => Some(8),
        _ => None,
    }
}

fn bottleneck_rank(tag: &str) -> Option<u8> {
    match tag {
        "none" => Some(0),
        "core_imb" => Some(1),
        "barrier" => Some(2),
        "xip_bw" => Some(3),
        "xip_bus" => Some(4),
        "core_sat" => Some(5),
        _ => None,
    }
}

fn validate_policy(policy: &McuComputeEfficiencyPolicy) -> Result<(), String> {
    if policy.required_active_monitors > 2 {
        return Err(format!(
            "policy required_active_monitors {} exceeds 2",
            policy.required_active_monitors
        ));
    }
    if policy.required_score_permille > 1000 {
        return Err(format!(
            "policy required_score_permille {} exceeds 1000",
            policy.required_score_permille
        ));
    }
    if !policy.required_bus_mode.is_empty() && bus_mode_width(&policy.required_bus_mode).is_none() {
        return Err(format!(
            "policy required_bus_mode `{}` must be empty or one of spi|dual|quad|octal",
            policy.required_bus_mode
        ));
    }
    if policy.max_core_util_p99_permille > 1000 {
        return Err(format!(
            "policy max_core_util_p99_permille {} exceeds 1000",
            policy.max_core_util_p99_permille
        ));
    }
    if policy.max_imbalance_permille > 1000 {
        return Err(format!(
            "policy max_imbalance_permille {} exceeds 1000",
            policy.max_imbalance_permille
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

fn req_u16(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u16, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-integer `{key}`"))?;
    u16::try_from(raw).map_err(|_| format!("{ctx}: `{key}` value {raw} out of u16 range"))
}

fn req_permille(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u16, String> {
    let v = req_u16(obj, key, ctx)?;
    if v > 1000 {
        return Err(format!("{ctx}: `{key}` value {v} exceeds 1000 permille"));
    }
    Ok(v)
}

fn req_u32(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u32, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-integer `{key}`"))?;
    u32::try_from(raw).map_err(|_| format!("{ctx}: `{key}` value {raw} out of u32 range"))
}

fn req_mask2(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u8, String> {
    let val = obj
        .get(key)
        .ok_or_else(|| format!("{ctx}: missing `{key}`"))?;
    let raw = if let Some(n) = val.as_u64() {
        n
    } else if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if let Some(hex) = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
        {
            u64::from_str_radix(hex, 16).map_err(|_| format!("{ctx}: invalid hex `{key}` `{s}`"))?
        } else {
            trimmed
                .parse::<u64>()
                .map_err(|_| format!("{ctx}: invalid integer `{key}` `{s}`"))?
        }
    } else {
        return Err(format!("{ctx}: `{key}` must be an integer or hex string"));
    };
    if raw > u64::from(COMPUTE_EFF_MASK_ALL) {
        return Err(format!(
            "{ctx}: `{key}` 0x{raw:x} exceeds 2-monitor range 0x03"
        ));
    }
    Ok(raw as u8)
}

fn parse_target_name(
    obj: &serde_json::Map<String, Value>,
    fallback: &str,
) -> Result<String, String> {
    for key in ["target", "node_id", "name", "id"] {
        if let Some(v) = obj.get(key) {
            let s = v
                .as_str()
                .ok_or_else(|| format!("target identifier `{key}` must be a string"))?
                .trim();
            if s.is_empty() {
                return Err(format!("target identifier `{key}` must be non-empty"));
            }
            return Ok(s.to_string());
        }
    }
    Ok(fallback.to_string())
}

fn parse_bottleneck_tag(obj: &serde_json::Map<String, Value>, ctx: &str) -> Result<String, String> {
    let raw = if let Some(v) = obj.get("primary_bottleneck_tag") {
        v.as_str()
            .ok_or_else(|| format!("{ctx}: `primary_bottleneck_tag` must be a string"))?
    } else if let Some(v) = obj.get("primary_bottleneck") {
        v.as_str()
            .ok_or_else(|| format!("{ctx}: `primary_bottleneck` must be a string"))?
    } else {
        return Err(format!(
            "{ctx}: missing `primary_bottleneck_tag` (or `primary_bottleneck`)"
        ));
    };
    if bottleneck_rank(raw).is_none() {
        return Err(format!(
            "{ctx}: invalid `primary_bottleneck_tag` `{raw}` (expected none|xip_bus|xip_bw|core_imb|core_sat|barrier)"
        ));
    }
    Ok(raw.to_string())
}

fn evaluate_one_target(
    obj: &serde_json::Map<String, Value>,
    fallback_name: &str,
    policy: &McuComputeEfficiencyPolicy,
) -> Result<McuComputeEfficiencyTargetSummary, String> {
    let target = parse_target_name(obj, fallback_name)?;
    let ctx = format!("target `{target}`");

    if let Some(ep_val) = obj.get("endpoint") {
        let ep = ep_val
            .as_str()
            .ok_or_else(|| format!("{ctx}: `endpoint` must be a string"))?;
        if ep != EXPECTED_ENDPOINT {
            return Err(format!(
                "{ctx}: unexpected `endpoint` `{ep}` (expected `{EXPECTED_ENDPOINT}`)"
            ));
        }
    }

    let overall = req_str(obj, "overall", &ctx)?.to_string();
    if verdict_rank(&overall).is_none() {
        return Err(format!(
            "{ctx}: invalid `overall` verdict `{overall}` (expected optimal|bottlenecked|saturated)"
        ));
    }
    let active_mask = req_mask2(obj, "active_mask", &ctx)?;
    let active_monitors = active_mask.count_ones() as u8;
    let compute_efficiency_score_permille =
        req_permille(obj, "compute_efficiency_score_permille", &ctx)?;
    let actual_bus_mode = req_str(obj, "actual_bus_mode", &ctx)?.to_string();
    let actual_bus_width_bits = bus_mode_width(&actual_bus_mode).ok_or_else(|| {
        format!(
            "{ctx}: invalid `actual_bus_mode` `{actual_bus_mode}` (expected spi|dual|quad|octal)"
        )
    })?;
    let actual_flash_mhz = req_u16(obj, "actual_flash_mhz", &ctx)?;
    let theoretical_xip_peak_kb_s =
        u32::from(actual_bus_width_bits) * u32::from(actual_flash_mhz) * 125;

    let xip_stall_p99_us = req_u32(obj, "xip_stall_p99_us", &ctx)?;
    let xip_stall_max_us = req_u32(obj, "xip_stall_max_us", &ctx)?;
    if xip_stall_p99_us > xip_stall_max_us {
        return Err(format!(
            "{ctx}: non-monotonic XIP stall timings: xip_stall_p99_us({xip_stall_p99_us}) > xip_stall_max_us({xip_stall_max_us})"
        ));
    }

    let core0_util_p99_permille = req_permille(obj, "core0_util_p99_permille", &ctx)?;
    let core1_util_p99_permille = req_permille(obj, "core1_util_p99_permille", &ctx)?;
    let imbalance_max_permille = req_permille(obj, "imbalance_max_permille", &ctx)?;
    let barrier_wait_p99_us = req_u32(obj, "barrier_wait_p99_us", &ctx)?;
    let primary_bottleneck_tag = parse_bottleneck_tag(obj, &ctx)?;

    // Policy evaluation (fail-closed).
    let mut violations = Vec::new();
    if overall == "saturated" {
        violations.push(format!(
            "{ctx}: overall verdict is `saturated` (primary_bottleneck=`{primary_bottleneck_tag}`)"
        ));
    } else if policy.require_optimal && overall != "optimal" {
        violations.push(format!(
            "{ctx}: require_optimal violated (overall=`{overall}`, expected `optimal`, bottleneck=`{primary_bottleneck_tag}`)"
        ));
    }
    if policy.required_active_monitors > 0 && active_monitors < policy.required_active_monitors {
        violations.push(format!(
            "{ctx}: active_monitors {active_monitors} (mask 0x{active_mask:02x}) < required_active_monitors {}",
            policy.required_active_monitors
        ));
    }
    if policy.required_score_permille > 0
        && compute_efficiency_score_permille < policy.required_score_permille
    {
        violations.push(format!(
            "{ctx}: compute_efficiency_score_permille {compute_efficiency_score_permille} < required_score_permille {}",
            policy.required_score_permille
        ));
    }
    if !policy.required_bus_mode.is_empty() {
        let req_width = bus_mode_width(&policy.required_bus_mode).unwrap_or(4);
        if actual_bus_width_bits < req_width {
            violations.push(format!(
                "{ctx}: actual_bus_mode `{actual_bus_mode}` ({actual_bus_width_bits}-bit) below required_bus_mode `{}` ({req_width}-bit)",
                policy.required_bus_mode
            ));
        }
    }
    if policy.required_flash_mhz > 0 && actual_flash_mhz < policy.required_flash_mhz {
        violations.push(format!(
            "{ctx}: actual_flash_mhz {actual_flash_mhz} MHz < required_flash_mhz {} MHz",
            policy.required_flash_mhz
        ));
    }
    if policy.max_xip_stall_us > 0 && xip_stall_max_us > policy.max_xip_stall_us {
        violations.push(format!(
            "{ctx}: xip_stall_max_us {xip_stall_max_us} > max_xip_stall_us {}",
            policy.max_xip_stall_us
        ));
    }
    if policy.max_core_util_p99_permille > 0 {
        let peak_core = core0_util_p99_permille.max(core1_util_p99_permille);
        if peak_core > policy.max_core_util_p99_permille {
            violations.push(format!(
                "{ctx}: core utilization p99 (c0={core0_util_p99_permille}, c1={core1_util_p99_permille}) > max_core_util_p99_permille {}",
                policy.max_core_util_p99_permille
            ));
        }
    }
    if policy.max_imbalance_permille > 0 && imbalance_max_permille > policy.max_imbalance_permille {
        violations.push(format!(
            "{ctx}: imbalance_max_permille {imbalance_max_permille} > max_imbalance_permille {}",
            policy.max_imbalance_permille
        ));
    }
    if policy.max_barrier_wait_p99_us > 0 && barrier_wait_p99_us > policy.max_barrier_wait_p99_us {
        violations.push(format!(
            "{ctx}: barrier_wait_p99_us {barrier_wait_p99_us} > max_barrier_wait_p99_us {}",
            policy.max_barrier_wait_p99_us
        ));
    }

    Ok(McuComputeEfficiencyTargetSummary {
        target,
        passed: violations.is_empty(),
        overall,
        active_mask,
        active_monitors,
        compute_efficiency_score_permille,
        actual_bus_mode,
        actual_bus_width_bits,
        actual_flash_mhz,
        theoretical_xip_peak_kb_s,
        xip_stall_p99_us,
        xip_stall_max_us,
        core0_util_p99_permille,
        core1_util_p99_permille,
        imbalance_max_permille,
        barrier_wait_p99_us,
        primary_bottleneck_tag,
        violations,
    })
}

/// Evaluates raw `/v1/runtime/compute-efficiency` JSON bytes (`single object`,
/// `{ "targets": [...] }`, or `[...]`) against `policy`.
pub fn evaluate_mcu_compute_efficiency_payload(
    product: &str,
    raw: &[u8],
    policy: McuComputeEfficiencyPolicy,
) -> Result<McuComputeEfficiencyGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("product must be non-empty".into());
    }
    validate_policy(&policy)?;

    let root: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing compute efficiency receipt JSON: {e}"))?;
    reject_compute_efficiency_forbidden_min_keys(&root, "")?;

    let mut targets = Vec::new();
    match &root {
        Value::Object(map) => {
            if let Some(arr_val) = map.get("targets") {
                let arr = arr_val
                    .as_array()
                    .ok_or_else(|| "`targets` must be a JSON array".to_string())?;
                if arr.is_empty() {
                    return Err("`targets` array must be non-empty".into());
                }
                for (idx, item) in arr.iter().enumerate() {
                    let obj = item
                        .as_object()
                        .ok_or_else(|| format!("targets[{idx}] must be a JSON object"))?;
                    targets.push(evaluate_one_target(obj, &format!("target-{idx}"), &policy)?);
                }
            } else {
                targets.push(evaluate_one_target(map, "default", &policy)?);
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                return Err("compute efficiency receipt JSON array must be non-empty".into());
            }
            for (idx, item) in arr.iter().enumerate() {
                let obj = item
                    .as_object()
                    .ok_or_else(|| format!("entry[{idx}] must be a JSON object"))?;
                targets.push(evaluate_one_target(obj, &format!("target-{idx}"), &policy)?);
            }
        }
        _ => {
            return Err(
                "compute efficiency receipt JSON must be an object, `{ targets: [...] }`, or array"
                    .into(),
            );
        }
    }

    let mut seen_names = BTreeSet::new();
    for t in &targets {
        if !seen_names.insert(t.target.clone()) {
            return Err(format!(
                "duplicate compute efficiency target `{}`",
                t.target
            ));
        }
    }
    targets.sort_by(|a, b| a.target.cmp(&b.target));

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_overall = "optimal".to_string();
    let mut worst_overall_rank = 0u8;
    let mut floor_active_monitors = u8::MAX;
    let mut floor_score_permille = u16::MAX;
    let mut floor_bus_mode = "octal".to_string();
    let mut floor_bus_width_bits = u8::MAX;
    let mut floor_flash_mhz = u16::MAX;
    let mut worst_xip_stall_p99_us = 0u32;
    let mut worst_xip_stall_max_us = 0u32;
    let mut worst_core_util_p99_permille = 0u16;
    let mut worst_imbalance_max_permille = 0u16;
    let mut worst_barrier_wait_p99_us = 0u32;
    let mut primary_bottleneck_tag = "none".to_string();
    let mut worst_bn_rank = 0u8;
    let mut violations = Vec::new();

    for t in &targets {
        if t.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            violations.extend(t.violations.iter().cloned());
        }
        let ov_rank = verdict_rank(&t.overall).unwrap_or(2);
        if ov_rank > worst_overall_rank {
            worst_overall_rank = ov_rank;
            worst_overall = t.overall.clone();
        }
        floor_active_monitors = floor_active_monitors.min(t.active_monitors);
        floor_score_permille = floor_score_permille.min(t.compute_efficiency_score_permille);
        if t.actual_bus_width_bits < floor_bus_width_bits {
            floor_bus_width_bits = t.actual_bus_width_bits;
            floor_bus_mode = t.actual_bus_mode.clone();
        }
        floor_flash_mhz = floor_flash_mhz.min(t.actual_flash_mhz);
        worst_xip_stall_p99_us = worst_xip_stall_p99_us.max(t.xip_stall_p99_us);
        worst_xip_stall_max_us = worst_xip_stall_max_us.max(t.xip_stall_max_us);
        worst_core_util_p99_permille = worst_core_util_p99_permille
            .max(t.core0_util_p99_permille)
            .max(t.core1_util_p99_permille);
        worst_imbalance_max_permille = worst_imbalance_max_permille.max(t.imbalance_max_permille);
        worst_barrier_wait_p99_us = worst_barrier_wait_p99_us.max(t.barrier_wait_p99_us);
        let bn_rank = bottleneck_rank(&t.primary_bottleneck_tag).unwrap_or(5);
        if bn_rank > worst_bn_rank {
            worst_bn_rank = bn_rank;
            primary_bottleneck_tag = t.primary_bottleneck_tag.clone();
        }
    }

    let telemetry_sha256 = Digest::of_bytes(raw).hex();
    Ok(McuComputeEfficiencyGateReport {
        format: MCU_COMPUTE_EFFICIENCY_GATE_FORMAT.into(),
        version: MCU_COMPUTE_EFFICIENCY_GATE_VERSION,
        product: product.to_string(),
        passed: failed_targets == 0,
        telemetry_sha256,
        target_count: targets.len(),
        passed_targets,
        failed_targets,
        worst_overall,
        floor_active_monitors,
        floor_score_permille,
        floor_bus_mode,
        floor_bus_width_bits,
        floor_flash_mhz,
        worst_xip_stall_p99_us,
        worst_xip_stall_max_us,
        worst_core_util_p99_permille,
        worst_imbalance_max_permille,
        worst_barrier_wait_p99_us,
        primary_bottleneck_tag,
        policy,
        targets,
        violations,
    })
}

/// Renders a deterministic Markdown summary for a compute-efficiency gate
/// report (strictly omitting any `min` metric).
pub fn render_mcu_compute_efficiency_markdown(report: &McuComputeEfficiencyGateReport) -> String {
    let mut md = String::new();
    md.push_str(&format!(
        "# MCU Compute Efficiency Receipt Gate — `{}`\n\n",
        report.product
    ));
    md.push_str(&format!(
        "- **Status**: `{}` ({}/{} targets passed)\n",
        if report.passed { "PASS" } else { "FAIL" },
        report.passed_targets,
        report.target_count
    ));
    md.push_str(&format!(
        "- **Worst Overall**: `{}` (primary bottleneck: `{}`)\n",
        report.worst_overall, report.primary_bottleneck_tag
    ));
    md.push_str(&format!(
        "- **Efficiency Score Floor**: `{:.1}%` (`{}` permille; required `>= {:.1}%`)\n",
        f64::from(report.floor_score_permille) / 10.0,
        report.floor_score_permille,
        f64::from(report.policy.required_score_permille) / 10.0
    ));
    md.push_str(&format!(
        "- **Flash XIP Bus Floor**: `{} @ {} MHz` ({}-bit; required `{} @ >= {} MHz`)\n",
        report.floor_bus_mode,
        report.floor_flash_mhz,
        report.floor_bus_width_bits,
        if report.policy.required_bus_mode.is_empty() {
            "any"
        } else {
            report.policy.required_bus_mode.as_str()
        },
        report.policy.required_flash_mhz
    ));
    md.push_str(&format!(
        "- **XIP Stall Latency**: P99 `{} us`, MAX `{} us` (cap `<= {} us`)\n",
        report.worst_xip_stall_p99_us,
        report.worst_xip_stall_max_us,
        report.policy.max_xip_stall_us
    ));
    md.push_str(&format!(
        "- **Dual-Core Utilization / Imbalance / Barrier**: peak core P99 `{:.1}%` (cap `<= {:.1}%`), imbalance MAX `{:.1}%` (cap `<= {:.1}%`), barrier P99 `{} us` (cap `<= {} us`)\n",
        f64::from(report.worst_core_util_p99_permille) / 10.0,
        f64::from(report.policy.max_core_util_p99_permille) / 10.0,
        f64::from(report.worst_imbalance_max_permille) / 10.0,
        f64::from(report.policy.max_imbalance_permille) / 10.0,
        report.worst_barrier_wait_p99_us,
        report.policy.max_barrier_wait_p99_us
    ));
    md.push_str(&format!(
        "- **Active Monitors**: floor `{}/2` (required `>= {}/2`)\n",
        report.floor_active_monitors, report.policy.required_active_monitors
    ));
    md.push_str(&format!(
        "- **Telemetry SHA-256**: `{}`\n\n",
        report.telemetry_sha256
    ));
    md.push_str(
        "| Target | Status | Overall | Score | Bus @ MHz | Peak (kB/s) | XIP Stall P99/MAX (us) | Core0/Core1 P99 | Imbalance MAX | Barrier P99 (us) | Bottleneck |\n",
    );
    md.push_str("| --- | --- | --- | ---: | --- | ---: | --- | --- | ---: | ---: | --- |\n");
    for t in &report.targets {
        md.push_str(&format!(
            "| `{}` | {} | `{}` | {:.1}% | `{} @ {} MHz` | {} | {}/{} | {:.1}%/{:.1}% | {:.1}% | {} | `{}` |\n",
            t.target,
            if t.passed { "PASS" } else { "FAIL" },
            t.overall,
            f64::from(t.compute_efficiency_score_permille) / 10.0,
            t.actual_bus_mode,
            t.actual_flash_mhz,
            t.theoretical_xip_peak_kb_s,
            t.xip_stall_p99_us,
            t.xip_stall_max_us,
            f64::from(t.core0_util_p99_permille) / 10.0,
            f64::from(t.core1_util_p99_permille) / 10.0,
            f64::from(t.imbalance_max_permille) / 10.0,
            t.barrier_wait_p99_us,
            t.primary_bottleneck_tag
        ));
    }
    if !report.violations.is_empty() {
        md.push_str("\n## Violations\n\n");
        for v in &report.violations {
            md.push_str(&format!("- {v}\n"));
        }
    }
    md
}

/// Independently verifies a serialized `gaia.mcu-compute-efficiency-gate` v1
/// report against `policy`, catching tampering, bus/timing/score/tag/mask
/// inconsistency, forbidden `min` keys, or policy violations.
pub fn verify_mcu_compute_efficiency_gate_report(
    raw: &[u8],
    policy: McuComputeEfficiencyPolicy,
) -> Result<McuComputeEfficiencyGateVerifyReceipt, String> {
    validate_policy(&policy)?;
    let root: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing compute efficiency gate report JSON: {e}"))?;
    reject_compute_efficiency_forbidden_min_keys(&root, "")?;

    let report: McuComputeEfficiencyGateReport = serde_json::from_value(root)
        .map_err(|e| format!("decoding compute efficiency gate report: {e}"))?;
    if report.format != MCU_COMPUTE_EFFICIENCY_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_COMPUTE_EFFICIENCY_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_COMPUTE_EFFICIENCY_GATE_VERSION {
        return Err(format!(
            "unsupported report version {} (expected {MCU_COMPUTE_EFFICIENCY_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("report `product` must be non-empty".into());
    }
    if report.telemetry_sha256.len() != 64
        || !report
            .telemetry_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    {
        return Err("report `telemetry_sha256` must be 64 hex chars".into());
    }
    if report.targets.is_empty() || report.target_count != report.targets.len() {
        return Err(format!(
            "report target_count {} does not match targets.len() {}",
            report.target_count,
            report.targets.len()
        ));
    }

    let mut seen_names = BTreeSet::new();
    let mut prev_name: Option<&str> = None;
    let mut calc_passed = 0usize;
    let mut calc_failed = 0usize;
    let mut calc_worst_overall = "optimal".to_string();
    let mut calc_worst_overall_rank = 0u8;
    let mut calc_floor_active = u8::MAX;
    let mut calc_floor_score = u16::MAX;
    let mut calc_floor_bus_mode = "octal".to_string();
    let mut calc_floor_bus_width = u8::MAX;
    let mut calc_floor_flash_mhz = u16::MAX;
    let mut calc_worst_stall_p99 = 0u32;
    let mut calc_worst_stall_max = 0u32;
    let mut calc_worst_core_p99 = 0u16;
    let mut calc_worst_imbalance = 0u16;
    let mut calc_worst_barrier = 0u32;
    let mut calc_primary_bn = "none".to_string();
    let mut calc_bn_rank = 0u8;
    let mut policy_violations = Vec::new();

    for t in &report.targets {
        if !seen_names.insert(t.target.as_str()) {
            return Err(format!("duplicate target `{}` in report", t.target));
        }
        if let Some(prev) = prev_name
            && t.target.as_str() < prev
        {
            return Err(format!(
                "targets are not sorted canonically (`{}` after `{prev}`)",
                t.target
            ));
        }
        prev_name = Some(t.target.as_str());

        let ctx = format!("target `{}`", t.target);
        let ov_rank = verdict_rank(&t.overall)
            .ok_or_else(|| format!("{ctx}: invalid overall `{}`", t.overall))?;
        let width = bus_mode_width(&t.actual_bus_mode)
            .ok_or_else(|| format!("{ctx}: invalid actual_bus_mode `{}`", t.actual_bus_mode))?;
        if t.actual_bus_width_bits != width {
            return Err(format!(
                "{ctx}: actual_bus_width_bits {} != width(`{}`)={width}",
                t.actual_bus_width_bits, t.actual_bus_mode
            ));
        }
        let expected_peak = u32::from(width) * u32::from(t.actual_flash_mhz) * 125;
        if t.theoretical_xip_peak_kb_s != expected_peak {
            return Err(format!(
                "{ctx}: theoretical_xip_peak_kb_s {} != expected {expected_peak}",
                t.theoretical_xip_peak_kb_s
            ));
        }
        if t.active_mask > COMPUTE_EFF_MASK_ALL {
            return Err(format!(
                "{ctx}: active_mask 0x{:02x} exceeds 0x03",
                t.active_mask
            ));
        }
        if t.active_monitors != t.active_mask.count_ones() as u8 {
            return Err(format!(
                "{ctx}: active_monitors {} != popcount(0x{:02x})",
                t.active_monitors, t.active_mask
            ));
        }
        if t.compute_efficiency_score_permille > 1000
            || t.core0_util_p99_permille > 1000
            || t.core1_util_p99_permille > 1000
            || t.imbalance_max_permille > 1000
        {
            return Err(format!("{ctx}: permille field exceeds 1000"));
        }
        if t.xip_stall_p99_us > t.xip_stall_max_us {
            return Err(format!(
                "{ctx}: non-monotonic XIP stall timings {} > {}",
                t.xip_stall_p99_us, t.xip_stall_max_us
            ));
        }
        let bn_rank = bottleneck_rank(&t.primary_bottleneck_tag).ok_or_else(|| {
            format!(
                "{ctx}: invalid primary_bottleneck_tag `{}`",
                t.primary_bottleneck_tag
            )
        })?;

        if t.passed {
            calc_passed += 1;
        } else {
            calc_failed += 1;
        }
        if ov_rank > calc_worst_overall_rank {
            calc_worst_overall_rank = ov_rank;
            calc_worst_overall = t.overall.clone();
        }
        calc_floor_active = calc_floor_active.min(t.active_monitors);
        calc_floor_score = calc_floor_score.min(t.compute_efficiency_score_permille);
        if width < calc_floor_bus_width {
            calc_floor_bus_width = width;
            calc_floor_bus_mode = t.actual_bus_mode.clone();
        }
        calc_floor_flash_mhz = calc_floor_flash_mhz.min(t.actual_flash_mhz);
        calc_worst_stall_p99 = calc_worst_stall_p99.max(t.xip_stall_p99_us);
        calc_worst_stall_max = calc_worst_stall_max.max(t.xip_stall_max_us);
        calc_worst_core_p99 = calc_worst_core_p99
            .max(t.core0_util_p99_permille)
            .max(t.core1_util_p99_permille);
        calc_worst_imbalance = calc_worst_imbalance.max(t.imbalance_max_permille);
        calc_worst_barrier = calc_worst_barrier.max(t.barrier_wait_p99_us);
        if bn_rank > calc_bn_rank {
            calc_bn_rank = bn_rank;
            calc_primary_bn = t.primary_bottleneck_tag.clone();
        }

        // Independently enforce verifier's policy.
        if t.overall == "saturated" {
            policy_violations.push(format!("{ctx}: overall verdict is `saturated`"));
        } else if policy.require_optimal && t.overall != "optimal" {
            policy_violations.push(format!(
                "{ctx}: require_optimal violated (overall=`{}`)",
                t.overall
            ));
        }
        if policy.required_active_monitors > 0
            && t.active_monitors < policy.required_active_monitors
        {
            policy_violations.push(format!(
                "{ctx}: active_monitors {} < required_active_monitors {}",
                t.active_monitors, policy.required_active_monitors
            ));
        }
        if policy.required_score_permille > 0
            && t.compute_efficiency_score_permille < policy.required_score_permille
        {
            policy_violations.push(format!(
                "{ctx}: compute_efficiency_score_permille {} < required_score_permille {}",
                t.compute_efficiency_score_permille, policy.required_score_permille
            ));
        }
        if !policy.required_bus_mode.is_empty() {
            let req_width = bus_mode_width(&policy.required_bus_mode).unwrap_or(4);
            if width < req_width {
                policy_violations.push(format!(
                    "{ctx}: actual_bus_mode `{}` below required_bus_mode `{}`",
                    t.actual_bus_mode, policy.required_bus_mode
                ));
            }
        }
        if policy.required_flash_mhz > 0 && t.actual_flash_mhz < policy.required_flash_mhz {
            policy_violations.push(format!(
                "{ctx}: actual_flash_mhz {} < required_flash_mhz {}",
                t.actual_flash_mhz, policy.required_flash_mhz
            ));
        }
        if policy.max_xip_stall_us > 0 && t.xip_stall_max_us > policy.max_xip_stall_us {
            policy_violations.push(format!(
                "{ctx}: xip_stall_max_us {} > max_xip_stall_us {}",
                t.xip_stall_max_us, policy.max_xip_stall_us
            ));
        }
        if policy.max_core_util_p99_permille > 0 {
            let peak = t.core0_util_p99_permille.max(t.core1_util_p99_permille);
            if peak > policy.max_core_util_p99_permille {
                policy_violations.push(format!(
                    "{ctx}: peak core util p99 {peak} > max_core_util_p99_permille {}",
                    policy.max_core_util_p99_permille
                ));
            }
        }
        if policy.max_imbalance_permille > 0
            && t.imbalance_max_permille > policy.max_imbalance_permille
        {
            policy_violations.push(format!(
                "{ctx}: imbalance_max_permille {} > max_imbalance_permille {}",
                t.imbalance_max_permille, policy.max_imbalance_permille
            ));
        }
        if policy.max_barrier_wait_p99_us > 0
            && t.barrier_wait_p99_us > policy.max_barrier_wait_p99_us
        {
            policy_violations.push(format!(
                "{ctx}: barrier_wait_p99_us {} > max_barrier_wait_p99_us {}",
                t.barrier_wait_p99_us, policy.max_barrier_wait_p99_us
            ));
        }
    }

    if report.passed_targets != calc_passed
        || report.failed_targets != calc_failed
        || report.passed != (calc_failed == 0)
        || report.worst_overall != calc_worst_overall
        || report.floor_active_monitors != calc_floor_active
        || report.floor_score_permille != calc_floor_score
        || report.floor_bus_mode != calc_floor_bus_mode
        || report.floor_bus_width_bits != calc_floor_bus_width
        || report.floor_flash_mhz != calc_floor_flash_mhz
        || report.worst_xip_stall_p99_us != calc_worst_stall_p99
        || report.worst_xip_stall_max_us != calc_worst_stall_max
        || report.worst_core_util_p99_permille != calc_worst_core_p99
        || report.worst_imbalance_max_permille != calc_worst_imbalance
        || report.worst_barrier_wait_p99_us != calc_worst_barrier
        || report.primary_bottleneck_tag != calc_primary_bn
    {
        return Err(
            "report rollups do not match recomputed target metrics (tamper detected)".into(),
        );
    }

    if !report.passed {
        return Err(format!(
            "compute efficiency gate report did not pass: {}",
            report.violations.join("; ")
        ));
    }
    if !policy_violations.is_empty() {
        return Err(format!(
            "compute efficiency gate report violates verifier policy: {}",
            policy_violations.join("; ")
        ));
    }

    Ok(McuComputeEfficiencyGateVerifyReceipt {
        format: MCU_COMPUTE_EFFICIENCY_GATE_VERIFY_FORMAT.into(),
        version: MCU_COMPUTE_EFFICIENCY_GATE_VERSION,
        product: report.product,
        verified: true,
        report_sha256: Digest::of_bytes(raw).hex(),
        telemetry_sha256: report.telemetry_sha256,
        target_count: report.target_count,
        worst_overall: calc_worst_overall,
        floor_active_monitors: calc_floor_active,
        floor_score_permille: calc_floor_score,
        floor_bus_mode: calc_floor_bus_mode,
        floor_flash_mhz: calc_floor_flash_mhz,
        worst_xip_stall_max_us: calc_worst_stall_max,
        worst_core_util_p99_permille: calc_worst_core_p99,
        worst_imbalance_max_permille: calc_worst_imbalance,
        worst_barrier_wait_p99_us: calc_worst_barrier,
        primary_bottleneck_tag: calc_primary_bn,
        policy,
        violations: Vec::new(),
    })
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
    require_optimal: bool,
    required_active_monitors: i64,
    required_score_permille: i64,
    required_bus_mode: &str,
    required_flash_mhz: i64,
    max_xip_stall_us: i64,
    max_core_util_p99_permille: i64,
    max_imbalance_permille: i64,
    max_barrier_wait_p99_us: i64,
) -> Result<McuComputeEfficiencyPolicy, String> {
    let policy = McuComputeEfficiencyPolicy {
        require_optimal,
        required_active_monitors: u8::try_from(required_active_monitors)
            .map_err(|_| format!("invalid required_active_monitors {required_active_monitors}"))?,
        required_score_permille: u16::try_from(required_score_permille)
            .map_err(|_| format!("invalid required_score_permille {required_score_permille}"))?,
        required_bus_mode: required_bus_mode.trim().to_ascii_lowercase(),
        required_flash_mhz: u16::try_from(required_flash_mhz)
            .map_err(|_| format!("invalid required_flash_mhz {required_flash_mhz}"))?,
        max_xip_stall_us: u32::try_from(max_xip_stall_us)
            .map_err(|_| format!("invalid max_xip_stall_us {max_xip_stall_us}"))?,
        max_core_util_p99_permille: u16::try_from(max_core_util_p99_permille).map_err(|_| {
            format!("invalid max_core_util_p99_permille {max_core_util_p99_permille}")
        })?,
        max_imbalance_permille: u16::try_from(max_imbalance_permille)
            .map_err(|_| format!("invalid max_imbalance_permille {max_imbalance_permille}"))?,
        max_barrier_wait_p99_us: u32::try_from(max_barrier_wait_p99_us)
            .map_err(|_| format!("invalid max_barrier_wait_p99_us {max_barrier_wait_p99_us}"))?,
    };
    validate_policy(&policy)?;
    Ok(policy)
}

/// Evaluates an MCU `/v1/runtime/compute-efficiency` artifact against
/// configurable Flash XIP bus/clock, stall, dual-core utilization/imbalance,
/// and barrier-wait policies and emits deterministic JSON + Markdown reports.
#[node(
    id = "gaia.report.mcu-compute-efficiency-gate",
    inputs(
        store,
        product,
        compute_efficiency,
        require_optimal,
        required_active_monitors,
        required_score_permille,
        required_bus_mode,
        required_flash_mhz,
        max_xip_stall_us,
        max_core_util_p99_permille,
        max_imbalance_permille,
        max_barrier_wait_p99_us,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_compute_efficiency_gate(
    store: &str,
    product: &str,
    compute_efficiency: Artifact,
    require_optimal: bool,
    required_active_monitors: i64,
    required_score_permille: i64,
    required_bus_mode: &str,
    required_flash_mhz: i64,
    max_xip_stall_us: i64,
    max_core_util_p99_permille: i64,
    max_imbalance_permille: i64,
    max_barrier_wait_p99_us: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);
    let product = product.trim();
    if product.is_empty() {
        return Err(fail("`product` must be non-empty".into()));
    }
    let (tel_obj, tel_path) =
        resolve_artifact_file(&store, &compute_efficiency, "compute_efficiency").map_err(fail)?;
    let policy = parse_policy_inputs(
        require_optimal,
        required_active_monitors,
        required_score_permille,
        required_bus_mode,
        required_flash_mhz,
        max_xip_stall_us,
        max_core_util_p99_permille,
        max_imbalance_permille,
        max_barrier_wait_p99_us,
    )
    .map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("compute_efficiency", tel_obj.digest)
        .config("product", product)
        .config("require_optimal", policy.require_optimal.to_string())
        .config(
            "required_active_monitors",
            policy.required_active_monitors.to_string(),
        )
        .config(
            "required_score_permille",
            policy.required_score_permille.to_string(),
        )
        .config("required_bus_mode", &policy.required_bus_mode)
        .config("required_flash_mhz", policy.required_flash_mhz.to_string())
        .config("max_xip_stall_us", policy.max_xip_stall_us.to_string())
        .config(
            "max_core_util_p99_permille",
            policy.max_core_util_p99_permille.to_string(),
        )
        .config(
            "max_imbalance_permille",
            policy.max_imbalance_permille.to_string(),
        )
        .config(
            "max_barrier_wait_p99_us",
            policy.max_barrier_wait_p99_us.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new("compute-efficiency-gate.json")),
            ("summary", Path::new("compute-efficiency-gate.md")),
        ],
        |work| {
            let raw = std::fs::read(&tel_path)
                .map_err(|e| fail(format!("reading compute_efficiency artifact: {e}")))?;
            let report =
                evaluate_mcu_compute_efficiency_payload(product, &raw, policy).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "MCU compute efficiency receipt gate failed for `{product}`: {}",
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing compute-efficiency-gate.json: {e}")))?;
            let md = render_mcu_compute_efficiency_markdown(&report);
            std::fs::write(work.dir().join("compute-efficiency-gate.json"), json)
                .map_err(|e| fail(format!("writing compute-efficiency-gate.json: {e}")))?;
            std::fs::write(work.dir().join("compute-efficiency-gate.md"), md)
                .map_err(|e| fail(format!("writing compute-efficiency-gate.md: {e}")))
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

/// Offline fail-closed verifier node for `gaia.mcu-compute-efficiency-gate`
/// reports; emits a `gaia.mcu-compute-efficiency-gate-verify` v1 receipt.
#[node(
    id = "gaia.check.mcu-compute-efficiency-gate",
    inputs(
        store,
        report,
        require_optimal,
        required_active_monitors,
        required_score_permille,
        required_bus_mode,
        required_flash_mhz,
        max_xip_stall_us,
        max_core_util_p99_permille,
        max_imbalance_permille,
        max_barrier_wait_p99_us
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_compute_efficiency_gate(
    store: &str,
    report: Artifact,
    require_optimal: bool,
    required_active_monitors: i64,
    required_score_permille: i64,
    required_bus_mode: &str,
    required_flash_mhz: i64,
    max_xip_stall_us: i64,
    max_core_util_p99_permille: i64,
    max_imbalance_permille: i64,
    max_barrier_wait_p99_us: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;
    let policy = parse_policy_inputs(
        require_optimal,
        required_active_monitors,
        required_score_permille,
        required_bus_mode,
        required_flash_mhz,
        max_xip_stall_us,
        max_core_util_p99_permille,
        max_imbalance_permille,
        max_barrier_wait_p99_us,
    )
    .map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("report", rep_obj.digest)
        .config("require_optimal", policy.require_optimal.to_string())
        .config(
            "required_active_monitors",
            policy.required_active_monitors.to_string(),
        )
        .config(
            "required_score_permille",
            policy.required_score_permille.to_string(),
        )
        .config("required_bus_mode", &policy.required_bus_mode)
        .config("required_flash_mhz", policy.required_flash_mhz.to_string())
        .config("max_xip_stall_us", policy.max_xip_stall_us.to_string())
        .config(
            "max_core_util_p99_permille",
            policy.max_core_util_p99_permille.to_string(),
        )
        .config(
            "max_imbalance_permille",
            policy.max_imbalance_permille.to_string(),
        )
        .config(
            "max_barrier_wait_p99_us",
            policy.max_barrier_wait_p99_us.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new("compute-efficiency-gate-verify.json"))],
        |work| {
            let raw = std::fs::read(&rep_path)
                .map_err(|e| fail(format!("reading compute efficiency gate report: {e}")))?;
            let receipt = verify_mcu_compute_efficiency_gate_report(&raw, policy).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&receipt).map_err(|e| {
                fail(format!(
                    "serializing compute-efficiency-gate-verify.json: {e}"
                ))
            })?;
            std::fs::write(work.dir().join("compute-efficiency-gate-verify.json"), json)
                .map_err(|e| fail(format!("writing compute-efficiency-gate-verify.json: {e}")))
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

    fn sample_optimal_receipt() -> Value {
        serde_json::json!({
            "endpoint": "/v1/runtime/compute-efficiency",
            "overall": "optimal",
            "active_mask": 3,
            "compute_efficiency_score_permille": 1000,
            "actual_bus_mode": "quad",
            "actual_flash_mhz": 80,
            "xip_stall_p99_us": 180,
            "xip_stall_max_us": 240,
            "core0_util_p99_permille": 540,
            "core1_util_p99_permille": 500,
            "imbalance_max_permille": 85,
            "barrier_wait_p99_us": 220,
            "primary_bottleneck_tag": "none"
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_compute_efficiency_reproducibly() {
        let single = sample_optimal_receipt();
        let raw_single = serde_json::to_vec(&single).expect("ser");
        let rep = evaluate_mcu_compute_efficiency_payload(
            "demo-product",
            &raw_single,
            McuComputeEfficiencyPolicy::default(),
        )
        .expect("single pass");
        assert!(rep.passed);
        assert_eq!(rep.target_count, 1);
        assert_eq!(rep.worst_overall, "optimal");
        assert_eq!(rep.floor_score_permille, 1000);
        assert_eq!(rep.floor_bus_mode, "quad");
        assert_eq!(rep.floor_bus_width_bits, 4);
        assert_eq!(rep.floor_flash_mhz, 80);
        assert_eq!(rep.targets[0].theoretical_xip_peak_kb_s, 40_000);
        assert_eq!(rep.worst_xip_stall_max_us, 240);
        assert_eq!(rep.worst_core_util_p99_permille, 540);
        assert_eq!(rep.worst_imbalance_max_permille, 85);
        assert_eq!(rep.worst_barrier_wait_p99_us, 220);
        assert_eq!(rep.primary_bottleneck_tag, "none");

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("rep json");
        let receipt = verify_mcu_compute_efficiency_gate_report(
            &rep_bytes,
            McuComputeEfficiencyPolicy::default(),
        )
        .expect("verify pass");
        assert!(receipt.verified);
        assert_eq!(receipt.floor_bus_mode, "quad");
        assert_eq!(receipt.floor_flash_mhz, 80);

        let md = render_mcu_compute_efficiency_markdown(&rep);
        assert!(md.contains("MCU Compute Efficiency Receipt Gate"));
        assert!(md.contains("quad @ 80 MHz"));
        assert!(!md.to_ascii_lowercase().contains("min_"));

        // Multi-target `{ "targets": [...] }` and `[...]` array sort canonically.
        let mut t_b = single.clone();
        t_b["target"] = serde_json::json!("node-b");
        t_b["actual_bus_mode"] = serde_json::json!("octal");
        t_b["actual_flash_mhz"] = serde_json::json!(120);
        let mut t_a = single;
        t_a["target"] = serde_json::json!("node-a");
        t_a["compute_efficiency_score_permille"] = serde_json::json!(960);

        let wrapped = serde_json::json!({ "targets": [t_b.clone(), t_a.clone()] });
        let arr = serde_json::json!([t_b, t_a]);
        let r1 = evaluate_mcu_compute_efficiency_payload(
            "demo-product",
            &serde_json::to_vec(&wrapped).expect("w"),
            McuComputeEfficiencyPolicy::default(),
        )
        .expect("wrapped");
        let r2 = evaluate_mcu_compute_efficiency_payload(
            "demo-product",
            &serde_json::to_vec(&arr).expect("a"),
            McuComputeEfficiencyPolicy::default(),
        )
        .expect("arr");
        assert_eq!(r1.targets.len(), 2);
        assert_eq!(r1.targets[0].target, "node-a");
        assert_eq!(r1.targets[1].target, "node-b");
        assert_eq!(r1.floor_bus_mode, "quad");
        assert_eq!(r1.floor_flash_mhz, 80);
        assert_eq!(r1.floor_score_permille, 960);
        assert_eq!(r1.targets, r2.targets);

        // Node-level cross-store byte reproducibility.
        let tmp = tempfile::tempdir().expect("tmp");
        let in_file = tmp.path().join("compute-efficiency.json");
        std::fs::write(&in_file, &raw_single).expect("write input");
        let sa = tmp.path().join("store-a");
        let sb = tmp.path().join("store-b");
        let run_in = |store_dir: &Path| {
            let store = Store::open(store_dir).expect("open");
            let obj = store.put_file(&in_file).expect("put");
            let art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: obj.into(),
            };
            let s_str = store_dir.to_string_lossy().to_string();
            let (rep_art, md_art) = report_mcu_compute_efficiency_gate(
                &s_str,
                "demo-product",
                art,
                true,
                2,
                850,
                "quad",
                80,
                500,
                850,
                250,
                1000,
                true,
                &Ctx::new(),
            )
            .expect("report node");
            let ver_art = check_mcu_compute_efficiency_gate(
                &s_str,
                rep_art.clone(),
                true,
                2,
                850,
                "quad",
                80,
                500,
                850,
                250,
                1000,
                &Ctx::new(),
            )
            .expect("check node");
            (
                std::fs::read(rep_art.object.path_in(&store).expect("rp")).expect("rr"),
                std::fs::read(md_art.object.path_in(&store).expect("mp")).expect("rm"),
                std::fs::read(ver_art.object.path_in(&store).expect("vp")).expect("rv"),
            )
        };
        assert_eq!(run_in(&sa), run_in(&sb));
    }

    #[test]
    fn fails_closed_on_bus_regressions_invariants_policy_tampering_and_min_keys() {
        let base = sample_optimal_receipt();

        // 1. DIO @ 40 MHz regression caught automatically by bus_mode + flash_mhz floors.
        let mut dio40 = base.clone();
        dio40["actual_bus_mode"] = serde_json::json!("dual");
        dio40["actual_flash_mhz"] = serde_json::json!(40);
        let rep_dio = evaluate_mcu_compute_efficiency_payload(
            "demo",
            &serde_json::to_vec(&dio40).expect("s"),
            McuComputeEfficiencyPolicy::default(),
        )
        .expect("eval dio");
        assert!(!rep_dio.passed);
        assert!(
            rep_dio
                .violations
                .iter()
                .any(|v| v.contains("required_bus_mode"))
        );
        assert!(
            rep_dio
                .violations
                .iter()
                .any(|v| v.contains("required_flash_mhz"))
        );

        // 2. Non-monotonic XIP stall timings fail closed.
        let mut bad_stall = base.clone();
        bad_stall["xip_stall_p99_us"] = serde_json::json!(300);
        bad_stall["xip_stall_max_us"] = serde_json::json!(240);
        let err = evaluate_mcu_compute_efficiency_payload(
            "demo",
            &serde_json::to_vec(&bad_stall).expect("s"),
            McuComputeEfficiencyPolicy::default(),
        )
        .expect_err("non-monotonic stall");
        assert!(err.contains("non-monotonic XIP stall timings"), "{err}");

        // 3. Invalid bottleneck tag fails closed.
        let mut bad_tag = base.clone();
        bad_tag["primary_bottleneck_tag"] = serde_json::json!("mystery_tag");
        let err = evaluate_mcu_compute_efficiency_payload(
            "demo",
            &serde_json::to_vec(&bad_tag).expect("s"),
            McuComputeEfficiencyPolicy::default(),
        )
        .expect_err("bad tag");
        assert!(err.contains("invalid `primary_bottleneck_tag`"), "{err}");

        // 4. Invalid bus mode fails closed.
        let mut bad_bus = base.clone();
        bad_bus["actual_bus_mode"] = serde_json::json!("hex");
        let err = evaluate_mcu_compute_efficiency_payload(
            "demo",
            &serde_json::to_vec(&bad_bus).expect("s"),
            McuComputeEfficiencyPolicy::default(),
        )
        .expect_err("bad bus");
        assert!(err.contains("invalid `actual_bus_mode`"), "{err}");

        // 5. Forbidden `min` key fails closed.
        let mut bad_min = base.clone();
        bad_min["min_flash_mhz"] = serde_json::json!(80);
        let err = evaluate_mcu_compute_efficiency_payload(
            "demo",
            &serde_json::to_vec(&bad_min).expect("s"),
            McuComputeEfficiencyPolicy::default(),
        )
        .expect_err("min key");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 6. Tampered rollup caught by verifier.
        let mut good_rep = evaluate_mcu_compute_efficiency_payload(
            "demo",
            &serde_json::to_vec(&base).expect("s"),
            McuComputeEfficiencyPolicy::default(),
        )
        .expect("good");
        good_rep.floor_flash_mhz = 160;
        let err = verify_mcu_compute_efficiency_gate_report(
            &serde_json::to_vec(&good_rep).expect("s"),
            McuComputeEfficiencyPolicy::default(),
        )
        .expect_err("tamper");
        assert!(err.contains("tamper detected"), "{err}");
    }
}
