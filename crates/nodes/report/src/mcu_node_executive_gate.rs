//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU 4-Domain Node Executive Receipt Gate
//! (`gaia.report.mcu-node-executive-gate`) and fail-closed offline verifier
//! (`gaia.check.mcu-node-executive-gate`).
//!
//! Consumes Daedalus's `#![no_std]` `McuNodeExecutiveReceipt` `/v1/node/executive` snapshot JSON
//! (`write_node_executive_receipt_json`, Daedalus commit `c7e2df4a`) verbatim — either as a
//! single executive receipt object, a `{ "targets": [...] }` fleet object, or a JSON array of
//! executive receipt snapshots — and enforces:
//!
//! - Configurable policy thresholds (strictly zero `min_` knob names):
//!   - `required_executive_score_permille`: floor on `executive_score_permille` (`0..=1000`, `0` disables),
//!   - `required_active_domains`: floor on `active_domain_mask.count_ones()` (`0..=4`, `0` disables),
//!   - `max_degraded_domains`: ceiling on per-target `degraded_count` (`0..=4`),
//!   - `require_zero_blocked_domains`: when `true`, any `blocked_count > 0` or `overall == "blocked"` fails,
//!   - `max_worst_latency_us`: ceiling on `worst_latency_us` (`0` disables),
//!   - `max_total_fault_events`: ceiling on per-target `total_fault_events`.
//! - Structural & parity invariants:
//!   - `active_domain_mask <= 0x0F`,
//!   - `ready_count + degraded_count + blocked_count == active_domain_mask.count_ones()`,
//!   - Per-domain `present` bits match `active_domain_mask` (`vision=0x01`, `media=0x02`,
//!     `runtime=0x04`, `platform=0x08`); absent domains must have `verdict == "ready"`,
//!     `score_permille == 1000`, and `worst_sub == "none"`,
//!   - Present domain verdict tallies match `ready_count`, `degraded_count`, `blocked_count`,
//!   - `overall`, `worst_domain`, and `worst_sub` match the deterministic worst present domain
//!     (or `"none"`/`"none"` when `overall == "ready"`),
//!   - `executive_score_permille <= 1000` (and `== 1000` when all active domains are ready) and
//!     every domain `score_permille <= 1000`.
//! - Strict zero-`min` metric contract: any `min`, `min_*`, or `*_min` key anywhere in inputs or
//!   emitted reports fails closed.
//!
//! Reproduces byte-for-byte across fresh stores under `PATH=""`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const REPORT_NAME: &str = "gaia.report.mcu-node-executive-gate";
const CHECK_NAME: &str = "gaia.check.mcu-node-executive-gate";
const RECIPE_VERSION: u32 = 1;

pub const MCU_NODE_EXECUTIVE_GATE_FORMAT: &str = "gaia.mcu-node-executive-gate";
pub const MCU_NODE_EXECUTIVE_GATE_VERIFY_FORMAT: &str = "gaia.mcu-node-executive-gate-verify";
pub const MCU_NODE_EXECUTIVE_GATE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-node-executive-gate.json";
const SUMMARY_FILE: &str = "mcu-node-executive-gate.md";
const VERIFY_FILE: &str = "mcu-node-executive-gate-verify.json";

const DOMAIN_DEFS: [(&str, u8); 4] = [
    ("vision", 0x01),
    ("media", 0x02),
    ("runtime", 0x04),
    ("platform", 0x08),
];

/// Policy thresholds enforced by `gaia.report.mcu-node-executive-gate` and
/// re-verified by `gaia.check.mcu-node-executive-gate`. Strictly omits any `min_*` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuNodeExecutivePolicy {
    pub required_executive_score_permille: u16,
    pub required_active_domains: u8,
    pub max_degraded_domains: u8,
    pub require_zero_blocked_domains: bool,
    pub max_worst_latency_us: u64,
    pub max_total_fault_events: u64,
}

impl Default for McuNodeExecutivePolicy {
    fn default() -> Self {
        Self {
            required_executive_score_permille: 850,
            required_active_domains: 4,
            max_degraded_domains: 0,
            require_zero_blocked_domains: true,
            max_worst_latency_us: 20_000,
            max_total_fault_events: 0,
        }
    }
}

/// Per-domain entry from `/v1/node/executive`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutiveDomainEntryReport {
    pub present: bool,
    pub verdict: String,
    pub score_permille: u16,
    pub worst_sub: String,
}

/// Canonical 4-domain map from `/v1/node/executive`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutiveDomainsReport {
    pub vision: ExecutiveDomainEntryReport,
    pub media: ExecutiveDomainEntryReport,
    pub runtime: ExecutiveDomainEntryReport,
    pub platform: ExecutiveDomainEntryReport,
}

/// Per-target evaluated 4-domain node executive receipt record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuNodeExecutiveTargetReport {
    pub label: String,
    pub overall: String,
    pub worst_domain: String,
    pub worst_sub: String,
    pub active_domain_mask: u8,
    pub active_domains: u8,
    pub ready_count: u8,
    pub degraded_count: u8,
    pub blocked_count: u8,
    pub executive_score_permille: u16,
    pub worst_latency_us: u32,
    pub total_fault_events: u32,
    pub domains: ExecutiveDomainsReport,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Full report emitted by `gaia.report.mcu-node-executive-gate` (`mcu-node-executive-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuNodeExecutiveGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub input_sha256: String,
    pub policy: McuNodeExecutivePolicy,
    pub target_count: usize,
    pub passed_target_count: usize,
    pub failed_target_count: usize,
    pub worst_overall: String,
    pub floor_executive_score_permille: u16,
    pub floor_active_domains: u8,
    pub common_active_domain_mask: u8,
    pub total_ready_domains: u64,
    pub total_degraded_domains: u64,
    pub total_blocked_domains: u64,
    pub worst_degraded_domains: u8,
    pub worst_blocked_domains: u8,
    pub worst_latency_us: u32,
    pub total_fault_events: u64,
    pub targets: Vec<McuNodeExecutiveTargetReport>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Offline verification receipt emitted by `gaia.check.mcu-node-executive-gate`
/// (`mcu-node-executive-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuNodeExecutiveGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub report_sha256: String,
    pub input_sha256: String,
    pub target_count: usize,
    pub worst_overall: String,
    pub floor_executive_score_permille: u16,
    pub floor_active_domains: u8,
    pub common_active_domain_mask: u8,
    pub worst_latency_us: u32,
    pub total_fault_events: u64,
    pub violations: Vec<String>,
}

type TargetObjectEntry<'a> = (String, &'a serde_json::Map<String, Value>);

fn is_forbidden_min_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower == "min" || lower.starts_with("min_") || lower.ends_with("_min")
}

/// Recursively rejects any JSON object key named `min`, `min_*`, or `*_min`.
pub fn reject_node_executive_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` metric key `{child}` in node executive payload"
                    ));
                }
                reject_node_executive_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child = if path.is_empty() {
                    format!("[{idx}]")
                } else {
                    format!("{path}[{idx}]")
                };
                reject_node_executive_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_policy(policy: &McuNodeExecutivePolicy) -> Result<(), String> {
    if policy.required_executive_score_permille > 1_000 {
        return Err(format!(
            "policy `required_executive_score_permille` {} exceeds 1000",
            policy.required_executive_score_permille
        ));
    }
    if policy.required_active_domains > 4 {
        return Err(format!(
            "policy `required_active_domains` {} exceeds 4",
            policy.required_active_domains
        ));
    }
    if policy.max_degraded_domains > 4 {
        return Err(format!(
            "policy `max_degraded_domains` {} exceeds 4",
            policy.max_degraded_domains
        ));
    }
    Ok(())
}

fn verdict_rank(verdict: &str) -> Option<u8> {
    match verdict {
        "ready" => Some(0),
        "degraded" => Some(1),
        "blocked" => Some(2),
        _ => None,
    }
}

fn is_valid_worst_domain(domain: &str) -> bool {
    matches!(domain, "none" | "vision" | "media" | "runtime" | "platform")
}

fn req_str<'a>(
    map: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a str, String> {
    map.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}: missing or non-string field `{key}`"))
}

fn req_bool(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<bool, String> {
    map.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{ctx}: missing or non-boolean field `{key}`"))
}

fn req_u8(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u8, String> {
    let raw = map
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-integer field `{key}`"))?;
    u8::try_from(raw).map_err(|_| format!("{ctx}: field `{key}`={raw} exceeds u8"))
}

fn req_u16(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u16, String> {
    let raw = map
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-integer field `{key}`"))?;
    u16::try_from(raw).map_err(|_| format!("{ctx}: field `{key}`={raw} exceeds u16"))
}

fn req_u32(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u32, String> {
    let raw = map
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-integer field `{key}`"))?;
    u32::try_from(raw).map_err(|_| format!("{ctx}: field `{key}`={raw} exceeds u32"))
}

fn extract_target_objects(root: &Value) -> Result<Vec<TargetObjectEntry<'_>>, String> {
    match root {
        Value::Object(map) => {
            if let Some(targets_val) = map.get("targets") {
                let arr = targets_val
                    .as_array()
                    .ok_or_else(|| "`targets` field must be a JSON array".to_string())?;
                if arr.is_empty() {
                    return Err("`targets` array must not be empty".to_string());
                }
                let mut out = Vec::with_capacity(arr.len());
                for (idx, item) in arr.iter().enumerate() {
                    let obj = item
                        .as_object()
                        .ok_or_else(|| format!("targets[{idx}] must be a JSON object"))?;
                    let label = obj
                        .get("label")
                        .or_else(|| obj.get("target"))
                        .or_else(|| obj.get("name"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("target-{idx}"));
                    out.push((label, obj));
                }
                out.sort_by(|a, b| a.0.cmp(&b.0));
                Ok(out)
            } else {
                let label = map
                    .get("label")
                    .or_else(|| map.get("target"))
                    .or_else(|| map.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| "default".to_string());
                Ok(vec![(label, map)])
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                return Err("top-level JSON array must not be empty".to_string());
            }
            let mut out = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let obj = item
                    .as_object()
                    .ok_or_else(|| format!("entry[{idx}] must be a JSON object"))?;
                let label = obj
                    .get("label")
                    .or_else(|| obj.get("target"))
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("target-{idx}"));
                out.push((label, obj));
            }
            out.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(out)
        }
        _ => Err("node executive receipt JSON must be an object or array".to_string()),
    }
}

fn parse_domain_entry(
    domains_map: &serde_json::Map<String, Value>,
    domain_name: &str,
    ctx: &str,
) -> Result<ExecutiveDomainEntryReport, String> {
    let sub_ctx = format!("{ctx}.domains.{domain_name}");
    let entry_map = domains_map
        .get(domain_name)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{sub_ctx}: missing or non-object domain entry"))?;
    let present = req_bool(entry_map, "present", &sub_ctx)?;
    let verdict = req_str(entry_map, "verdict", &sub_ctx)?.to_string();
    if verdict_rank(&verdict).is_none() {
        return Err(format!("{sub_ctx}: unknown verdict `{verdict}`"));
    }
    let score_permille = req_u16(entry_map, "score_permille", &sub_ctx)?;
    if score_permille > 1_000 {
        return Err(format!(
            "{sub_ctx}: score_permille {score_permille} exceeds 1000"
        ));
    }
    let worst_sub = req_str(entry_map, "worst_sub", &sub_ctx)?.to_string();
    if worst_sub.is_empty() {
        return Err(format!("{sub_ctx}: worst_sub must be non-empty"));
    }
    Ok(ExecutiveDomainEntryReport {
        present,
        verdict,
        score_permille,
        worst_sub,
    })
}

fn validate_target_invariants(target: &McuNodeExecutiveTargetReport) -> Result<(), String> {
    let ctx = format!("target `{}`", target.label);

    if verdict_rank(&target.overall).is_none() {
        return Err(format!(
            "{ctx}: unknown overall verdict `{}`",
            target.overall
        ));
    }
    if !is_valid_worst_domain(&target.worst_domain) {
        return Err(format!(
            "{ctx}: unknown worst_domain `{}`",
            target.worst_domain
        ));
    }
    if target.worst_sub.is_empty() {
        return Err(format!("{ctx}: worst_sub must be non-empty"));
    }
    if target.active_domain_mask > 0x0F {
        return Err(format!(
            "{ctx}: active_domain_mask 0x{:02x} exceeds 0x0f",
            target.active_domain_mask
        ));
    }
    let expected_active = target.active_domain_mask.count_ones() as u8;
    if target.active_domains != expected_active {
        return Err(format!(
            "{ctx}: active_domains {} does not match active_domain_mask 0x{:02x} popcount {}",
            target.active_domains, target.active_domain_mask, expected_active
        ));
    }
    let sum_counts = u16::from(target.ready_count)
        + u16::from(target.degraded_count)
        + u16::from(target.blocked_count);
    if sum_counts != u16::from(expected_active) {
        return Err(format!(
            "{ctx}: ready_count({}) + degraded_count({}) + blocked_count({}) = {} != active_domain_mask popcount {}",
            target.ready_count,
            target.degraded_count,
            target.blocked_count,
            sum_counts,
            expected_active
        ));
    }
    if target.executive_score_permille > 1_000 {
        return Err(format!(
            "{ctx}: executive_score_permille {} exceeds 1000",
            target.executive_score_permille
        ));
    }

    let ordered: [(&str, u8, &ExecutiveDomainEntryReport); 4] = [
        ("vision", DOMAIN_DEFS[0].1, &target.domains.vision),
        ("media", DOMAIN_DEFS[1].1, &target.domains.media),
        ("runtime", DOMAIN_DEFS[2].1, &target.domains.runtime),
        ("platform", DOMAIN_DEFS[3].1, &target.domains.platform),
    ];

    let mut tally_ready = 0u8;
    let mut tally_degraded = 0u8;
    let mut tally_blocked = 0u8;

    for (name, bit, entry) in ordered {
        let mask_present = (target.active_domain_mask & bit) != 0;
        if entry.present != mask_present {
            return Err(format!(
                "{ctx}: domain `{name}` present={} disagrees with active_domain_mask 0x{:02x}",
                entry.present, target.active_domain_mask
            ));
        }
        if verdict_rank(&entry.verdict).is_none() {
            return Err(format!(
                "{ctx}: domain `{name}` has unknown verdict `{}`",
                entry.verdict
            ));
        }
        if entry.score_permille > 1_000 {
            return Err(format!(
                "{ctx}: domain `{name}` score_permille {} exceeds 1000",
                entry.score_permille
            ));
        }
        if entry.worst_sub.is_empty() {
            return Err(format!(
                "{ctx}: domain `{name}` worst_sub must be non-empty"
            ));
        }
        if !entry.present {
            if entry.verdict != "ready"
                || entry.score_permille != 1_000
                || entry.worst_sub != "none"
            {
                return Err(format!(
                    "{ctx}: absent domain `{name}` must have verdict=ready, score_permille=1000, worst_sub=none (got verdict={}, score_permille={}, worst_sub={})",
                    entry.verdict, entry.score_permille, entry.worst_sub
                ));
            }
            continue;
        }
        match entry.verdict.as_str() {
            "ready" => tally_ready = tally_ready.saturating_add(1),
            "degraded" => tally_degraded = tally_degraded.saturating_add(1),
            "blocked" => tally_blocked = tally_blocked.saturating_add(1),
            _ => {}
        }
    }

    if tally_ready != target.ready_count
        || tally_degraded != target.degraded_count
        || tally_blocked != target.blocked_count
    {
        return Err(format!(
            "{ctx}: domain verdict tally ({tally_ready}R/{tally_degraded}D/{tally_blocked}B) disagrees with reported ({}R/{}D/{}B)",
            target.ready_count, target.degraded_count, target.blocked_count
        ));
    }

    let expected_overall = if tally_blocked > 0 {
        "blocked"
    } else if tally_degraded > 0 {
        "degraded"
    } else {
        "ready"
    };
    if target.overall != expected_overall {
        return Err(format!(
            "{ctx}: overall `{}` disagrees with composed verdict `{expected_overall}`",
            target.overall
        ));
    }

    let (expected_worst_domain, expected_worst_sub) = if expected_overall == "ready" {
        ("none", "none")
    } else {
        let mut found = ("none", "none");
        for (name, _, entry) in ordered {
            if entry.present && entry.verdict == expected_overall {
                found = (name, entry.worst_sub.as_str());
                break;
            }
        }
        found
    };
    if target.worst_domain != expected_worst_domain {
        return Err(format!(
            "{ctx}: worst_domain `{}` disagrees with expected `{expected_worst_domain}`",
            target.worst_domain
        ));
    }
    if target.worst_sub != expected_worst_sub {
        return Err(format!(
            "{ctx}: worst_sub `{}` disagrees with expected `{expected_worst_sub}`",
            target.worst_sub
        ));
    }
    if tally_degraded == 0 && tally_blocked == 0 && target.executive_score_permille != 1_000 {
        return Err(format!(
            "{ctx}: all active domains are ready but executive_score_permille={} != 1000",
            target.executive_score_permille
        ));
    }

    Ok(())
}

fn evaluate_target_policy(
    target: &McuNodeExecutiveTargetReport,
    policy: &McuNodeExecutivePolicy,
) -> Vec<String> {
    let mut violations = Vec::new();
    let label = &target.label;

    if policy.required_executive_score_permille > 0
        && target.executive_score_permille < policy.required_executive_score_permille
    {
        violations.push(format!(
            "target `{label}`: executive_score_permille {} below required {}",
            target.executive_score_permille, policy.required_executive_score_permille
        ));
    }
    if policy.required_active_domains > 0 && target.active_domains < policy.required_active_domains
    {
        violations.push(format!(
            "target `{label}`: active_domains {} (mask 0x{:02x}) below required {}",
            target.active_domains, target.active_domain_mask, policy.required_active_domains
        ));
    }
    if target.degraded_count > policy.max_degraded_domains {
        violations.push(format!(
            "target `{label}`: degraded_count {} exceeds max_degraded_domains {} (worst_domain={}, worst_sub={})",
            target.degraded_count,
            policy.max_degraded_domains,
            target.worst_domain,
            target.worst_sub
        ));
    }
    if policy.require_zero_blocked_domains
        && (target.blocked_count > 0 || target.overall == "blocked")
    {
        violations.push(format!(
            "target `{label}`: blocked_count {} (overall={}) violates require_zero_blocked_domains (worst_domain={}, worst_sub={})",
            target.blocked_count, target.overall, target.worst_domain, target.worst_sub
        ));
    }
    if policy.max_worst_latency_us > 0
        && u64::from(target.worst_latency_us) > policy.max_worst_latency_us
    {
        violations.push(format!(
            "target `{label}`: worst_latency_us {} exceeds max_worst_latency_us {}",
            target.worst_latency_us, policy.max_worst_latency_us
        ));
    }
    if u64::from(target.total_fault_events) > policy.max_total_fault_events {
        violations.push(format!(
            "target `{label}`: total_fault_events {} exceeds max_total_fault_events {}",
            target.total_fault_events, policy.max_total_fault_events
        ));
    }

    violations
}

fn parse_and_evaluate_target(
    label: String,
    map: &serde_json::Map<String, Value>,
    policy: &McuNodeExecutivePolicy,
) -> Result<McuNodeExecutiveTargetReport, String> {
    let ctx = format!("target `{label}`");
    let overall = req_str(map, "overall", &ctx)?.to_string();
    let worst_domain = req_str(map, "worst_domain", &ctx)?.to_string();
    let worst_sub = req_str(map, "worst_sub", &ctx)?.to_string();
    let active_domain_mask = req_u8(map, "active_domain_mask", &ctx)?;
    let ready_count = req_u8(map, "ready_count", &ctx)?;
    let degraded_count = req_u8(map, "degraded_count", &ctx)?;
    let blocked_count = req_u8(map, "blocked_count", &ctx)?;
    let executive_score_permille = req_u16(map, "executive_score_permille", &ctx)?;
    let worst_latency_us = req_u32(map, "worst_latency_us", &ctx)?;
    let total_fault_events = req_u32(map, "total_fault_events", &ctx)?;

    let domains_map = map
        .get("domains")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{ctx}: missing or non-object `domains` field"))?;

    let domains = ExecutiveDomainsReport {
        vision: parse_domain_entry(domains_map, "vision", &ctx)?,
        media: parse_domain_entry(domains_map, "media", &ctx)?,
        runtime: parse_domain_entry(domains_map, "runtime", &ctx)?,
        platform: parse_domain_entry(domains_map, "platform", &ctx)?,
    };

    let active_domains = active_domain_mask.count_ones() as u8;
    let mut target = McuNodeExecutiveTargetReport {
        label,
        overall,
        worst_domain,
        worst_sub,
        active_domain_mask,
        active_domains,
        ready_count,
        degraded_count,
        blocked_count,
        executive_score_permille,
        worst_latency_us,
        total_fault_events,
        domains,
        passed: true,
        violations: Vec::new(),
    };

    validate_target_invariants(&target)?;
    let violations = evaluate_target_policy(&target, policy);
    target.passed = violations.is_empty();
    target.violations = violations;
    Ok(target)
}

/// Evaluates raw `/v1/node/executive` JSON bytes (single object, `{ "targets": [...] }`,
/// or `[...]` array) against `policy` and returns a deterministic [`McuNodeExecutiveGateReport`].
pub fn evaluate_mcu_node_executive_payload(
    product: &str,
    raw: &[u8],
    policy: McuNodeExecutivePolicy,
) -> Result<McuNodeExecutiveGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".to_string());
    }
    validate_policy(&policy)?;
    let input_sha256 = Digest::of_bytes(raw).hex();
    let val: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing node executive receipt JSON: {e}"))?;
    reject_node_executive_forbidden_min_keys(&val, "")?;

    let entries = extract_target_objects(&val)?;
    let mut seen_labels: BTreeMap<String, usize> = BTreeMap::new();
    let mut targets = Vec::with_capacity(entries.len());

    for (label, map) in entries {
        if seen_labels.insert(label.clone(), 1).is_some() {
            return Err(format!("duplicate target label `{label}`"));
        }
        let target = parse_and_evaluate_target(label, map, &policy)?;
        targets.push(target);
    }

    let target_count = targets.len();
    let mut passed_target_count = 0usize;
    let mut failed_target_count = 0usize;
    let mut worst_overall_rank = 0u8;
    let mut worst_overall = "ready".to_string();
    let mut floor_executive_score_permille = 1_000u16;
    let mut floor_active_domains = 4u8;
    let mut common_active_domain_mask = 0x0Fu8;
    let mut total_ready_domains = 0u64;
    let mut total_degraded_domains = 0u64;
    let mut total_blocked_domains = 0u64;
    let mut worst_degraded_domains = 0u8;
    let mut worst_blocked_domains = 0u8;
    let mut worst_latency_us = 0u32;
    let mut total_fault_events = 0u64;
    let mut violations = Vec::new();

    for t in &targets {
        if t.passed {
            passed_target_count += 1;
        } else {
            failed_target_count += 1;
        }
        if let Some(rank) = verdict_rank(&t.overall)
            && rank > worst_overall_rank
        {
            worst_overall_rank = rank;
            worst_overall = t.overall.clone();
        }
        if t.executive_score_permille < floor_executive_score_permille {
            floor_executive_score_permille = t.executive_score_permille;
        }
        if t.active_domains < floor_active_domains {
            floor_active_domains = t.active_domains;
        }
        common_active_domain_mask &= t.active_domain_mask;
        total_ready_domains = total_ready_domains.saturating_add(u64::from(t.ready_count));
        total_degraded_domains = total_degraded_domains.saturating_add(u64::from(t.degraded_count));
        total_blocked_domains = total_blocked_domains.saturating_add(u64::from(t.blocked_count));
        if t.degraded_count > worst_degraded_domains {
            worst_degraded_domains = t.degraded_count;
        }
        if t.blocked_count > worst_blocked_domains {
            worst_blocked_domains = t.blocked_count;
        }
        if t.worst_latency_us > worst_latency_us {
            worst_latency_us = t.worst_latency_us;
        }
        total_fault_events = total_fault_events.saturating_add(u64::from(t.total_fault_events));
        violations.extend(t.violations.iter().cloned());
    }

    let report = McuNodeExecutiveGateReport {
        format: MCU_NODE_EXECUTIVE_GATE_FORMAT.to_string(),
        version: MCU_NODE_EXECUTIVE_GATE_VERSION,
        product: product.to_string(),
        input_sha256,
        policy,
        target_count,
        passed_target_count,
        failed_target_count,
        worst_overall,
        floor_executive_score_permille,
        floor_active_domains,
        common_active_domain_mask,
        total_ready_domains,
        total_degraded_domains,
        total_blocked_domains,
        worst_degraded_domains,
        worst_blocked_domains,
        worst_latency_us,
        total_fault_events,
        targets,
        passed: violations.is_empty(),
        violations,
    };

    let emitted = serde_json::to_value(&report)
        .map_err(|e| format!("checking emitted node executive report JSON: {e}"))?;
    reject_node_executive_forbidden_min_keys(&emitted, "")?;

    Ok(report)
}

fn is_lower_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Fail-closed offline verifier for `mcu-node-executive-gate.json`.
pub fn verify_mcu_node_executive_gate_report(
    report_bytes: &[u8],
    policy: McuNodeExecutivePolicy,
) -> Result<McuNodeExecutiveGateVerifyReceipt, String> {
    validate_policy(&policy)?;
    let report_sha256 = Digest::of_bytes(report_bytes).hex();
    let val: Value = serde_json::from_slice(report_bytes)
        .map_err(|e| format!("parsing node executive gate report JSON: {e}"))?;
    reject_node_executive_forbidden_min_keys(&val, "")?;

    let report: McuNodeExecutiveGateReport = serde_json::from_value(val)
        .map_err(|e| format!("deserializing node executive gate report: {e}"))?;

    if report.format != MCU_NODE_EXECUTIVE_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_NODE_EXECUTIVE_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_NODE_EXECUTIVE_GATE_VERSION {
        return Err(format!(
            "unexpected report version {} (expected {MCU_NODE_EXECUTIVE_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("node executive gate report has empty `product`".to_string());
    }
    if !is_lower_hex_64(&report.input_sha256) {
        return Err(format!(
            "invalid input_sha256 `{}` (expected 64 lowercase hex chars)",
            report.input_sha256
        ));
    }
    if report.targets.is_empty() || report.target_count != report.targets.len() {
        return Err(format!(
            "invalid target_count {} for {} targets",
            report.target_count,
            report.targets.len()
        ));
    }

    let mut seen_labels: BTreeMap<&str, usize> = BTreeMap::new();
    let mut prev_label: Option<&str> = None;
    let mut calc_passed = 0usize;
    let mut calc_failed = 0usize;
    let mut worst_overall_rank = 0u8;
    let mut calc_worst_overall = "ready";
    let mut calc_floor_score = 1_000u16;
    let mut calc_floor_active = 4u8;
    let mut calc_common_mask = 0x0Fu8;
    let mut calc_ready_total = 0u64;
    let mut calc_degraded_total = 0u64;
    let mut calc_blocked_total = 0u64;
    let mut calc_worst_degraded = 0u8;
    let mut calc_worst_blocked = 0u8;
    let mut calc_worst_latency = 0u32;
    let mut calc_total_faults = 0u64;
    let mut verify_violations = Vec::new();

    for t in &report.targets {
        if let Some(prev) = prev_label
            && t.label.as_str() < prev
        {
            return Err(format!(
                "targets not sorted canonically: `{}` appears after `{prev}`",
                t.label
            ));
        }
        prev_label = Some(t.label.as_str());
        if seen_labels.insert(t.label.as_str(), 1).is_some() {
            return Err(format!("duplicate target label `{}` in report", t.label));
        }

        validate_target_invariants(t)?;

        let report_policy_viols = evaluate_target_policy(t, &report.policy);
        if t.passed != report_policy_viols.is_empty() {
            return Err(format!(
                "target `{}` passed={} disagrees with its own policy evaluation",
                t.label, t.passed
            ));
        }

        if t.passed {
            calc_passed += 1;
        } else {
            calc_failed += 1;
        }
        if let Some(rank) = verdict_rank(&t.overall)
            && rank > worst_overall_rank
        {
            worst_overall_rank = rank;
            calc_worst_overall = t.overall.as_str();
        }
        if t.executive_score_permille < calc_floor_score {
            calc_floor_score = t.executive_score_permille;
        }
        if t.active_domains < calc_floor_active {
            calc_floor_active = t.active_domains;
        }
        calc_common_mask &= t.active_domain_mask;
        calc_ready_total = calc_ready_total.saturating_add(u64::from(t.ready_count));
        calc_degraded_total = calc_degraded_total.saturating_add(u64::from(t.degraded_count));
        calc_blocked_total = calc_blocked_total.saturating_add(u64::from(t.blocked_count));
        if t.degraded_count > calc_worst_degraded {
            calc_worst_degraded = t.degraded_count;
        }
        if t.blocked_count > calc_worst_blocked {
            calc_worst_blocked = t.blocked_count;
        }
        if t.worst_latency_us > calc_worst_latency {
            calc_worst_latency = t.worst_latency_us;
        }
        calc_total_faults = calc_total_faults.saturating_add(u64::from(t.total_fault_events));

        let check_viols = evaluate_target_policy(t, &policy);
        verify_violations.extend(check_viols);
    }

    if report.passed_target_count != calc_passed
        || report.failed_target_count != calc_failed
        || report.worst_overall != calc_worst_overall
        || report.floor_executive_score_permille != calc_floor_score
        || report.floor_active_domains != calc_floor_active
        || report.common_active_domain_mask != calc_common_mask
        || report.total_ready_domains != calc_ready_total
        || report.total_degraded_domains != calc_degraded_total
        || report.total_blocked_domains != calc_blocked_total
        || report.worst_degraded_domains != calc_worst_degraded
        || report.worst_blocked_domains != calc_worst_blocked
        || report.worst_latency_us != calc_worst_latency
        || report.total_fault_events != calc_total_faults
        || report.passed != (calc_failed == 0)
    {
        return Err(
            "node executive gate report aggregate summary disagrees with target rows".into(),
        );
    }

    if !report.passed {
        verify_violations.push("input node executive gate report recorded passed=false".into());
    }

    let receipt = McuNodeExecutiveGateVerifyReceipt {
        format: MCU_NODE_EXECUTIVE_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_NODE_EXECUTIVE_GATE_VERSION,
        verified: verify_violations.is_empty(),
        report_sha256,
        input_sha256: report.input_sha256,
        target_count: report.target_count,
        worst_overall: report.worst_overall,
        floor_executive_score_permille: report.floor_executive_score_permille,
        floor_active_domains: report.floor_active_domains,
        common_active_domain_mask: report.common_active_domain_mask,
        worst_latency_us: report.worst_latency_us,
        total_fault_events: report.total_fault_events,
        violations: verify_violations,
    };

    let emitted = serde_json::to_value(&receipt)
        .map_err(|e| format!("checking emitted node executive verify receipt JSON: {e}"))?;
    reject_node_executive_forbidden_min_keys(&emitted, "")?;

    Ok(receipt)
}

/// Renders a concise deterministic Markdown summary of [`McuNodeExecutiveGateReport`].
pub fn render_mcu_node_executive_markdown(report: &McuNodeExecutiveGateReport) -> String {
    let mut out = String::new();
    let status = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(out, "# MCU 4-Domain Node Executive Receipt Gate: {status}");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- Targets: {} ({} passed, {} failed)",
        report.target_count, report.passed_target_count, report.failed_target_count
    );
    let _ = writeln!(
        out,
        "- Worst overall: `{}` | Floor executive score: `{}.{}%` (`{}` permille) | Floor active domains: `{}/4` (common mask `0x{:02x}`)",
        report.worst_overall,
        report.floor_executive_score_permille / 10,
        report.floor_executive_score_permille % 10,
        report.floor_executive_score_permille,
        report.floor_active_domains,
        report.common_active_domain_mask
    );
    let _ = writeln!(
        out,
        "- Domains: `{}R / {}D / {}B` | Worst latency: `{} us` | Total fault events: `{}`",
        report.total_ready_domains,
        report.total_degraded_domains,
        report.total_blocked_domains,
        report.worst_latency_us,
        report.total_fault_events
    );
    let _ = writeln!(
        out,
        "- Policy: `required_executive_score_permille={}`, `required_active_domains={}`, `max_degraded_domains={}`, `require_zero_blocked_domains={}`, `max_worst_latency_us={}`, `max_total_fault_events={}`",
        report.policy.required_executive_score_permille,
        report.policy.required_active_domains,
        report.policy.max_degraded_domains,
        report.policy.require_zero_blocked_domains,
        report.policy.max_worst_latency_us,
        report.policy.max_total_fault_events
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Overall | Score | Active | R/D/B | Worst Domain/Sub | Worst Latency (us) | Faults | Status |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | ---: | --- | --- | --- | ---: | ---: | --- |"
    );
    for t in &report.targets {
        let row_status = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {}.{}% | {}/4 (`0x{:02x}`) | {}/{}/{} | `{}` / `{}` | {} | {} | {} |",
            t.label,
            t.overall,
            t.executive_score_permille / 10,
            t.executive_score_permille % 10,
            t.active_domains,
            t.active_domain_mask,
            t.ready_count,
            t.degraded_count,
            t.blocked_count,
            t.worst_domain,
            t.worst_sub,
            t.worst_latency_us,
            t.total_fault_events,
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

/// Evaluates an MCU 4-domain node executive receipt JSON artifact (`/v1/node/executive`)
/// against configurable policy thresholds and emits `mcu-node-executive-gate.json` and
/// `mcu-node-executive-gate.md`.
#[allow(clippy::too_many_arguments)]
#[node(
    id = "gaia.report.mcu-node-executive-gate",
    inputs(
        store,
        product,
        telemetry,
        required_executive_score_permille,
        required_active_domains,
        max_degraded_domains,
        require_zero_blocked_domains,
        max_worst_latency_us,
        max_total_fault_events,
        fail_on_violation
    ),
    outputs(report, summary)
)]
pub fn report_mcu_node_executive_gate(
    store: &str,
    product: &str,
    telemetry: Artifact,
    required_executive_score_permille: i64,
    required_active_domains: i64,
    max_degraded_domains: i64,
    require_zero_blocked_domains: bool,
    max_worst_latency_us: i64,
    max_total_fault_events: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let product = product.trim();
    if product.is_empty() {
        return Err(fail("`product` must be non-empty".into()));
    }

    let req_score = u16::try_from(required_executive_score_permille).map_err(|_| {
        fail(format!(
            "`required_executive_score_permille` {required_executive_score_permille} out of range 0..=1000"
        ))
    })?;
    let req_domains = u8::try_from(required_active_domains).map_err(|_| {
        fail(format!(
            "`required_active_domains` {required_active_domains} out of range 0..=4"
        ))
    })?;
    let max_deg = u8::try_from(max_degraded_domains).map_err(|_| {
        fail(format!(
            "`max_degraded_domains` {max_degraded_domains} out of range 0..=4"
        ))
    })?;
    let max_lat = u64::try_from(max_worst_latency_us).map_err(|_| {
        fail(format!(
            "`max_worst_latency_us` {max_worst_latency_us} must be non-negative"
        ))
    })?;
    let max_faults = u64::try_from(max_total_fault_events).map_err(|_| {
        fail(format!(
            "`max_total_fault_events` {max_total_fault_events} must be non-negative"
        ))
    })?;

    let policy = McuNodeExecutivePolicy {
        required_executive_score_permille: req_score,
        required_active_domains: req_domains,
        max_degraded_domains: max_deg,
        require_zero_blocked_domains,
        max_worst_latency_us: max_lat,
        max_total_fault_events: max_faults,
    };
    validate_policy(&policy).map_err(fail)?;

    let (obj, tel_path) = resolve_artifact_file(&store, &telemetry, "telemetry").map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product)
        .input("telemetry", obj.digest)
        .config(
            "required_executive_score_permille",
            policy.required_executive_score_permille.to_string(),
        )
        .config(
            "required_active_domains",
            policy.required_active_domains.to_string(),
        )
        .config(
            "max_degraded_domains",
            policy.max_degraded_domains.to_string(),
        )
        .config(
            "require_zero_blocked_domains",
            policy.require_zero_blocked_domains.to_string(),
        )
        .config(
            "max_worst_latency_us",
            policy.max_worst_latency_us.to_string(),
        )
        .config(
            "max_total_fault_events",
            policy.max_total_fault_events.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let raw = std::fs::read(&tel_path)
                .map_err(|e| fail(format!("reading node executive receipt artifact: {e}")))?;
            let report =
                evaluate_mcu_node_executive_payload(product, &raw, policy).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "MCU node executive receipt gate failed: {}",
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_mcu_node_executive_markdown(&report);
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
            std::fs::write(work.dir().join(SUMMARY_FILE), md)
                .map_err(|e| fail(format!("writing {SUMMARY_FILE}: {e}")))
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

/// Offline fail-closed verifier for `gaia.report.mcu-node-executive-gate` JSON reports.
#[allow(clippy::too_many_arguments)]
#[node(
    id = "gaia.check.mcu-node-executive-gate",
    inputs(
        store,
        report,
        required_executive_score_permille,
        required_active_domains,
        max_degraded_domains,
        require_zero_blocked_domains,
        max_worst_latency_us,
        max_total_fault_events
    ),
    outputs(report)
)]
pub fn check_mcu_node_executive_gate(
    store: &str,
    report: Artifact,
    required_executive_score_permille: i64,
    required_active_domains: i64,
    max_degraded_domains: i64,
    require_zero_blocked_domains: bool,
    max_worst_latency_us: i64,
    max_total_fault_events: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let req_score = u16::try_from(required_executive_score_permille).map_err(|_| {
        fail(format!(
            "`required_executive_score_permille` {required_executive_score_permille} out of range 0..=1000"
        ))
    })?;
    let req_domains = u8::try_from(required_active_domains).map_err(|_| {
        fail(format!(
            "`required_active_domains` {required_active_domains} out of range 0..=4"
        ))
    })?;
    let max_deg = u8::try_from(max_degraded_domains).map_err(|_| {
        fail(format!(
            "`max_degraded_domains` {max_degraded_domains} out of range 0..=4"
        ))
    })?;
    let max_lat = u64::try_from(max_worst_latency_us).map_err(|_| {
        fail(format!(
            "`max_worst_latency_us` {max_worst_latency_us} must be non-negative"
        ))
    })?;
    let max_faults = u64::try_from(max_total_fault_events).map_err(|_| {
        fail(format!(
            "`max_total_fault_events` {max_total_fault_events} must be non-negative"
        ))
    })?;

    let policy = McuNodeExecutivePolicy {
        required_executive_score_permille: req_score,
        required_active_domains: req_domains,
        max_degraded_domains: max_deg,
        require_zero_blocked_domains,
        max_worst_latency_us: max_lat,
        max_total_fault_events: max_faults,
    };
    validate_policy(&policy).map_err(fail)?;

    let (obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("report", obj.digest)
        .config(
            "required_executive_score_permille",
            policy.required_executive_score_permille.to_string(),
        )
        .config(
            "required_active_domains",
            policy.required_active_domains.to_string(),
        )
        .config(
            "max_degraded_domains",
            policy.max_degraded_domains.to_string(),
        )
        .config(
            "require_zero_blocked_domains",
            policy.require_zero_blocked_domains.to_string(),
        )
        .config(
            "max_worst_latency_us",
            policy.max_worst_latency_us.to_string(),
        )
        .config(
            "max_total_fault_events",
            policy.max_total_fault_events.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw = std::fs::read(&rep_path)
                .map_err(|e| fail(format!("reading node executive gate report: {e}")))?;
            let receipt = verify_mcu_node_executive_gate_report(&raw, policy).map_err(fail)?;
            if !receipt.verified {
                return Err(fail(format!(
                    "MCU node executive gate verification failed: {}",
                    receipt.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&receipt)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            std::fs::write(work.dir().join(VERIFY_FILE), json)
                .map_err(|e| fail(format!("writing {VERIFY_FILE}: {e}")))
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

    fn nominal_receipt_json() -> Value {
        json!({
            "overall": "ready",
            "worst_domain": "none",
            "worst_sub": "none",
            "active_domain_mask": 15,
            "ready_count": 4,
            "degraded_count": 0,
            "blocked_count": 0,
            "executive_score_permille": 1000,
            "worst_latency_us": 9500,
            "total_fault_events": 0,
            "domains": {
                "vision": {
                    "present": true,
                    "verdict": "ready",
                    "score_permille": 1000,
                    "worst_sub": "none"
                },
                "media": {
                    "present": true,
                    "verdict": "ready",
                    "score_permille": 1000,
                    "worst_sub": "none"
                },
                "runtime": {
                    "present": true,
                    "verdict": "ready",
                    "score_permille": 1000,
                    "worst_sub": "none"
                },
                "platform": {
                    "present": true,
                    "verdict": "ready",
                    "score_permille": 1000,
                    "worst_sub": "none"
                }
            }
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_node_executive_reproducibly() {
        let policy = McuNodeExecutivePolicy::default();

        // 1. Verbatim Daedalus single-object JSON
        let verbatim = br#"{"overall":"ready","worst_domain":"none","worst_sub":"none","active_domain_mask":15,"ready_count":4,"degraded_count":0,"blocked_count":0,"executive_score_permille":1000,"worst_latency_us":9500,"total_fault_events":0,"domains":{"vision":{"present":true,"verdict":"ready","score_permille":1000,"worst_sub":"none"},"media":{"present":true,"verdict":"ready","score_permille":1000,"worst_sub":"none"},"runtime":{"present":true,"verdict":"ready","score_permille":1000,"worst_sub":"none"},"platform":{"present":true,"verdict":"ready","score_permille":1000,"worst_sub":"none"}}}"#;
        let rep1 =
            evaluate_mcu_node_executive_payload("demo", verbatim, policy).expect("single ready");
        assert!(rep1.passed);
        assert_eq!(rep1.target_count, 1);
        assert_eq!(rep1.worst_overall, "ready");
        assert_eq!(rep1.floor_executive_score_permille, 1000);
        assert_eq!(rep1.floor_active_domains, 4);
        assert_eq!(rep1.common_active_domain_mask, 0x0F);
        assert_eq!(rep1.worst_latency_us, 9500);
        assert_eq!(rep1.total_fault_events, 0);

        let rep_bytes = serde_json::to_vec_pretty(&rep1).expect("serialize");
        let rep_text = String::from_utf8(rep_bytes.clone()).expect("utf8");
        assert!(!rep_text.contains("\"min\""));
        assert!(!rep_text.contains("\"min_"));
        assert!(!rep_text.contains("_min\""));

        let verify = verify_mcu_node_executive_gate_report(&rep_bytes, policy).expect("verify");
        assert!(verify.verified);
        assert_eq!(verify.target_count, 1);
        assert_eq!(verify.worst_overall, "ready");
        assert_eq!(verify.worst_latency_us, 9500);

        let md = render_mcu_node_executive_markdown(&rep1);
        assert!(md.contains("MCU 4-Domain Node Executive Receipt Gate: PASS"));
        assert!(md.contains("0x0f"));

        // 2. Verbatim degraded partial subset from Daedalus test (media degraded -> score 850, mask 0x02)
        let partial_degraded = br#"{"overall":"degraded","worst_domain":"media","worst_sub":"vision","active_domain_mask":2,"ready_count":0,"degraded_count":1,"blocked_count":0,"executive_score_permille":850,"worst_latency_us":18000,"total_fault_events":0,"domains":{"vision":{"present":false,"verdict":"ready","score_permille":1000,"worst_sub":"none"},"media":{"present":true,"verdict":"degraded","score_permille":850,"worst_sub":"vision"},"runtime":{"present":false,"verdict":"ready","score_permille":1000,"worst_sub":"none"},"platform":{"present":false,"verdict":"ready","score_permille":1000,"worst_sub":"none"}}}"#;
        let relaxed = McuNodeExecutivePolicy {
            required_executive_score_permille: 850,
            required_active_domains: 1,
            max_degraded_domains: 1,
            require_zero_blocked_domains: true,
            max_worst_latency_us: 20_000,
            max_total_fault_events: 0,
        };
        let rep_deg = evaluate_mcu_node_executive_payload("demo", partial_degraded, relaxed)
            .expect("degraded");
        assert!(rep_deg.passed);
        assert_eq!(rep_deg.worst_overall, "degraded");
        assert_eq!(rep_deg.floor_active_domains, 1);
        assert_eq!(rep_deg.common_active_domain_mask, 0x02);
        assert_eq!(rep_deg.targets[0].worst_domain, "media");
        assert_eq!(rep_deg.targets[0].worst_sub, "vision");

        // 3. Multi-target `{ "targets": [...] }` and `[...]` array produce identical sorted output
        let mut node_a = nominal_receipt_json();
        node_a["label"] = json!("node-a");
        node_a["worst_latency_us"] = json!(8200);
        let mut node_b = nominal_receipt_json();
        node_b["label"] = json!("node-b");
        node_b["worst_latency_us"] = json!(11400);

        let wrapped = serde_json::to_vec(&json!({ "targets": [node_b.clone(), node_a.clone()] }))
            .expect("wrap");
        let array = serde_json::to_vec(&json!([node_a, node_b])).expect("array");
        let rep_wrap =
            evaluate_mcu_node_executive_payload("demo", &wrapped, policy).expect("wrapped");
        let rep_arr = evaluate_mcu_node_executive_payload("demo", &array, policy).expect("array");
        assert_eq!(rep_wrap.targets, rep_arr.targets);
        assert_eq!(rep_wrap.targets[0].label, "node-a");
        assert_eq!(rep_wrap.targets[1].label, "node-b");
        assert_eq!(rep_wrap.worst_latency_us, 11400);
        assert_eq!(rep_wrap.total_ready_domains, 8);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_all_six_policy_thresholds() {
        let policy = McuNodeExecutivePolicy::default();

        // 1. Forbidden `min` / `min_*` / `*_min` keys at top-level and nested in domains
        for bad_key in ["min", "min_score_permille", "latency_min"] {
            let mut top = nominal_receipt_json();
            top[bad_key] = json!(1);
            let err = evaluate_mcu_node_executive_payload(
                "demo",
                &serde_json::to_vec(&top).expect("json"),
                policy,
            )
            .expect_err("must reject forbidden min key");
            assert!(err.contains("forbidden `min` metric key"), "{err}");

            let mut nested = nominal_receipt_json();
            nested["domains"]["media"][bad_key] = json!(1);
            let err2 = evaluate_mcu_node_executive_payload(
                "demo",
                &serde_json::to_vec(&nested).expect("json"),
                policy,
            )
            .expect_err("must reject nested forbidden min key");
            assert!(err2.contains("forbidden `min` metric key"), "{err2}");
        }

        // 2. Structural & parity invariants
        // 2a. active_domain_mask > 0x0F
        let mut bad_mask = nominal_receipt_json();
        bad_mask["active_domain_mask"] = json!(0x1F);
        assert!(
            evaluate_mcu_node_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_mask).expect("json"),
                policy
            )
            .is_err()
        );

        // 2b. ready + degraded + blocked != popcount(mask)
        let mut bad_sum = nominal_receipt_json();
        bad_sum["ready_count"] = json!(3);
        assert!(
            evaluate_mcu_node_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_sum).expect("json"),
                policy
            )
            .is_err()
        );

        // 2c. Domain present disagrees with active_domain_mask
        let mut bad_bit = nominal_receipt_json();
        bad_bit["domains"]["platform"]["present"] = json!(false);
        assert!(
            evaluate_mcu_node_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_bit).expect("json"),
                policy
            )
            .is_err()
        );

        // 2d. Absent domain with non-ready verdict or non-1000 score or non-none worst_sub
        let mut bad_absent = nominal_receipt_json();
        bad_absent["active_domain_mask"] = json!(0x07);
        bad_absent["ready_count"] = json!(3);
        bad_absent["domains"]["platform"]["present"] = json!(false);
        bad_absent["domains"]["platform"]["score_permille"] = json!(900);
        assert!(
            evaluate_mcu_node_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_absent).expect("json"),
                policy
            )
            .is_err()
        );

        // 2e. overall disagrees with composed verdict
        let mut bad_overall = nominal_receipt_json();
        bad_overall["overall"] = json!("degraded");
        assert!(
            evaluate_mcu_node_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_overall).expect("json"),
                policy
            )
            .is_err()
        );

        // 2f. worst_domain disagrees with first matching domain in canonical order
        let mut bad_worst_dom = nominal_receipt_json();
        bad_worst_dom["overall"] = json!("blocked");
        bad_worst_dom["worst_domain"] = json!("platform"); // runtime comes before platform!
        bad_worst_dom["worst_sub"] = json!("clock");
        bad_worst_dom["ready_count"] = json!(2);
        bad_worst_dom["blocked_count"] = json!(2);
        bad_worst_dom["executive_score_permille"] = json!(200);
        bad_worst_dom["domains"]["runtime"]["verdict"] = json!("blocked");
        bad_worst_dom["domains"]["runtime"]["score_permille"] = json!(400);
        bad_worst_dom["domains"]["runtime"]["worst_sub"] = json!("clock");
        bad_worst_dom["domains"]["platform"]["verdict"] = json!("blocked");
        bad_worst_dom["domains"]["platform"]["score_permille"] = json!(400);
        bad_worst_dom["domains"]["platform"]["worst_sub"] = json!("mem");
        assert!(
            evaluate_mcu_node_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_worst_dom).expect("json"),
                policy
            )
            .is_err()
        );

        // 2g. worst_sub disagrees with worst_domain's worst_sub
        let mut bad_worst_sub = bad_worst_dom.clone();
        bad_worst_sub["worst_domain"] = json!("runtime");
        bad_worst_sub["worst_sub"] = json!("mem");
        assert!(
            evaluate_mcu_node_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_worst_sub).expect("json"),
                policy
            )
            .is_err()
        );

        // 3. All 6 policy thresholds fail individually:
        // 3a. required_executive_score_permille
        let mut low_score = nominal_receipt_json();
        low_score["overall"] = json!("degraded");
        low_score["worst_domain"] = json!("media");
        low_score["worst_sub"] = json!("vision");
        low_score["ready_count"] = json!(3);
        low_score["degraded_count"] = json!(1);
        low_score["executive_score_permille"] = json!(800);
        low_score["domains"]["media"]["verdict"] = json!("degraded");
        low_score["domains"]["media"]["score_permille"] = json!(800);
        low_score["domains"]["media"]["worst_sub"] = json!("vision");
        let rep = evaluate_mcu_node_executive_payload(
            "demo",
            &serde_json::to_vec(&low_score).expect("json"),
            McuNodeExecutivePolicy {
                max_degraded_domains: 1,
                ..policy
            },
        )
        .expect("eval low score");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("executive_score_permille 800 below required 850"))
        );

        // 3b. required_active_domains
        let mut few_doms = nominal_receipt_json();
        few_doms["active_domain_mask"] = json!(0x07);
        few_doms["ready_count"] = json!(3);
        few_doms["domains"]["platform"]["present"] = json!(false);
        let rep = evaluate_mcu_node_executive_payload(
            "demo",
            &serde_json::to_vec(&few_doms).expect("json"),
            policy,
        )
        .expect("eval few domains");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("active_domains 3 (mask 0x07) below required 4"))
        );

        // 3c. max_degraded_domains
        let rep = evaluate_mcu_node_executive_payload(
            "demo",
            &serde_json::to_vec(&low_score).expect("json"),
            McuNodeExecutivePolicy {
                required_executive_score_permille: 0,
                ..policy
            },
        )
        .expect("eval degraded");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("degraded_count 1 exceeds max_degraded_domains 0"))
        );

        // 3d. require_zero_blocked_domains
        let mut blocked = bad_worst_dom;
        blocked["worst_domain"] = json!("runtime");
        blocked["worst_sub"] = json!("clock");
        let rep = evaluate_mcu_node_executive_payload(
            "demo",
            &serde_json::to_vec(&blocked).expect("json"),
            McuNodeExecutivePolicy {
                required_executive_score_permille: 0,
                ..policy
            },
        )
        .expect("eval blocked");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("violates require_zero_blocked_domains"))
        );

        // 3e. max_worst_latency_us
        let mut slow = nominal_receipt_json();
        slow["worst_latency_us"] = json!(25_000);
        let rep = evaluate_mcu_node_executive_payload(
            "demo",
            &serde_json::to_vec(&slow).expect("json"),
            policy,
        )
        .expect("eval slow");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("worst_latency_us 25000 exceeds max_worst_latency_us 20000"))
        );

        // 3f. max_total_fault_events
        let mut faulty = nominal_receipt_json();
        faulty["total_fault_events"] = json!(2);
        let rep = evaluate_mcu_node_executive_payload(
            "demo",
            &serde_json::to_vec(&faulty).expect("json"),
            policy,
        )
        .expect("eval faulty");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("total_fault_events 2 exceeds max_total_fault_events 0"))
        );

        // 4. Verifier rejects tampered report (forged passed=true or mismatched aggregate)
        let good = evaluate_mcu_node_executive_payload(
            "demo",
            &serde_json::to_vec(&nominal_receipt_json()).expect("json"),
            policy,
        )
        .expect("good");
        let mut tampered = good.clone();
        tampered.worst_latency_us = 1;
        assert!(
            verify_mcu_node_executive_gate_report(
                &serde_json::to_vec(&tampered).expect("json"),
                policy
            )
            .is_err()
        );

        let verify_strict = verify_mcu_node_executive_gate_report(
            &serde_json::to_vec(&good).expect("json"),
            McuNodeExecutivePolicy {
                max_worst_latency_us: 5_000,
                ..policy
            },
        )
        .expect("strict verify receipt");
        assert!(!verify_strict.verified);
        assert!(
            verify_strict
                .violations
                .iter()
                .any(|v| v.contains("worst_latency_us 9500 exceeds max_worst_latency_us 5000"))
        );
    }
}
