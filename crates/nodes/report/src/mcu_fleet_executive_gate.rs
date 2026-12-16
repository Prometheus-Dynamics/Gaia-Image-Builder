//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU Multi-Node Fleet Executive Rollup Gate
//! (`gaia.report.mcu-fleet-executive-gate` + fail-closed `gaia.check.mcu-fleet-executive-gate`).
//!
//! Aligned directly with Daedalus `McuFleetExecutiveRollup` /
//! `write_fleet_executive_rollup_json` (`/v1/fleet/executive`, 48-byte `"DEX1"` Castagnoli
//! CRC-32C executive beacons): ingests verbatim Daedalus single-object JSON as well as
//! multi-target `{ "targets": [...] }` and `[...]` arrays carrying:
//! - Fleet verdict (`"ready" | "degraded" | "blocked"`), `worst_node_id`, `now_ms`,
//!   `stale_timeout_ms`
//! - Fleet counts: `active_nodes`, `ready_nodes`, `degraded_nodes`, `blocked_nodes`,
//!   `stale_nodes`
//! - Fleet score & counters: `fleet_score_permille` (`0..=1000`), `worst_latency_us`,
//!   `total_fault_events`, `ingested_beacons`, `rejected_out_of_order`,
//!   `rejected_bad_beacons`, `rejected_table_full`
//! - Rolling `latency_us` distribution: `samples`, `avg`, `p50`, `p90`, `p99`, `max`,
//!   `lifetime_max` (strictly omitting `min`)
//! - Per-node `nodes[]` array: `node_id`, `overall`, `worst_domain`, `worst_sub`, `stale`,
//!   `seq`, `uptime_ms`, `score_permille`, `active_domain_mask` (`0x00..=0x0F`),
//!   `worst_latency_us`, `total_fault_events`, `rx_count`
//!
//! Enforces configurable policy ceilings (zero `min_` names: `required_ready_nodes`,
//! `required_fleet_score_permille`, `max_degraded_nodes`, `require_zero_blocked_nodes`,
//! `max_stale_nodes`, `max_worst_latency_us`), strict per-node/fleet count, score, latency,
//! fault, verdict, and `worst_node_id` parity, monotonic `AVG/P50/P90/P99/MAX` +
//! `lifetime_max` latency distributions, and fail-closed rejection of any `min` / `min_*` /
//! `*_min` metric key.

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

const REPORT_NAME: &str = "gaia.report.mcu-fleet-executive-gate";
const CHECK_NAME: &str = "gaia.check.mcu-fleet-executive-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-fleet-executive-gate.json";
const SUMMARY_FILE: &str = "mcu-fleet-executive-gate.md";
const VERIFY_FILE: &str = "mcu-fleet-executive-gate-verify.json";

/// Schema identifier of [`McuFleetExecutiveGateReport`].
pub const MCU_FLEET_EXECUTIVE_GATE_FORMAT: &str = "gaia.mcu-fleet-executive-gate";
/// Schema identifier of [`McuFleetExecutiveGateVerifyReceipt`].
pub const MCU_FLEET_EXECUTIVE_GATE_VERIFY_FORMAT: &str = "gaia.mcu-fleet-executive-gate-verify";
/// Schema version for both report and verify receipt.
pub const MCU_FLEET_EXECUTIVE_GATE_VERSION: u32 = 1;

const VALID_DOMAINS: [&str; 5] = ["none", "vision", "media", "runtime", "platform"];

/// Configurable policy thresholds enforced by `gaia.report.mcu-fleet-executive-gate` and
/// `gaia.check.mcu-fleet-executive-gate` (strictly zero `min_*` field names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetExecutivePolicy {
    /// Required ready (non-stale, `overall == "ready"`) node count per target (`0` disables).
    pub required_ready_nodes: u16,
    /// Required floor on `fleet_score_permille` (`0..=1000`, `0` disables).
    pub required_fleet_score_permille: u16,
    /// Maximum permitted non-stale degraded nodes per target.
    pub max_degraded_nodes: u16,
    /// When `true`, rejects any target with `blocked_nodes > 0` or `verdict == "blocked"`.
    pub require_zero_blocked_nodes: bool,
    /// Maximum permitted stale nodes per target.
    pub max_stale_nodes: u16,
    /// Maximum permitted `worst_latency_us` in microseconds (`0` disables).
    pub max_worst_latency_us: u64,
}

impl Default for McuFleetExecutivePolicy {
    fn default() -> Self {
        Self {
            required_ready_nodes: 1,
            required_fleet_score_permille: 850,
            max_degraded_nodes: 0,
            require_zero_blocked_nodes: true,
            max_stale_nodes: 0,
            max_worst_latency_us: 20_000,
        }
    }
}

/// Rolling `AVG / P50 / P90 / P99 / MAX` + `lifetime_max` latency stats (strictly omitting `min`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetExecLatencyDist {
    pub samples: u64,
    pub avg: u64,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
    pub lifetime_max: u64,
}

/// One validated fleet node snapshot inside [`McuFleetExecutiveTargetReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetExecNodeReport {
    pub node_id: String,
    pub overall: String,
    pub worst_domain: String,
    pub worst_sub: String,
    pub stale: bool,
    pub seq: u64,
    pub uptime_ms: u64,
    pub score_permille: u16,
    pub active_domain_mask: u8,
    pub worst_latency_us: u64,
    pub total_fault_events: u64,
    pub rx_count: u64,
}

/// Evaluated fleet executive target row inside [`McuFleetExecutiveGateReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetExecutiveTargetReport {
    pub label: String,
    pub verdict: String,
    pub worst_node_id: String,
    pub now_ms: u64,
    pub stale_timeout_ms: u64,
    pub active_nodes: u16,
    pub ready_nodes: u16,
    pub degraded_nodes: u16,
    pub blocked_nodes: u16,
    pub stale_nodes: u16,
    pub fleet_score_permille: u16,
    pub worst_latency_us: u64,
    pub total_fault_events: u64,
    pub ingested_beacons: u64,
    pub rejected_out_of_order: u64,
    pub rejected_bad_beacons: u64,
    pub rejected_table_full: u64,
    pub latency_us: FleetExecLatencyDist,
    pub nodes: Vec<FleetExecNodeReport>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Deterministic JSON report emitted by `gaia.report.mcu-fleet-executive-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetExecutiveGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub telemetry_sha256: String,
    pub policy: McuFleetExecutivePolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_verdict: String,
    pub worst_node_id: String,
    pub floor_ready_nodes: u16,
    pub floor_fleet_score_permille: u16,
    pub total_active_nodes: u64,
    pub total_ready_nodes: u64,
    pub total_degraded_nodes: u64,
    pub total_blocked_nodes: u64,
    pub total_stale_nodes: u64,
    pub worst_degraded_nodes: u16,
    pub worst_blocked_nodes: u16,
    pub worst_stale_nodes: u16,
    pub worst_latency_us: u64,
    pub worst_window_max_us: u64,
    pub worst_lifetime_max_us: u64,
    pub total_fault_events: u64,
    pub total_ingested_beacons: u64,
    pub total_rejected_out_of_order: u64,
    pub total_rejected_bad_beacons: u64,
    pub total_rejected_table_full: u64,
    pub targets: Vec<McuFleetExecutiveTargetReport>,
    pub violations: Vec<String>,
}

/// Deterministic verify receipt emitted by `gaia.check.mcu-fleet-executive-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetExecutiveGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub product: String,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub policy: McuFleetExecutivePolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_verdict: String,
    pub worst_node_id: String,
    pub floor_ready_nodes: u16,
    pub floor_fleet_score_permille: u16,
    pub total_active_nodes: u64,
    pub total_ready_nodes: u64,
    pub total_degraded_nodes: u64,
    pub total_blocked_nodes: u64,
    pub total_stale_nodes: u64,
    pub worst_degraded_nodes: u16,
    pub worst_blocked_nodes: u16,
    pub worst_stale_nodes: u16,
    pub worst_latency_us: u64,
    pub worst_window_max_us: u64,
    pub worst_lifetime_max_us: u64,
    pub total_fault_events: u64,
    pub violations: Vec<String>,
}

/// Recursively rejects any forbidden `min`, `min_*`, or `*_min` key (case-insensitive) in a JSON
/// payload, report, or verify receipt.
pub fn reject_fleet_executive_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                    return Err(format!("forbidden `min` metric key `{loc}`"));
                }
                let next = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_fleet_executive_forbidden_min_keys(v, &next)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let next = format!("{path}[{idx}]");
                reject_fleet_executive_forbidden_min_keys(item, &next)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_policy(policy: &McuFleetExecutivePolicy) -> Result<(), String> {
    if policy.required_fleet_score_permille > 1_000 {
        return Err(format!(
            "`required_fleet_score_permille` {} exceeds 1000",
            policy.required_fleet_score_permille
        ));
    }
    Ok(())
}

fn verdict_rank(v: &str) -> Result<u8, String> {
    match v {
        "ready" => Ok(0),
        "degraded" => Ok(1),
        "blocked" => Ok(2),
        other => Err(format!(
            "invalid executive verdict `{other}` (expected `ready`, `degraded`, or `blocked`)"
        )),
    }
}

fn classify_fleet(active: u16, degraded: u16, blocked: u16, stale: u16) -> &'static str {
    if active == 0 || (blocked == 0 && degraded == 0 && stale == 0) {
        "ready"
    } else if blocked > 0 || stale >= active {
        "blocked"
    } else {
        "degraded"
    }
}

fn req_obj<'a>(
    map: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a serde_json::Map<String, Value>, String> {
    map.get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{ctx}: missing or non-object `{key}`"))
}

fn req_arr<'a>(
    map: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a Vec<Value>, String> {
    map.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{ctx}: missing or non-array `{key}`"))
}

fn req_str<'a>(
    map: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a str, String> {
    let s = map
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}: missing or non-string `{key}`"))?
        .trim();
    if s.is_empty() {
        return Err(format!("{ctx}: `{key}` must be non-empty"));
    }
    Ok(s)
}

fn req_bool(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<bool, String> {
    map.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{ctx}: missing or non-boolean `{key}`"))
}

fn req_u64(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    map.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-integer `{key}`"))
}

fn req_u16(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u16, String> {
    let v = req_u64(map, key, ctx)?;
    u16::try_from(v).map_err(|_| format!("{ctx}: `{key}` value {v} exceeds u16::MAX"))
}

fn req_u8(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u8, String> {
    let v = req_u64(map, key, ctx)?;
    u8::try_from(v).map_err(|_| format!("{ctx}: `{key}` value {v} exceeds u8::MAX"))
}

fn validate_latency_dist(
    dist: &FleetExecLatencyDist,
    worst_latency_us: u64,
    ctx: &str,
) -> Result<(), String> {
    if dist.samples == 0
        && (dist.avg != 0 || dist.p50 != 0 || dist.p90 != 0 || dist.p99 != 0 || dist.max != 0)
    {
        return Err(format!(
            "{ctx}: `latency_us` has samples=0 with non-zero avg/percentiles/max"
        ));
    }
    if !(dist.p50 <= dist.p90 && dist.p90 <= dist.p99 && dist.p99 <= dist.max) {
        return Err(format!(
            "{ctx}: `latency_us` quantiles non-monotonic: p50={} p90={} p99={} max={}",
            dist.p50, dist.p90, dist.p99, dist.max
        ));
    }
    if dist.avg > dist.max {
        return Err(format!(
            "{ctx}: `latency_us` avg {} exceeds max {}",
            dist.avg, dist.max
        ));
    }
    if dist.max > dist.lifetime_max {
        return Err(format!(
            "{ctx}: `latency_us` max {} exceeds lifetime_max {}",
            dist.max, dist.lifetime_max
        ));
    }
    if worst_latency_us > dist.lifetime_max {
        return Err(format!(
            "{ctx}: fleet `worst_latency_us` {} exceeds `latency_us.lifetime_max` {}",
            worst_latency_us, dist.lifetime_max
        ));
    }
    Ok(())
}

fn validate_node_entry(node: &FleetExecNodeReport, ctx: &str) -> Result<(), String> {
    if node.node_id.trim().is_empty() {
        return Err(format!("{ctx}: `node_id` must be non-empty"));
    }
    let _ = verdict_rank(&node.overall)?;
    if !VALID_DOMAINS.contains(&node.worst_domain.as_str()) {
        return Err(format!(
            "{ctx} (node `{}`): invalid `worst_domain` `{}`",
            node.node_id, node.worst_domain
        ));
    }
    if node.worst_sub.trim().is_empty() {
        return Err(format!(
            "{ctx} (node `{}`): `worst_sub` must be non-empty",
            node.node_id
        ));
    }
    if node.score_permille > 1_000 {
        return Err(format!(
            "{ctx} (node `{}`): `score_permille` {} exceeds 1000",
            node.node_id, node.score_permille
        ));
    }
    if node.active_domain_mask > 0x0F {
        return Err(format!(
            "{ctx} (node `{}`): `active_domain_mask` 0x{:02x} exceeds 0x0f",
            node.node_id, node.active_domain_mask
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_target_invariants(
    label: &str,
    verdict: &str,
    worst_node_id: &str,
    stale_timeout_ms: u64,
    active_nodes: u16,
    ready_nodes: u16,
    degraded_nodes: u16,
    blocked_nodes: u16,
    stale_nodes: u16,
    fleet_score_permille: u16,
    worst_latency_us: u64,
    total_fault_events: u64,
    latency_us: &FleetExecLatencyDist,
    nodes: &[FleetExecNodeReport],
    enforce_slot_order_worst_node: bool,
) -> Result<(), String> {
    let ctx = format!("target `{label}`");
    let _ = verdict_rank(verdict)?;
    if stale_timeout_ms == 0 {
        return Err(format!("{ctx}: `stale_timeout_ms` must be >= 1"));
    }
    if fleet_score_permille > 1_000 {
        return Err(format!(
            "{ctx}: `fleet_score_permille` {fleet_score_permille} exceeds 1000"
        ));
    }
    if usize::from(active_nodes) != nodes.len() {
        return Err(format!(
            "{ctx}: `active_nodes` ({active_nodes}) does not match `nodes` array length ({})",
            nodes.len()
        ));
    }
    let count_sum = u32::from(ready_nodes)
        + u32::from(degraded_nodes)
        + u32::from(blocked_nodes)
        + u32::from(stale_nodes);
    if count_sum != u32::from(active_nodes) {
        return Err(format!(
            "{ctx}: ready({ready_nodes})+degraded({degraded_nodes})+blocked({blocked_nodes})+stale({stale_nodes})={count_sum} does not equal active_nodes ({active_nodes})"
        ));
    }

    let mut seen_ids = BTreeSet::new();
    let (mut c_ready, mut c_deg, mut c_blk, mut c_stale) = (0u16, 0u16, 0u16, 0u16);
    let mut score_sum: u64 = 0;
    let mut calc_worst_lat: u64 = 0;
    let mut calc_faults: u64 = 0;
    let mut best_rank: u8 = 0;
    let mut best_score: u16 = u16::MAX;
    let mut first_worst_node: Option<&str> = None;

    for n in nodes {
        validate_node_entry(n, &ctx)?;
        if !seen_ids.insert(n.node_id.clone()) {
            return Err(format!("{ctx}: duplicate `node_id` `{}`", n.node_id));
        }
        let (rank, sc) = if n.stale {
            c_stale = c_stale.saturating_add(1);
            (3u8, 0u16)
        } else {
            score_sum = score_sum.saturating_add(u64::from(n.score_permille));
            calc_worst_lat = calc_worst_lat.max(n.worst_latency_us);
            calc_faults = calc_faults.saturating_add(n.total_fault_events);
            match n.overall.as_str() {
                "ready" => c_ready = c_ready.saturating_add(1),
                "degraded" => c_deg = c_deg.saturating_add(1),
                "blocked" => c_blk = c_blk.saturating_add(1),
                _ => unreachable!("validated above"),
            }
            (verdict_rank(&n.overall)?, n.score_permille)
        };
        if rank > 0 && (rank > best_rank || (rank == best_rank && sc < best_score)) {
            best_rank = rank;
            best_score = sc;
            first_worst_node = Some(n.node_id.as_str());
        }
    }

    if c_ready != ready_nodes
        || c_deg != degraded_nodes
        || c_blk != blocked_nodes
        || c_stale != stale_nodes
    {
        return Err(format!(
            "{ctx}: node verdict counts ({c_ready}R/{c_deg}D/{c_blk}B/{c_stale}S) disagree with fleet summary ({ready_nodes}R/{degraded_nodes}D/{blocked_nodes}B/{stale_nodes}S)"
        ));
    }

    let expected_score: u16 = if active_nodes == 0 {
        1_000
    } else {
        (score_sum / u64::from(active_nodes)).min(1_000) as u16
    };
    if fleet_score_permille != expected_score {
        return Err(format!(
            "{ctx}: `fleet_score_permille` ({fleet_score_permille}) disagrees with computed fleet score ({expected_score})"
        ));
    }

    if worst_latency_us != calc_worst_lat {
        return Err(format!(
            "{ctx}: `worst_latency_us` ({worst_latency_us}) disagrees with max live node latency ({calc_worst_lat})"
        ));
    }

    if total_fault_events != calc_faults {
        return Err(format!(
            "{ctx}: `total_fault_events` ({total_fault_events}) disagrees with sum of live node faults ({calc_faults})"
        ));
    }

    let expected_verdict = classify_fleet(active_nodes, degraded_nodes, blocked_nodes, stale_nodes);
    if verdict != expected_verdict {
        return Err(format!(
            "{ctx}: `verdict` (`{verdict}`) disagrees with expected fleet verdict (`{expected_verdict}`)"
        ));
    }

    if best_rank == 0 {
        if worst_node_id != "none" {
            return Err(format!(
                "{ctx}: `worst_node_id` must be `none` when all active nodes are ready (got `{worst_node_id}`)"
            ));
        }
    } else if enforce_slot_order_worst_node {
        let expected_worst = first_worst_node.unwrap_or("none");
        if worst_node_id != expected_worst {
            return Err(format!(
                "{ctx}: `worst_node_id` (`{worst_node_id}`) disagrees with worst node (`{expected_worst}`)"
            ));
        }
    } else {
        // After nodes are canonically sorted by node_id in persisted reports, verify that
        // `worst_node_id` matches a node tied for `(best_rank, best_score)`.
        let valid_tie = nodes.iter().any(|n| {
            let (r, sc) = if n.stale {
                (3u8, 0u16)
            } else {
                (verdict_rank(&n.overall).unwrap_or(0), n.score_permille)
            };
            n.node_id == worst_node_id && r == best_rank && sc == best_score
        });
        if !valid_tie {
            return Err(format!(
                "{ctx}: `worst_node_id` (`{worst_node_id}`) does not match any worst-ranked node"
            ));
        }
    }

    validate_latency_dist(latency_us, worst_latency_us, &ctx)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn evaluate_target_policy(
    label: &str,
    verdict: &str,
    ready_nodes: u16,
    degraded_nodes: u16,
    blocked_nodes: u16,
    stale_nodes: u16,
    fleet_score_permille: u16,
    worst_latency_us: u64,
    policy: &McuFleetExecutivePolicy,
) -> Vec<String> {
    let mut v = Vec::new();
    if policy.required_ready_nodes > 0 && ready_nodes < policy.required_ready_nodes {
        v.push(format!(
            "target `{label}`: ready_nodes {ready_nodes} below required {}",
            policy.required_ready_nodes
        ));
    }
    if policy.required_fleet_score_permille > 0
        && fleet_score_permille < policy.required_fleet_score_permille
    {
        v.push(format!(
            "target `{label}`: fleet_score_permille {fleet_score_permille} below required {}",
            policy.required_fleet_score_permille
        ));
    }
    if degraded_nodes > policy.max_degraded_nodes {
        v.push(format!(
            "target `{label}`: degraded_nodes {degraded_nodes} exceeds max_degraded_nodes {}",
            policy.max_degraded_nodes
        ));
    }
    if policy.require_zero_blocked_nodes && (blocked_nodes > 0 || verdict == "blocked") {
        v.push(format!(
            "target `{label}`: blocked_nodes {blocked_nodes} (verdict `{verdict}`) violates require_zero_blocked_nodes"
        ));
    }
    if stale_nodes > policy.max_stale_nodes {
        v.push(format!(
            "target `{label}`: stale_nodes {stale_nodes} exceeds max_stale_nodes {}",
            policy.max_stale_nodes
        ));
    }
    if policy.max_worst_latency_us > 0 && worst_latency_us > policy.max_worst_latency_us {
        v.push(format!(
            "target `{label}`: worst_latency_us {worst_latency_us} exceeds max_worst_latency_us {}",
            policy.max_worst_latency_us
        ));
    }
    v
}

fn parse_one_target(
    val: &Value,
    default_label: &str,
    policy: &McuFleetExecutivePolicy,
) -> Result<McuFleetExecutiveTargetReport, String> {
    let map = val
        .as_object()
        .ok_or_else(|| format!("target `{default_label}` must be a JSON object"))?;
    let label = map
        .get("label")
        .or_else(|| map.get("target"))
        .or_else(|| map.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_label)
        .to_string();
    let ctx = format!("target `{label}`");

    let verdict = req_str(map, "verdict", &ctx)?.to_string();
    let worst_node_id = req_str(map, "worst_node_id", &ctx)?.to_string();
    let now_ms = req_u64(map, "now_ms", &ctx)?;
    let stale_timeout_ms = req_u64(map, "stale_timeout_ms", &ctx)?;
    let active_nodes = req_u16(map, "active_nodes", &ctx)?;
    let ready_nodes = req_u16(map, "ready_nodes", &ctx)?;
    let degraded_nodes = req_u16(map, "degraded_nodes", &ctx)?;
    let blocked_nodes = req_u16(map, "blocked_nodes", &ctx)?;
    let stale_nodes = req_u16(map, "stale_nodes", &ctx)?;
    let fleet_score_permille = req_u16(map, "fleet_score_permille", &ctx)?;
    let worst_latency_us = req_u64(map, "worst_latency_us", &ctx)?;
    let total_fault_events = req_u64(map, "total_fault_events", &ctx)?;
    let ingested_beacons = req_u64(map, "ingested_beacons", &ctx)?;
    let rejected_out_of_order = req_u64(map, "rejected_out_of_order", &ctx)?;
    let rejected_bad_beacons = req_u64(map, "rejected_bad_beacons", &ctx)?;
    let rejected_table_full = req_u64(map, "rejected_table_full", &ctx)?;

    let lat_obj = req_obj(map, "latency_us", &ctx)?;
    let lat_ctx = format!("{ctx}.latency_us");
    let latency_us = FleetExecLatencyDist {
        samples: req_u64(lat_obj, "samples", &lat_ctx)?,
        avg: req_u64(lat_obj, "avg", &lat_ctx)?,
        p50: req_u64(lat_obj, "p50", &lat_ctx)?,
        p90: req_u64(lat_obj, "p90", &lat_ctx)?,
        p99: req_u64(lat_obj, "p99", &lat_ctx)?,
        max: req_u64(lat_obj, "max", &lat_ctx)?,
        lifetime_max: req_u64(lat_obj, "lifetime_max", &lat_ctx)?,
    };

    let raw_nodes = req_arr(map, "nodes", &ctx)?;
    let mut nodes = Vec::with_capacity(raw_nodes.len());
    for (idx, item) in raw_nodes.iter().enumerate() {
        let nctx = format!("{ctx}.nodes[{idx}]");
        let nmap = item
            .as_object()
            .ok_or_else(|| format!("{nctx}: node entry must be a JSON object"))?;
        nodes.push(FleetExecNodeReport {
            node_id: req_str(nmap, "node_id", &nctx)?.to_string(),
            overall: req_str(nmap, "overall", &nctx)?.to_string(),
            worst_domain: req_str(nmap, "worst_domain", &nctx)?.to_string(),
            worst_sub: req_str(nmap, "worst_sub", &nctx)?.to_string(),
            stale: req_bool(nmap, "stale", &nctx)?,
            seq: req_u64(nmap, "seq", &nctx)?,
            uptime_ms: req_u64(nmap, "uptime_ms", &nctx)?,
            score_permille: req_u16(nmap, "score_permille", &nctx)?,
            active_domain_mask: req_u8(nmap, "active_domain_mask", &nctx)?,
            worst_latency_us: req_u64(nmap, "worst_latency_us", &nctx)?,
            total_fault_events: req_u64(nmap, "total_fault_events", &nctx)?,
            rx_count: req_u64(nmap, "rx_count", &nctx)?,
        });
    }

    // Validate exact Daedalus slot-order parity BEFORE canonically sorting `nodes`.
    validate_target_invariants(
        &label,
        &verdict,
        &worst_node_id,
        stale_timeout_ms,
        active_nodes,
        ready_nodes,
        degraded_nodes,
        blocked_nodes,
        stale_nodes,
        fleet_score_permille,
        worst_latency_us,
        total_fault_events,
        &latency_us,
        &nodes,
        true,
    )?;

    nodes.sort_by(|a, b| a.node_id.cmp(&b.node_id));

    let violations = evaluate_target_policy(
        &label,
        &verdict,
        ready_nodes,
        degraded_nodes,
        blocked_nodes,
        stale_nodes,
        fleet_score_permille,
        worst_latency_us,
        policy,
    );
    let passed = violations.is_empty();

    Ok(McuFleetExecutiveTargetReport {
        label,
        verdict,
        worst_node_id,
        now_ms,
        stale_timeout_ms,
        active_nodes,
        ready_nodes,
        degraded_nodes,
        blocked_nodes,
        stale_nodes,
        fleet_score_permille,
        worst_latency_us,
        total_fault_events,
        ingested_beacons,
        rejected_out_of_order,
        rejected_bad_beacons,
        rejected_table_full,
        latency_us,
        nodes,
        passed,
        violations,
    })
}

/// Evaluates raw `/v1/fleet/executive` JSON bytes (single object, `{ "targets": [...] }`, or
/// `[...]` array) against `policy` and returns a deterministic [`McuFleetExecutiveGateReport`].
pub fn evaluate_mcu_fleet_executive_payload(
    product: &str,
    raw: &[u8],
    policy: McuFleetExecutivePolicy,
) -> Result<McuFleetExecutiveGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".to_string());
    }
    validate_policy(&policy)?;

    let root: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing fleet executive rollup JSON: {e}"))?;
    reject_fleet_executive_forbidden_min_keys(&root, "")?;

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
                return Err("fleet executive target array must not be empty".to_string());
            }
            for (i, item) in items.iter().enumerate() {
                targets.push(parse_one_target(item, &format!("target-{i}"), &policy)?);
            }
        }
        _ => {
            return Err(
                "fleet executive payload must be a JSON object, `{ \"targets\": [...] }`, or array"
                    .to_string(),
            );
        }
    }

    targets.sort_by(|a, b| a.label.cmp(&b.label));
    let mut seen_labels = BTreeSet::new();
    for t in &targets {
        if !seen_labels.insert(t.label.clone()) {
            return Err(format!(
                "duplicate fleet executive target label `{}`",
                t.label
            ));
        }
    }

    let target_count = targets.len();
    let passing_targets = targets.iter().filter(|t| t.passed).count();
    let failing_targets = target_count - passing_targets;

    let mut worst_rank: u8 = 0;
    let mut worst_verdict = "ready".to_string();
    let mut worst_node_id = "none".to_string();
    let mut floor_ready_nodes = u16::MAX;
    let mut floor_fleet_score_permille = u16::MAX;
    let mut total_active_nodes: u64 = 0;
    let mut total_ready_nodes: u64 = 0;
    let mut total_degraded_nodes: u64 = 0;
    let mut total_blocked_nodes: u64 = 0;
    let mut total_stale_nodes: u64 = 0;
    let mut worst_degraded_nodes: u16 = 0;
    let mut worst_blocked_nodes: u16 = 0;
    let mut worst_stale_nodes: u16 = 0;
    let mut worst_latency_us: u64 = 0;
    let mut worst_window_max_us: u64 = 0;
    let mut worst_lifetime_max_us: u64 = 0;
    let mut total_fault_events: u64 = 0;
    let mut total_ingested_beacons: u64 = 0;
    let mut total_rejected_out_of_order: u64 = 0;
    let mut total_rejected_bad_beacons: u64 = 0;
    let mut total_rejected_table_full: u64 = 0;
    let mut violations = Vec::new();

    for t in &targets {
        let r = verdict_rank(&t.verdict)?;
        if r > worst_rank {
            worst_rank = r;
            worst_verdict = t.verdict.clone();
            worst_node_id = t.worst_node_id.clone();
        } else if r == worst_rank && worst_node_id == "none" && t.worst_node_id != "none" {
            worst_node_id = t.worst_node_id.clone();
        }
        floor_ready_nodes = floor_ready_nodes.min(t.ready_nodes);
        floor_fleet_score_permille = floor_fleet_score_permille.min(t.fleet_score_permille);
        total_active_nodes = total_active_nodes.saturating_add(u64::from(t.active_nodes));
        total_ready_nodes = total_ready_nodes.saturating_add(u64::from(t.ready_nodes));
        total_degraded_nodes = total_degraded_nodes.saturating_add(u64::from(t.degraded_nodes));
        total_blocked_nodes = total_blocked_nodes.saturating_add(u64::from(t.blocked_nodes));
        total_stale_nodes = total_stale_nodes.saturating_add(u64::from(t.stale_nodes));
        worst_degraded_nodes = worst_degraded_nodes.max(t.degraded_nodes);
        worst_blocked_nodes = worst_blocked_nodes.max(t.blocked_nodes);
        worst_stale_nodes = worst_stale_nodes.max(t.stale_nodes);
        worst_latency_us = worst_latency_us.max(t.worst_latency_us);
        worst_window_max_us = worst_window_max_us.max(t.latency_us.max);
        worst_lifetime_max_us = worst_lifetime_max_us.max(t.latency_us.lifetime_max);
        total_fault_events = total_fault_events.saturating_add(t.total_fault_events);
        total_ingested_beacons = total_ingested_beacons.saturating_add(t.ingested_beacons);
        total_rejected_out_of_order =
            total_rejected_out_of_order.saturating_add(t.rejected_out_of_order);
        total_rejected_bad_beacons =
            total_rejected_bad_beacons.saturating_add(t.rejected_bad_beacons);
        total_rejected_table_full = total_rejected_table_full.saturating_add(t.rejected_table_full);
        violations.extend(t.violations.iter().cloned());
    }

    let report = McuFleetExecutiveGateReport {
        format: MCU_FLEET_EXECUTIVE_GATE_FORMAT.to_string(),
        version: MCU_FLEET_EXECUTIVE_GATE_VERSION,
        product: product.to_string(),
        passed: failing_targets == 0 && violations.is_empty(),
        telemetry_sha256: Digest::of_bytes(raw).hex(),
        policy,
        target_count,
        passing_targets,
        failing_targets,
        worst_verdict,
        worst_node_id,
        floor_ready_nodes,
        floor_fleet_score_permille,
        total_active_nodes,
        total_ready_nodes,
        total_degraded_nodes,
        total_blocked_nodes,
        total_stale_nodes,
        worst_degraded_nodes,
        worst_blocked_nodes,
        worst_stale_nodes,
        worst_latency_us,
        worst_window_max_us,
        worst_lifetime_max_us,
        total_fault_events,
        total_ingested_beacons,
        total_rejected_out_of_order,
        total_rejected_bad_beacons,
        total_rejected_table_full,
        targets,
        violations,
    };

    let rep_val = serde_json::to_value(&report)
        .map_err(|e| format!("serializing fleet executive report: {e}"))?;
    reject_fleet_executive_forbidden_min_keys(&rep_val, "")?;

    Ok(report)
}

/// Offline fail-closed verifier for `mcu-fleet-executive-gate.json`.
pub fn verify_mcu_fleet_executive_gate_report(
    raw: &[u8],
    policy: McuFleetExecutivePolicy,
) -> Result<McuFleetExecutiveGateVerifyReceipt, String> {
    validate_policy(&policy)?;

    let raw_val: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing fleet executive gate report JSON: {e}"))?;
    reject_fleet_executive_forbidden_min_keys(&raw_val, "")?;

    let report: McuFleetExecutiveGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("deserializing fleet executive gate report: {e}"))?;

    if report.format != MCU_FLEET_EXECUTIVE_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_FLEET_EXECUTIVE_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_FLEET_EXECUTIVE_GATE_VERSION {
        return Err(format!(
            "unexpected report version {} (expected {MCU_FLEET_EXECUTIVE_GATE_VERSION})",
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
    let mut worst_verdict = "ready".to_string();
    let mut worst_node_id = "none".to_string();
    let mut floor_ready_nodes = u16::MAX;
    let mut floor_fleet_score_permille = u16::MAX;
    let mut total_active_nodes: u64 = 0;
    let mut total_ready_nodes: u64 = 0;
    let mut total_degraded_nodes: u64 = 0;
    let mut total_blocked_nodes: u64 = 0;
    let mut total_stale_nodes: u64 = 0;
    let mut worst_degraded_nodes: u16 = 0;
    let mut worst_blocked_nodes: u16 = 0;
    let mut worst_stale_nodes: u16 = 0;
    let mut worst_latency_us: u64 = 0;
    let mut worst_window_max_us: u64 = 0;
    let mut worst_lifetime_max_us: u64 = 0;
    let mut total_fault_events: u64 = 0;
    let mut total_ingested_beacons: u64 = 0;
    let mut total_rejected_out_of_order: u64 = 0;
    let mut total_rejected_bad_beacons: u64 = 0;
    let mut total_rejected_table_full: u64 = 0;

    for t in &report.targets {
        if !seen_labels.insert(t.label.clone()) {
            return Err(format!("duplicate target label `{}` in report", t.label));
        }
        validate_target_invariants(
            &t.label,
            &t.verdict,
            &t.worst_node_id,
            t.stale_timeout_ms,
            t.active_nodes,
            t.ready_nodes,
            t.degraded_nodes,
            t.blocked_nodes,
            t.stale_nodes,
            t.fleet_score_permille,
            t.worst_latency_us,
            t.total_fault_events,
            &t.latency_us,
            &t.nodes,
            false,
        )?;

        let emb_viols = evaluate_target_policy(
            &t.label,
            &t.verdict,
            t.ready_nodes,
            t.degraded_nodes,
            t.blocked_nodes,
            t.stale_nodes,
            t.fleet_score_permille,
            t.worst_latency_us,
            &report.policy,
        );
        let emb_ok = emb_viols.is_empty();
        if t.passed != emb_ok {
            return Err(format!(
                "target `{}` `passed` flag ({}) disagrees with embedded policy evaluation ({emb_ok})",
                t.label, t.passed
            ));
        }
        if emb_ok {
            embedded_passing += 1;
        }

        let ver_viols = evaluate_target_policy(
            &t.label,
            &t.verdict,
            t.ready_nodes,
            t.degraded_nodes,
            t.blocked_nodes,
            t.stale_nodes,
            t.fleet_score_permille,
            t.worst_latency_us,
            &policy,
        );
        if ver_viols.is_empty() {
            verify_passing += 1;
        } else {
            verify_violations.extend(ver_viols);
        }

        let r = verdict_rank(&t.verdict)?;
        if r > worst_rank {
            worst_rank = r;
            worst_verdict = t.verdict.clone();
            worst_node_id = t.worst_node_id.clone();
        } else if r == worst_rank && worst_node_id == "none" && t.worst_node_id != "none" {
            worst_node_id = t.worst_node_id.clone();
        }
        floor_ready_nodes = floor_ready_nodes.min(t.ready_nodes);
        floor_fleet_score_permille = floor_fleet_score_permille.min(t.fleet_score_permille);
        total_active_nodes = total_active_nodes.saturating_add(u64::from(t.active_nodes));
        total_ready_nodes = total_ready_nodes.saturating_add(u64::from(t.ready_nodes));
        total_degraded_nodes = total_degraded_nodes.saturating_add(u64::from(t.degraded_nodes));
        total_blocked_nodes = total_blocked_nodes.saturating_add(u64::from(t.blocked_nodes));
        total_stale_nodes = total_stale_nodes.saturating_add(u64::from(t.stale_nodes));
        worst_degraded_nodes = worst_degraded_nodes.max(t.degraded_nodes);
        worst_blocked_nodes = worst_blocked_nodes.max(t.blocked_nodes);
        worst_stale_nodes = worst_stale_nodes.max(t.stale_nodes);
        worst_latency_us = worst_latency_us.max(t.worst_latency_us);
        worst_window_max_us = worst_window_max_us.max(t.latency_us.max);
        worst_lifetime_max_us = worst_lifetime_max_us.max(t.latency_us.lifetime_max);
        total_fault_events = total_fault_events.saturating_add(t.total_fault_events);
        total_ingested_beacons = total_ingested_beacons.saturating_add(t.ingested_beacons);
        total_rejected_out_of_order =
            total_rejected_out_of_order.saturating_add(t.rejected_out_of_order);
        total_rejected_bad_beacons =
            total_rejected_bad_beacons.saturating_add(t.rejected_bad_beacons);
        total_rejected_table_full = total_rejected_table_full.saturating_add(t.rejected_table_full);
    }

    let embedded_failing = report.target_count - embedded_passing;
    if report.passing_targets != embedded_passing
        || report.failing_targets != embedded_failing
        || report.passed != (embedded_failing == 0)
    {
        return Err("report pass/fail target summary does not match target rows".to_string());
    }

    if report.worst_verdict != worst_verdict
        || report.worst_node_id != worst_node_id
        || report.floor_ready_nodes != floor_ready_nodes
        || report.floor_fleet_score_permille != floor_fleet_score_permille
        || report.total_active_nodes != total_active_nodes
        || report.total_ready_nodes != total_ready_nodes
        || report.total_degraded_nodes != total_degraded_nodes
        || report.total_blocked_nodes != total_blocked_nodes
        || report.total_stale_nodes != total_stale_nodes
        || report.worst_degraded_nodes != worst_degraded_nodes
        || report.worst_blocked_nodes != worst_blocked_nodes
        || report.worst_stale_nodes != worst_stale_nodes
        || report.worst_latency_us != worst_latency_us
        || report.worst_window_max_us != worst_window_max_us
        || report.worst_lifetime_max_us != worst_lifetime_max_us
        || report.total_fault_events != total_fault_events
        || report.total_ingested_beacons != total_ingested_beacons
        || report.total_rejected_out_of_order != total_rejected_out_of_order
        || report.total_rejected_bad_beacons != total_rejected_bad_beacons
        || report.total_rejected_table_full != total_rejected_table_full
    {
        return Err("report rollup aggregates do not match target rows".to_string());
    }

    let verify_failing = report.target_count - verify_passing;
    let verified = report.passed && verify_failing == 0 && verify_violations.is_empty();
    let mut final_violations = verify_violations;
    if !report.passed {
        final_violations.push(format!(
            "embedded fleet executive gate report failed: {}",
            report.violations.join("; ")
        ));
    }

    let receipt = McuFleetExecutiveGateVerifyReceipt {
        format: MCU_FLEET_EXECUTIVE_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_FLEET_EXECUTIVE_GATE_VERSION,
        verified,
        product: report.product,
        report_sha256: Digest::of_bytes(raw).hex(),
        telemetry_sha256: report.telemetry_sha256,
        policy,
        target_count: report.target_count,
        passing_targets: verify_passing,
        failing_targets: verify_failing,
        worst_verdict,
        worst_node_id,
        floor_ready_nodes,
        floor_fleet_score_permille,
        total_active_nodes,
        total_ready_nodes,
        total_degraded_nodes,
        total_blocked_nodes,
        total_stale_nodes,
        worst_degraded_nodes,
        worst_blocked_nodes,
        worst_stale_nodes,
        worst_latency_us,
        worst_window_max_us,
        worst_lifetime_max_us,
        total_fault_events,
        violations: final_violations,
    };

    let val = serde_json::to_value(&receipt)
        .map_err(|e| format!("serializing fleet executive verify receipt: {e}"))?;
    reject_fleet_executive_forbidden_min_keys(&val, "")?;

    Ok(receipt)
}

/// Renders deterministic Markdown summary for `mcu-fleet-executive-gate.md`.
pub fn render_mcu_fleet_executive_markdown(report: &McuFleetExecutiveGateReport) -> String {
    let mut out = String::new();
    let status = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(out, "# MCU Fleet Executive Rollup Gate: {status}");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- Product: `{}` | Targets: `{}/{}` passing | Worst verdict: `{}` (worst node: `{}`)",
        report.product,
        report.passing_targets,
        report.target_count,
        report.worst_verdict,
        report.worst_node_id
    );
    let _ = writeln!(
        out,
        "- Fleet score floor: `{}.{}%` (`{}` permille) | Ready nodes floor: `{}` | Totals: `{}A / {}R / {}D / {}B / {}S`",
        report.floor_fleet_score_permille / 10,
        report.floor_fleet_score_permille % 10,
        report.floor_fleet_score_permille,
        report.floor_ready_nodes,
        report.total_active_nodes,
        report.total_ready_nodes,
        report.total_degraded_nodes,
        report.total_blocked_nodes,
        report.total_stale_nodes
    );
    let _ = writeln!(
        out,
        "- Worst latency: `{} us` (window max `{} us`, lifetime max `{} us`) | Faults: `{}` | Beacons: `{}` (OOO `{}`, bad `{}`, full `{}`)",
        report.worst_latency_us,
        report.worst_window_max_us,
        report.worst_lifetime_max_us,
        report.total_fault_events,
        report.total_ingested_beacons,
        report.total_rejected_out_of_order,
        report.total_rejected_bad_beacons,
        report.total_rejected_table_full
    );
    let _ = writeln!(
        out,
        "- Policy: `required_ready_nodes={}`, `required_fleet_score_permille={}`, `max_degraded_nodes={}`, `require_zero_blocked_nodes={}`, `max_stale_nodes={}`, `max_worst_latency_us={}`",
        report.policy.required_ready_nodes,
        report.policy.required_fleet_score_permille,
        report.policy.max_degraded_nodes,
        report.policy.require_zero_blocked_nodes,
        report.policy.max_stale_nodes,
        report.policy.max_worst_latency_us
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Verdict | Score | R/D/B/S (Active) | Worst Node | Worst Lat (us) | Rolling AVG/P50/P90/P99/MAX/Life (us) | Faults | Status |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | ---: | --- | --- | ---: | --- | ---: | --- |"
    );
    for t in &report.targets {
        let row_status = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {}.{}% | {}/{}/{}/{} ({}) | `{}` | {} | {}/{}/{}/{}/{}/{} | {} | {} |",
            t.label,
            t.verdict,
            t.fleet_score_permille / 10,
            t.fleet_score_permille % 10,
            t.ready_nodes,
            t.degraded_nodes,
            t.blocked_nodes,
            t.stale_nodes,
            t.active_nodes,
            t.worst_node_id,
            t.worst_latency_us,
            t.latency_us.avg,
            t.latency_us.p50,
            t.latency_us.p90,
            t.latency_us.p99,
            t.latency_us.max,
            t.latency_us.lifetime_max,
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

fn parse_policy_inputs(
    required_ready_nodes: i64,
    required_fleet_score_permille: i64,
    max_degraded_nodes: i64,
    require_zero_blocked_nodes: bool,
    max_stale_nodes: i64,
    max_worst_latency_us: i64,
) -> Result<McuFleetExecutivePolicy, String> {
    let req_ready = u16::try_from(required_ready_nodes).map_err(|_| {
        format!("`required_ready_nodes` {required_ready_nodes} out of range 0..=65535")
    })?;
    let req_score = u16::try_from(required_fleet_score_permille).map_err(|_| {
        format!(
            "`required_fleet_score_permille` {required_fleet_score_permille} out of range 0..=1000"
        )
    })?;
    let max_deg = u16::try_from(max_degraded_nodes)
        .map_err(|_| format!("`max_degraded_nodes` {max_degraded_nodes} out of range 0..=65535"))?;
    let max_stale = u16::try_from(max_stale_nodes)
        .map_err(|_| format!("`max_stale_nodes` {max_stale_nodes} out of range 0..=65535"))?;
    let max_lat = u64::try_from(max_worst_latency_us).map_err(|_| {
        format!("`max_worst_latency_us` {max_worst_latency_us} must be non-negative")
    })?;
    let policy = McuFleetExecutivePolicy {
        required_ready_nodes: req_ready,
        required_fleet_score_permille: req_score,
        max_degraded_nodes: max_deg,
        require_zero_blocked_nodes,
        max_stale_nodes: max_stale,
        max_worst_latency_us: max_lat,
    };
    validate_policy(&policy)?;
    Ok(policy)
}

/// Evaluates an MCU fleet executive rollup JSON artifact (`/v1/fleet/executive`) against
/// configurable policy ceilings and emits `mcu-fleet-executive-gate.json` and
/// `mcu-fleet-executive-gate.md`.
#[allow(clippy::too_many_arguments)]
#[node(
    id = "gaia.report.mcu-fleet-executive-gate",
    inputs(
        store,
        product,
        telemetry,
        required_ready_nodes,
        required_fleet_score_permille,
        max_degraded_nodes,
        require_zero_blocked_nodes,
        max_stale_nodes,
        max_worst_latency_us,
        fail_on_violation
    ),
    outputs(report, summary)
)]
pub fn report_mcu_fleet_executive_gate(
    store: &str,
    product: &str,
    telemetry: Artifact,
    required_ready_nodes: i64,
    required_fleet_score_permille: i64,
    max_degraded_nodes: i64,
    require_zero_blocked_nodes: bool,
    max_stale_nodes: i64,
    max_worst_latency_us: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let product = product.trim();
    if product.is_empty() {
        return Err(fail("`product` must be non-empty".into()));
    }

    let policy = parse_policy_inputs(
        required_ready_nodes,
        required_fleet_score_permille,
        max_degraded_nodes,
        require_zero_blocked_nodes,
        max_stale_nodes,
        max_worst_latency_us,
    )
    .map_err(fail)?;

    let (obj, tel_path) = resolve_artifact_file(&store, &telemetry, "telemetry").map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product)
        .input("telemetry", obj.digest)
        .config(
            "required_ready_nodes",
            policy.required_ready_nodes.to_string(),
        )
        .config(
            "required_fleet_score_permille",
            policy.required_fleet_score_permille.to_string(),
        )
        .config("max_degraded_nodes", policy.max_degraded_nodes.to_string())
        .config(
            "require_zero_blocked_nodes",
            policy.require_zero_blocked_nodes.to_string(),
        )
        .config("max_stale_nodes", policy.max_stale_nodes.to_string())
        .config(
            "max_worst_latency_us",
            policy.max_worst_latency_us.to_string(),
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
                .map_err(|e| fail(format!("reading fleet executive rollup artifact: {e}")))?;
            let report =
                evaluate_mcu_fleet_executive_payload(product, &raw, policy).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "MCU fleet executive rollup gate failed: {}",
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_mcu_fleet_executive_markdown(&report);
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

/// Offline fail-closed verifier for `gaia.report.mcu-fleet-executive-gate` JSON reports.
#[allow(clippy::too_many_arguments)]
#[node(
    id = "gaia.check.mcu-fleet-executive-gate",
    inputs(
        store,
        report,
        required_ready_nodes,
        required_fleet_score_permille,
        max_degraded_nodes,
        require_zero_blocked_nodes,
        max_stale_nodes,
        max_worst_latency_us
    ),
    outputs(report)
)]
pub fn check_mcu_fleet_executive_gate(
    store: &str,
    report: Artifact,
    required_ready_nodes: i64,
    required_fleet_score_permille: i64,
    max_degraded_nodes: i64,
    require_zero_blocked_nodes: bool,
    max_stale_nodes: i64,
    max_worst_latency_us: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let policy = parse_policy_inputs(
        required_ready_nodes,
        required_fleet_score_permille,
        max_degraded_nodes,
        require_zero_blocked_nodes,
        max_stale_nodes,
        max_worst_latency_us,
    )
    .map_err(fail)?;

    let (obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("report", obj.digest)
        .config(
            "required_ready_nodes",
            policy.required_ready_nodes.to_string(),
        )
        .config(
            "required_fleet_score_permille",
            policy.required_fleet_score_permille.to_string(),
        )
        .config("max_degraded_nodes", policy.max_degraded_nodes.to_string())
        .config(
            "require_zero_blocked_nodes",
            policy.require_zero_blocked_nodes.to_string(),
        )
        .config("max_stale_nodes", policy.max_stale_nodes.to_string())
        .config(
            "max_worst_latency_us",
            policy.max_worst_latency_us.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw = std::fs::read(&rep_path)
                .map_err(|e| fail(format!("reading fleet executive gate report: {e}")))?;
            let receipt = verify_mcu_fleet_executive_gate_report(&raw, policy).map_err(fail)?;
            if !receipt.verified {
                return Err(fail(format!(
                    "MCU fleet executive gate verification failed: {}",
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

    fn nominal_fleet_json() -> Value {
        json!({
            "verdict": "ready",
            "worst_node_id": "none",
            "now_ms": 1200,
            "stale_timeout_ms": 5000,
            "active_nodes": 2,
            "ready_nodes": 2,
            "degraded_nodes": 0,
            "blocked_nodes": 0,
            "stale_nodes": 0,
            "fleet_score_permille": 1000,
            "worst_latency_us": 5000,
            "total_fault_events": 0,
            "ingested_beacons": 4,
            "rejected_out_of_order": 0,
            "rejected_bad_beacons": 0,
            "rejected_table_full": 0,
            "latency_us": {
                "samples": 4,
                "avg": 4500,
                "p50": 4500,
                "p90": 5000,
                "p99": 5000,
                "max": 5000,
                "lifetime_max": 5000
            },
            "nodes": [
                {
                    "node_id": "node_a",
                    "overall": "ready",
                    "worst_domain": "none",
                    "worst_sub": "none",
                    "stale": false,
                    "seq": 2,
                    "uptime_ms": 10100,
                    "score_permille": 1000,
                    "active_domain_mask": 15,
                    "worst_latency_us": 4000,
                    "total_fault_events": 0,
                    "rx_count": 2
                },
                {
                    "node_id": "node_b",
                    "overall": "ready",
                    "worst_domain": "none",
                    "worst_sub": "none",
                    "stale": false,
                    "seq": 2,
                    "uptime_ms": 10200,
                    "score_permille": 1000,
                    "active_domain_mask": 15,
                    "worst_latency_us": 5000,
                    "total_fault_events": 0,
                    "rx_count": 2
                }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_fleet_executive_reproducibly() {
        let policy = McuFleetExecutivePolicy::default();

        // 1. Verbatim Daedalus single-object JSON from `write_fleet_executive_rollup_json`
        let verbatim = br#"{"verdict":"ready","worst_node_id":"none","now_ms":500,"stale_timeout_ms":1000,"active_nodes":1,"ready_nodes":1,"degraded_nodes":0,"blocked_nodes":0,"stale_nodes":0,"fleet_score_permille":1000,"worst_latency_us":4500,"total_fault_events":0,"ingested_beacons":1,"rejected_out_of_order":0,"rejected_bad_beacons":0,"rejected_table_full":0,"latency_us":{"samples":1,"avg":4500,"p50":4500,"p90":4500,"p99":4500,"max":4500,"lifetime_max":4500},"nodes":[{"node_id":"node0","overall":"ready","worst_domain":"none","worst_sub":"none","stale":false,"seq":1,"uptime_ms":5000,"score_permille":1000,"active_domain_mask":15,"worst_latency_us":4500,"total_fault_events":0,"rx_count":1}]}"#;
        let rep1 =
            evaluate_mcu_fleet_executive_payload("demo", verbatim, policy).expect("single ready");
        assert!(rep1.passed);
        assert_eq!(rep1.target_count, 1);
        assert_eq!(rep1.worst_verdict, "ready");
        assert_eq!(rep1.floor_ready_nodes, 1);
        assert_eq!(rep1.floor_fleet_score_permille, 1000);
        assert_eq!(rep1.worst_latency_us, 4500);
        assert_eq!(rep1.worst_lifetime_max_us, 4500);

        let rep_bytes = serde_json::to_vec_pretty(&rep1).expect("serialize");
        let rep_text = String::from_utf8(rep_bytes.clone()).expect("utf8");
        assert!(!rep_text.contains("\"min\""));
        assert!(!rep_text.contains("\"min_"));
        assert!(!rep_text.contains("_min\""));

        let verify = verify_mcu_fleet_executive_gate_report(&rep_bytes, policy).expect("verify");
        assert!(verify.verified);
        assert_eq!(verify.target_count, 1);
        assert_eq!(verify.worst_verdict, "ready");
        assert_eq!(verify.worst_latency_us, 4500);

        let md = render_mcu_fleet_executive_markdown(&rep1);
        assert!(md.contains("MCU Fleet Executive Rollup Gate: PASS"));
        assert!(md.contains("4500/4500/4500/4500/4500/4500"));

        // 2. Multi-target `{ "targets": [...] }` and `[...]` array produce identical sorted output
        let mut fleet_a = nominal_fleet_json();
        fleet_a["label"] = json!("rack-a");
        let mut fleet_b = nominal_fleet_json();
        fleet_b["label"] = json!("rack-b");
        fleet_b["worst_latency_us"] = json!(6200);
        fleet_b["latency_us"]["p90"] = json!(6200);
        fleet_b["latency_us"]["p99"] = json!(6200);
        fleet_b["latency_us"]["max"] = json!(6200);
        fleet_b["latency_us"]["lifetime_max"] = json!(6200);
        fleet_b["nodes"][1]["worst_latency_us"] = json!(6200);

        let wrapped = serde_json::to_vec(&json!({ "targets": [fleet_b.clone(), fleet_a.clone()] }))
            .expect("wrap");
        let array = serde_json::to_vec(&json!([fleet_a, fleet_b])).expect("array");
        let rep_wrap =
            evaluate_mcu_fleet_executive_payload("demo", &wrapped, policy).expect("wrapped");
        let rep_arr = evaluate_mcu_fleet_executive_payload("demo", &array, policy).expect("array");
        assert_eq!(rep_wrap.targets, rep_arr.targets);
        assert_eq!(rep_wrap.targets[0].label, "rack-a");
        assert_eq!(rep_wrap.targets[1].label, "rack-b");
        assert_eq!(rep_wrap.worst_latency_us, 6200);
        assert_eq!(rep_wrap.total_ready_nodes, 4);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_monotonicity_and_all_six_policy_thresholds() {
        let policy = McuFleetExecutivePolicy {
            required_ready_nodes: 2,
            required_fleet_score_permille: 850,
            max_degraded_nodes: 0,
            require_zero_blocked_nodes: true,
            max_stale_nodes: 0,
            max_worst_latency_us: 20_000,
        };

        // 1. Forbidden `min` / `min_*` / `*_min` keys at top-level, in latency_us, and in nodes[]
        for bad_key in ["min", "min_us", "latency_min"] {
            let mut top = nominal_fleet_json();
            top[bad_key] = json!(1);
            let err = evaluate_mcu_fleet_executive_payload(
                "demo",
                &serde_json::to_vec(&top).expect("json"),
                policy,
            )
            .expect_err("must reject top-level min key");
            assert!(err.contains("forbidden `min` metric key"), "{err}");

            let mut in_lat = nominal_fleet_json();
            in_lat["latency_us"][bad_key] = json!(1);
            let err2 = evaluate_mcu_fleet_executive_payload(
                "demo",
                &serde_json::to_vec(&in_lat).expect("json"),
                policy,
            )
            .expect_err("must reject latency_us min key");
            assert!(err2.contains("forbidden `min` metric key"), "{err2}");

            let mut in_node = nominal_fleet_json();
            in_node["nodes"][0][bad_key] = json!(1);
            let err3 = evaluate_mcu_fleet_executive_payload(
                "demo",
                &serde_json::to_vec(&in_node).expect("json"),
                policy,
            )
            .expect_err("must reject node min key");
            assert!(err3.contains("forbidden `min` metric key"), "{err3}");
        }

        // 2. Structural, parity, and monotonicity invariants
        // 2a. active_nodes != nodes.len()
        let mut bad_len = nominal_fleet_json();
        bad_len["active_nodes"] = json!(3);
        bad_len["ready_nodes"] = json!(3);
        assert!(
            evaluate_mcu_fleet_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_len).expect("json"),
                policy
            )
            .is_err()
        );

        // 2b. ready+degraded+blocked+stale != active_nodes
        let mut bad_sum = nominal_fleet_json();
        bad_sum["ready_nodes"] = json!(1);
        assert!(
            evaluate_mcu_fleet_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_sum).expect("json"),
                policy
            )
            .is_err()
        );

        // 2c. Non-monotonic rolling latency_us (p90 > p99)
        let mut bad_mono = nominal_fleet_json();
        bad_mono["latency_us"]["p90"] = json!(6000);
        bad_mono["latency_us"]["p99"] = json!(5000);
        assert!(
            evaluate_mcu_fleet_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_mono).expect("json"),
                policy
            )
            .is_err()
        );

        // 2d. max > lifetime_max
        let mut bad_life = nominal_fleet_json();
        bad_life["latency_us"]["lifetime_max"] = json!(4000);
        assert!(
            evaluate_mcu_fleet_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_life).expect("json"),
                policy
            )
            .is_err()
        );

        // 2e. verdict disagrees with node states
        let mut bad_verdict = nominal_fleet_json();
        bad_verdict["verdict"] = json!("degraded");
        assert!(
            evaluate_mcu_fleet_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_verdict).expect("json"),
                policy
            )
            .is_err()
        );

        // 2f. fleet_score_permille disagrees with mean node score
        let mut bad_score = nominal_fleet_json();
        bad_score["fleet_score_permille"] = json!(900);
        assert!(
            evaluate_mcu_fleet_executive_payload(
                "demo",
                &serde_json::to_vec(&bad_score).expect("json"),
                policy
            )
            .is_err()
        );

        // 3. All 6 policy thresholds fail individually
        // 3a. required_ready_nodes
        let mut one_ready = nominal_fleet_json();
        one_ready["active_nodes"] = json!(1);
        one_ready["ready_nodes"] = json!(1);
        one_ready["worst_latency_us"] = json!(4000);
        one_ready["nodes"] = json!([one_ready["nodes"][0].clone()]);
        let rep = evaluate_mcu_fleet_executive_payload(
            "demo",
            &serde_json::to_vec(&one_ready).expect("json"),
            policy,
        )
        .expect("eval 1 ready");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("ready_nodes 1 below required 2"))
        );

        // 3b. required_fleet_score_permille & 3c. max_degraded_nodes
        let mut deg_fleet = nominal_fleet_json();
        deg_fleet["verdict"] = json!("degraded");
        deg_fleet["worst_node_id"] = json!("node_b");
        deg_fleet["ready_nodes"] = json!(1);
        deg_fleet["degraded_nodes"] = json!(1);
        deg_fleet["fleet_score_permille"] = json!(800);
        deg_fleet["nodes"][1]["overall"] = json!("degraded");
        deg_fleet["nodes"][1]["worst_domain"] = json!("media");
        deg_fleet["nodes"][1]["worst_sub"] = json!("vision");
        deg_fleet["nodes"][1]["score_permille"] = json!(600);
        let rep = evaluate_mcu_fleet_executive_payload(
            "demo",
            &serde_json::to_vec(&deg_fleet).expect("json"),
            McuFleetExecutivePolicy {
                required_ready_nodes: 1,
                max_degraded_nodes: 1,
                ..policy
            },
        )
        .expect("eval low score");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("fleet_score_permille 800 below required 850"))
        );

        let rep = evaluate_mcu_fleet_executive_payload(
            "demo",
            &serde_json::to_vec(&deg_fleet).expect("json"),
            McuFleetExecutivePolicy {
                required_ready_nodes: 1,
                required_fleet_score_permille: 0,
                ..policy
            },
        )
        .expect("eval degraded");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("degraded_nodes 1 exceeds max_degraded_nodes 0"))
        );

        // 3d. require_zero_blocked_nodes
        let mut blk_fleet = nominal_fleet_json();
        blk_fleet["verdict"] = json!("blocked");
        blk_fleet["worst_node_id"] = json!("node_a");
        blk_fleet["ready_nodes"] = json!(1);
        blk_fleet["blocked_nodes"] = json!(1);
        blk_fleet["fleet_score_permille"] = json!(700);
        blk_fleet["nodes"][0]["overall"] = json!("blocked");
        blk_fleet["nodes"][0]["worst_domain"] = json!("runtime");
        blk_fleet["nodes"][0]["worst_sub"] = json!("clock");
        blk_fleet["nodes"][0]["score_permille"] = json!(400);
        let rep = evaluate_mcu_fleet_executive_payload(
            "demo",
            &serde_json::to_vec(&blk_fleet).expect("json"),
            McuFleetExecutivePolicy {
                required_ready_nodes: 1,
                required_fleet_score_permille: 0,
                ..policy
            },
        )
        .expect("eval blocked");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("blocked_nodes 1 (verdict `blocked`)"))
        );

        // 3e. max_stale_nodes
        let mut stale_fleet = nominal_fleet_json();
        stale_fleet["verdict"] = json!("degraded");
        stale_fleet["worst_node_id"] = json!("node_b");
        stale_fleet["ready_nodes"] = json!(1);
        stale_fleet["stale_nodes"] = json!(1);
        stale_fleet["fleet_score_permille"] = json!(500);
        stale_fleet["worst_latency_us"] = json!(4000);
        stale_fleet["nodes"][1]["stale"] = json!(true);
        let rep = evaluate_mcu_fleet_executive_payload(
            "demo",
            &serde_json::to_vec(&stale_fleet).expect("json"),
            McuFleetExecutivePolicy {
                required_ready_nodes: 1,
                required_fleet_score_permille: 0,
                ..policy
            },
        )
        .expect("eval stale");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("stale_nodes 1 exceeds max_stale_nodes 0"))
        );

        // 3f. max_worst_latency_us
        let mut slow_fleet = nominal_fleet_json();
        slow_fleet["worst_latency_us"] = json!(25_000);
        slow_fleet["latency_us"]["p99"] = json!(25_000);
        slow_fleet["latency_us"]["max"] = json!(25_000);
        slow_fleet["latency_us"]["lifetime_max"] = json!(25_000);
        slow_fleet["nodes"][1]["worst_latency_us"] = json!(25_000);
        let rep = evaluate_mcu_fleet_executive_payload(
            "demo",
            &serde_json::to_vec(&slow_fleet).expect("json"),
            policy,
        )
        .expect("eval slow");
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("worst_latency_us 25000 exceeds max_worst_latency_us 20000"))
        );

        // 4. Verifier rejects tampered report and stricter policy
        let good = evaluate_mcu_fleet_executive_payload(
            "demo",
            &serde_json::to_vec(&nominal_fleet_json()).expect("json"),
            policy,
        )
        .expect("good");
        let mut tampered = good.clone();
        tampered.worst_latency_us = 1;
        assert!(
            verify_mcu_fleet_executive_gate_report(
                &serde_json::to_vec(&tampered).expect("json"),
                policy
            )
            .is_err()
        );

        let verify_strict = verify_mcu_fleet_executive_gate_report(
            &serde_json::to_vec(&good).expect("json"),
            McuFleetExecutivePolicy {
                max_worst_latency_us: 4_000,
                ..policy
            },
        )
        .expect("strict verify");
        assert!(!verify_strict.verified);
        assert!(
            verify_strict
                .violations
                .iter()
                .any(|v| v.contains("worst_latency_us 5000 exceeds max_worst_latency_us 4000"))
        );
    }
}
