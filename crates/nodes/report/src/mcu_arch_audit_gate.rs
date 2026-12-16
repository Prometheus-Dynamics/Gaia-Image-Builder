//! Deterministic MCU 3-monitor architectural audit gate (`gaia.report.mcu-arch-audit-gate`)
//! and independent fail-closed verifier (`gaia.check.mcu-arch-audit-gate`).
//!
//! Ingests Daedalus `/v1/platform/arch-audit` (`McuArchitectureAuditReceipt` /
//! `write_architecture_audit_receipt_json`) verbatim — single JSON object,
//! `{ "targets": [...] }`, or `[...]` array payloads — enforcing:
//!
//! - `overall` verdict (`optimal` | `bottlenecked` | `faulted`), always rejecting `faulted` and
//!   rejecting `bottlenecked` when `require_optimal` is set;
//! - `active_monitor_mask <= 0x07` across `xip` (`1<<0`), `mem_tier` (`1<<1`), and
//!   `dualcore` (`1<<2`) (accepting integer or hex string);
//! - `optimal_count + bottlenecked_count + faulted_count == active_monitor_mask.count_ones()`
//!   and verdict-count parity (`faulted > 0 => faulted`, `bottlenecked > 0 => bottlenecked`,
//!   else `optimal`);
//! - `arch_score_permille` floor (`0..=1000`);
//! - `actual_bus_mode` (`spi` | `dual` | `quad` | `octal`, e.g. `quad`+ floor) and
//!   `actual_flash_mhz` floor (e.g. `80 MHz`);
//! - `hot_iram_text_bytes` floor;
//! - `total_ext_spills` and `max_abs_heap_delta_bytes` ceilings (default `0` == strict zero);
//! - `imbalance_max_permille` (`0..=1000`) and `xip_stall_p99_us` ceilings;
//! - canonical `worst_monitor_tag` (`none` | `xip` | `mem_tier` | `dualcore`, also accepting
//!   `worst_monitor` alias): `optimal` requires `none`, non-`optimal` requires an active offending
//!   monitor bit set in `active_monitor_mask`;
//! - fail-closed rejection on any `min` / `min_*` / `*_min` key anywhere in the JSON tree.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError};
use gaia_store::{ObjectRef, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const REPORT_NAME: &str = "gaia.report.mcu-arch-audit-gate";
const CHECK_NAME: &str = "gaia.check.mcu-arch-audit-gate";
const RECIPE_VERSION: u32 = 1;

pub const MCU_ARCH_AUDIT_GATE_FORMAT: &str = "gaia.mcu-arch-audit-gate";
pub const MCU_ARCH_AUDIT_GATE_VERSION: u32 = 1;
pub const MCU_ARCH_AUDIT_GATE_VERIFY_FORMAT: &str = "gaia.mcu-arch-audit-gate-verify";
pub const MCU_ARCH_AUDIT_GATE_VERIFY_VERSION: u32 = 1;

const EXPECTED_ENDPOINT: &str = "/v1/platform/arch-audit";
const ARCH_MASK_XIP: u8 = 1 << 0;
const ARCH_MASK_MEM_TIER: u8 = 1 << 1;
const ARCH_MASK_DUAL_CORE: u8 = 1 << 2;
const ARCH_MASK_ALL: u8 = ARCH_MASK_XIP | ARCH_MASK_MEM_TIER | ARCH_MASK_DUAL_CORE;

/// Policy thresholds enforced by `gaia.report.mcu-arch-audit-gate` and verified by
/// `gaia.check.mcu-arch-audit-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuArchAuditPolicy {
    /// When `true`, refuses `bottlenecked` verdicts (`faulted` is always refused).
    pub require_optimal: bool,
    /// Floor on active architectural monitors (`0..=3`; `0` disables floor).
    pub required_active_monitors: u8,
    /// Floor on `arch_score_permille` (`0..=1000`; `0` disables floor).
    pub required_score_permille: u16,
    /// Floor on `actual_bus_mode` (`""` disables; `spi` | `dual` | `quad` | `octal`).
    pub required_bus_mode: String,
    /// Floor on `actual_flash_mhz` (`0` disables floor).
    pub required_flash_mhz: u16,
    /// Floor on `hot_iram_text_bytes` (`0` disables floor).
    pub required_hot_iram_text_bytes: u32,
    /// Ceiling on `total_ext_spills` (`0` enforces strict zero spills).
    pub max_total_ext_spills: u32,
    /// Ceiling on `max_abs_heap_delta_bytes` (`0` enforces strict zero steady-state heap drift).
    pub max_abs_heap_delta_bytes: u32,
    /// Ceiling on `imbalance_max_permille` (`0..=1000`; `0` disables ceiling).
    pub max_imbalance_permille: u16,
    /// Ceiling on `xip_stall_p99_us` (`0` disables ceiling).
    pub max_xip_stall_p99_us: u32,
}

/// Per-target evaluated 3-monitor architectural audit summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuArchAuditTargetSummary {
    pub target: String,
    pub passed: bool,
    pub overall: String,
    pub active_monitor_mask: u8,
    pub active_monitors: u8,
    pub optimal_count: u8,
    pub bottlenecked_count: u8,
    pub faulted_count: u8,
    pub arch_score_permille: u16,
    pub worst_monitor_tag: String,
    pub actual_bus_mode: String,
    pub actual_flash_mhz: u16,
    pub hot_iram_text_bytes: u32,
    pub total_ext_spills: u32,
    pub max_abs_heap_delta_bytes: u32,
    pub imbalance_max_permille: u16,
    pub xip_stall_p99_us: u32,
    pub violations: Vec<String>,
}

/// Deterministic `gaia.mcu-arch-audit-gate` v1 report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuArchAuditGateReport {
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
    pub floor_flash_mhz: u16,
    pub floor_hot_iram_text_bytes: u32,
    pub total_ext_spills: u64,
    pub worst_abs_heap_delta_bytes: u32,
    pub worst_imbalance_max_permille: u16,
    pub worst_xip_stall_p99_us: u32,
    pub worst_monitor_tag: String,
    pub policy: McuArchAuditPolicy,
    pub targets: Vec<McuArchAuditTargetSummary>,
    pub violations: Vec<String>,
}

/// Deterministic `gaia.mcu-arch-audit-gate-verify` v1 receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuArchAuditGateVerifyReceipt {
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
    pub floor_hot_iram_text_bytes: u32,
    pub total_ext_spills: u64,
    pub worst_abs_heap_delta_bytes: u32,
    pub worst_imbalance_max_permille: u16,
    pub worst_xip_stall_p99_us: u32,
    pub worst_monitor_tag: String,
    pub policy: McuArchAuditPolicy,
    pub violations: Vec<String>,
}

/// Recursively refuses any JSON object key named `min`, starting with `min_`,
/// or ending with `_min` (case-insensitive).
pub fn reject_arch_audit_forbidden_min_keys(value: &Value, path: &str) -> Result<(), String> {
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
                reject_arch_audit_forbidden_min_keys(v, &child)?;
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                reject_arch_audit_forbidden_min_keys(item, &format!("{path}[{i}]"))?;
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
        "faulted" => Some(2),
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

fn monitor_tag_bit(tag: &str) -> Option<u8> {
    match tag {
        "none" => Some(0),
        "xip" => Some(ARCH_MASK_XIP),
        "mem_tier" => Some(ARCH_MASK_MEM_TIER),
        "dualcore" => Some(ARCH_MASK_DUAL_CORE),
        _ => None,
    }
}

fn monitor_tag_rank(tag: &str) -> u8 {
    match tag {
        "none" => 0,
        "dualcore" => 1,
        "mem_tier" => 2,
        "xip" => 3,
        _ => 4,
    }
}

fn validate_policy(policy: &McuArchAuditPolicy) -> Result<(), String> {
    if policy.required_active_monitors > 3 {
        return Err(format!(
            "policy required_active_monitors {} exceeds 3",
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
    if policy.max_imbalance_permille > 1000 {
        return Err(format!(
            "policy max_imbalance_permille {} exceeds 1000",
            policy.max_imbalance_permille
        ));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Digest::of_bytes(bytes).hex()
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

fn req_u8(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u8, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-integer `{key}`"))?;
    u8::try_from(raw).map_err(|_| format!("{ctx}: `{key}` value {raw} out of u8 range"))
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

fn req_mask3(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u8, String> {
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
    if raw > u64::from(ARCH_MASK_ALL) {
        return Err(format!(
            "{ctx}: `{key}` 0x{raw:x} exceeds 3-monitor range 0x07"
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

fn parse_worst_monitor_tag(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<String, String> {
    let raw = if let Some(v) = obj.get("worst_monitor_tag") {
        v.as_str()
            .ok_or_else(|| format!("{ctx}: `worst_monitor_tag` must be a string"))?
    } else if let Some(v) = obj.get("worst_monitor") {
        v.as_str()
            .ok_or_else(|| format!("{ctx}: `worst_monitor` must be a string"))?
    } else {
        return Err(format!(
            "{ctx}: missing `worst_monitor_tag` (or `worst_monitor`)"
        ));
    };
    if monitor_tag_bit(raw).is_none() {
        return Err(format!(
            "{ctx}: invalid `worst_monitor_tag` `{raw}` (expected none|xip|mem_tier|dualcore)"
        ));
    }
    Ok(raw.to_string())
}

fn validate_counts_and_tag_parity(
    ctx: &str,
    overall: &str,
    mask: u8,
    optimal: u8,
    bottlenecked: u8,
    faulted: u8,
    worst_tag: &str,
) -> Result<(), String> {
    let expected_active = mask.count_ones() as u8;
    let sum = optimal.saturating_add(bottlenecked).saturating_add(faulted);
    if sum != expected_active {
        return Err(format!(
            "{ctx}: optimal_count({optimal}) + bottlenecked_count({bottlenecked}) + faulted_count({faulted}) = {sum} does not equal popcount(active_monitor_mask 0x{mask:02x}) = {expected_active}"
        ));
    }
    let expected_overall = if faulted > 0 {
        "faulted"
    } else if bottlenecked > 0 {
        "bottlenecked"
    } else {
        "optimal"
    };
    if overall != expected_overall {
        return Err(format!(
            "{ctx}: overall `{overall}` disagrees with monitor counts (optimal={optimal}, bottlenecked={bottlenecked}, faulted={faulted} require `{expected_overall}`)"
        ));
    }
    let tag_bit = monitor_tag_bit(worst_tag).ok_or_else(|| {
        format!(
            "{ctx}: invalid `worst_monitor_tag` `{worst_tag}` (expected none|xip|mem_tier|dualcore)"
        )
    })?;
    if overall == "optimal" {
        if worst_tag != "none" {
            return Err(format!(
                "{ctx}: overall is `optimal` so `worst_monitor_tag` must be `none` (got `{worst_tag}`)"
            ));
        }
    } else {
        if worst_tag == "none" {
            return Err(format!(
                "{ctx}: overall is `{overall}` so `worst_monitor_tag` must name an active offending monitor (got `none`)"
            ));
        }
        if (mask & tag_bit) == 0 {
            return Err(format!(
                "{ctx}: `worst_monitor_tag` `{worst_tag}` is not enabled in active_monitor_mask 0x{mask:02x}"
            ));
        }
    }
    Ok(())
}

fn evaluate_one_target(
    obj: &serde_json::Map<String, Value>,
    fallback_name: &str,
    policy: &McuArchAuditPolicy,
) -> Result<McuArchAuditTargetSummary, String> {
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
            "{ctx}: invalid `overall` verdict `{overall}` (expected optimal|bottlenecked|faulted)"
        ));
    }
    let active_monitor_mask = req_mask3(obj, "active_monitor_mask", &ctx)?;
    let active_monitors = active_monitor_mask.count_ones() as u8;
    let optimal_count = req_u8(obj, "optimal_count", &ctx)?;
    let bottlenecked_count = req_u8(obj, "bottlenecked_count", &ctx)?;
    let faulted_count = req_u8(obj, "faulted_count", &ctx)?;
    let arch_score_permille = req_permille(obj, "arch_score_permille", &ctx)?;
    let worst_monitor_tag = parse_worst_monitor_tag(obj, &ctx)?;
    let actual_bus_mode = req_str(obj, "actual_bus_mode", &ctx)?.to_string();
    let bus_width = bus_mode_width(&actual_bus_mode).ok_or_else(|| {
        format!(
            "{ctx}: invalid `actual_bus_mode` `{actual_bus_mode}` (expected spi|dual|quad|octal)"
        )
    })?;
    let actual_flash_mhz = req_u16(obj, "actual_flash_mhz", &ctx)?;
    let hot_iram_text_bytes = req_u32(obj, "hot_iram_text_bytes", &ctx)?;
    let total_ext_spills = req_u32(obj, "total_ext_spills", &ctx)?;
    let max_abs_heap_delta_bytes = req_u32(obj, "max_abs_heap_delta_bytes", &ctx)?;
    let imbalance_max_permille = req_permille(obj, "imbalance_max_permille", &ctx)?;
    let xip_stall_p99_us = req_u32(obj, "xip_stall_p99_us", &ctx)?;

    validate_counts_and_tag_parity(
        &ctx,
        &overall,
        active_monitor_mask,
        optimal_count,
        bottlenecked_count,
        faulted_count,
        &worst_monitor_tag,
    )?;

    // Policy evaluation (fail-closed).
    let mut violations = Vec::new();
    if overall == "faulted" {
        violations.push(format!(
            "{ctx}: overall verdict is `faulted` (faulted_count={faulted_count}, worst_monitor=`{worst_monitor_tag}`)"
        ));
    } else if policy.require_optimal && overall != "optimal" {
        violations.push(format!(
            "{ctx}: require_optimal violated (overall=`{overall}`, expected `optimal`, worst_monitor=`{worst_monitor_tag}`)"
        ));
    }
    if policy.required_active_monitors > 0 && active_monitors < policy.required_active_monitors {
        violations.push(format!(
            "{ctx}: active_monitors {active_monitors} (mask 0x{active_monitor_mask:02x}) < required_active_monitors {}",
            policy.required_active_monitors
        ));
    }
    if policy.required_score_permille > 0 && arch_score_permille < policy.required_score_permille {
        violations.push(format!(
            "{ctx}: arch_score_permille {arch_score_permille} < required_score_permille {}",
            policy.required_score_permille
        ));
    }
    if !policy.required_bus_mode.is_empty()
        && let Some(req_w) = bus_mode_width(&policy.required_bus_mode)
        && bus_width < req_w
    {
        violations.push(format!(
            "{ctx}: actual_bus_mode `{actual_bus_mode}` narrower than required_bus_mode `{}`",
            policy.required_bus_mode
        ));
    }
    if policy.required_flash_mhz > 0 && actual_flash_mhz < policy.required_flash_mhz {
        violations.push(format!(
            "{ctx}: actual_flash_mhz {actual_flash_mhz} MHz < required_flash_mhz {} MHz",
            policy.required_flash_mhz
        ));
    }
    if policy.required_hot_iram_text_bytes > 0
        && hot_iram_text_bytes < policy.required_hot_iram_text_bytes
    {
        violations.push(format!(
            "{ctx}: hot_iram_text_bytes {hot_iram_text_bytes} < required_hot_iram_text_bytes {}",
            policy.required_hot_iram_text_bytes
        ));
    }
    if total_ext_spills > policy.max_total_ext_spills {
        violations.push(format!(
            "{ctx}: total_ext_spills {total_ext_spills} > max_total_ext_spills {}",
            policy.max_total_ext_spills
        ));
    }
    if max_abs_heap_delta_bytes > policy.max_abs_heap_delta_bytes {
        violations.push(format!(
            "{ctx}: max_abs_heap_delta_bytes {max_abs_heap_delta_bytes} > max_abs_heap_delta_bytes {}",
            policy.max_abs_heap_delta_bytes
        ));
    }
    if policy.max_imbalance_permille > 0 && imbalance_max_permille > policy.max_imbalance_permille {
        violations.push(format!(
            "{ctx}: imbalance_max_permille {imbalance_max_permille} > max_imbalance_permille {}",
            policy.max_imbalance_permille
        ));
    }
    if policy.max_xip_stall_p99_us > 0 && xip_stall_p99_us > policy.max_xip_stall_p99_us {
        violations.push(format!(
            "{ctx}: xip_stall_p99_us {xip_stall_p99_us} > max_xip_stall_p99_us {}",
            policy.max_xip_stall_p99_us
        ));
    }

    Ok(McuArchAuditTargetSummary {
        target,
        passed: violations.is_empty(),
        overall,
        active_monitor_mask,
        active_monitors,
        optimal_count,
        bottlenecked_count,
        faulted_count,
        arch_score_permille,
        worst_monitor_tag,
        actual_bus_mode,
        actual_flash_mhz,
        hot_iram_text_bytes,
        total_ext_spills,
        max_abs_heap_delta_bytes,
        imbalance_max_permille,
        xip_stall_p99_us,
        violations,
    })
}

/// Evaluates raw `/v1/platform/arch-audit` JSON bytes (`single object`,
/// `{ "targets": [...] }`, or `[...]`) against `policy`.
pub fn evaluate_mcu_arch_audit_payload(
    product: &str,
    raw: &[u8],
    policy: McuArchAuditPolicy,
) -> Result<McuArchAuditGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".into());
    }
    validate_policy(&policy)?;

    let parsed: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing `/v1/platform/arch-audit` JSON: {e}"))?;
    reject_arch_audit_forbidden_min_keys(&parsed, "")?;

    let mut target_objs: Vec<(String, &serde_json::Map<String, Value>)> = Vec::new();
    match &parsed {
        Value::Object(map) => {
            if let Some(arr_val) = map.get("targets") {
                let arr = arr_val
                    .as_array()
                    .ok_or_else(|| "`targets` must be a JSON array".to_string())?;
                if arr.is_empty() {
                    return Err("`targets` array must be non-empty".into());
                }
                for (i, item) in arr.iter().enumerate() {
                    let obj = item
                        .as_object()
                        .ok_or_else(|| format!("targets[{i}] must be a JSON object"))?;
                    target_objs.push((format!("target-{i}"), obj));
                }
            } else {
                target_objs.push(("default".to_string(), map));
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                return Err("architectural audit array must be non-empty".into());
            }
            for (i, item) in arr.iter().enumerate() {
                let obj = item
                    .as_object()
                    .ok_or_else(|| format!("[{i}] must be a JSON object"))?;
                target_objs.push((format!("target-{i}"), obj));
            }
        }
        _ => {
            return Err("architectural audit payload must be a JSON object or array".into());
        }
    }

    let mut targets = Vec::with_capacity(target_objs.len());
    let mut seen = BTreeSet::new();
    for (fallback, obj) in target_objs {
        let t = evaluate_one_target(obj, &fallback, &policy)?;
        if !seen.insert(t.target.clone()) {
            return Err(format!("duplicate target `{}` in payload", t.target));
        }
        targets.push(t);
    }
    targets.sort_by(|a, b| a.target.cmp(&b.target));

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_overall = "optimal".to_string();
    let mut worst_overall_rank = 0u8;
    let mut floor_active_monitors = u8::MAX;
    let mut floor_score_permille = u16::MAX;
    let mut floor_bus_mode = "octal".to_string();
    let mut floor_bus_width = u8::MAX;
    let mut floor_flash_mhz = u16::MAX;
    let mut floor_hot_iram_text_bytes = u32::MAX;
    let mut total_ext_spills = 0u64;
    let mut worst_abs_heap_delta_bytes = 0u32;
    let mut worst_imbalance_max_permille = 0u16;
    let mut worst_xip_stall_p99_us = 0u32;
    let mut worst_monitor_tag = "none".to_string();
    let mut worst_tag_rank = 0u8;
    let mut violations = Vec::new();

    for t in &targets {
        if t.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            violations.extend(t.violations.iter().cloned());
        }
        if let Some(r) = verdict_rank(&t.overall)
            && r > worst_overall_rank
        {
            worst_overall_rank = r;
            worst_overall = t.overall.clone();
        }
        floor_active_monitors = floor_active_monitors.min(t.active_monitors);
        floor_score_permille = floor_score_permille.min(t.arch_score_permille);
        if let Some(w) = bus_mode_width(&t.actual_bus_mode)
            && w < floor_bus_width
        {
            floor_bus_width = w;
            floor_bus_mode = t.actual_bus_mode.clone();
        }
        floor_flash_mhz = floor_flash_mhz.min(t.actual_flash_mhz);
        floor_hot_iram_text_bytes = floor_hot_iram_text_bytes.min(t.hot_iram_text_bytes);
        total_ext_spills = total_ext_spills.saturating_add(u64::from(t.total_ext_spills));
        worst_abs_heap_delta_bytes = worst_abs_heap_delta_bytes.max(t.max_abs_heap_delta_bytes);
        worst_imbalance_max_permille = worst_imbalance_max_permille.max(t.imbalance_max_permille);
        worst_xip_stall_p99_us = worst_xip_stall_p99_us.max(t.xip_stall_p99_us);
        let tr = monitor_tag_rank(&t.worst_monitor_tag);
        if tr > worst_tag_rank {
            worst_tag_rank = tr;
            worst_monitor_tag = t.worst_monitor_tag.clone();
        }
    }

    Ok(McuArchAuditGateReport {
        format: MCU_ARCH_AUDIT_GATE_FORMAT.into(),
        version: MCU_ARCH_AUDIT_GATE_VERSION,
        product: product.into(),
        passed: failed_targets == 0,
        telemetry_sha256: sha256_hex(raw),
        target_count: targets.len(),
        passed_targets,
        failed_targets,
        worst_overall,
        floor_active_monitors,
        floor_score_permille,
        floor_bus_mode,
        floor_flash_mhz,
        floor_hot_iram_text_bytes,
        total_ext_spills,
        worst_abs_heap_delta_bytes,
        worst_imbalance_max_permille,
        worst_xip_stall_p99_us,
        worst_monitor_tag,
        policy,
        targets,
        violations,
    })
}

/// Renders a deterministic Markdown summary for [`McuArchAuditGateReport`].
pub fn render_mcu_arch_audit_markdown(report: &McuArchAuditGateReport) -> String {
    let mut out = String::new();
    let status = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        &mut out,
        "# MCU 3-Monitor Architectural Audit Gate — {} ({})",
        report.product, status
    );
    let _ = writeln!(&mut out);
    let _ = writeln!(
        &mut out,
        "- **Overall:** `{}` | **Score Floor:** `{}.{}%` | **Active Monitors Floor:** `{}/3` | **Bus/Flash Floor:** `{}@{} MHz` | **Hot IRAM Floor:** `{} B` | **Ext Spills:** `{}` | **Heap Delta MAX:** `{} B` | **Imbalance MAX:** `{}.{}%` | **XIP P99:** `{} us` | **Worst Monitor:** `{}`",
        report.worst_overall,
        report.floor_score_permille / 10,
        report.floor_score_permille % 10,
        report.floor_active_monitors,
        report.floor_bus_mode,
        report.floor_flash_mhz,
        report.floor_hot_iram_text_bytes,
        report.total_ext_spills,
        report.worst_abs_heap_delta_bytes,
        report.worst_imbalance_max_permille / 10,
        report.worst_imbalance_max_permille % 10,
        report.worst_xip_stall_p99_us,
        report.worst_monitor_tag,
    );
    let _ = writeln!(&mut out);
    let _ = writeln!(
        &mut out,
        "| Target | Verdict | Mask | O/B/F | Score | Bus@MHz | Hot IRAM (B) | Spills | Heap Δ (B) | Imb (%) | XIP P99 (us) | Worst | Status |"
    );
    let _ = writeln!(
        &mut out,
        "| --- | --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | --- | --- |"
    );
    for t in &report.targets {
        let _ = writeln!(
            &mut out,
            "| `{}` | `{}` | `0x{:02x}` ({}/3) | {}/{}/{} | {}.{}% | `{}@{}` | {} | {} | {} | {}.{}% | {} | `{}` | {} |",
            t.target,
            t.overall,
            t.active_monitor_mask,
            t.active_monitors,
            t.optimal_count,
            t.bottlenecked_count,
            t.faulted_count,
            t.arch_score_permille / 10,
            t.arch_score_permille % 10,
            t.actual_bus_mode,
            t.actual_flash_mhz,
            t.hot_iram_text_bytes,
            t.total_ext_spills,
            t.max_abs_heap_delta_bytes,
            t.imbalance_max_permille / 10,
            t.imbalance_max_permille % 10,
            t.xip_stall_p99_us,
            t.worst_monitor_tag,
            if t.passed { "PASS" } else { "FAIL" },
        );
    }
    if !report.violations.is_empty() {
        let _ = writeln!(&mut out);
        let _ = writeln!(&mut out, "## Violations");
        for v in &report.violations {
            let _ = writeln!(&mut out, "- {v}");
        }
    }
    out
}

/// Independently verifies a serialized `gaia.mcu-arch-audit-gate` JSON report
/// against `policy`, checking schema, forbidden `min` keys, canonical sorting,
/// mask/count/tag parity, rollups, and policy compliance.
pub fn verify_mcu_arch_audit_gate_report(
    raw: &[u8],
    policy: McuArchAuditPolicy,
) -> Result<McuArchAuditGateVerifyReceipt, String> {
    validate_policy(&policy)?;
    let parsed: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing architectural audit gate report JSON: {e}"))?;
    reject_arch_audit_forbidden_min_keys(&parsed, "")?;

    let report: McuArchAuditGateReport = serde_json::from_value(parsed)
        .map_err(|e| format!("decoding architectural audit gate report: {e}"))?;

    if report.format != MCU_ARCH_AUDIT_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_ARCH_AUDIT_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_ARCH_AUDIT_GATE_VERSION {
        return Err(format!(
            "unsupported report version {} (expected {MCU_ARCH_AUDIT_GATE_VERSION})",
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
    let mut calc_floor_bus = "octal".to_string();
    let mut calc_floor_bus_w = u8::MAX;
    let mut calc_floor_flash = u16::MAX;
    let mut calc_floor_iram = u32::MAX;
    let mut calc_total_spills = 0u64;
    let mut calc_worst_heap_delta = 0u32;
    let mut calc_worst_imb = 0u16;
    let mut calc_worst_xip = 0u32;
    let mut calc_worst_tag = "none".to_string();
    let mut calc_tag_rank = 0u8;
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
        let bw = bus_mode_width(&t.actual_bus_mode)
            .ok_or_else(|| format!("{ctx}: invalid actual_bus_mode `{}`", t.actual_bus_mode))?;
        if t.active_monitor_mask > ARCH_MASK_ALL {
            return Err(format!(
                "{ctx}: active_monitor_mask 0x{:02x} exceeds 0x07",
                t.active_monitor_mask
            ));
        }
        if t.active_monitors != t.active_monitor_mask.count_ones() as u8 {
            return Err(format!(
                "{ctx}: active_monitors {} != popcount(0x{:02x})",
                t.active_monitors, t.active_monitor_mask
            ));
        }
        if t.arch_score_permille > 1000 || t.imbalance_max_permille > 1000 {
            return Err(format!("{ctx}: permille field exceeds 1000"));
        }
        validate_counts_and_tag_parity(
            &ctx,
            &t.overall,
            t.active_monitor_mask,
            t.optimal_count,
            t.bottlenecked_count,
            t.faulted_count,
            &t.worst_monitor_tag,
        )?;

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
        calc_floor_score = calc_floor_score.min(t.arch_score_permille);
        if bw < calc_floor_bus_w {
            calc_floor_bus_w = bw;
            calc_floor_bus = t.actual_bus_mode.clone();
        }
        calc_floor_flash = calc_floor_flash.min(t.actual_flash_mhz);
        calc_floor_iram = calc_floor_iram.min(t.hot_iram_text_bytes);
        calc_total_spills = calc_total_spills.saturating_add(u64::from(t.total_ext_spills));
        calc_worst_heap_delta = calc_worst_heap_delta.max(t.max_abs_heap_delta_bytes);
        calc_worst_imb = calc_worst_imb.max(t.imbalance_max_permille);
        calc_worst_xip = calc_worst_xip.max(t.xip_stall_p99_us);
        let t_rank = monitor_tag_rank(&t.worst_monitor_tag);
        if t_rank > calc_tag_rank {
            calc_tag_rank = t_rank;
            calc_worst_tag = t.worst_monitor_tag.clone();
        }

        // Independently enforce verifier's policy.
        if t.overall == "faulted" {
            policy_violations.push(format!("{ctx}: overall verdict is `faulted`"));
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
            && t.arch_score_permille < policy.required_score_permille
        {
            policy_violations.push(format!(
                "{ctx}: arch_score_permille {} < required_score_permille {}",
                t.arch_score_permille, policy.required_score_permille
            ));
        }
        if !policy.required_bus_mode.is_empty()
            && let Some(req_w) = bus_mode_width(&policy.required_bus_mode)
            && bw < req_w
        {
            policy_violations.push(format!(
                "{ctx}: actual_bus_mode `{}` narrower than required_bus_mode `{}`",
                t.actual_bus_mode, policy.required_bus_mode
            ));
        }
        if policy.required_flash_mhz > 0 && t.actual_flash_mhz < policy.required_flash_mhz {
            policy_violations.push(format!(
                "{ctx}: actual_flash_mhz {} MHz < required_flash_mhz {} MHz",
                t.actual_flash_mhz, policy.required_flash_mhz
            ));
        }
        if policy.required_hot_iram_text_bytes > 0
            && t.hot_iram_text_bytes < policy.required_hot_iram_text_bytes
        {
            policy_violations.push(format!(
                "{ctx}: hot_iram_text_bytes {} < required_hot_iram_text_bytes {}",
                t.hot_iram_text_bytes, policy.required_hot_iram_text_bytes
            ));
        }
        if t.total_ext_spills > policy.max_total_ext_spills {
            policy_violations.push(format!(
                "{ctx}: total_ext_spills {} > max_total_ext_spills {}",
                t.total_ext_spills, policy.max_total_ext_spills
            ));
        }
        if t.max_abs_heap_delta_bytes > policy.max_abs_heap_delta_bytes {
            policy_violations.push(format!(
                "{ctx}: max_abs_heap_delta_bytes {} > max_abs_heap_delta_bytes {}",
                t.max_abs_heap_delta_bytes, policy.max_abs_heap_delta_bytes
            ));
        }
        if policy.max_imbalance_permille > 0
            && t.imbalance_max_permille > policy.max_imbalance_permille
        {
            policy_violations.push(format!(
                "{ctx}: imbalance_max_permille {} > max_imbalance_permille {}",
                t.imbalance_max_permille, policy.max_imbalance_permille
            ));
        }
        if policy.max_xip_stall_p99_us > 0 && t.xip_stall_p99_us > policy.max_xip_stall_p99_us {
            policy_violations.push(format!(
                "{ctx}: xip_stall_p99_us {} > max_xip_stall_p99_us {}",
                t.xip_stall_p99_us, policy.max_xip_stall_p99_us
            ));
        }
    }

    if report.passed_targets != calc_passed
        || report.failed_targets != calc_failed
        || report.passed != (calc_failed == 0)
        || report.worst_overall != calc_worst_overall
        || report.floor_active_monitors != calc_floor_active
        || report.floor_score_permille != calc_floor_score
        || report.floor_bus_mode != calc_floor_bus
        || report.floor_flash_mhz != calc_floor_flash
        || report.floor_hot_iram_text_bytes != calc_floor_iram
        || report.total_ext_spills != calc_total_spills
        || report.worst_abs_heap_delta_bytes != calc_worst_heap_delta
        || report.worst_imbalance_max_permille != calc_worst_imb
        || report.worst_xip_stall_p99_us != calc_worst_xip
        || report.worst_monitor_tag != calc_worst_tag
    {
        return Err(
            "report rollups do not match recomputed target metrics (tamper detected)".into(),
        );
    }

    if !report.passed {
        return Err(format!(
            "architectural audit gate report did not pass: {}",
            report.violations.join("; ")
        ));
    }
    if !policy_violations.is_empty() {
        return Err(format!(
            "architectural audit gate verifier policy violations: {}",
            policy_violations.join("; ")
        ));
    }

    Ok(McuArchAuditGateVerifyReceipt {
        format: MCU_ARCH_AUDIT_GATE_VERIFY_FORMAT.into(),
        version: MCU_ARCH_AUDIT_GATE_VERIFY_VERSION,
        product: report.product,
        verified: true,
        report_sha256: sha256_hex(raw),
        telemetry_sha256: report.telemetry_sha256,
        target_count: report.target_count,
        worst_overall: calc_worst_overall,
        floor_active_monitors: calc_floor_active,
        floor_score_permille: calc_floor_score,
        floor_bus_mode: calc_floor_bus,
        floor_flash_mhz: calc_floor_flash,
        floor_hot_iram_text_bytes: calc_floor_iram,
        total_ext_spills: calc_total_spills,
        worst_abs_heap_delta_bytes: calc_worst_heap_delta,
        worst_imbalance_max_permille: calc_worst_imb,
        worst_xip_stall_p99_us: calc_worst_xip,
        worst_monitor_tag: calc_worst_tag,
        policy,
        violations: Vec::new(),
    })
}

fn resolve_artifact_file(
    store: &Store,
    artifact: &Artifact,
    label: &str,
) -> Result<(ObjectRef, PathBuf), String> {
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
    required_hot_iram_text_bytes: i64,
    max_total_ext_spills: i64,
    max_abs_heap_delta_bytes: i64,
    max_imbalance_permille: i64,
    max_xip_stall_p99_us: i64,
) -> Result<McuArchAuditPolicy, String> {
    let policy = McuArchAuditPolicy {
        require_optimal,
        required_active_monitors: u8::try_from(required_active_monitors)
            .map_err(|_| format!("invalid required_active_monitors {required_active_monitors}"))?,
        required_score_permille: u16::try_from(required_score_permille)
            .map_err(|_| format!("invalid required_score_permille {required_score_permille}"))?,
        required_bus_mode: required_bus_mode.trim().to_string(),
        required_flash_mhz: u16::try_from(required_flash_mhz)
            .map_err(|_| format!("invalid required_flash_mhz {required_flash_mhz}"))?,
        required_hot_iram_text_bytes: u32::try_from(required_hot_iram_text_bytes).map_err(
            |_| format!("invalid required_hot_iram_text_bytes {required_hot_iram_text_bytes}"),
        )?,
        max_total_ext_spills: u32::try_from(max_total_ext_spills)
            .map_err(|_| format!("invalid max_total_ext_spills {max_total_ext_spills}"))?,
        max_abs_heap_delta_bytes: u32::try_from(max_abs_heap_delta_bytes)
            .map_err(|_| format!("invalid max_abs_heap_delta_bytes {max_abs_heap_delta_bytes}"))?,
        max_imbalance_permille: u16::try_from(max_imbalance_permille)
            .map_err(|_| format!("invalid max_imbalance_permille {max_imbalance_permille}"))?,
        max_xip_stall_p99_us: u32::try_from(max_xip_stall_p99_us)
            .map_err(|_| format!("invalid max_xip_stall_p99_us {max_xip_stall_p99_us}"))?,
    };
    validate_policy(&policy)?;
    Ok(policy)
}

/// Evaluates an MCU `/v1/platform/arch-audit` artifact against configurable
/// 3-monitor architectural audit policies (XIP bus/clock/stalls, internal/external
/// memory tiers, and dual-core balance) and emits deterministic JSON + Markdown reports.
#[node(
    id = "gaia.report.mcu-arch-audit-gate",
    inputs(
        store,
        product,
        arch_audit,
        require_optimal,
        required_active_monitors,
        required_score_permille,
        required_bus_mode,
        required_flash_mhz,
        required_hot_iram_text_bytes,
        max_total_ext_spills,
        max_abs_heap_delta_bytes,
        max_imbalance_permille,
        max_xip_stall_p99_us,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_arch_audit_gate(
    store: &str,
    product: &str,
    arch_audit: Artifact,
    require_optimal: bool,
    required_active_monitors: i64,
    required_score_permille: i64,
    required_bus_mode: &str,
    required_flash_mhz: i64,
    required_hot_iram_text_bytes: i64,
    max_total_ext_spills: i64,
    max_abs_heap_delta_bytes: i64,
    max_imbalance_permille: i64,
    max_xip_stall_p99_us: i64,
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
        resolve_artifact_file(&store, &arch_audit, "arch_audit").map_err(fail)?;
    let policy = parse_policy_inputs(
        require_optimal,
        required_active_monitors,
        required_score_permille,
        required_bus_mode,
        required_flash_mhz,
        required_hot_iram_text_bytes,
        max_total_ext_spills,
        max_abs_heap_delta_bytes,
        max_imbalance_permille,
        max_xip_stall_p99_us,
    )
    .map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("arch_audit", tel_obj.digest)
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
        .config(
            "required_hot_iram_text_bytes",
            policy.required_hot_iram_text_bytes.to_string(),
        )
        .config(
            "max_total_ext_spills",
            policy.max_total_ext_spills.to_string(),
        )
        .config(
            "max_abs_heap_delta_bytes",
            policy.max_abs_heap_delta_bytes.to_string(),
        )
        .config(
            "max_imbalance_permille",
            policy.max_imbalance_permille.to_string(),
        )
        .config(
            "max_xip_stall_p99_us",
            policy.max_xip_stall_p99_us.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new("arch-audit-gate.json")),
            ("summary", Path::new("arch-audit-gate.md")),
        ],
        |work| {
            let raw = std::fs::read(&tel_path)
                .map_err(|e| fail(format!("reading arch_audit artifact: {e}")))?;
            let report = evaluate_mcu_arch_audit_payload(product, &raw, policy).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "MCU architectural audit gate failed: {}",
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing report JSON: {e}")))?;
            let md = render_mcu_arch_audit_markdown(&report);
            std::fs::write(work.dir().join("arch-audit-gate.json"), json)
                .map_err(|e| fail(format!("writing report JSON: {e}")))?;
            std::fs::write(work.dir().join("arch-audit-gate.md"), md)
                .map_err(|e| fail(format!("writing summary Markdown: {e}")))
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

/// Independently verifies a `gaia.mcu-arch-audit-gate` JSON report against policy
/// thresholds and emits a fail-closed `gaia.mcu-arch-audit-gate-verify` receipt.
#[node(
    id = "gaia.check.mcu-arch-audit-gate",
    inputs(
        store,
        report,
        require_optimal,
        required_active_monitors,
        required_score_permille,
        required_bus_mode,
        required_flash_mhz,
        required_hot_iram_text_bytes,
        max_total_ext_spills,
        max_abs_heap_delta_bytes,
        max_imbalance_permille,
        max_xip_stall_p99_us
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_arch_audit_gate(
    store: &str,
    report: Artifact,
    require_optimal: bool,
    required_active_monitors: i64,
    required_score_permille: i64,
    required_bus_mode: &str,
    required_flash_mhz: i64,
    required_hot_iram_text_bytes: i64,
    max_total_ext_spills: i64,
    max_abs_heap_delta_bytes: i64,
    max_imbalance_permille: i64,
    max_xip_stall_p99_us: i64,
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
        required_hot_iram_text_bytes,
        max_total_ext_spills,
        max_abs_heap_delta_bytes,
        max_imbalance_permille,
        max_xip_stall_p99_us,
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
        .config(
            "required_hot_iram_text_bytes",
            policy.required_hot_iram_text_bytes.to_string(),
        )
        .config(
            "max_total_ext_spills",
            policy.max_total_ext_spills.to_string(),
        )
        .config(
            "max_abs_heap_delta_bytes",
            policy.max_abs_heap_delta_bytes.to_string(),
        )
        .config(
            "max_imbalance_permille",
            policy.max_imbalance_permille.to_string(),
        )
        .config(
            "max_xip_stall_p99_us",
            policy.max_xip_stall_p99_us.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new("arch-audit-gate-verify.json"))],
        |work| {
            let raw = std::fs::read(&rep_path)
                .map_err(|e| fail(format!("reading gate report artifact: {e}")))?;
            let receipt = verify_mcu_arch_audit_gate_report(&raw, policy).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&receipt)
                .map_err(|e| fail(format!("serializing verify receipt JSON: {e}")))?;
            std::fs::write(work.dir().join("arch-audit-gate-verify.json"), json)
                .map_err(|e| fail(format!("writing verify receipt JSON: {e}")))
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

    fn default_policy() -> McuArchAuditPolicy {
        McuArchAuditPolicy {
            require_optimal: true,
            required_active_monitors: 3,
            required_score_permille: 850,
            required_bus_mode: "quad".into(),
            required_flash_mhz: 80,
            required_hot_iram_text_bytes: 8192,
            max_total_ext_spills: 0,
            max_abs_heap_delta_bytes: 0,
            max_imbalance_permille: 250,
            max_xip_stall_p99_us: 500,
        }
    }

    fn clean_single() -> Value {
        serde_json::json!({
            "endpoint": "/v1/platform/arch-audit",
            "overall": "optimal",
            "active_monitor_mask": 7,
            "optimal_count": 3,
            "bottlenecked_count": 0,
            "faulted_count": 0,
            "arch_score_permille": 1000,
            "worst_monitor_tag": "none",
            "actual_bus_mode": "quad",
            "actual_flash_mhz": 80,
            "hot_iram_text_bytes": 16384,
            "total_ext_spills": 0,
            "max_abs_heap_delta_bytes": 0,
            "imbalance_max_permille": 85,
            "xip_stall_p99_us": 180
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_arch_audit_reproducibly() {
        let single_bytes = serde_json::to_vec(&clean_single()).expect("ser");
        let rep = evaluate_mcu_arch_audit_payload("mcu-demo", &single_bytes, default_policy())
            .expect("eval single");
        assert!(rep.passed);
        assert_eq!(rep.target_count, 1);
        assert_eq!(rep.worst_overall, "optimal");
        assert_eq!(rep.floor_active_monitors, 3);
        assert_eq!(rep.floor_score_permille, 1000);
        assert_eq!(rep.floor_bus_mode, "quad");
        assert_eq!(rep.floor_flash_mhz, 80);
        assert_eq!(rep.floor_hot_iram_text_bytes, 16384);
        assert_eq!(rep.total_ext_spills, 0);
        assert_eq!(rep.worst_abs_heap_delta_bytes, 0);
        assert_eq!(rep.worst_imbalance_max_permille, 85);
        assert_eq!(rep.worst_xip_stall_p99_us, 180);
        assert_eq!(rep.worst_monitor_tag, "none");

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("ser rep");
        let receipt =
            verify_mcu_arch_audit_gate_report(&rep_bytes, default_policy()).expect("verify single");
        assert!(receipt.verified);
        assert_eq!(receipt.floor_bus_mode, "quad");
        assert_eq!(receipt.floor_flash_mhz, 80);

        // Multi-target payload in reverse order with hex mask and worst_monitor alias.
        let multi = serde_json::json!({
            "targets": [
                {
                    "target": "node-b",
                    "endpoint": "/v1/platform/arch-audit",
                    "overall": "optimal",
                    "active_monitor_mask": "0x07",
                    "optimal_count": 3,
                    "bottlenecked_count": 0,
                    "faulted_count": 0,
                    "arch_score_permille": 960,
                    "worst_monitor": "none",
                    "actual_bus_mode": "octal",
                    "actual_flash_mhz": 120,
                    "hot_iram_text_bytes": 24576,
                    "total_ext_spills": 0,
                    "max_abs_heap_delta_bytes": 0,
                    "imbalance_max_permille": 140,
                    "xip_stall_p99_us": 210
                },
                {
                    "target": "node-a",
                    "endpoint": "/v1/platform/arch-audit",
                    "overall": "optimal",
                    "active_monitor_mask": 7,
                    "optimal_count": 3,
                    "bottlenecked_count": 0,
                    "faulted_count": 0,
                    "arch_score_permille": 1000,
                    "worst_monitor_tag": "none",
                    "actual_bus_mode": "quad",
                    "actual_flash_mhz": 80,
                    "hot_iram_text_bytes": 12288,
                    "total_ext_spills": 0,
                    "max_abs_heap_delta_bytes": 0,
                    "imbalance_max_permille": 75,
                    "xip_stall_p99_us": 150
                }
            ]
        });
        let multi_bytes = serde_json::to_vec(&multi).expect("ser multi");
        let mrep = evaluate_mcu_arch_audit_payload("mcu-fleet", &multi_bytes, default_policy())
            .expect("eval multi");
        assert!(mrep.passed);
        assert_eq!(mrep.targets[0].target, "node-a");
        assert_eq!(mrep.targets[1].target, "node-b");
        assert_eq!(mrep.floor_score_permille, 960);
        assert_eq!(mrep.floor_bus_mode, "quad");
        assert_eq!(mrep.floor_flash_mhz, 80);
        assert_eq!(mrep.floor_hot_iram_text_bytes, 12288);
        assert_eq!(mrep.worst_imbalance_max_permille, 140);
        assert_eq!(mrep.worst_xip_stall_p99_us, 210);

        // Array payload also accepted.
        let arr_bytes = serde_json::to_vec(&multi["targets"]).expect("ser arr");
        let arep = evaluate_mcu_arch_audit_payload("mcu-fleet", &arr_bytes, default_policy())
            .expect("eval arr");
        assert_eq!(arep.targets, mrep.targets);

        // Cross-store reproducibility via node functions.
        let tmp_a = tempfile::tempdir().expect("ta");
        let tmp_b = tempfile::tempdir().expect("tb");
        let run = |dir: &Path| {
            let store = Store::open(dir.join("store")).expect("open");
            let in_file = dir.join("in.json");
            std::fs::write(&in_file, &single_bytes).expect("w in");
            let obj = store.put_file(&in_file).expect("put");
            let art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: obj.into(),
            };
            let cx = Ctx::new();
            let sp = dir.join("store").to_string_lossy().into_owned();
            let (r, s) = report_mcu_arch_audit_gate(
                &sp, "mcu-demo", art, true, 3, 850, "quad", 80, 8192, 0, 0, 250, 500, true, &cx,
            )
            .expect("gate");
            let v = check_mcu_arch_audit_gate(
                &sp,
                r.clone(),
                true,
                3,
                850,
                "quad",
                80,
                8192,
                0,
                0,
                250,
                500,
                &cx,
            )
            .expect("check");
            (
                std::fs::read(r.object.path_in(&store).expect("rp")).expect("rr"),
                std::fs::read(s.object.path_in(&store).expect("sp")).expect("sr"),
                std::fs::read(v.object.path_in(&store).expect("vp")).expect("vr"),
            )
        };
        assert_eq!(run(tmp_a.path()), run(tmp_b.path()));
    }

    #[test]
    fn fails_closed_on_mask_counts_tag_parity_bus_mem_policy_tampering_and_min_keys() {
        // Mask > 0x07
        let mut bad = clean_single();
        bad["active_monitor_mask"] = serde_json::json!(8);
        assert!(
            evaluate_mcu_arch_audit_payload(
                "p",
                &serde_json::to_vec(&bad).expect("ser"),
                default_policy()
            )
            .expect_err("mask > 0x07")
            .contains("0x07")
        );

        // Count sum != popcount
        let mut bad = clean_single();
        bad["optimal_count"] = serde_json::json!(2);
        assert!(
            evaluate_mcu_arch_audit_payload(
                "p",
                &serde_json::to_vec(&bad).expect("ser"),
                default_policy()
            )
            .expect_err("popcount")
            .contains("popcount")
        );

        // Verdict disagrees with counts
        let mut bad = clean_single();
        bad["overall"] = serde_json::json!("optimal");
        bad["optimal_count"] = serde_json::json!(2);
        bad["bottlenecked_count"] = serde_json::json!(1);
        assert!(
            evaluate_mcu_arch_audit_payload(
                "p",
                &serde_json::to_vec(&bad).expect("ser"),
                default_policy()
            )
            .expect_err("counts")
            .contains("disagrees with monitor counts")
        );

        // Optimal with non-none tag
        let mut bad = clean_single();
        bad["worst_monitor_tag"] = serde_json::json!("xip");
        assert!(
            evaluate_mcu_arch_audit_payload(
                "p",
                &serde_json::to_vec(&bad).expect("ser"),
                default_policy()
            )
            .expect_err("optimal tag")
            .contains("must be `none`")
        );

        // Non-optimal with none tag
        let mut bad = clean_single();
        bad["overall"] = serde_json::json!("bottlenecked");
        bad["optimal_count"] = serde_json::json!(2);
        bad["bottlenecked_count"] = serde_json::json!(1);
        bad["worst_monitor_tag"] = serde_json::json!("none");
        assert!(
            evaluate_mcu_arch_audit_payload(
                "p",
                &serde_json::to_vec(&bad).expect("ser"),
                default_policy()
            )
            .expect_err("non-optimal none tag")
            .contains("active offending monitor")
        );

        // Offending monitor tag bit not active in mask
        let mut bad = clean_single();
        bad["overall"] = serde_json::json!("bottlenecked");
        bad["active_monitor_mask"] = serde_json::json!(3);
        bad["optimal_count"] = serde_json::json!(1);
        bad["bottlenecked_count"] = serde_json::json!(1);
        bad["worst_monitor_tag"] = serde_json::json!("dualcore");
        assert!(
            evaluate_mcu_arch_audit_payload(
                "p",
                &serde_json::to_vec(&bad).expect("ser"),
                default_policy()
            )
            .expect_err("tag bit unset")
            .contains("not enabled in active_monitor_mask")
        );

        // Forbidden min key
        let mut bad = clean_single();
        bad["min_hot_iram_bytes"] = serde_json::json!(8192);
        assert!(
            evaluate_mcu_arch_audit_payload(
                "p",
                &serde_json::to_vec(&bad).expect("ser"),
                default_policy()
            )
            .expect_err("forbidden min")
            .contains("forbidden `min`")
        );

        // Policy violations (dual bus, 40 MHz flash, low IRAM, ext spills, heap delta, imb, stall)
        let mut bad = clean_single();
        bad["actual_bus_mode"] = serde_json::json!("dual");
        bad["actual_flash_mhz"] = serde_json::json!(40);
        bad["hot_iram_text_bytes"] = serde_json::json!(2048);
        bad["total_ext_spills"] = serde_json::json!(3);
        bad["max_abs_heap_delta_bytes"] = serde_json::json!(64);
        bad["imbalance_max_permille"] = serde_json::json!(400);
        bad["xip_stall_p99_us"] = serde_json::json!(900);
        let rep = evaluate_mcu_arch_audit_payload(
            "p",
            &serde_json::to_vec(&bad).expect("ser"),
            default_policy(),
        )
        .expect("eval policy fail");
        assert!(!rep.passed);
        assert_eq!(rep.violations.len(), 7);

        // Verifier tamper detection
        let mut good_rep = evaluate_mcu_arch_audit_payload(
            "p",
            &serde_json::to_vec(&clean_single()).expect("ser"),
            default_policy(),
        )
        .expect("good");
        good_rep.floor_flash_mhz = 160;
        let tampered = serde_json::to_vec(&good_rep).expect("ser tampered");
        assert!(
            verify_mcu_arch_audit_gate_report(&tampered, default_policy())
                .expect_err("tampered")
                .contains("tamper detected")
        );
    }
}
