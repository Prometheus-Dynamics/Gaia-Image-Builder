//! Deterministic MCU 7-domain full-fleet health rollup gate (`gaia.report.mcu-full-fleet-health-gate`)
//! and offline fail-closed verifier (`gaia.check.mcu-full-fleet-health-gate`).
//!
//! Ingests verbatim Daedalus `/v1/fleet/full-health` JSON summaries
//! (`McuFullFleetHealthRollup` / `write_full_fleet_health_json`, single object,
//! `{ "targets": [...] }`, or `[...]` array payloads), validates active/nominal/
//! degraded/faulted/stale node count parity (`nominal + degraded + faulted + stale == total_nodes`),
//! `union_active_domain_mask <= 0x7F`, `overall`, `worst_node_id`, `worst_domain`,
//! `fleet_full_score_permille`, and `total_fleet_faults` parity, and enforces
//! declarative fleet score, node count, union active domain, degraded/faulted/stale,
//! and fault count policies. Strictly rejects any `min` / `min_*` / `*_min` key.

use std::collections::BTreeSet;
use std::path::Path;

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError};
use gaia_store::Store;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MCU_FULL_FLEET_HEALTH_GATE_FORMAT: &str = "gaia.mcu-full-fleet-health-gate";
pub const MCU_FULL_FLEET_HEALTH_GATE_VERIFY_FORMAT: &str = "gaia.mcu-full-fleet-health-gate-verify";
pub const MCU_FULL_FLEET_HEALTH_GATE_VERSION: u32 = 1;

const REPORT_NAME: &str = "gaia.report.mcu-full-fleet-health-gate";
const CHECK_NAME: &str = "gaia.check.mcu-full-fleet-health-gate";
const RECIPE_VERSION: u32 = 1;
const FULL_NODE_DOMAIN_COUNT: u8 = 7;
const FULL_NODE_DOMAIN_MASK_ALL: u8 = 0x7F;
const FULL_FLEET_NODE_ID_LEN: usize = 8;

/// Canonical 7 full-node domains matching Daedalus `FullNodeDomain`.
pub const FULL_FLEET_DOMAINS: [&str; 7] = [
    "vision",
    "media",
    "runtime",
    "platform",
    "ops",
    "reliability",
    "peripherals",
];

/// Declarative thresholds enforced by `gaia.report.mcu-full-fleet-health-gate`
/// and independently re-verified by `gaia.check.mcu-full-fleet-health-gate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFullFleetHealthPolicy {
    /// Required floor on `fleet_full_score_permille` (0..=1000; 0 disables).
    pub required_fleet_full_score_permille: u16,
    /// Required floor on `total_nodes` per target (0 disables).
    pub required_total_nodes: u8,
    /// Required floor on `union_active_domains` (`union_active_domain_mask.count_ones()`, 0..=7; 0 disables).
    pub required_union_active_domains: u8,
    /// Maximum permitted `degraded_nodes` per target.
    pub max_degraded_nodes: u8,
    /// When `true`, any `faulted_nodes > 0` or `overall == "faulted"` fails.
    pub require_zero_faulted_nodes: bool,
    /// Maximum permitted `stale_nodes` per target.
    pub max_stale_nodes: u8,
    /// Maximum permitted `total_fleet_faults` per target.
    pub max_total_fleet_faults: u32,
}

impl Default for McuFullFleetHealthPolicy {
    fn default() -> Self {
        Self {
            required_fleet_full_score_permille: 850,
            required_total_nodes: 1,
            required_union_active_domains: 7,
            max_degraded_nodes: 0,
            require_zero_faulted_nodes: true,
            max_stale_nodes: 0,
            max_total_fleet_faults: 0,
        }
    }
}

/// Evaluated summary of one `/v1/fleet/full-health` fleet rollup target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFullFleetHealthTargetSummary {
    pub target: String,
    pub passed: bool,
    pub overall: String,
    pub worst_node_id: String,
    pub worst_domain: String,
    pub now_ms: u32,
    pub total_nodes: u8,
    pub active_nodes: u8,
    pub nominal_nodes: u8,
    pub degraded_nodes: u8,
    pub faulted_nodes: u8,
    pub stale_nodes: u8,
    pub fleet_full_score_permille: u16,
    pub total_fleet_faults: u32,
    pub union_active_domain_mask: u8,
    pub union_active_domains: u8,
    pub domain_capacity: u8,
    pub violations: Vec<String>,
}

/// Deterministic `gaia.mcu-full-fleet-health-gate` v1 report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFullFleetHealthGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub telemetry_sha256: String,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_overall: String,
    pub worst_node_id: String,
    pub worst_domain: String,
    pub floor_fleet_full_score_permille: u16,
    pub floor_total_nodes: u8,
    pub floor_union_active_domains: u8,
    pub total_nodes: u32,
    pub total_active_nodes: u32,
    pub total_nominal_nodes: u32,
    pub total_degraded_nodes: u32,
    pub total_faulted_nodes: u32,
    pub total_stale_nodes: u32,
    pub max_degraded_nodes_observed: u8,
    pub max_faulted_nodes_observed: u8,
    pub max_stale_nodes_observed: u8,
    pub total_fleet_faults: u64,
    pub max_target_fleet_faults: u32,
    pub policy: McuFullFleetHealthPolicy,
    pub targets: Vec<McuFullFleetHealthTargetSummary>,
    pub violations: Vec<String>,
}

/// Deterministic `gaia.mcu-full-fleet-health-gate-verify` v1 receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFullFleetHealthGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub verified: bool,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub target_count: usize,
    pub worst_overall: String,
    pub worst_node_id: String,
    pub worst_domain: String,
    pub floor_fleet_full_score_permille: u16,
    pub floor_total_nodes: u8,
    pub floor_union_active_domains: u8,
    pub total_nominal_nodes: u32,
    pub total_degraded_nodes: u32,
    pub total_faulted_nodes: u32,
    pub total_stale_nodes: u32,
    pub total_fleet_faults: u64,
    pub policy: McuFullFleetHealthPolicy,
    pub violations: Vec<String>,
}

/// Recursively rejects any forbidden `min` / `min_*` / `*_min` key inside a
/// JSON payload.
pub fn reject_full_fleet_health_forbidden_min_keys(v: &Value, path: &str) -> Result<(), String> {
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                let lower = k.to_ascii_lowercase();
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if lower == "min" || lower.starts_with("min_") || lower.ends_with("_min") {
                    return Err(format!(
                        "full-fleet health payload contains forbidden `min` key `{child}`"
                    ));
                }
                reject_full_fleet_health_forbidden_min_keys(val, &child)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                reject_full_fleet_health_forbidden_min_keys(item, &format!("{path}[{i}]"))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_policy(policy: &McuFullFleetHealthPolicy) -> Result<(), String> {
    if policy.required_fleet_full_score_permille > 1_000 {
        return Err(format!(
            "required_fleet_full_score_permille {} exceeds 1000",
            policy.required_fleet_full_score_permille
        ));
    }
    if policy.required_union_active_domains > FULL_NODE_DOMAIN_COUNT {
        return Err(format!(
            "required_union_active_domains {} exceeds 7",
            policy.required_union_active_domains
        ));
    }
    Ok(())
}

fn verdict_rank(verdict: &str) -> Option<u8> {
    match verdict {
        "nominal" => Some(0),
        "degraded" => Some(1),
        "faulted" => Some(2),
        _ => None,
    }
}

fn is_valid_domain_name(name: &str) -> bool {
    FULL_FLEET_DOMAINS.contains(&name)
}

fn is_valid_node_id(id: &str) -> bool {
    if id == "none" {
        return true;
    }
    !id.is_empty()
        && id.len() <= FULL_FLEET_NODE_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn classify_fleet(total: u8, deg: u8, flt: u8, stale: u8) -> &'static str {
    if total == 0 || (flt == 0 && deg == 0 && stale == 0) {
        "nominal"
    } else if flt > 0 || stale >= total {
        "faulted"
    } else {
        "degraded"
    }
}

fn req_str<'a>(
    obj: &'a serde_json::Map<String, Value>,
    field: &str,
    ctx: &str,
) -> Result<&'a str, String> {
    obj.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}: missing or non-string `{field}`"))
}

fn req_u8(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<u8, String> {
    let raw = obj
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u8 `{field}`"))?;
    u8::try_from(raw).map_err(|_| format!("{ctx}: `{field}` value {raw} out of u8 range"))
}

fn req_u16(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<u16, String> {
    let raw = obj
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u16 `{field}`"))?;
    u16::try_from(raw).map_err(|_| format!("{ctx}: `{field}` value {raw} out of u16 range"))
}

fn req_u32(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<u32, String> {
    let raw = obj
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u32 `{field}`"))?;
    u32::try_from(raw).map_err(|_| format!("{ctx}: `{field}` value {raw} out of u32 range"))
}

fn req_mask7(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<u8, String> {
    let val = obj
        .get(field)
        .ok_or_else(|| format!("{ctx}: missing `{field}`"))?;
    let raw: u64 = if let Some(n) = val.as_u64() {
        n
    } else if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        let hex = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .ok_or_else(|| format!("{ctx}: `{field}` string `{s}` must be 0x-prefixed hex"))?;
        u64::from_str_radix(hex, 16).map_err(|_| format!("{ctx}: `{field}` invalid hex `{s}`"))?
    } else {
        return Err(format!("{ctx}: `{field}` must be integer or 0x hex string"));
    };
    if raw > u64::from(FULL_NODE_DOMAIN_MASK_ALL) {
        return Err(format!(
            "{ctx}: `{field}` 0x{raw:02x} exceeds 7-domain range 0x7F"
        ));
    }
    Ok(raw as u8)
}

fn parse_target_name(
    obj: &serde_json::Map<String, Value>,
    fallback: &str,
) -> Result<String, String> {
    if let Some(val) = obj.get("target").or_else(|| obj.get("name")) {
        let s = val
            .as_str()
            .ok_or_else(|| format!("target `{fallback}`: `target`/`name` must be a string"))?
            .trim();
        if s.is_empty() {
            return Err(format!("target `{fallback}`: `target` must be non-empty"));
        }
        return Ok(s.to_string());
    }
    Ok(fallback.to_string())
}

fn evaluate_one_target(
    obj: &serde_json::Map<String, Value>,
    fallback_name: &str,
    policy: &McuFullFleetHealthPolicy,
) -> Result<McuFullFleetHealthTargetSummary, String> {
    let target = parse_target_name(obj, fallback_name)?;
    let ctx = format!("target `{target}`");

    let overall = req_str(obj, "overall", &ctx)?.to_string();
    if verdict_rank(&overall).is_none() {
        return Err(format!(
            "{ctx}: invalid `overall` verdict `{overall}` (expected nominal|degraded|faulted)"
        ));
    }
    let worst_node_id = req_str(obj, "worst_node_id", &ctx)?.to_string();
    if !is_valid_node_id(&worst_node_id) {
        return Err(format!(
            "{ctx}: invalid `worst_node_id` `{worst_node_id}` (expected none or 1..=8 lowercase [a-z0-9_-])"
        ));
    }
    let worst_domain = req_str(obj, "worst_domain", &ctx)?.to_string();
    if worst_domain != "none" && !is_valid_domain_name(&worst_domain) {
        return Err(format!(
            "{ctx}: invalid `worst_domain` `{worst_domain}` (expected none|vision|media|runtime|platform|ops|reliability|peripherals)"
        ));
    }

    let now_ms = req_u32(obj, "now_ms", &ctx)?;
    let total_nodes = req_u8(obj, "total_nodes", &ctx)?;
    let nominal_nodes = req_u8(obj, "nominal_nodes", &ctx)?;
    let degraded_nodes = req_u8(obj, "degraded_nodes", &ctx)?;
    let faulted_nodes = req_u8(obj, "faulted_nodes", &ctx)?;
    let stale_nodes = req_u8(obj, "stale_nodes", &ctx)?;
    let fleet_full_score_permille = req_u16(obj, "fleet_full_score_permille", &ctx)?;
    let total_fleet_faults = req_u32(obj, "total_fleet_faults", &ctx)?;
    let union_active_domain_mask = req_mask7(obj, "union_active_domain_mask", &ctx)?;
    let union_active_domains = union_active_domain_mask.count_ones() as u8;

    let domain_capacity = match obj.get("domain_capacity") {
        Some(v) => {
            let raw = v
                .as_u64()
                .ok_or_else(|| format!("{ctx}: `domain_capacity` must be an integer"))?;
            let cap = u8::try_from(raw)
                .map_err(|_| format!("{ctx}: `domain_capacity` {raw} out of u8 range"))?;
            if cap != FULL_NODE_DOMAIN_COUNT {
                return Err(format!(
                    "{ctx}: `domain_capacity` is {cap} (expected {FULL_NODE_DOMAIN_COUNT})"
                ));
            }
            cap
        }
        None => FULL_NODE_DOMAIN_COUNT,
    };

    if fleet_full_score_permille > 1_000 {
        return Err(format!(
            "{ctx}: `fleet_full_score_permille` {fleet_full_score_permille} exceeds 1000"
        ));
    }

    // Strict node count parity: nominal + degraded + faulted + stale == total_nodes.
    let sum_nodes = u16::from(nominal_nodes)
        + u16::from(degraded_nodes)
        + u16::from(faulted_nodes)
        + u16::from(stale_nodes);
    if sum_nodes != u16::from(total_nodes) {
        return Err(format!(
            "{ctx}: nominal_nodes({nominal_nodes}) + degraded_nodes({degraded_nodes}) + faulted_nodes({faulted_nodes}) + stale_nodes({stale_nodes}) = {sum_nodes} does not equal total_nodes({total_nodes})"
        ));
    }
    let active_nodes = total_nodes - stale_nodes;

    // Empty-fleet invariants matching Daedalus `summary_at`.
    if total_nodes == 0 {
        if union_active_domain_mask != 0 {
            return Err(format!(
                "{ctx}: `union_active_domain_mask` is 0x{union_active_domain_mask:02x} with total_nodes=0 (expected 0x00)"
            ));
        }
        if fleet_full_score_permille != 1_000 {
            return Err(format!(
                "{ctx}: `fleet_full_score_permille` is {fleet_full_score_permille} with total_nodes=0 (expected 1000)"
            ));
        }
        if total_fleet_faults != 0 {
            return Err(format!(
                "{ctx}: `total_fleet_faults` is {total_fleet_faults} with total_nodes=0 (expected 0)"
            ));
        }
    } else {
        // Every stale node contributes 0 to score_sum and each active node contributes <= 1000.
        let max_possible_score =
            ((u32::from(active_nodes) * 1_000) / u32::from(total_nodes)) as u16;
        if fleet_full_score_permille > max_possible_score {
            return Err(format!(
                "{ctx}: `fleet_full_score_permille` {fleet_full_score_permille} exceeds upper bound {max_possible_score} for {active_nodes}/{total_nodes} active nodes"
            ));
        }
        // Every nominal node contributes 1000 to score_sum.
        let min_possible_score =
            ((u32::from(nominal_nodes) * 1_000) / u32::from(total_nodes)) as u16;
        if fleet_full_score_permille < min_possible_score {
            return Err(format!(
                "{ctx}: `fleet_full_score_permille` {fleet_full_score_permille} is below lower bound {min_possible_score} for {nominal_nodes}/{total_nodes} nominal nodes"
            ));
        }
        if stale_nodes == total_nodes && total_fleet_faults != 0 {
            return Err(format!(
                "{ctx}: `total_fleet_faults` is {total_fleet_faults} when all {total_nodes} nodes are stale (expected 0)"
            ));
        }
    }

    // Strict `overall` verdict parity matching Daedalus `classify_fleet`.
    let expected_overall = classify_fleet(total_nodes, degraded_nodes, faulted_nodes, stale_nodes);
    if overall != expected_overall {
        return Err(format!(
            "{ctx}: `overall` is `{overall}` but node counts ({nominal_nodes}N/{degraded_nodes}D/{faulted_nodes}F/{stale_nodes}S of {total_nodes}) require `{expected_overall}`"
        ));
    }

    // Strict `worst_node_id` & `worst_domain` parity matching Daedalus `summary_at`.
    let has_non_nominal = degraded_nodes > 0 || faulted_nodes > 0 || stale_nodes > 0;
    if !has_non_nominal {
        if worst_node_id != "none" {
            return Err(format!(
                "{ctx}: `worst_node_id` is `{worst_node_id}` with zero degraded/faulted/stale nodes (expected `none`)"
            ));
        }
        if worst_domain != "none" {
            return Err(format!(
                "{ctx}: `worst_domain` is `{worst_domain}` with zero degraded/faulted/stale nodes (expected `none`)"
            ));
        }
    } else {
        if worst_node_id == "none" {
            return Err(format!(
                "{ctx}: `worst_node_id` is `none` despite non-nominal nodes ({degraded_nodes}D/{faulted_nodes}F/{stale_nodes}S)"
            ));
        }
        if stale_nodes == 0 && worst_domain == "none" {
            return Err(format!(
                "{ctx}: `worst_domain` is `none` despite non-stale degraded/faulted nodes ({degraded_nodes}D/{faulted_nodes}F)"
            ));
        }
    }

    // Policy evaluation (fail-closed).
    let mut violations = Vec::new();
    if policy.required_fleet_full_score_permille > 0
        && fleet_full_score_permille < policy.required_fleet_full_score_permille
    {
        violations.push(format!(
            "{ctx}: fleet_full_score_permille {fleet_full_score_permille} < required_fleet_full_score_permille {}",
            policy.required_fleet_full_score_permille
        ));
    }
    if policy.required_total_nodes > 0 && total_nodes < policy.required_total_nodes {
        violations.push(format!(
            "{ctx}: total_nodes {total_nodes} < required_total_nodes {}",
            policy.required_total_nodes
        ));
    }
    if policy.required_union_active_domains > 0
        && union_active_domains < policy.required_union_active_domains
    {
        violations.push(format!(
            "{ctx}: union_active_domains {union_active_domains} < required_union_active_domains {}",
            policy.required_union_active_domains
        ));
    }
    if degraded_nodes > policy.max_degraded_nodes {
        violations.push(format!(
            "{ctx}: degraded_nodes {degraded_nodes} > max_degraded_nodes {}",
            policy.max_degraded_nodes
        ));
    }
    if policy.require_zero_faulted_nodes && (faulted_nodes > 0 || overall == "faulted") {
        violations.push(format!(
            "{ctx}: require_zero_faulted_nodes violated (overall=`{overall}`, faulted_nodes={faulted_nodes}, stale_nodes={stale_nodes}/{total_nodes}, worst_node=`{worst_node_id}`, worst_domain=`{worst_domain}`)"
        ));
    }
    if stale_nodes > policy.max_stale_nodes {
        violations.push(format!(
            "{ctx}: stale_nodes {stale_nodes} > max_stale_nodes {}",
            policy.max_stale_nodes
        ));
    }
    if total_fleet_faults > policy.max_total_fleet_faults {
        violations.push(format!(
            "{ctx}: total_fleet_faults {total_fleet_faults} > max_total_fleet_faults {}",
            policy.max_total_fleet_faults
        ));
    }

    Ok(McuFullFleetHealthTargetSummary {
        target,
        passed: violations.is_empty(),
        overall,
        worst_node_id,
        worst_domain,
        now_ms,
        total_nodes,
        active_nodes,
        nominal_nodes,
        degraded_nodes,
        faulted_nodes,
        stale_nodes,
        fleet_full_score_permille,
        total_fleet_faults,
        union_active_domain_mask,
        union_active_domains,
        domain_capacity,
        violations,
    })
}

/// Evaluates raw `/v1/fleet/full-health` JSON bytes (`single object`,
/// `{ "targets": [...] }`, or `[...]`) against `policy`.
pub fn evaluate_mcu_full_fleet_health_payload(
    product: &str,
    raw: &[u8],
    policy: McuFullFleetHealthPolicy,
) -> Result<McuFullFleetHealthGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("product must be non-empty".into());
    }
    validate_policy(&policy)?;

    let root: Value =
        serde_json::from_slice(raw).map_err(|e| format!("parsing full-fleet health JSON: {e}"))?;
    reject_full_fleet_health_forbidden_min_keys(&root, "")?;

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
                return Err("full-fleet health JSON array must be non-empty".into());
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
                "full-fleet health JSON must be an object, `{ targets: [...] }`, or array".into(),
            );
        }
    }

    // Deterministic target ordering & duplicate-name rejection.
    let mut seen_names = BTreeSet::new();
    for t in &targets {
        if !seen_names.insert(t.target.clone()) {
            return Err(format!("duplicate full-fleet health target `{}`", t.target));
        }
    }
    targets.sort_by(|a, b| a.target.cmp(&b.target));

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_overall = "nominal".to_string();
    let mut worst_overall_rank = 0u8;
    let mut worst_node_id = "none".to_string();
    let mut worst_domain = "none".to_string();
    let mut worst_score_tie = u16::MAX;
    let mut floor_fleet_full_score_permille = u16::MAX;
    let mut floor_total_nodes = u8::MAX;
    let mut floor_union_active_domains = u8::MAX;
    let mut total_nodes = 0u32;
    let mut total_active_nodes = 0u32;
    let mut total_nominal_nodes = 0u32;
    let mut total_degraded_nodes = 0u32;
    let mut total_faulted_nodes = 0u32;
    let mut total_stale_nodes = 0u32;
    let mut max_degraded_nodes_observed = 0u8;
    let mut max_faulted_nodes_observed = 0u8;
    let mut max_stale_nodes_observed = 0u8;
    let mut total_fleet_faults = 0u64;
    let mut max_target_fleet_faults = 0u32;
    let mut violations = Vec::new();

    for t in &targets {
        if t.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            violations.extend(t.violations.iter().cloned());
        }
        let rank = verdict_rank(&t.overall).unwrap_or(2);
        if rank > worst_overall_rank
            || (rank == worst_overall_rank
                && rank > 0
                && (worst_node_id == "none" || t.fleet_full_score_permille < worst_score_tie))
        {
            worst_overall_rank = rank;
            worst_overall = t.overall.clone();
            worst_node_id = t.worst_node_id.clone();
            worst_domain = t.worst_domain.clone();
            worst_score_tie = t.fleet_full_score_permille;
        }
        floor_fleet_full_score_permille =
            floor_fleet_full_score_permille.min(t.fleet_full_score_permille);
        floor_total_nodes = floor_total_nodes.min(t.total_nodes);
        floor_union_active_domains = floor_union_active_domains.min(t.union_active_domains);
        total_nodes += u32::from(t.total_nodes);
        total_active_nodes += u32::from(t.active_nodes);
        total_nominal_nodes += u32::from(t.nominal_nodes);
        total_degraded_nodes += u32::from(t.degraded_nodes);
        total_faulted_nodes += u32::from(t.faulted_nodes);
        total_stale_nodes += u32::from(t.stale_nodes);
        max_degraded_nodes_observed = max_degraded_nodes_observed.max(t.degraded_nodes);
        max_faulted_nodes_observed = max_faulted_nodes_observed.max(t.faulted_nodes);
        max_stale_nodes_observed = max_stale_nodes_observed.max(t.stale_nodes);
        total_fleet_faults += u64::from(t.total_fleet_faults);
        max_target_fleet_faults = max_target_fleet_faults.max(t.total_fleet_faults);
    }

    let telemetry_sha256 = Digest::of_bytes(raw).hex();
    let report = McuFullFleetHealthGateReport {
        format: MCU_FULL_FLEET_HEALTH_GATE_FORMAT.into(),
        version: MCU_FULL_FLEET_HEALTH_GATE_VERSION,
        product: product.to_string(),
        passed: failed_targets == 0,
        telemetry_sha256,
        target_count: targets.len(),
        passed_targets,
        failed_targets,
        worst_overall,
        worst_node_id,
        worst_domain,
        floor_fleet_full_score_permille,
        floor_total_nodes,
        floor_union_active_domains,
        total_nodes,
        total_active_nodes,
        total_nominal_nodes,
        total_degraded_nodes,
        total_faulted_nodes,
        total_stale_nodes,
        max_degraded_nodes_observed,
        max_faulted_nodes_observed,
        max_stale_nodes_observed,
        total_fleet_faults,
        max_target_fleet_faults,
        policy,
        targets,
        violations,
    };

    let report_val = serde_json::to_value(&report)
        .map_err(|e| format!("serializing full-fleet health report for key audit: {e}"))?;
    reject_full_fleet_health_forbidden_min_keys(&report_val, "")?;
    Ok(report)
}

/// Renders a deterministic human-readable Markdown summary for a
/// `gaia.mcu-full-fleet-health-gate` report (strictly zero `min` tokens).
pub fn render_mcu_full_fleet_health_markdown(report: &McuFullFleetHealthGateReport) -> String {
    let mut md = String::new();
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    md.push_str(&format!(
        "# MCU 7-Domain Full-Fleet Health Gate — {} ({})\n\n",
        report.product, verdict
    ));
    md.push_str(&format!(
        "- **Overall**: `{}` (worst node: `{}`, worst domain: `{}`)\n",
        report.worst_overall, report.worst_node_id, report.worst_domain
    ));
    md.push_str(&format!(
        "- **Floor Fleet Score**: `{:.1}%` (required `>= {:.1}%`)\n",
        f64::from(report.floor_fleet_full_score_permille) / 10.0,
        f64::from(report.policy.required_fleet_full_score_permille) / 10.0
    ));
    md.push_str(&format!(
        "- **Nodes**: `{}` total (`{}N / {}D / {}F / {}S`, active `{}`, floor `{}` vs req `>= {}`)\n",
        report.total_nodes,
        report.total_nominal_nodes,
        report.total_degraded_nodes,
        report.total_faulted_nodes,
        report.total_stale_nodes,
        report.total_active_nodes,
        report.floor_total_nodes,
        report.policy.required_total_nodes
    ));
    md.push_str(&format!(
        "- **Union Active Domains**: floor `{}/7` (required `>= {}/7`)\n",
        report.floor_union_active_domains, report.policy.required_union_active_domains
    ));
    md.push_str(&format!(
        "- **Total Fleet Faults**: `{}` (max per target `{}`, cap `<= {}`)\n",
        report.total_fleet_faults,
        report.max_target_fleet_faults,
        report.policy.max_total_fleet_faults
    ));
    md.push_str(&format!(
        "- **Telemetry SHA-256**: `{}`\n\n",
        report.telemetry_sha256
    ));
    md.push_str(
        "| Target | Status | Overall | Score | Nodes (N/D/F/S) | Union Dom | Mask | Worst Node | Worst Domain | Faults | Now (ms) |\n",
    );
    md.push_str("| --- | --- | --- | ---: | --- | --- | --- | --- | --- | ---: | ---: |\n");
    for t in &report.targets {
        md.push_str(&format!(
            "| `{}` | {} | `{}` | {:.1}% | `{}` ({}N/{}D/{}F/{}S) | {}/{} | `0x{:02x}` | `{}` | `{}` | {} | {} |\n",
            t.target,
            if t.passed { "PASS" } else { "FAIL" },
            t.overall,
            f64::from(t.fleet_full_score_permille) / 10.0,
            t.total_nodes,
            t.nominal_nodes,
            t.degraded_nodes,
            t.faulted_nodes,
            t.stale_nodes,
            t.union_active_domains,
            t.domain_capacity,
            t.union_active_domain_mask,
            t.worst_node_id,
            t.worst_domain,
            t.total_fleet_faults,
            t.now_ms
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

/// Independently verifies a serialized `gaia.mcu-full-fleet-health-gate` v1
/// report against `policy`, catching tampering, count/mask/verdict/score
/// inconsistency, forbidden `min` keys, or policy violations.
pub fn verify_mcu_full_fleet_health_gate_report(
    raw: &[u8],
    policy: McuFullFleetHealthPolicy,
) -> Result<McuFullFleetHealthGateVerifyReceipt, String> {
    validate_policy(&policy)?;
    let root: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing full-fleet health gate report JSON: {e}"))?;
    reject_full_fleet_health_forbidden_min_keys(&root, "")?;

    let report: McuFullFleetHealthGateReport = serde_json::from_value(root)
        .map_err(|e| format!("decoding full-fleet health gate report: {e}"))?;
    if report.format != MCU_FULL_FLEET_HEALTH_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_FULL_FLEET_HEALTH_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_FULL_FLEET_HEALTH_GATE_VERSION {
        return Err(format!(
            "unsupported report version {} (expected {MCU_FULL_FLEET_HEALTH_GATE_VERSION})",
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
    let mut calc_worst_overall = "nominal".to_string();
    let mut calc_worst_rank = 0u8;
    let mut calc_worst_node = "none".to_string();
    let mut calc_worst_domain = "none".to_string();
    let mut calc_worst_tie = u16::MAX;
    let mut calc_floor_score = u16::MAX;
    let mut calc_floor_nodes = u8::MAX;
    let mut calc_floor_domains = u8::MAX;
    let mut calc_total_nodes = 0u32;
    let mut calc_total_active = 0u32;
    let mut calc_total_nom = 0u32;
    let mut calc_total_deg = 0u32;
    let mut calc_total_flt = 0u32;
    let mut calc_total_stale = 0u32;
    let mut calc_max_deg = 0u8;
    let mut calc_max_flt = 0u8;
    let mut calc_max_stale = 0u8;
    let mut calc_total_faults = 0u64;
    let mut calc_max_target_faults = 0u32;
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
        let rank = verdict_rank(&t.overall)
            .ok_or_else(|| format!("{ctx}: invalid overall `{}`", t.overall))?;
        if !is_valid_node_id(&t.worst_node_id) {
            return Err(format!(
                "{ctx}: invalid worst_node_id `{}`",
                t.worst_node_id
            ));
        }
        if t.worst_domain != "none" && !is_valid_domain_name(&t.worst_domain) {
            return Err(format!("{ctx}: invalid worst_domain `{}`", t.worst_domain));
        }
        if t.union_active_domain_mask > FULL_NODE_DOMAIN_MASK_ALL {
            return Err(format!(
                "{ctx}: union_active_domain_mask 0x{:02x} exceeds 0x7F",
                t.union_active_domain_mask
            ));
        }
        if t.union_active_domains != t.union_active_domain_mask.count_ones() as u8 {
            return Err(format!(
                "{ctx}: union_active_domains {} != popcount(0x{:02x})",
                t.union_active_domains, t.union_active_domain_mask
            ));
        }
        if t.domain_capacity != FULL_NODE_DOMAIN_COUNT {
            return Err(format!("{ctx}: domain_capacity {} != 7", t.domain_capacity));
        }
        if t.fleet_full_score_permille > 1_000 {
            return Err(format!(
                "{ctx}: fleet_full_score_permille {} exceeds 1000",
                t.fleet_full_score_permille
            ));
        }
        let sum_nodes = u16::from(t.nominal_nodes)
            + u16::from(t.degraded_nodes)
            + u16::from(t.faulted_nodes)
            + u16::from(t.stale_nodes);
        if sum_nodes != u16::from(t.total_nodes) {
            return Err(format!(
                "{ctx}: node count sum {sum_nodes} != total_nodes {}",
                t.total_nodes
            ));
        }
        if t.active_nodes != t.total_nodes - t.stale_nodes {
            return Err(format!(
                "{ctx}: active_nodes {} != total_nodes - stale_nodes ({})",
                t.active_nodes,
                t.total_nodes - t.stale_nodes
            ));
        }
        let expected_overall = classify_fleet(
            t.total_nodes,
            t.degraded_nodes,
            t.faulted_nodes,
            t.stale_nodes,
        );
        if t.overall != expected_overall {
            return Err(format!(
                "{ctx}: overall `{}` != expected `{expected_overall}`",
                t.overall
            ));
        }
        if t.total_nodes == 0 {
            if t.union_active_domain_mask != 0
                || t.fleet_full_score_permille != 1_000
                || t.total_fleet_faults != 0
            {
                return Err(format!(
                    "{ctx}: empty fleet has inconsistent mask/score/faults"
                ));
            }
        } else {
            let max_sc = ((u32::from(t.active_nodes) * 1_000) / u32::from(t.total_nodes)) as u16;
            let min_sc = ((u32::from(t.nominal_nodes) * 1_000) / u32::from(t.total_nodes)) as u16;
            if t.fleet_full_score_permille > max_sc || t.fleet_full_score_permille < min_sc {
                return Err(format!(
                    "{ctx}: fleet_full_score_permille {} outside valid bounds [{min_sc}, {max_sc}]",
                    t.fleet_full_score_permille
                ));
            }
            if t.stale_nodes == t.total_nodes && t.total_fleet_faults != 0 {
                return Err(format!(
                    "{ctx}: total_fleet_faults {} must be 0 when all nodes are stale",
                    t.total_fleet_faults
                ));
            }
        }
        let has_non_nom = t.degraded_nodes > 0 || t.faulted_nodes > 0 || t.stale_nodes > 0;
        if !has_non_nom && (t.worst_node_id != "none" || t.worst_domain != "none") {
            return Err(format!(
                "{ctx}: nominal fleet must have worst_node_id=`none` and worst_domain=`none`"
            ));
        }
        if has_non_nom && t.worst_node_id == "none" {
            return Err(format!(
                "{ctx}: non-nominal fleet must identify worst_node_id"
            ));
        }
        if has_non_nom && t.stale_nodes == 0 && t.worst_domain == "none" {
            return Err(format!(
                "{ctx}: non-stale degraded/faulted fleet must identify worst_domain"
            ));
        }

        if t.passed {
            calc_passed += 1;
        } else {
            calc_failed += 1;
        }
        if rank > calc_worst_rank
            || (rank == calc_worst_rank
                && rank > 0
                && (calc_worst_node == "none" || t.fleet_full_score_permille < calc_worst_tie))
        {
            calc_worst_rank = rank;
            calc_worst_overall = t.overall.clone();
            calc_worst_node = t.worst_node_id.clone();
            calc_worst_domain = t.worst_domain.clone();
            calc_worst_tie = t.fleet_full_score_permille;
        }
        calc_floor_score = calc_floor_score.min(t.fleet_full_score_permille);
        calc_floor_nodes = calc_floor_nodes.min(t.total_nodes);
        calc_floor_domains = calc_floor_domains.min(t.union_active_domains);
        calc_total_nodes += u32::from(t.total_nodes);
        calc_total_active += u32::from(t.active_nodes);
        calc_total_nom += u32::from(t.nominal_nodes);
        calc_total_deg += u32::from(t.degraded_nodes);
        calc_total_flt += u32::from(t.faulted_nodes);
        calc_total_stale += u32::from(t.stale_nodes);
        calc_max_deg = calc_max_deg.max(t.degraded_nodes);
        calc_max_flt = calc_max_flt.max(t.faulted_nodes);
        calc_max_stale = calc_max_stale.max(t.stale_nodes);
        calc_total_faults += u64::from(t.total_fleet_faults);
        calc_max_target_faults = calc_max_target_faults.max(t.total_fleet_faults);

        // Independently enforce verifier's policy.
        if policy.required_fleet_full_score_permille > 0
            && t.fleet_full_score_permille < policy.required_fleet_full_score_permille
        {
            policy_violations.push(format!(
                "{ctx}: fleet_full_score_permille {} < required_fleet_full_score_permille {}",
                t.fleet_full_score_permille, policy.required_fleet_full_score_permille
            ));
        }
        if policy.required_total_nodes > 0 && t.total_nodes < policy.required_total_nodes {
            policy_violations.push(format!(
                "{ctx}: total_nodes {} < required_total_nodes {}",
                t.total_nodes, policy.required_total_nodes
            ));
        }
        if policy.required_union_active_domains > 0
            && t.union_active_domains < policy.required_union_active_domains
        {
            policy_violations.push(format!(
                "{ctx}: union_active_domains {} < required_union_active_domains {}",
                t.union_active_domains, policy.required_union_active_domains
            ));
        }
        if t.degraded_nodes > policy.max_degraded_nodes {
            policy_violations.push(format!(
                "{ctx}: degraded_nodes {} > max_degraded_nodes {}",
                t.degraded_nodes, policy.max_degraded_nodes
            ));
        }
        if policy.require_zero_faulted_nodes && (t.faulted_nodes > 0 || t.overall == "faulted") {
            policy_violations.push(format!(
                "{ctx}: require_zero_faulted_nodes violated (overall=`{}`, faulted_nodes={})",
                t.overall, t.faulted_nodes
            ));
        }
        if t.stale_nodes > policy.max_stale_nodes {
            policy_violations.push(format!(
                "{ctx}: stale_nodes {} > max_stale_nodes {}",
                t.stale_nodes, policy.max_stale_nodes
            ));
        }
        if t.total_fleet_faults > policy.max_total_fleet_faults {
            policy_violations.push(format!(
                "{ctx}: total_fleet_faults {} > max_total_fleet_faults {}",
                t.total_fleet_faults, policy.max_total_fleet_faults
            ));
        }
    }

    if report.passed_targets != calc_passed
        || report.failed_targets != calc_failed
        || report.passed != (calc_failed == 0)
        || report.worst_overall != calc_worst_overall
        || report.worst_node_id != calc_worst_node
        || report.worst_domain != calc_worst_domain
        || report.floor_fleet_full_score_permille != calc_floor_score
        || report.floor_total_nodes != calc_floor_nodes
        || report.floor_union_active_domains != calc_floor_domains
        || report.total_nodes != calc_total_nodes
        || report.total_active_nodes != calc_total_active
        || report.total_nominal_nodes != calc_total_nom
        || report.total_degraded_nodes != calc_total_deg
        || report.total_faulted_nodes != calc_total_flt
        || report.total_stale_nodes != calc_total_stale
        || report.max_degraded_nodes_observed != calc_max_deg
        || report.max_faulted_nodes_observed != calc_max_flt
        || report.max_stale_nodes_observed != calc_max_stale
        || report.total_fleet_faults != calc_total_faults
        || report.max_target_fleet_faults != calc_max_target_faults
    {
        return Err(
            "report rollups do not match recomputed target metrics (tamper detected)".into(),
        );
    }

    if !report.passed {
        return Err(format!(
            "full-fleet health gate report did not pass: {}",
            report.violations.join("; ")
        ));
    }
    if !policy_violations.is_empty() {
        return Err(format!(
            "full-fleet health gate report violates verifier policy: {}",
            policy_violations.join("; ")
        ));
    }

    Ok(McuFullFleetHealthGateVerifyReceipt {
        format: MCU_FULL_FLEET_HEALTH_GATE_VERIFY_FORMAT.into(),
        version: MCU_FULL_FLEET_HEALTH_GATE_VERSION,
        product: report.product,
        verified: true,
        report_sha256: Digest::of_bytes(raw).hex(),
        telemetry_sha256: report.telemetry_sha256,
        target_count: report.target_count,
        worst_overall: calc_worst_overall,
        worst_node_id: calc_worst_node,
        worst_domain: calc_worst_domain,
        floor_fleet_full_score_permille: calc_floor_score,
        floor_total_nodes: calc_floor_nodes,
        floor_union_active_domains: calc_floor_domains,
        total_nominal_nodes: calc_total_nom,
        total_degraded_nodes: calc_total_deg,
        total_faulted_nodes: calc_total_flt,
        total_stale_nodes: calc_total_stale,
        total_fleet_faults: calc_total_faults,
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
    required_fleet_full_score_permille: i64,
    required_total_nodes: i64,
    required_union_active_domains: i64,
    max_degraded_nodes: i64,
    require_zero_faulted_nodes: bool,
    max_stale_nodes: i64,
    max_total_fleet_faults: i64,
) -> Result<McuFullFleetHealthPolicy, String> {
    let policy = McuFullFleetHealthPolicy {
        required_fleet_full_score_permille: u16::try_from(required_fleet_full_score_permille)
            .map_err(|_| {
                format!(
                    "invalid required_fleet_full_score_permille {required_fleet_full_score_permille}"
                )
            })?,
        required_total_nodes: u8::try_from(required_total_nodes)
            .map_err(|_| format!("invalid required_total_nodes {required_total_nodes}"))?,
        required_union_active_domains: u8::try_from(required_union_active_domains).map_err(
            |_| format!("invalid required_union_active_domains {required_union_active_domains}"),
        )?,
        max_degraded_nodes: u8::try_from(max_degraded_nodes)
            .map_err(|_| format!("invalid max_degraded_nodes {max_degraded_nodes}"))?,
        require_zero_faulted_nodes,
        max_stale_nodes: u8::try_from(max_stale_nodes)
            .map_err(|_| format!("invalid max_stale_nodes {max_stale_nodes}"))?,
        max_total_fleet_faults: u32::try_from(max_total_fleet_faults)
            .map_err(|_| format!("invalid max_total_fleet_faults {max_total_fleet_faults}"))?,
    };
    validate_policy(&policy)?;
    Ok(policy)
}

/// Evaluates an MCU `/v1/fleet/full-health` 7-domain fleet rollup receipt
/// artifact against configurable policy thresholds and emits deterministic
/// JSON + Markdown reports.
#[node(
    id = "gaia.report.mcu-full-fleet-health-gate",
    inputs(
        store,
        product,
        full_fleet_health,
        required_fleet_full_score_permille,
        required_total_nodes,
        required_union_active_domains,
        max_degraded_nodes,
        require_zero_faulted_nodes,
        max_stale_nodes,
        max_total_fleet_faults,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_full_fleet_health_gate(
    store: &str,
    product: &str,
    full_fleet_health: Artifact,
    required_fleet_full_score_permille: i64,
    required_total_nodes: i64,
    required_union_active_domains: i64,
    max_degraded_nodes: i64,
    require_zero_faulted_nodes: bool,
    max_stale_nodes: i64,
    max_total_fleet_faults: i64,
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
        resolve_artifact_file(&store, &full_fleet_health, "full_fleet_health").map_err(fail)?;
    let policy = parse_policy_inputs(
        required_fleet_full_score_permille,
        required_total_nodes,
        required_union_active_domains,
        max_degraded_nodes,
        require_zero_faulted_nodes,
        max_stale_nodes,
        max_total_fleet_faults,
    )
    .map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("full_fleet_health", tel_obj.digest)
        .config("product", product)
        .config(
            "required_fleet_full_score_permille",
            policy.required_fleet_full_score_permille.to_string(),
        )
        .config(
            "required_total_nodes",
            policy.required_total_nodes.to_string(),
        )
        .config(
            "required_union_active_domains",
            policy.required_union_active_domains.to_string(),
        )
        .config("max_degraded_nodes", policy.max_degraded_nodes.to_string())
        .config(
            "require_zero_faulted_nodes",
            policy.require_zero_faulted_nodes.to_string(),
        )
        .config("max_stale_nodes", policy.max_stale_nodes.to_string())
        .config(
            "max_total_fleet_faults",
            policy.max_total_fleet_faults.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new("full-fleet-health-gate.json")),
            ("summary", Path::new("full-fleet-health-gate.md")),
        ],
        |work| {
            let raw = std::fs::read(&tel_path)
                .map_err(|e| fail(format!("reading full_fleet_health artifact: {e}")))?;
            let report =
                evaluate_mcu_full_fleet_health_payload(product, &raw, policy).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "MCU 7-domain full-fleet health gate failed for `{product}`: {}",
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing full-fleet-health-gate.json: {e}")))?;
            let md = render_mcu_full_fleet_health_markdown(&report);
            std::fs::write(work.dir().join("full-fleet-health-gate.json"), json)
                .map_err(|e| fail(format!("writing full-fleet-health-gate.json: {e}")))?;
            std::fs::write(work.dir().join("full-fleet-health-gate.md"), md)
                .map_err(|e| fail(format!("writing full-fleet-health-gate.md: {e}")))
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

/// Offline fail-closed verifier node for `gaia.mcu-full-fleet-health-gate`
/// reports; emits a `gaia.mcu-full-fleet-health-gate-verify` v1 receipt.
#[node(
    id = "gaia.check.mcu-full-fleet-health-gate",
    inputs(
        store,
        report,
        required_fleet_full_score_permille,
        required_total_nodes,
        required_union_active_domains,
        max_degraded_nodes,
        require_zero_faulted_nodes,
        max_stale_nodes,
        max_total_fleet_faults
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_full_fleet_health_gate(
    store: &str,
    report: Artifact,
    required_fleet_full_score_permille: i64,
    required_total_nodes: i64,
    required_union_active_domains: i64,
    max_degraded_nodes: i64,
    require_zero_faulted_nodes: bool,
    max_stale_nodes: i64,
    max_total_fleet_faults: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;
    let policy = parse_policy_inputs(
        required_fleet_full_score_permille,
        required_total_nodes,
        required_union_active_domains,
        max_degraded_nodes,
        require_zero_faulted_nodes,
        max_stale_nodes,
        max_total_fleet_faults,
    )
    .map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("report", rep_obj.digest)
        .config(
            "required_fleet_full_score_permille",
            policy.required_fleet_full_score_permille.to_string(),
        )
        .config(
            "required_total_nodes",
            policy.required_total_nodes.to_string(),
        )
        .config(
            "required_union_active_domains",
            policy.required_union_active_domains.to_string(),
        )
        .config("max_degraded_nodes", policy.max_degraded_nodes.to_string())
        .config(
            "require_zero_faulted_nodes",
            policy.require_zero_faulted_nodes.to_string(),
        )
        .config("max_stale_nodes", policy.max_stale_nodes.to_string())
        .config(
            "max_total_fleet_faults",
            policy.max_total_fleet_faults.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new("full-fleet-health-gate-verify.json"))],
        |work| {
            let raw = std::fs::read(&rep_path)
                .map_err(|e| fail(format!("reading report artifact: {e}")))?;
            let receipt = verify_mcu_full_fleet_health_gate_report(&raw, policy).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&receipt).map_err(|e| {
                fail(format!(
                    "serializing full-fleet-health-gate-verify.json: {e}"
                ))
            })?;
            std::fs::write(work.dir().join("full-fleet-health-gate-verify.json"), json)
                .map_err(|e| fail(format!("writing full-fleet-health-gate-verify.json: {e}")))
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

    fn nominal_payload() -> serde_json::Value {
        serde_json::json!({
            "overall": "nominal",
            "worst_node_id": "none",
            "worst_domain": "none",
            "now_ms": 12000,
            "total_nodes": 3,
            "nominal_nodes": 3,
            "degraded_nodes": 0,
            "faulted_nodes": 0,
            "stale_nodes": 0,
            "fleet_full_score_permille": 1000,
            "total_fleet_faults": 0,
            "union_active_domain_mask": 127,
            "domain_capacity": 7
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_full_fleet_health_reproducibly() {
        let single_raw = serde_json::to_vec(&nominal_payload()).expect("ser");
        let policy = McuFullFleetHealthPolicy::default();
        let rep = evaluate_mcu_full_fleet_health_payload("fleet-demo", &single_raw, policy)
            .expect("eval single");
        assert!(rep.passed);
        assert_eq!(rep.target_count, 1);
        assert_eq!(rep.worst_overall, "nominal");
        assert_eq!(rep.worst_node_id, "none");
        assert_eq!(rep.worst_domain, "none");
        assert_eq!(rep.floor_fleet_full_score_permille, 1000);
        assert_eq!(rep.floor_total_nodes, 3);
        assert_eq!(rep.floor_union_active_domains, 7);
        assert_eq!(rep.total_nominal_nodes, 3);
        assert_eq!(rep.total_fleet_faults, 0);

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("ser rep");
        let verified =
            verify_mcu_full_fleet_health_gate_report(&rep_bytes, policy).expect("verify");
        assert!(verified.verified);
        assert_eq!(verified.format, MCU_FULL_FLEET_HEALTH_GATE_VERIFY_FORMAT);

        let md = render_mcu_full_fleet_health_markdown(&rep);
        assert!(md.contains("MCU 7-Domain Full-Fleet Health Gate"));
        assert!(md.contains("100.0%"));
        assert!(!md.contains("min_"));

        // Multi-target `{ "targets": [...] }` and `[...]` array payloads with hex mask.
        let mut t_b = nominal_payload();
        t_b["target"] = serde_json::json!("cell-b");
        t_b["union_active_domain_mask"] = serde_json::json!("0x7f");
        let mut t_a = nominal_payload();
        t_a["target"] = serde_json::json!("cell-a");
        t_a["total_nodes"] = serde_json::json!(2);
        t_a["nominal_nodes"] = serde_json::json!(2);

        let wrapped =
            serde_json::to_vec(&serde_json::json!({ "targets": [t_b.clone(), t_a.clone()] }))
                .expect("ser wrapped");
        let rep_w = evaluate_mcu_full_fleet_health_payload("fleet-demo", &wrapped, policy)
            .expect("eval wrapped");
        assert!(rep_w.passed);
        assert_eq!(rep_w.target_count, 2);
        assert_eq!(rep_w.targets[0].target, "cell-a");
        assert_eq!(rep_w.targets[1].target, "cell-b");
        assert_eq!(rep_w.floor_total_nodes, 2);
        assert_eq!(rep_w.total_nodes, 5);

        let arr_raw = serde_json::to_vec(&serde_json::json!([t_b, t_a])).expect("ser arr");
        let rep_a = evaluate_mcu_full_fleet_health_payload("fleet-demo", &arr_raw, policy)
            .expect("eval arr");
        assert_eq!(rep_a.targets, rep_w.targets);
    }

    #[test]
    fn fails_closed_on_invariants_policy_thresholds_tampering_and_min_keys() {
        let policy = McuFullFleetHealthPolicy::default();

        // 1. Mask > 0x7F
        let mut bad_mask = nominal_payload();
        bad_mask["union_active_domain_mask"] = serde_json::json!(128);
        let err = evaluate_mcu_full_fleet_health_payload(
            "demo",
            &serde_json::to_vec(&bad_mask).expect("s"),
            policy,
        )
        .expect_err("expected failure");
        assert!(err.contains("exceeds 7-domain range 0x7F"), "{err}");

        // 2. Node count parity mismatch
        let mut bad_sum = nominal_payload();
        bad_sum["nominal_nodes"] = serde_json::json!(2);
        let err = evaluate_mcu_full_fleet_health_payload(
            "demo",
            &serde_json::to_vec(&bad_sum).expect("s"),
            policy,
        )
        .expect_err("expected failure");
        assert!(err.contains("does not equal total_nodes"), "{err}");

        // 3. Overall verdict parity mismatch
        let mut bad_overall = nominal_payload();
        bad_overall["overall"] = serde_json::json!("degraded");
        let err = evaluate_mcu_full_fleet_health_payload(
            "demo",
            &serde_json::to_vec(&bad_overall).expect("s"),
            policy,
        )
        .expect_err("expected failure");
        assert!(err.contains("require `nominal`"), "{err}");

        // 4. Stale >= total requires overall == "faulted"
        let mut all_stale = nominal_payload();
        all_stale["overall"] = serde_json::json!("degraded");
        all_stale["worst_node_id"] = serde_json::json!("cam-01");
        all_stale["nominal_nodes"] = serde_json::json!(0);
        all_stale["stale_nodes"] = serde_json::json!(3);
        all_stale["fleet_full_score_permille"] = serde_json::json!(0);
        let err = evaluate_mcu_full_fleet_health_payload(
            "demo",
            &serde_json::to_vec(&all_stale).expect("s"),
            policy,
        )
        .expect_err("expected failure");
        assert!(err.contains("require `faulted`"), "{err}");

        // 5. Forged score above upper bound when stale node present
        let mut bad_score = nominal_payload();
        bad_score["overall"] = serde_json::json!("degraded");
        bad_score["worst_node_id"] = serde_json::json!("cam-02");
        bad_score["nominal_nodes"] = serde_json::json!(2);
        bad_score["stale_nodes"] = serde_json::json!(1);
        bad_score["fleet_full_score_permille"] = serde_json::json!(900);
        let err = evaluate_mcu_full_fleet_health_payload(
            "demo",
            &serde_json::to_vec(&bad_score).expect("s"),
            policy,
        )
        .expect_err("expected failure");
        assert!(err.contains("exceeds upper bound"), "{err}");

        // 6. Forbidden `min` key
        let mut bad_min = nominal_payload();
        bad_min["min_score"] = serde_json::json!(800);
        let err = evaluate_mcu_full_fleet_health_payload(
            "demo",
            &serde_json::to_vec(&bad_min).expect("s"),
            policy,
        )
        .expect_err("expected failure");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 7. Policy violations (degraded + low score + stale + faults + union domains)
        let mut deg = nominal_payload();
        deg["overall"] = serde_json::json!("degraded");
        deg["worst_node_id"] = serde_json::json!("node-2");
        deg["worst_domain"] = serde_json::json!("peripherals");
        deg["nominal_nodes"] = serde_json::json!(1);
        deg["degraded_nodes"] = serde_json::json!(1);
        deg["stale_nodes"] = serde_json::json!(1);
        deg["fleet_full_score_permille"] = serde_json::json!(600);
        deg["total_fleet_faults"] = serde_json::json!(2);
        deg["union_active_domain_mask"] = serde_json::json!(63);
        let rep = evaluate_mcu_full_fleet_health_payload(
            "demo",
            &serde_json::to_vec(&deg).expect("s"),
            policy,
        )
        .expect("eval degraded");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("required_fleet_full_score_permille"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("required_union_active_domains"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_degraded_nodes"))
        );
        assert!(rep.violations.iter().any(|v| v.contains("max_stale_nodes")));
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_total_fleet_faults"))
        );

        // 8. Tamper detection in verifier
        let good = evaluate_mcu_full_fleet_health_payload(
            "demo",
            &serde_json::to_vec(&nominal_payload()).expect("s"),
            policy,
        )
        .expect("eval good");
        let mut tampered = serde_json::to_value(&good).expect("val");
        tampered["floor_fleet_full_score_permille"] = serde_json::json!(999);
        let err = verify_mcu_full_fleet_health_gate_report(
            &serde_json::to_vec(&tampered).expect("s"),
            policy,
        )
        .expect_err("expected failure");
        assert!(err.contains("tamper detected"), "{err}");
    }
}
