//! `gaia.report.mcu-full-node-health-gate` and `gaia.check.mcu-full-node-health-gate`:
//! deterministic, fail-closed release-gate evaluator and offline verifier for
//! MCU 7-domain full-node health crown receipts (`McuFullNodeHealthReceipt` /
//! `/v1/node/full-health`, Daedalus commit `4b38e197`).
//!
//! Ingests verbatim `/v1/node/full-health` JSON (`full-node-health.json`)
//! emitted by `write_full_node_health_receipt_json` (single-object,
//! `{ "targets": [...] }`, or `[...]` array shapes), verifies 7-domain parity
//! (`vision`, `media`, `runtime`, `platform`, `ops`, `reliability`,
//! `peripherals`), `active_domain_mask <= 0x7F`, count, full-score, per-domain
//! score, fault-count, `overall`, and `worst_domain` parity, and enforces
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

/// Report format identifier for `gaia.report.mcu-full-node-health-gate`.
pub const MCU_FULL_NODE_HEALTH_GATE_FORMAT: &str = "gaia.mcu-full-node-health-gate";
/// Report schema version for `gaia.report.mcu-full-node-health-gate`.
pub const MCU_FULL_NODE_HEALTH_GATE_VERSION: u32 = 1;
/// Verify receipt format identifier for `gaia.check.mcu-full-node-health-gate`.
pub const MCU_FULL_NODE_HEALTH_GATE_VERIFY_FORMAT: &str = "gaia.mcu-full-node-health-gate-verify";
/// Verify receipt schema version for `gaia.check.mcu-full-node-health-gate`.
pub const MCU_FULL_NODE_HEALTH_GATE_VERIFY_VERSION: u32 = 1;

/// Canonical 7 full-node health domains in bitmask order (`0..=6`).
pub const FULL_NODE_DOMAIN_NAMES: [&str; 7] = [
    "vision",
    "media",
    "runtime",
    "platform",
    "ops",
    "reliability",
    "peripherals",
];

const REPORT_NAME: &str = "gaia.report.mcu-full-node-health-gate";
const CHECK_NAME: &str = "gaia.check.mcu-full-node-health-gate";
const RECIPE_VERSION: u32 = 1;

/// Configurable policy thresholds for `gaia.report.mcu-full-node-health-gate`
/// and `gaia.check.mcu-full-node-health-gate` (strictly zero `min_*` field names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFullNodeHealthPolicy {
    /// Required floor on `full_score_permille` (`0..=1000`; `0` disables).
    pub required_full_score_permille: u16,
    /// Required floor on active domain count (`0..=7`; `0` disables).
    pub required_active_domains: u8,
    /// Required floor on every present domain's `score_permille` (`0..=1000`; `0` disables).
    pub required_domain_score_permille: u16,
    /// Maximum permitted `degraded_count` per target (`0..=7`).
    pub max_degraded_count: u8,
    /// When `true`, any `faulted_count > 0` or `overall == "faulted"` fails.
    pub require_zero_faulted_count: bool,
    /// Maximum permitted `total_faults` per target.
    pub max_total_faults: u32,
}

impl Default for McuFullNodeHealthPolicy {
    fn default() -> Self {
        Self {
            required_full_score_permille: 850,
            required_active_domains: 7,
            required_domain_score_permille: 800,
            max_degraded_count: 0,
            require_zero_faulted_count: true,
            max_total_faults: 0,
        }
    }
}

/// Per-domain evaluated entry inside one full-node health receipt target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FullNodeDomainReport {
    pub name: String,
    pub present: bool,
    pub verdict: String,
    pub score_permille: u16,
}

/// Evaluated 7-domain full-node health receipt for one target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFullNodeHealthTargetReport {
    pub label: String,
    pub overall: String,
    pub worst_domain: String,
    pub active_domain_mask: u8,
    pub active_domain_count: u8,
    pub nominal_count: u8,
    pub degraded_count: u8,
    pub faulted_count: u8,
    pub full_score_permille: u16,
    pub floor_domain_score_permille: u16,
    pub total_faults: u32,
    pub domains: Vec<FullNodeDomainReport>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Complete report emitted by `gaia.report.mcu-full-node-health-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFullNodeHealthGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub telemetry_sha256: String,
    pub policy: McuFullNodeHealthPolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_overall: String,
    pub worst_domain: String,
    pub floor_full_score_permille: u16,
    pub floor_domain_score_permille: u16,
    pub floor_active_domains: u8,
    pub total_active_domains: u64,
    pub total_nominal_domains: u64,
    pub total_degraded_domains: u64,
    pub total_faulted_domains: u64,
    pub worst_degraded_count: u8,
    pub worst_faulted_count: u8,
    pub total_faults: u64,
    pub worst_target_faults: u32,
    pub targets: Vec<McuFullNodeHealthTargetReport>,
    pub violations: Vec<String>,
}

/// Fail-closed verification receipt emitted by `gaia.check.mcu-full-node-health-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFullNodeHealthGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub product: String,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub policy: McuFullNodeHealthPolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_overall: String,
    pub worst_domain: String,
    pub floor_full_score_permille: u16,
    pub floor_domain_score_permille: u16,
    pub floor_active_domains: u8,
    pub total_active_domains: u64,
    pub total_nominal_domains: u64,
    pub total_degraded_domains: u64,
    pub total_faulted_domains: u64,
    pub worst_degraded_count: u8,
    pub worst_faulted_count: u8,
    pub total_faults: u64,
    pub worst_target_faults: u32,
    pub violations: Vec<String>,
}

/// Recursively rejects any forbidden `min` / `min_*` / `*_min` key inside a
/// full-node health JSON payload or report.
pub fn reject_full_node_health_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if lower == "min" || lower.starts_with("min_") || lower.ends_with("_min") {
                    return Err(format!(
                        "full-node health payload contains forbidden `min` key `{child}`"
                    ));
                }
                reject_full_node_health_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child = format!("{path}[{idx}]");
                reject_full_node_health_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_policy(policy: &McuFullNodeHealthPolicy) -> Result<(), String> {
    if policy.required_full_score_permille > 1_000 {
        return Err(format!(
            "required_full_score_permille {} exceeds 1000",
            policy.required_full_score_permille
        ));
    }
    if policy.required_active_domains > 7 {
        return Err(format!(
            "required_active_domains {} exceeds 7",
            policy.required_active_domains
        ));
    }
    if policy.required_domain_score_permille > 1_000 {
        return Err(format!(
            "required_domain_score_permille {} exceeds 1000",
            policy.required_domain_score_permille
        ));
    }
    if policy.max_degraded_count > 7 {
        return Err(format!(
            "max_degraded_count {} exceeds 7",
            policy.max_degraded_count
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

fn domain_index(name: &str) -> Option<usize> {
    FULL_NODE_DOMAIN_NAMES.iter().position(|&d| d == name)
}

fn req_str<'a>(
    obj: &'a serde_json::Map<String, Value>,
    field: &str,
    ctx: &str,
) -> Result<&'a str, String> {
    obj.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}: missing string `{field}`"))
}

fn req_bool(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<bool, String> {
    obj.get(field)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{ctx}: missing boolean `{field}`"))
}

fn req_u64(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<u64, String> {
    obj.get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing non-negative integer `{field}`"))
}

fn req_u8(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<u8, String> {
    let raw = req_u64(obj, field, ctx)?;
    u8::try_from(raw).map_err(|_| format!("{ctx}: `{field}` value {raw} exceeds u8"))
}

fn req_u16(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<u16, String> {
    let raw = req_u64(obj, field, ctx)?;
    u16::try_from(raw).map_err(|_| format!("{ctx}: `{field}` value {raw} exceeds u16"))
}

fn req_u32(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<u32, String> {
    let raw = req_u64(obj, field, ctx)?;
    u32::try_from(raw).map_err(|_| format!("{ctx}: `{field}` value {raw} exceeds u32"))
}

fn parse_domain_mask(
    obj: &serde_json::Map<String, Value>,
    field: &str,
    ctx: &str,
) -> Result<u8, String> {
    let Some(val) = obj.get(field) else {
        return Err(format!("{ctx}: missing `{field}`"));
    };
    let raw: u64 = if let Some(n) = val.as_u64() {
        n
    } else if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        let hex = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .ok_or_else(|| format!("{ctx}: `{field}` string `{s}` must be 0x-prefixed hex"))?;
        u64::from_str_radix(hex, 16)
            .map_err(|e| format!("{ctx}: invalid hex `{field}` `{s}`: {e}"))?
    } else {
        return Err(format!(
            "{ctx}: `{field}` must be a non-negative integer or 0x-prefixed hex string"
        ));
    };
    if raw > 0x7F {
        return Err(format!(
            "{ctx}: `{field}` 0x{raw:02x} exceeds 7-domain range 0x7F"
        ));
    }
    Ok(raw as u8)
}

fn evaluate_one_target(
    val: &Value,
    default_label: &str,
    policy: &McuFullNodeHealthPolicy,
) -> Result<McuFullNodeHealthTargetReport, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("target `{default_label}` must be a JSON object"))?;
    let label = obj
        .get("label")
        .or_else(|| obj.get("target"))
        .or_else(|| obj.get("node"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_label)
        .to_string();
    let ctx = format!("target `{label}`");

    let overall = req_str(obj, "overall", &ctx)?.to_string();
    if verdict_rank(&overall).is_none() {
        return Err(format!(
            "{ctx}: invalid `overall` verdict `{overall}` (expected nominal|degraded|faulted)"
        ));
    }

    let worst_domain = req_str(obj, "worst_domain", &ctx)?.to_string();
    if worst_domain != "none" && domain_index(&worst_domain).is_none() {
        return Err(format!(
            "{ctx}: invalid `worst_domain` `{worst_domain}` (expected none|vision|media|runtime|platform|ops|reliability|peripherals)"
        ));
    }

    let active_domain_mask = parse_domain_mask(obj, "active_domain_mask", &ctx)?;
    let active_domain_count = active_domain_mask.count_ones() as u8;

    let nominal_count = req_u8(obj, "nominal_count", &ctx)?;
    let degraded_count = req_u8(obj, "degraded_count", &ctx)?;
    let faulted_count = req_u8(obj, "faulted_count", &ctx)?;
    let sum_counts =
        u16::from(nominal_count) + u16::from(degraded_count) + u16::from(faulted_count);
    if sum_counts != u16::from(active_domain_count) {
        return Err(format!(
            "{ctx}: nominal_count({nominal_count}) + degraded_count({degraded_count}) + faulted_count({faulted_count}) = {sum_counts} does not equal active_domain_mask popcount {active_domain_count} (mask 0x{active_domain_mask:02x})"
        ));
    }

    let full_score_permille = req_u16(obj, "full_score_permille", &ctx)?;
    if full_score_permille > 1_000 {
        return Err(format!(
            "{ctx}: `full_score_permille` {full_score_permille} exceeds 1000"
        ));
    }
    if degraded_count == 0 && faulted_count == 0 && full_score_permille != 1_000 {
        return Err(format!(
            "{ctx}: `full_score_permille` is {full_score_permille} with zero degraded/faulted domains (expected 1000)"
        ));
    }

    let total_faults = req_u32(obj, "total_faults", &ctx)?;
    if active_domain_mask == 0 && total_faults != 0 {
        return Err(format!(
            "{ctx}: `total_faults` is {total_faults} with active_domain_mask=0x00 (expected 0)"
        ));
    }

    let domains_arr = obj
        .get("domains")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{ctx}: missing `domains` array"))?;
    if domains_arr.len() != FULL_NODE_DOMAIN_NAMES.len() {
        return Err(format!(
            "{ctx}: `domains` length is {}, expected {}",
            domains_arr.len(),
            FULL_NODE_DOMAIN_NAMES.len()
        ));
    }

    let mut ordered: [Option<FullNodeDomainReport>; 7] = Default::default();
    let mut seen = BTreeSet::new();
    for (idx, item) in domains_arr.iter().enumerate() {
        let dctx = format!("{ctx}.domains[{idx}]");
        let dobj = item
            .as_object()
            .ok_or_else(|| format!("{dctx}: domain entry must be a JSON object"))?;
        let dname = req_str(dobj, "name", &dctx)?;
        let Some(canon_idx) = domain_index(dname) else {
            return Err(format!(
                "{dctx}: unknown domain name `{dname}` (expected vision|media|runtime|platform|ops|reliability|peripherals)"
            ));
        };
        if !seen.insert(canon_idx) {
            return Err(format!("{dctx}: duplicate domain `{dname}`"));
        }
        let present = req_bool(dobj, "present", &dctx)?;
        let expected_present = (active_domain_mask & (1u8 << canon_idx)) != 0;
        if present != expected_present {
            return Err(format!(
                "{dctx}: domain `{dname}` present={present} contradicts active_domain_mask 0x{active_domain_mask:02x}"
            ));
        }
        let verdict = req_str(dobj, "verdict", &dctx)?.to_string();
        if verdict_rank(&verdict).is_none() {
            return Err(format!(
                "{dctx}: invalid domain verdict `{verdict}` (expected nominal|degraded|faulted)"
            ));
        }
        let score_permille = req_u16(dobj, "score_permille", &dctx)?;
        if score_permille > 1_000 {
            return Err(format!(
                "{dctx}: domain `{dname}` score_permille {score_permille} exceeds 1000"
            ));
        }
        if !present && (verdict != "nominal" || score_permille != 0) {
            return Err(format!(
                "{dctx}: absent domain `{dname}` must have verdict=`nominal` and score_permille=0 (got verdict=`{verdict}`, score_permille={score_permille})"
            ));
        }
        ordered[canon_idx] = Some(FullNodeDomainReport {
            name: dname.to_string(),
            present,
            verdict,
            score_permille,
        });
    }

    let mut domains = Vec::with_capacity(FULL_NODE_DOMAIN_NAMES.len());
    for (idx, slot) in ordered.into_iter().enumerate() {
        let entry = slot.ok_or_else(|| {
            format!(
                "{ctx}: missing canonical domain `{}`",
                FULL_NODE_DOMAIN_NAMES[idx]
            )
        })?;
        domains.push(entry);
    }

    // Recompute counts, overall, worst_domain (matching Daedalus 4b38e197 tie-break),
    // and floor present domain score.
    let mut calc_nom = 0u8;
    let mut calc_deg = 0u8;
    let mut calc_flt = 0u8;
    let mut worst_rank = 0u8;
    let mut worst_score = u16::MAX;
    let mut calc_worst_domain: &str = "none";
    let mut floor_domain_score: Option<u16> = None;

    for d in &domains {
        if d.present {
            floor_domain_score = Some(match floor_domain_score {
                Some(cur) => cur.min(d.score_permille),
                None => d.score_permille,
            });
            let rank = verdict_rank(&d.verdict).unwrap_or(0);
            match rank {
                0 => calc_nom = calc_nom.saturating_add(1),
                1 => calc_deg = calc_deg.saturating_add(1),
                _ => calc_flt = calc_flt.saturating_add(1),
            }
            if rank > 0
                && (rank > worst_rank
                    || (rank == worst_rank
                        && (calc_worst_domain == "none" || d.score_permille < worst_score)))
            {
                worst_rank = rank;
                worst_score = d.score_permille;
                calc_worst_domain = d.name.as_str();
            }
        }
    }

    if calc_nom != nominal_count || calc_deg != degraded_count || calc_flt != faulted_count {
        return Err(format!(
            "{ctx}: domain verdict counts ({calc_nom}N/{calc_deg}D/{calc_flt}F) do not match header counts ({nominal_count}N/{degraded_count}D/{faulted_count}F)"
        ));
    }

    let expected_overall = if calc_flt > 0 {
        "faulted"
    } else if calc_deg > 0 {
        "degraded"
    } else {
        "nominal"
    };
    if overall != expected_overall {
        return Err(format!(
            "{ctx}: `overall` is `{overall}` but domain counts ({calc_nom}N/{calc_deg}D/{calc_flt}F) require `{expected_overall}`"
        ));
    }
    if worst_domain != calc_worst_domain {
        return Err(format!(
            "{ctx}: `worst_domain` is `{worst_domain}` but canonical evaluation yields `{calc_worst_domain}`"
        ));
    }

    let floor_domain_score_permille = floor_domain_score.unwrap_or(0);

    // Evaluate policy thresholds.
    let mut violations = Vec::new();
    if policy.required_full_score_permille > 0
        && full_score_permille < policy.required_full_score_permille
    {
        violations.push(format!(
            "{ctx}: full_score_permille {full_score_permille} < required_full_score_permille {}",
            policy.required_full_score_permille
        ));
    }
    if policy.required_active_domains > 0 && active_domain_count < policy.required_active_domains {
        violations.push(format!(
            "{ctx}: active_domain_count {active_domain_count} < required_active_domains {}",
            policy.required_active_domains
        ));
    }
    if policy.required_domain_score_permille > 0 {
        for d in &domains {
            if d.present && d.score_permille < policy.required_domain_score_permille {
                violations.push(format!(
                    "{ctx}: domain `{}` score_permille {} < required_domain_score_permille {}",
                    d.name, d.score_permille, policy.required_domain_score_permille
                ));
            }
        }
    }
    if degraded_count > policy.max_degraded_count {
        violations.push(format!(
            "{ctx}: degraded_count {degraded_count} > max_degraded_count {}",
            policy.max_degraded_count
        ));
    }
    if policy.require_zero_faulted_count && (faulted_count > 0 || overall == "faulted") {
        violations.push(format!(
            "{ctx}: faulted_count={faulted_count} overall={overall} violates require_zero_faulted_count"
        ));
    }
    if total_faults > policy.max_total_faults {
        violations.push(format!(
            "{ctx}: total_faults {total_faults} > max_total_faults {}",
            policy.max_total_faults
        ));
    }

    let passed = violations.is_empty();
    Ok(McuFullNodeHealthTargetReport {
        label,
        overall,
        worst_domain,
        active_domain_mask,
        active_domain_count,
        nominal_count,
        degraded_count,
        faulted_count,
        full_score_permille,
        floor_domain_score_permille,
        total_faults,
        domains,
        passed,
        violations,
    })
}

/// Evaluates raw `/v1/node/full-health` JSON bytes (single object,
/// `{ "targets": [...] }`, or `[...]` array) against `policy` and returns a
/// deterministic [`McuFullNodeHealthGateReport`].
pub fn evaluate_mcu_full_node_health_payload(
    product: &str,
    raw: &[u8],
    policy: McuFullNodeHealthPolicy,
) -> Result<McuFullNodeHealthGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".into());
    }
    validate_policy(&policy)?;

    let val: Value =
        serde_json::from_slice(raw).map_err(|e| format!("parsing full-node health JSON: {e}"))?;
    reject_full_node_health_forbidden_min_keys(&val, "")?;

    let target_values: Vec<&Value> = match &val {
        Value::Object(map) => {
            if let Some(arr) = map.get("targets").and_then(Value::as_array) {
                if arr.is_empty() {
                    return Err("`targets` array must be non-empty".into());
                }
                arr.iter().collect()
            } else {
                vec![&val]
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                return Err("full-node health array must be non-empty".into());
            }
            arr.iter().collect()
        }
        _ => {
            return Err(
                "full-node health JSON must be an object, `{ \"targets\": [...] }`, or array"
                    .into(),
            );
        }
    };

    let mut targets = Vec::with_capacity(target_values.len());
    let mut seen_labels = BTreeSet::new();
    for (idx, tv) in target_values.iter().enumerate() {
        let default_label = if target_values.len() == 1 {
            "default".to_string()
        } else {
            format!("target-{idx}")
        };
        let t = evaluate_one_target(tv, &default_label, &policy)?;
        if !seen_labels.insert(t.label.clone()) {
            return Err(format!("duplicate target label `{}`", t.label));
        }
        targets.push(t);
    }
    targets.sort_by(|a, b| a.label.cmp(&b.label));

    let target_count = targets.len();
    let passing_targets = targets.iter().filter(|t| t.passed).count();
    let failing_targets = target_count - passing_targets;

    let mut worst_overall = "nominal".to_string();
    let mut worst_overall_rank = 0u8;
    let mut worst_domain = "none".to_string();
    let mut worst_domain_target_rank = 0u8;
    let mut worst_domain_score = u16::MAX;
    let mut floor_full_score_permille = u16::MAX;
    let mut floor_domain_score_permille = u16::MAX;
    let mut floor_active_domains = u8::MAX;
    let mut total_active_domains = 0u64;
    let mut total_nominal_domains = 0u64;
    let mut total_degraded_domains = 0u64;
    let mut total_faulted_domains = 0u64;
    let mut worst_degraded_count = 0u8;
    let mut worst_faulted_count = 0u8;
    let mut total_faults = 0u64;
    let mut worst_target_faults = 0u32;
    let mut violations = Vec::new();

    for t in &targets {
        let rank = verdict_rank(&t.overall).unwrap_or(0);
        if rank > worst_overall_rank {
            worst_overall_rank = rank;
            worst_overall = t.overall.clone();
        }
        if t.worst_domain != "none" {
            let wd_score = t
                .domains
                .iter()
                .find(|d| d.name == t.worst_domain)
                .map(|d| d.score_permille)
                .unwrap_or(u16::MAX);
            if rank > worst_domain_target_rank
                || (rank == worst_domain_target_rank
                    && (worst_domain == "none" || wd_score < worst_domain_score))
            {
                worst_domain_target_rank = rank;
                worst_domain_score = wd_score;
                worst_domain = t.worst_domain.clone();
            }
        }
        floor_full_score_permille = floor_full_score_permille.min(t.full_score_permille);
        floor_domain_score_permille =
            floor_domain_score_permille.min(t.floor_domain_score_permille);
        floor_active_domains = floor_active_domains.min(t.active_domain_count);
        total_active_domains += u64::from(t.active_domain_count);
        total_nominal_domains += u64::from(t.nominal_count);
        total_degraded_domains += u64::from(t.degraded_count);
        total_faulted_domains += u64::from(t.faulted_count);
        worst_degraded_count = worst_degraded_count.max(t.degraded_count);
        worst_faulted_count = worst_faulted_count.max(t.faulted_count);
        total_faults += u64::from(t.total_faults);
        worst_target_faults = worst_target_faults.max(t.total_faults);
        violations.extend(t.violations.iter().cloned());
    }

    let telemetry_sha256 = Digest::of_bytes(raw).hex();
    let passed = failing_targets == 0 && violations.is_empty();

    Ok(McuFullNodeHealthGateReport {
        format: MCU_FULL_NODE_HEALTH_GATE_FORMAT.into(),
        version: MCU_FULL_NODE_HEALTH_GATE_VERSION,
        product: product.into(),
        passed,
        telemetry_sha256,
        policy,
        target_count,
        passing_targets,
        failing_targets,
        worst_overall,
        worst_domain,
        floor_full_score_permille,
        floor_domain_score_permille,
        floor_active_domains,
        total_active_domains,
        total_nominal_domains,
        total_degraded_domains,
        total_faulted_domains,
        worst_degraded_count,
        worst_faulted_count,
        total_faults,
        worst_target_faults,
        targets,
        violations,
    })
}

/// Renders [`McuFullNodeHealthGateReport`] as deterministic Markdown.
pub fn render_mcu_full_node_health_markdown(report: &McuFullNodeHealthGateReport) -> String {
    let mut out = String::new();
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# MCU 7-Domain Full-Node Health Gate: `{}`",
        report.product
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "**Verdict:** {verdict} ({}/{} targets passed, overall `{}`, worst domain `{}`, full score floor {}.{}%, domain score floor {}.{}%, active floor {}/7, total faults {})",
        report.passing_targets,
        report.target_count,
        report.worst_overall,
        report.worst_domain,
        report.floor_full_score_permille / 10,
        report.floor_full_score_permille % 10,
        report.floor_domain_score_permille / 10,
        report.floor_domain_score_permille % 10,
        report.floor_active_domains,
        report.total_faults,
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Overall | Full Score | Mask | N/D/F | Worst Domain | Domain Floor | Faults | Domains | Status |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |"
    );
    for t in &report.targets {
        let dlist = t
            .domains
            .iter()
            .map(|d| {
                if d.present {
                    format!(
                        "{}:{}({}.{}%)",
                        d.name,
                        d.verdict,
                        d.score_permille / 10,
                        d.score_permille % 10
                    )
                } else {
                    format!("{}:absent", d.name)
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let st = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {}.{}% | `0x{:02x}` ({}/7) | {}/{}/{} | `{}` | {}.{}% | {} | `{}` | {} |",
            t.label,
            t.overall,
            t.full_score_permille / 10,
            t.full_score_permille % 10,
            t.active_domain_mask,
            t.active_domain_count,
            t.nominal_count,
            t.degraded_count,
            t.faulted_count,
            t.worst_domain,
            t.floor_domain_score_permille / 10,
            t.floor_domain_score_permille % 10,
            t.total_faults,
            dlist,
            st,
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

/// Offline fail-closed verifier for `gaia.mcu-full-node-health-gate` report bytes.
pub fn verify_mcu_full_node_health_gate_report(
    raw: &[u8],
    policy: McuFullNodeHealthPolicy,
) -> Result<McuFullNodeHealthGateVerifyReceipt, String> {
    validate_policy(&policy)?;
    let val: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing full-node health gate report JSON: {e}"))?;
    reject_full_node_health_forbidden_min_keys(&val, "")?;

    let report: McuFullNodeHealthGateReport = serde_json::from_value(val)
        .map_err(|e| format!("decoding full-node health gate report: {e}"))?;
    if report.format != MCU_FULL_NODE_HEALTH_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_FULL_NODE_HEALTH_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_FULL_NODE_HEALTH_GATE_VERSION {
        return Err(format!(
            "unexpected report version {} (expected {MCU_FULL_NODE_HEALTH_GATE_VERSION})",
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
        return Err("report `telemetry_sha256` must be a 64-character hex digest".into());
    }
    if report.targets.is_empty() {
        return Err("report `targets` must be non-empty".into());
    }

    // Re-evaluate every target from its embedded raw domain fields under `policy`.
    let synthetic_targets: Vec<Value> = report
        .targets
        .iter()
        .map(|t| {
            serde_json::json!({
                "label": t.label,
                "overall": t.overall,
                "worst_domain": t.worst_domain,
                "active_domain_mask": t.active_domain_mask,
                "nominal_count": t.nominal_count,
                "degraded_count": t.degraded_count,
                "faulted_count": t.faulted_count,
                "full_score_permille": t.full_score_permille,
                "total_faults": t.total_faults,
                "domains": t.domains,
            })
        })
        .collect();
    let synthetic_bytes = serde_json::to_vec(&serde_json::json!({ "targets": synthetic_targets }))
        .map_err(|e| format!("re-serializing targets: {e}"))?;
    let recomputed =
        evaluate_mcu_full_node_health_payload(&report.product, &synthetic_bytes, policy)?;

    // Cross-check report summary parity against recomputed aggregates (ignoring policy differences
    // only after checking structural invariants).
    if report.target_count != recomputed.target_count
        || report.worst_overall != recomputed.worst_overall
        || report.worst_domain != recomputed.worst_domain
        || report.floor_full_score_permille != recomputed.floor_full_score_permille
        || report.floor_domain_score_permille != recomputed.floor_domain_score_permille
        || report.floor_active_domains != recomputed.floor_active_domains
        || report.total_active_domains != recomputed.total_active_domains
        || report.total_nominal_domains != recomputed.total_nominal_domains
        || report.total_degraded_domains != recomputed.total_degraded_domains
        || report.total_faulted_domains != recomputed.total_faulted_domains
        || report.worst_degraded_count != recomputed.worst_degraded_count
        || report.worst_faulted_count != recomputed.worst_faulted_count
        || report.total_faults != recomputed.total_faults
        || report.worst_target_faults != recomputed.worst_target_faults
    {
        return Err(
            "full-node health gate report aggregate fields do not match embedded targets (possible tampering)"
                .into(),
        );
    }

    // Re-evaluate against the report's own recorded policy to catch forged passed=true.
    let self_checked =
        evaluate_mcu_full_node_health_payload(&report.product, &synthetic_bytes, report.policy)?;
    if report.passed != self_checked.passed
        || report.passing_targets != self_checked.passing_targets
        || report.failing_targets != self_checked.failing_targets
    {
        return Err(
            "full-node health gate report `passed` verdict contradicts its own recorded policy (forged pass)"
                .into(),
        );
    }

    if !report.passed {
        return Err(format!(
            "full-node health gate report has passed=false: {}",
            report.violations.join("; ")
        ));
    }
    if !recomputed.passed {
        return Err(format!(
            "full-node health gate report fails verifier policy: {}",
            recomputed.violations.join("; ")
        ));
    }

    Ok(McuFullNodeHealthGateVerifyReceipt {
        format: MCU_FULL_NODE_HEALTH_GATE_VERIFY_FORMAT.into(),
        version: MCU_FULL_NODE_HEALTH_GATE_VERIFY_VERSION,
        verified: true,
        product: report.product,
        report_sha256: Digest::of_bytes(raw).hex(),
        telemetry_sha256: report.telemetry_sha256,
        policy,
        target_count: recomputed.target_count,
        passing_targets: recomputed.passing_targets,
        failing_targets: recomputed.failing_targets,
        worst_overall: recomputed.worst_overall,
        worst_domain: recomputed.worst_domain,
        floor_full_score_permille: recomputed.floor_full_score_permille,
        floor_domain_score_permille: recomputed.floor_domain_score_permille,
        floor_active_domains: recomputed.floor_active_domains,
        total_active_domains: recomputed.total_active_domains,
        total_nominal_domains: recomputed.total_nominal_domains,
        total_degraded_domains: recomputed.total_degraded_domains,
        total_faulted_domains: recomputed.total_faulted_domains,
        worst_degraded_count: recomputed.worst_degraded_count,
        worst_faulted_count: recomputed.worst_faulted_count,
        total_faults: recomputed.total_faults,
        worst_target_faults: recomputed.worst_target_faults,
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

/// Evaluates an MCU `/v1/node/full-health` 7-domain crown receipt artifact
/// against configurable policy thresholds and emits deterministic JSON +
/// Markdown reports.
#[node(
    id = "gaia.report.mcu-full-node-health-gate",
    inputs(
        store,
        product,
        full_node_health,
        required_full_score_permille,
        required_active_domains,
        required_domain_score_permille,
        max_degraded_count,
        require_zero_faulted_count,
        max_total_faults,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_full_node_health_gate(
    store: &str,
    product: &str,
    full_node_health: Artifact,
    required_full_score_permille: i64,
    required_active_domains: i64,
    required_domain_score_permille: i64,
    max_degraded_count: i64,
    require_zero_faulted_count: bool,
    max_total_faults: i64,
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
        resolve_artifact_file(&store, &full_node_health, "full_node_health").map_err(fail)?;

    let policy = McuFullNodeHealthPolicy {
        required_full_score_permille: u16::try_from(required_full_score_permille).map_err(
            |_| {
                fail(format!(
                    "invalid required_full_score_permille {required_full_score_permille}"
                ))
            },
        )?,
        required_active_domains: u8::try_from(required_active_domains).map_err(|_| {
            fail(format!(
                "invalid required_active_domains {required_active_domains}"
            ))
        })?,
        required_domain_score_permille: u16::try_from(required_domain_score_permille).map_err(
            |_| {
                fail(format!(
                    "invalid required_domain_score_permille {required_domain_score_permille}"
                ))
            },
        )?,
        max_degraded_count: u8::try_from(max_degraded_count)
            .map_err(|_| fail(format!("invalid max_degraded_count {max_degraded_count}")))?,
        require_zero_faulted_count,
        max_total_faults: u32::try_from(max_total_faults)
            .map_err(|_| fail(format!("invalid max_total_faults {max_total_faults}")))?,
    };
    validate_policy(&policy).map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("full_node_health", tel_obj.digest)
        .config("product", product)
        .config(
            "required_full_score_permille",
            policy.required_full_score_permille.to_string(),
        )
        .config(
            "required_active_domains",
            policy.required_active_domains.to_string(),
        )
        .config(
            "required_domain_score_permille",
            policy.required_domain_score_permille.to_string(),
        )
        .config("max_degraded_count", policy.max_degraded_count.to_string())
        .config(
            "require_zero_faulted_count",
            policy.require_zero_faulted_count.to_string(),
        )
        .config("max_total_faults", policy.max_total_faults.to_string())
        .config("fail_on_violation", fail_on_violation.to_string())
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new("full-node-health-gate.json")),
            ("summary", Path::new("full-node-health-gate.md")),
        ],
        |work| {
            let raw = std::fs::read(&tel_path)
                .map_err(|e| fail(format!("reading full_node_health artifact: {e}")))?;
            let report =
                evaluate_mcu_full_node_health_payload(product, &raw, policy).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "MCU 7-domain full-node health gate failed for `{product}`: {}",
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing full-node-health-gate.json: {e}")))?;
            let md = render_mcu_full_node_health_markdown(&report);
            std::fs::write(work.dir().join("full-node-health-gate.json"), json)
                .map_err(|e| fail(format!("writing full-node-health-gate.json: {e}")))?;
            std::fs::write(work.dir().join("full-node-health-gate.md"), md)
                .map_err(|e| fail(format!("writing full-node-health-gate.md: {e}")))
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

/// Offline fail-closed verifier node for `gaia.mcu-full-node-health-gate`
/// reports; emits a `gaia.mcu-full-node-health-gate-verify` v1 receipt.
#[node(
    id = "gaia.check.mcu-full-node-health-gate",
    inputs(
        store,
        report,
        required_full_score_permille,
        required_active_domains,
        required_domain_score_permille,
        max_degraded_count,
        require_zero_faulted_count,
        max_total_faults
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_full_node_health_gate(
    store: &str,
    report: Artifact,
    required_full_score_permille: i64,
    required_active_domains: i64,
    required_domain_score_permille: i64,
    max_degraded_count: i64,
    require_zero_faulted_count: bool,
    max_total_faults: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;

    let policy = McuFullNodeHealthPolicy {
        required_full_score_permille: u16::try_from(required_full_score_permille).map_err(
            |_| {
                fail(format!(
                    "invalid required_full_score_permille {required_full_score_permille}"
                ))
            },
        )?,
        required_active_domains: u8::try_from(required_active_domains).map_err(|_| {
            fail(format!(
                "invalid required_active_domains {required_active_domains}"
            ))
        })?,
        required_domain_score_permille: u16::try_from(required_domain_score_permille).map_err(
            |_| {
                fail(format!(
                    "invalid required_domain_score_permille {required_domain_score_permille}"
                ))
            },
        )?,
        max_degraded_count: u8::try_from(max_degraded_count)
            .map_err(|_| fail(format!("invalid max_degraded_count {max_degraded_count}")))?,
        require_zero_faulted_count,
        max_total_faults: u32::try_from(max_total_faults)
            .map_err(|_| fail(format!("invalid max_total_faults {max_total_faults}")))?,
    };
    validate_policy(&policy).map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("report", rep_obj.digest)
        .config(
            "required_full_score_permille",
            policy.required_full_score_permille.to_string(),
        )
        .config(
            "required_active_domains",
            policy.required_active_domains.to_string(),
        )
        .config(
            "required_domain_score_permille",
            policy.required_domain_score_permille.to_string(),
        )
        .config("max_degraded_count", policy.max_degraded_count.to_string())
        .config(
            "require_zero_faulted_count",
            policy.require_zero_faulted_count.to_string(),
        )
        .config("max_total_faults", policy.max_total_faults.to_string())
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new("full-node-health-gate-verify.json"))],
        |work| {
            let raw = std::fs::read(&rep_path)
                .map_err(|e| fail(format!("reading report artifact: {e}")))?;
            let receipt = verify_mcu_full_node_health_gate_report(&raw, policy).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&receipt).map_err(|e| {
                fail(format!(
                    "serializing full-node-health-gate-verify.json: {e}"
                ))
            })?;
            std::fs::write(work.dir().join("full-node-health-gate-verify.json"), json)
                .map_err(|e| fail(format!("writing full-node-health-gate-verify.json: {e}")))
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

    fn nominal_receipt() -> Value {
        json!({
            "overall": "nominal",
            "worst_domain": "none",
            "active_domain_mask": 127,
            "nominal_count": 7,
            "degraded_count": 0,
            "faulted_count": 0,
            "full_score_permille": 1000,
            "total_faults": 0,
            "domains": [
                { "name": "vision", "present": true, "verdict": "nominal", "score_permille": 1000 },
                { "name": "media", "present": true, "verdict": "nominal", "score_permille": 1000 },
                { "name": "runtime", "present": true, "verdict": "nominal", "score_permille": 1000 },
                { "name": "platform", "present": true, "verdict": "nominal", "score_permille": 980 },
                { "name": "ops", "present": true, "verdict": "nominal", "score_permille": 1000 },
                { "name": "reliability", "present": true, "verdict": "nominal", "score_permille": 990 },
                { "name": "peripherals", "present": true, "verdict": "nominal", "score_permille": 1000 }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_full_node_health_reproducibly() {
        let single_raw = serde_json::to_vec_pretty(&nominal_receipt()).expect("serialize single");
        let policy = McuFullNodeHealthPolicy::default();
        let report = evaluate_mcu_full_node_health_payload("demo-node", &single_raw, policy)
            .expect("nominal single receipt must pass");
        assert!(report.passed);
        assert_eq!(report.format, MCU_FULL_NODE_HEALTH_GATE_FORMAT);
        assert_eq!(report.version, 1);
        assert_eq!(report.target_count, 1);
        assert_eq!(report.worst_overall, "nominal");
        assert_eq!(report.worst_domain, "none");
        assert_eq!(report.floor_full_score_permille, 1000);
        assert_eq!(report.floor_domain_score_permille, 980);
        assert_eq!(report.floor_active_domains, 7);
        assert_eq!(report.total_active_domains, 7);
        assert_eq!(report.total_nominal_domains, 7);
        assert_eq!(report.total_degraded_domains, 0);
        assert_eq!(report.total_faulted_domains, 0);
        assert_eq!(report.total_faults, 0);

        let report_bytes = serde_json::to_vec_pretty(&report).expect("serialize report");
        let verified = verify_mcu_full_node_health_gate_report(&report_bytes, policy)
            .expect("verify single report");
        assert!(verified.verified);
        assert_eq!(verified.format, MCU_FULL_NODE_HEALTH_GATE_VERIFY_FORMAT);
        assert_eq!(verified.floor_full_score_permille, 1000);
        assert_eq!(verified.floor_domain_score_permille, 980);

        let md = render_mcu_full_node_health_markdown(&report);
        assert!(md.contains("MCU 7-Domain Full-Node Health Gate"));
        assert!(md.contains("0x7f"));
        assert!(md.contains("PASS"));

        // Multi-target `{ "targets": [...] }` with hex mask + degraded tie-break by lowest score.
        let mut t1 = nominal_receipt();
        t1["label"] = json!("node-b");
        t1["active_domain_mask"] = json!("0x7F");
        let mut t2 = nominal_receipt();
        t2["label"] = json!("node-a");
        t2["overall"] = json!("degraded");
        t2["worst_domain"] = json!("ops");
        t2["nominal_count"] = json!(5);
        t2["degraded_count"] = json!(2);
        t2["full_score_permille"] = json!(760);
        t2["domains"][1]["verdict"] = json!("degraded");
        t2["domains"][1]["score_permille"] = json!(820);
        t2["domains"][4]["verdict"] = json!("degraded");
        t2["domains"][4]["score_permille"] = json!(710);

        let relaxed = McuFullNodeHealthPolicy {
            required_full_score_permille: 700,
            required_active_domains: 7,
            required_domain_score_permille: 700,
            max_degraded_count: 2,
            require_zero_faulted_count: true,
            max_total_faults: 0,
        };
        let wrapped = serde_json::to_vec(&json!({ "targets": [t1.clone(), t2.clone()] }))
            .expect("serialize wrapped");
        let arr = serde_json::to_vec(&json!([t2, t1])).expect("serialize array");
        let r1 = evaluate_mcu_full_node_health_payload("demo-fleet", &wrapped, relaxed)
            .expect("wrapped eval");
        let r2 =
            evaluate_mcu_full_node_health_payload("demo-fleet", &arr, relaxed).expect("array eval");
        assert!(r1.passed);
        assert!(r2.passed);
        assert_eq!(r1.targets, r2.targets);
        assert_eq!(r1.worst_overall, "degraded");
        assert_eq!(r1.worst_domain, "ops");
        assert_eq!(r1.floor_full_score_permille, 760);
        assert_eq!(r1.floor_domain_score_permille, 710);

        // Cross-store reproducibility via node functions.
        let tmp = tempfile::tempdir().expect("tempdir");
        let input_path = tmp.path().join("full-node-health.json");
        std::fs::write(&input_path, &single_raw).expect("write input");
        let run_store = |name: &str| {
            let sp = tmp.path().join(name);
            let store = Store::open(&sp).expect("open store");
            let art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&input_path).expect("put input").into(),
            };
            let s = sp.display().to_string();
            let (rep, sum) = report_mcu_full_node_health_gate(
                &s,
                "demo-node",
                art,
                850,
                7,
                800,
                0,
                true,
                0,
                true,
                &Ctx::new(),
            )
            .expect("run report node");
            let ver = check_mcu_full_node_health_gate(
                &s,
                rep.clone(),
                850,
                7,
                800,
                0,
                true,
                0,
                &Ctx::new(),
            )
            .expect("run check node");
            (
                std::fs::read(rep.object.path_in(&store).expect("rep path")).expect("read rep"),
                std::fs::read(sum.object.path_in(&store).expect("sum path")).expect("read sum"),
                std::fs::read(ver.object.path_in(&store).expect("ver path")).expect("read ver"),
            )
        };
        assert_eq!(run_store("store-a"), run_store("store-b"));
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_all_six_policy_thresholds() {
        let policy = McuFullNodeHealthPolicy::default();

        // 1. Forbidden min key
        let mut bad_min = nominal_receipt();
        bad_min["domains"][0]["min_score"] = json!(500);
        let err = evaluate_mcu_full_node_health_payload(
            "demo",
            &serde_json::to_vec(&bad_min).expect("s"),
            policy,
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Mask > 0x7F
        let mut bad_mask = nominal_receipt();
        bad_mask["active_domain_mask"] = json!(128);
        let err = evaluate_mcu_full_node_health_payload(
            "demo",
            &serde_json::to_vec(&bad_mask).expect("s"),
            policy,
        )
        .expect_err("mask > 0x7F must fail");
        assert!(err.contains("exceeds 7-domain range 0x7F"), "{err}");

        // 3. Count / popcount mismatch
        let mut bad_counts = nominal_receipt();
        bad_counts["nominal_count"] = json!(6);
        let err = evaluate_mcu_full_node_health_payload(
            "demo",
            &serde_json::to_vec(&bad_counts).expect("s"),
            policy,
        )
        .expect_err("count mismatch must fail");
        assert!(
            err.contains("does not equal active_domain_mask popcount"),
            "{err}"
        );

        // 4. Overall mismatch
        let mut bad_overall = nominal_receipt();
        bad_overall["overall"] = json!("degraded");
        let err = evaluate_mcu_full_node_health_payload(
            "demo",
            &serde_json::to_vec(&bad_overall).expect("s"),
            policy,
        )
        .expect_err("overall mismatch must fail");
        assert!(err.contains("require `nominal`"), "{err}");

        // 5. Worst-domain tie-break mismatch
        let mut bad_worst = nominal_receipt();
        bad_worst["overall"] = json!("degraded");
        bad_worst["worst_domain"] = json!("vision");
        bad_worst["nominal_count"] = json!(5);
        bad_worst["degraded_count"] = json!(2);
        bad_worst["full_score_permille"] = json!(760);
        bad_worst["domains"][0]["verdict"] = json!("degraded");
        bad_worst["domains"][0]["score_permille"] = json!(850);
        bad_worst["domains"][6]["verdict"] = json!("degraded");
        bad_worst["domains"][6]["score_permille"] = json!(620);
        let err = evaluate_mcu_full_node_health_payload(
            "demo",
            &serde_json::to_vec(&bad_worst).expect("s"),
            policy,
        )
        .expect_err("worst_domain mismatch must fail");
        assert!(err.contains("yields `peripherals`"), "{err}");

        // 6. Absent domain with non-zero score
        let mut bad_absent = nominal_receipt();
        bad_absent["active_domain_mask"] = json!(0x3F);
        bad_absent["nominal_count"] = json!(6);
        bad_absent["domains"][6]["present"] = json!(false);
        bad_absent["domains"][6]["score_permille"] = json!(100);
        let err = evaluate_mcu_full_node_health_payload(
            "demo",
            &serde_json::to_vec(&bad_absent).expect("s"),
            policy,
        )
        .expect_err("absent domain with score must fail");
        assert!(err.contains("absent domain `peripherals`"), "{err}");

        // 7. All 6 policy thresholds
        let cases: Vec<(&str, Value, &str)> = vec![
            (
                "full-score",
                {
                    let mut v = nominal_receipt();
                    v["overall"] = json!("degraded");
                    v["worst_domain"] = json!("vision");
                    v["nominal_count"] = json!(6);
                    v["degraded_count"] = json!(1);
                    v["full_score_permille"] = json!(800);
                    v["domains"][0]["verdict"] = json!("degraded");
                    v
                },
                "required_full_score_permille",
            ),
            (
                "active-domains",
                {
                    let mut v = nominal_receipt();
                    v["active_domain_mask"] = json!(0x3F);
                    v["nominal_count"] = json!(6);
                    v["domains"][6]["present"] = json!(false);
                    v["domains"][6]["score_permille"] = json!(0);
                    v
                },
                "required_active_domains",
            ),
            (
                "domain-score",
                {
                    let mut v = nominal_receipt();
                    v["domains"][3]["score_permille"] = json!(750);
                    v
                },
                "required_domain_score_permille",
            ),
            (
                "degraded",
                {
                    let mut v = nominal_receipt();
                    v["overall"] = json!("degraded");
                    v["worst_domain"] = json!("media");
                    v["nominal_count"] = json!(6);
                    v["degraded_count"] = json!(1);
                    v["full_score_permille"] = json!(880);
                    v["domains"][1]["verdict"] = json!("degraded");
                    v
                },
                "max_degraded_count",
            ),
            (
                "faulted",
                {
                    let mut v = nominal_receipt();
                    v["overall"] = json!("faulted");
                    v["worst_domain"] = json!("reliability");
                    v["nominal_count"] = json!(6);
                    v["faulted_count"] = json!(1);
                    v["full_score_permille"] = json!(650);
                    v["domains"][5]["verdict"] = json!("faulted");
                    v
                },
                "require_zero_faulted_count",
            ),
            (
                "total-faults",
                {
                    let mut v = nominal_receipt();
                    v["total_faults"] = json!(1);
                    v
                },
                "max_total_faults",
            ),
        ];

        for (tag, payload, needle) in cases {
            let rep = evaluate_mcu_full_node_health_payload(
                "demo",
                &serde_json::to_vec(&payload).expect("s"),
                policy,
            )
            .unwrap_or_else(|e| panic!("{tag}: unexpected parse error: {e}"));
            assert!(!rep.passed, "{tag} must fail policy");
            assert!(
                rep.violations.iter().any(|m| m.contains(needle)),
                "{tag}: expected `{needle}`, got {:?}",
                rep.violations
            );
            // Forged passed=true must be rejected by verifier.
            let mut forged = rep;
            forged.passed = true;
            forged.passing_targets = 1;
            forged.failing_targets = 0;
            let verr = verify_mcu_full_node_health_gate_report(
                &serde_json::to_vec(&forged).expect("s"),
                policy,
            )
            .expect_err("forged passed=true must be rejected");
            assert!(verr.contains("forged pass"), "{tag}: {verr}");
        }
    }
}
