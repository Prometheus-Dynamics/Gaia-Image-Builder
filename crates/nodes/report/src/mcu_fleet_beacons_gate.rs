//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU Fleet Health Beacons Gate
//! (`gaia.report.mcu-fleet-beacons-gate` + fail-closed `gaia.check.mcu-fleet-beacons-gate`).
//!
//! Aligned directly with Daedalus `McuFleetBeaconAggregator` / `write_fleet_beacons_json`
//! (`/v1/fleet/beacons`, 64-byte `"DHB1"` CRC-32C beacons): ingests verbatim Daedalus
//! single-object JSON as well as multi-target `{ "targets": [...] }` and `[...]` arrays carrying:
//! - `online_nodes`, `stale_nodes`, `ok_nodes`, `warn_nodes`, `degraded_nodes`, `critical_nodes`
//! - `worst_overall` (`"ok" | "warn" | "degraded" | "critical"`), `worst_node_hash`
//! - `worst_loop_max_us`, `worst_det_max_us`, `fleet_health_score_permille`
//! - Monotonic `AVG / P50 / P90 / P99 / MAX` windows for unsigned `loop_max_us` and signed
//!   `temp_c_x10` (0.1 C, `-32768` = N/A)
//! - Per-node `nodes[]` table with verdict, score, latency, temperature, SRAM, and seq counters
//!
//! Enforces `required_online_nodes`, `required_fleet_health_score_permille`,
//! `max_worst_loop_max_us`, `max_worst_det_max_us`, `require_zero_critical_nodes`,
//! monotonic unsigned/signed distributions, exact fleet/node count invariants, and fail-closed
//! rejection of any `min` / `min_*` / `*_min` key.

use crate::mcu_health_rollup_gate::{RollupVerdict, fmt_rollup_mask_hex, fmt_rollup_permille_pct};
use crate::mcu_latency_gate::reject_forbidden_min_keys;
use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

const REPORT_NODE_NAME: &str = "gaia.report.mcu-fleet-beacons-gate";
const VERIFY_NODE_NAME: &str = "gaia.check.mcu-fleet-beacons-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-fleet-beacons-gate.json";
const SUMMARY_FILE: &str = "mcu-fleet-beacons-gate.md";
const VERIFY_FILE: &str = "mcu-fleet-beacons-gate-verify.json";

/// Schema identifier of [`McuFleetBeaconsGateReport`].
pub const MCU_FLEET_BEACONS_GATE_FORMAT: &str = "gaia.mcu-fleet-beacons-gate";
/// Schema version of [`McuFleetBeaconsGateReport`].
pub const MCU_FLEET_BEACONS_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuFleetBeaconsGateVerifyReport`].
pub const MCU_FLEET_BEACONS_GATE_VERIFY_FORMAT: &str = "gaia.mcu-fleet-beacons-gate-verify";
/// Schema version of [`McuFleetBeaconsGateVerifyReport`].
pub const MCU_FLEET_BEACONS_GATE_VERIFY_VERSION: u32 = 1;

/// Sentinel temperature value (`i16::MIN` = `-32768`) matching Daedalus `BEACON_TEMP_NA`.
pub const BEACON_TEMP_NA_X10: i64 = i16::MIN as i64;

/// Unsigned `AVG / P50 / P90 / P99 / MAX` fleet distribution (strictly omitting `min`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetBeaconU64Dist {
    pub samples: u64,
    pub avg: u64,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
}

/// Signed `AVG / P50 / P90 / P99 / MAX` temperature (`0.1 C`) fleet distribution (strictly
/// omitting `min`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetBeaconTempDist {
    pub samples: u64,
    pub avg: i64,
    pub p50: i64,
    pub p90: i64,
    pub p99: i64,
    pub max: i64,
}

/// One validated peer node entry inside [`McuFleetBeaconsRow`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetBeaconNodeRow {
    pub node_id_hash: u32,
    pub node_id_hash_hex: String,
    pub stale: bool,
    pub age_ms: u64,
    pub seq: u64,
    pub beacons_received: u64,
    pub seq_gaps: u64,
    pub out_of_order: u64,
    pub overall_verdict: RollupVerdict,
    pub health_score_permille: u64,
    pub active_subsystem_mask: u16,
    pub active_subsystem_mask_hex: String,
    pub verdict_packed: u32,
    pub fps_x10: u64,
    pub det_p50_us: u64,
    pub det_max_us: u64,
    pub loop_p50_us: u64,
    pub loop_p99_us: u64,
    pub loop_max_us: u64,
    pub temp_c_x10: i64,
    pub sram_util_permille: u64,
    pub active_tags: u64,
}

/// Active policy thresholds enforced by `gaia.report.mcu-fleet-beacons-gate` and
/// `gaia.check.mcu-fleet-beacons-gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetBeaconsCeilings {
    /// Minimum required online nodes per target (`0` disables).
    pub required_online_nodes: u64,
    /// Required floor on `fleet_health_score_permille` (`0..=1000`, `0` disables).
    pub required_fleet_health_score_permille: u64,
    /// Hard ceiling on `worst_loop_max_us` in microseconds (`0` disables).
    pub max_worst_loop_max_us: u64,
    /// Hard ceiling on `worst_det_max_us` in microseconds (`0` disables).
    pub max_worst_det_max_us: u64,
    /// When `true`, rejects any target with `critical_nodes > 0` or `worst_overall == critical`.
    pub require_zero_critical_nodes: bool,
}

/// One validated fleet-beacons target row inside [`McuFleetBeaconsGateReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetBeaconsRow {
    pub label: String,
    pub online_nodes: u64,
    pub stale_nodes: u64,
    pub ok_nodes: u64,
    pub warn_nodes: u64,
    pub degraded_nodes: u64,
    pub critical_nodes: u64,
    pub worst_overall: RollupVerdict,
    pub worst_node_hash: u32,
    pub worst_node_hash_hex: String,
    pub worst_loop_max_us: u64,
    pub worst_det_max_us: u64,
    pub fleet_health_score_permille: u64,
    pub total_beacons_ingested: u64,
    pub total_seq_gaps: u64,
    pub total_out_of_order: u64,
    pub decode_errors: u64,
    pub stale_evictions: u64,
    pub loop_max_us: FleetBeaconU64Dist,
    pub temp_c_x10: FleetBeaconTempDist,
    pub nodes: Vec<FleetBeaconNodeRow>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.report.mcu-fleet-beacons-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetBeaconsGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub ceilings: McuFleetBeaconsCeilings,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_overall: RollupVerdict,
    pub floor_online_nodes: u64,
    pub total_online_nodes: u64,
    pub total_stale_nodes: u64,
    pub total_ok_nodes: u64,
    pub total_warn_nodes: u64,
    pub total_degraded_nodes: u64,
    pub total_critical_nodes: u64,
    pub floor_fleet_health_score_permille: u64,
    pub worst_loop_max_us: u64,
    pub worst_det_max_us: u64,
    pub worst_temp_max_c_x10: i64,
    pub total_seq_gaps: u64,
    pub total_out_of_order: u64,
    pub total_decode_errors: u64,
    pub targets: Vec<McuFleetBeaconsRow>,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.check.mcu-fleet-beacons-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetBeaconsGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub receipt_sha256: String,
    pub ceilings: McuFleetBeaconsCeilings,
    pub target_count: usize,
    pub worst_overall: RollupVerdict,
    pub floor_online_nodes: u64,
    pub total_online_nodes: u64,
    pub total_stale_nodes: u64,
    pub total_ok_nodes: u64,
    pub total_warn_nodes: u64,
    pub total_degraded_nodes: u64,
    pub total_critical_nodes: u64,
    pub floor_fleet_health_score_permille: u64,
    pub worst_loop_max_us: u64,
    pub worst_det_max_us: u64,
    pub worst_temp_max_c_x10: i64,
    pub total_seq_gaps: u64,
    pub total_out_of_order: u64,
    pub total_decode_errors: u64,
}

/// Formats a 32-bit FNV-1a node hash as lowercase `0x00000000`..`0xffffffff`.
pub fn fmt_node_hash_hex(hash: u32) -> String {
    format!("0x{hash:08x}")
}

/// Formats a signed `0.1 C` temperature (or `BEACON_TEMP_NA_X10` as `"n/a"`).
pub fn fmt_beacon_temp_c_x10(t: i64) -> String {
    if t == BEACON_TEMP_NA_X10 {
        return "n/a".into();
    }
    let sign = if t < 0 { "-" } else { "" };
    let mag = t.unsigned_abs();
    format!("{sign}{}.{}C", mag / 10, mag % 10)
}

/// Recursively rejects any `min` / `min_*` / `*_min` JSON key anywhere in a fleet-beacons payload.
pub fn reject_fleet_beacons_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)
}

fn validate_ceilings(ceilings: McuFleetBeaconsCeilings) -> Result<(), String> {
    if ceilings.required_fleet_health_score_permille > 1_000 {
        return Err(format!(
            "required_fleet_health_score_permille ({}) exceeds 1000",
            ceilings.required_fleet_health_score_permille
        ));
    }
    Ok(())
}

fn parse_verdict(raw: &str, ctx: &str) -> Result<RollupVerdict, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ok" => Ok(RollupVerdict::Ok),
        "warn" => Ok(RollupVerdict::Warn),
        "degraded" => Ok(RollupVerdict::Degraded),
        "critical" => Ok(RollupVerdict::Critical),
        other => Err(format!(
            "{ctx} verdict `{other}` is unsupported (expected ok|warn|degraded|critical)"
        )),
    }
}

fn req_u64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    let val = obj
        .get(key)
        .ok_or_else(|| format!("{ctx}.{key} is missing"))?;
    val.as_u64()
        .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer"))
}

fn opt_u64(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<Option<u64>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer")),
    }
}

fn req_i64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<i64, String> {
    let val = obj
        .get(key)
        .ok_or_else(|| format!("{ctx}.{key} is missing"))?;
    val.as_i64()
        .ok_or_else(|| format!("{ctx}.{key} must be a signed integer"))
}

fn parse_u32_hex_or_int(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<u32, String> {
    let val = obj
        .get(key)
        .ok_or_else(|| format!("{ctx}.{key} is missing"))?;
    match val {
        Value::Number(n) => {
            let v = n
                .as_u64()
                .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer"))?;
            u32::try_from(v).map_err(|_| format!("{ctx}.{key} ({v}) exceeds u32 range"))
        }
        Value::String(s) => {
            let trimmed = s.trim();
            let stripped = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
                .ok_or_else(|| format!("{ctx}.{key} string `{trimmed}` must start with `0x`"))?;
            u32::from_str_radix(stripped, 16)
                .map_err(|e| format!("{ctx}.{key} hex `{trimmed}` invalid: {e}"))
        }
        _ => Err(format!("{ctx}.{key} must be an integer or `0x` hex string")),
    }
}

fn opt_u16_hex_or_int(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<Option<u16>, String> {
    let Some(val) = obj.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    match val {
        Value::Number(n) => {
            let v = n
                .as_u64()
                .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer"))?;
            u16::try_from(v)
                .map(Some)
                .map_err(|_| format!("{ctx}.{key} ({v}) exceeds 16-bit mask range"))
        }
        Value::String(s) => {
            let trimmed = s.trim();
            let stripped = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
                .ok_or_else(|| format!("{ctx}.{key} string `{trimmed}` must start with `0x`"))?;
            u16::from_str_radix(stripped, 16)
                .map(Some)
                .map_err(|e| format!("{ctx}.{key} hex `{trimmed}` invalid: {e}"))
        }
        _ => Err(format!("{ctx}.{key} must be an integer or `0x` hex string")),
    }
}

fn parse_u64_dist(val: &Value, ctx: &str) -> Result<FleetBeaconU64Dist, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let dist = FleetBeaconU64Dist {
        samples: req_u64(obj, "samples", ctx)?,
        avg: req_u64(obj, "avg", ctx)?,
        p50: req_u64(obj, "p50", ctx)?,
        p90: req_u64(obj, "p90", ctx)?,
        p99: req_u64(obj, "p99", ctx)?,
        max: req_u64(obj, "max", ctx)?,
    };
    validate_u64_dist(&dist, ctx)?;
    Ok(dist)
}

fn validate_u64_dist(d: &FleetBeaconU64Dist, ctx: &str) -> Result<(), String> {
    if d.samples == 0 {
        if d.avg != 0 || d.p50 != 0 || d.p90 != 0 || d.p99 != 0 || d.max != 0 {
            return Err(format!(
                "{ctx} has samples=0 but non-zero distribution stats (avg={}, p50={}, p90={}, p99={}, max={})",
                d.avg, d.p50, d.p90, d.p99, d.max
            ));
        }
        return Ok(());
    }
    if !(d.p50 <= d.p90 && d.p90 <= d.p99 && d.p99 <= d.max) {
        return Err(format!(
            "{ctx} distribution window is not monotonic (p50={} <= p90={} <= p99={} <= max={})",
            d.p50, d.p90, d.p99, d.max
        ));
    }
    if d.avg > d.max {
        return Err(format!("{ctx}.avg ({}) exceeds max ({})", d.avg, d.max));
    }
    Ok(())
}

fn parse_temp_dist(val: &Value, ctx: &str) -> Result<FleetBeaconTempDist, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let dist = FleetBeaconTempDist {
        samples: req_u64(obj, "samples", ctx)?,
        avg: req_i64(obj, "avg", ctx)?,
        p50: req_i64(obj, "p50", ctx)?,
        p90: req_i64(obj, "p90", ctx)?,
        p99: req_i64(obj, "p99", ctx)?,
        max: req_i64(obj, "max", ctx)?,
    };
    validate_temp_dist(&dist, ctx)?;
    Ok(dist)
}

fn validate_temp_dist(d: &FleetBeaconTempDist, ctx: &str) -> Result<(), String> {
    if d.samples == 0 {
        let all_na = d.avg == BEACON_TEMP_NA_X10
            && d.p50 == BEACON_TEMP_NA_X10
            && d.p90 == BEACON_TEMP_NA_X10
            && d.p99 == BEACON_TEMP_NA_X10
            && d.max == BEACON_TEMP_NA_X10;
        let all_zero = d.avg == 0 && d.p50 == 0 && d.p90 == 0 && d.p99 == 0 && d.max == 0;
        if !all_na && !all_zero {
            return Err(format!(
                "{ctx} has samples=0 but unexpected temperature values (avg={}, p50={}, p90={}, p99={}, max={})",
                d.avg, d.p50, d.p90, d.p99, d.max
            ));
        }
        return Ok(());
    }
    if !(d.p50 <= d.p90 && d.p90 <= d.p99 && d.p99 <= d.max) {
        return Err(format!(
            "{ctx} temperature distribution window is not monotonic (p50={} <= p90={} <= p99={} <= max={})",
            d.p50, d.p90, d.p99, d.max
        ));
    }
    if d.avg > d.max {
        return Err(format!("{ctx}.avg ({}) exceeds max ({})", d.avg, d.max));
    }
    Ok(())
}

fn parse_nodes(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<Vec<FleetBeaconNodeRow>, String> {
    let arr = obj
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{ctx}.nodes missing or not an array"))?;
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let nctx = format!("{ctx}.nodes[{idx}]");
        let nobj = item
            .as_object()
            .ok_or_else(|| format!("{nctx} must be a JSON object"))?;
        let node_id_hash = parse_u32_hex_or_int(nobj, "node_id_hash", &nctx)?;
        let stale = match nobj.get("stale") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(format!("{nctx}.stale must be a boolean")),
        };
        let age_ms = opt_u64(nobj, "age_ms", &nctx)?.unwrap_or(0);
        let seq = opt_u64(nobj, "seq", &nctx)?.unwrap_or(0);
        let beacons_received = opt_u64(nobj, "beacons_received", &nctx)?.unwrap_or(1);
        let seq_gaps = opt_u64(nobj, "seq_gaps", &nctx)?.unwrap_or(0);
        let out_of_order = opt_u64(nobj, "out_of_order", &nctx)?.unwrap_or(0);

        let verdict_raw = nobj
            .get("overall_verdict")
            .or_else(|| nobj.get("overall"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                format!("{nctx}.overall_verdict (or `overall`) missing or not a string")
            })?;
        let overall_verdict = parse_verdict(verdict_raw, &format!("{nctx}.overall_verdict"))?;
        let health_score_permille = req_u64(nobj, "health_score_permille", &nctx)?;
        let active_subsystem_mask =
            opt_u16_hex_or_int(nobj, "active_subsystem_mask", &nctx)?.unwrap_or(0xffff);
        let verdict_packed_u64 = opt_u64(nobj, "verdict_packed", &nctx)?.unwrap_or(0);
        let verdict_packed = u32::try_from(verdict_packed_u64)
            .map_err(|_| format!("{nctx}.verdict_packed ({verdict_packed_u64}) exceeds u32"))?;
        let fps_x10 = opt_u64(nobj, "fps_x10", &nctx)?.unwrap_or(0);
        let det_p50_us = opt_u64(nobj, "det_p50_us", &nctx)?.unwrap_or(0);
        let det_max_us = req_u64(nobj, "det_max_us", &nctx)?;
        let loop_p50_us = opt_u64(nobj, "loop_p50_us", &nctx)?.unwrap_or(0);
        let loop_p99_us = opt_u64(nobj, "loop_p99_us", &nctx)?.unwrap_or(loop_p50_us);
        let loop_max_us = req_u64(nobj, "loop_max_us", &nctx)?;
        let temp_c_x10 = match nobj.get("temp_c_x10") {
            None | Some(Value::Null) => BEACON_TEMP_NA_X10,
            Some(v) => v
                .as_i64()
                .ok_or_else(|| format!("{nctx}.temp_c_x10 must be a signed integer"))?,
        };
        let sram_util_permille = opt_u64(nobj, "sram_util_permille", &nctx)?.unwrap_or(0);
        let active_tags = opt_u64(nobj, "active_tags", &nctx)?.unwrap_or(0);

        out.push(FleetBeaconNodeRow {
            node_id_hash,
            node_id_hash_hex: fmt_node_hash_hex(node_id_hash),
            stale,
            age_ms,
            seq,
            beacons_received,
            seq_gaps,
            out_of_order,
            overall_verdict,
            health_score_permille,
            active_subsystem_mask,
            active_subsystem_mask_hex: fmt_rollup_mask_hex(active_subsystem_mask),
            verdict_packed,
            fps_x10,
            det_p50_us,
            det_max_us,
            loop_p50_us,
            loop_p99_us,
            loop_max_us,
            temp_c_x10,
            sram_util_permille,
            active_tags,
        });
    }
    Ok(out)
}

fn validate_row_invariants(row: &McuFleetBeaconsRow, ctx: &str) -> Result<(), String> {
    if row.label.trim().is_empty() {
        return Err(format!("{ctx}.label must be non-empty"));
    }
    if row.fleet_health_score_permille > 1_000 {
        return Err(format!(
            "{ctx}.fleet_health_score_permille ({}) exceeds 1000",
            row.fleet_health_score_permille
        ));
    }
    let expected_worst_hex = fmt_node_hash_hex(row.worst_node_hash);
    if row.worst_node_hash_hex != expected_worst_hex {
        return Err(format!(
            "{ctx}.worst_node_hash_hex (`{}`) does not match `{expected_worst_hex}`",
            row.worst_node_hash_hex
        ));
    }

    validate_u64_dist(&row.loop_max_us, &format!("{ctx}.loop_max_us"))?;
    validate_temp_dist(&row.temp_c_x10, &format!("{ctx}.temp_c_x10"))?;

    let mut seen_hashes = BTreeSet::new();
    let mut online_cnt = 0u64;
    let mut stale_cnt = 0u64;
    let mut ok_cnt = 0u64;
    let mut warn_cnt = 0u64;
    let mut deg_cnt = 0u64;
    let mut crit_cnt = 0u64;
    let mut worst_ov = RollupVerdict::Ok;
    let mut max_loop = 0u64;
    let mut max_det = 0u64;
    let mut score_sum = 0u64;
    let mut temp_samples = 0u64;
    let mut max_temp: Option<i64> = None;
    let mut sum_beacons = 0u64;
    let mut sum_gaps = 0u64;
    let mut sum_ooo = 0u64;

    for (idx, n) in row.nodes.iter().enumerate() {
        let nctx = format!("{ctx}.nodes[{idx}]");
        if !seen_hashes.insert(n.node_id_hash) {
            return Err(format!(
                "{nctx} duplicate node_id_hash {} ({})",
                n.node_id_hash, n.node_id_hash_hex
            ));
        }
        let exp_hash_hex = fmt_node_hash_hex(n.node_id_hash);
        if n.node_id_hash_hex != exp_hash_hex {
            return Err(format!(
                "{nctx}.node_id_hash_hex (`{}`) does not match `{exp_hash_hex}`",
                n.node_id_hash_hex
            ));
        }
        let exp_mask_hex = fmt_rollup_mask_hex(n.active_subsystem_mask);
        if n.active_subsystem_mask_hex != exp_mask_hex {
            return Err(format!(
                "{nctx}.active_subsystem_mask_hex (`{}`) does not match `{exp_mask_hex}`",
                n.active_subsystem_mask_hex
            ));
        }
        if n.health_score_permille > 1_000 {
            return Err(format!(
                "{nctx}.health_score_permille ({}) exceeds 1000",
                n.health_score_permille
            ));
        }
        if n.sram_util_permille > 1_000 {
            return Err(format!(
                "{nctx}.sram_util_permille ({}) exceeds 1000",
                n.sram_util_permille
            ));
        }
        if n.det_p50_us > n.det_max_us {
            return Err(format!(
                "{nctx}.det_p50_us ({}) exceeds det_max_us ({})",
                n.det_p50_us, n.det_max_us
            ));
        }
        if !(n.loop_p50_us <= n.loop_p99_us && n.loop_p99_us <= n.loop_max_us) {
            return Err(format!(
                "{nctx} loop latencies are not monotonic (p50={} <= p99={} <= max={})",
                n.loop_p50_us, n.loop_p99_us, n.loop_max_us
            ));
        }
        sum_beacons = sum_beacons.saturating_add(n.beacons_received);
        sum_gaps = sum_gaps.saturating_add(n.seq_gaps);
        sum_ooo = sum_ooo.saturating_add(n.out_of_order);

        if n.stale {
            stale_cnt += 1;
            continue;
        }
        online_cnt += 1;
        match n.overall_verdict {
            RollupVerdict::Ok => ok_cnt += 1,
            RollupVerdict::Warn => warn_cnt += 1,
            RollupVerdict::Degraded => deg_cnt += 1,
            RollupVerdict::Critical => crit_cnt += 1,
        }
        if n.overall_verdict > worst_ov {
            worst_ov = n.overall_verdict;
        }
        max_loop = max_loop.max(n.loop_max_us);
        max_det = max_det.max(n.det_max_us);
        score_sum = score_sum.saturating_add(n.health_score_permille);
        if n.temp_c_x10 != BEACON_TEMP_NA_X10 {
            temp_samples += 1;
            max_temp = Some(match max_temp {
                Some(prev) => prev.max(n.temp_c_x10),
                None => n.temp_c_x10,
            });
        }
    }

    if online_cnt != row.online_nodes || stale_cnt != row.stale_nodes {
        return Err(format!(
            "{ctx} reported online/stale ({}/{}) contradict nodes[] ({online_cnt}/{stale_cnt})",
            row.online_nodes, row.stale_nodes
        ));
    }
    if (ok_cnt, warn_cnt, deg_cnt, crit_cnt)
        != (
            row.ok_nodes,
            row.warn_nodes,
            row.degraded_nodes,
            row.critical_nodes,
        )
    {
        return Err(format!(
            "{ctx} reported verdict counts (ok={}, warn={}, degraded={}, critical={}) contradict online nodes (ok={ok_cnt}, warn={warn_cnt}, degraded={deg_cnt}, critical={crit_cnt})",
            row.ok_nodes, row.warn_nodes, row.degraded_nodes, row.critical_nodes
        ));
    }
    if row.worst_overall != worst_ov {
        return Err(format!(
            "{ctx}.worst_overall (`{}`) contradicts online nodes worst verdict (`{}`)",
            row.worst_overall.as_str(),
            worst_ov.as_str()
        ));
    }
    if row.worst_loop_max_us != max_loop {
        return Err(format!(
            "{ctx}.worst_loop_max_us ({}) contradicts max online loop_max_us ({max_loop})",
            row.worst_loop_max_us
        ));
    }
    if row.worst_det_max_us != max_det {
        return Err(format!(
            "{ctx}.worst_det_max_us ({}) contradicts max online det_max_us ({max_det})",
            row.worst_det_max_us
        ));
    }
    if row.loop_max_us.samples != online_cnt {
        return Err(format!(
            "{ctx}.loop_max_us.samples ({}) does not match online_nodes ({online_cnt})",
            row.loop_max_us.samples
        ));
    }
    if online_cnt > 0 && row.loop_max_us.max != max_loop {
        return Err(format!(
            "{ctx}.loop_max_us.max ({}) contradicts worst_loop_max_us ({max_loop})",
            row.loop_max_us.max
        ));
    }
    if row.temp_c_x10.samples != temp_samples {
        return Err(format!(
            "{ctx}.temp_c_x10.samples ({}) does not match online valid temp nodes ({temp_samples})",
            row.temp_c_x10.samples
        ));
    }
    if let Some(mt) = max_temp
        && row.temp_c_x10.max != mt
    {
        return Err(format!(
            "{ctx}.temp_c_x10.max ({}) contradicts max online temp_c_x10 ({mt})",
            row.temp_c_x10.max
        ));
    }

    if let Some(lo_score) = score_sum.checked_div(online_cnt) {
        let matches_worst = row.nodes.iter().any(|n| {
            !n.stale
                && n.node_id_hash == row.worst_node_hash
                && n.overall_verdict == row.worst_overall
        });
        if !matches_worst {
            return Err(format!(
                "{ctx}.worst_node_hash ({}) does not match any online node with verdict `{}`",
                row.worst_node_hash_hex,
                row.worst_overall.as_str()
            ));
        }
        let hi_score = score_sum.div_ceil(online_cnt);
        if row.fleet_health_score_permille < lo_score || row.fleet_health_score_permille > hi_score
        {
            return Err(format!(
                "{ctx}.fleet_health_score_permille ({}) contradicts online nodes mean range {lo_score}..={hi_score}",
                row.fleet_health_score_permille
            ));
        }
    } else {
        if row.worst_node_hash != 0 {
            return Err(format!(
                "{ctx}.worst_node_hash ({}) must be 0 when online_nodes == 0",
                row.worst_node_hash_hex
            ));
        }
        if row.fleet_health_score_permille != 1_000 {
            return Err(format!(
                "{ctx}.fleet_health_score_permille ({}) must be 1000 when online_nodes == 0",
                row.fleet_health_score_permille
            ));
        }
    }

    if row.total_beacons_ingested > 0 && row.total_beacons_ingested < sum_beacons {
        return Err(format!(
            "{ctx}.total_beacons_ingested ({}) < sum(nodes.beacons_received) ({sum_beacons})",
            row.total_beacons_ingested
        ));
    }
    if row.total_seq_gaps < sum_gaps {
        return Err(format!(
            "{ctx}.total_seq_gaps ({}) < sum(nodes.seq_gaps) ({sum_gaps})",
            row.total_seq_gaps
        ));
    }
    if row.total_out_of_order < sum_ooo {
        return Err(format!(
            "{ctx}.total_out_of_order ({}) < sum(nodes.out_of_order) ({sum_ooo})",
            row.total_out_of_order
        ));
    }

    Ok(())
}

fn evaluate_row_violations(
    row: &McuFleetBeaconsRow,
    ceilings: McuFleetBeaconsCeilings,
) -> Vec<String> {
    let mut violations = Vec::new();
    if ceilings.required_online_nodes > 0 && row.online_nodes < ceilings.required_online_nodes {
        violations.push(format!(
            "{}: online_nodes {} < required_online_nodes {}",
            row.label, row.online_nodes, ceilings.required_online_nodes
        ));
    }
    if ceilings.required_fleet_health_score_permille > 0
        && row.fleet_health_score_permille < ceilings.required_fleet_health_score_permille
    {
        violations.push(format!(
            "{}: fleet_health_score_permille {} ({}) < required_fleet_health_score_permille {} ({})",
            row.label,
            row.fleet_health_score_permille,
            fmt_rollup_permille_pct(row.fleet_health_score_permille),
            ceilings.required_fleet_health_score_permille,
            fmt_rollup_permille_pct(ceilings.required_fleet_health_score_permille),
        ));
    }
    if ceilings.max_worst_loop_max_us > 0 && row.worst_loop_max_us > ceilings.max_worst_loop_max_us
    {
        violations.push(format!(
            "{}: worst_loop_max_us {} us > max_worst_loop_max_us {} us",
            row.label, row.worst_loop_max_us, ceilings.max_worst_loop_max_us
        ));
    }
    if ceilings.max_worst_det_max_us > 0 && row.worst_det_max_us > ceilings.max_worst_det_max_us {
        violations.push(format!(
            "{}: worst_det_max_us {} us > max_worst_det_max_us {} us",
            row.label, row.worst_det_max_us, ceilings.max_worst_det_max_us
        ));
    }
    if ceilings.require_zero_critical_nodes
        && (row.critical_nodes > 0 || row.worst_overall == RollupVerdict::Critical)
    {
        violations.push(format!(
            "{}: critical_nodes {} (worst_overall={}) violates require_zero_critical_nodes=true",
            row.label,
            row.critical_nodes,
            row.worst_overall.as_str()
        ));
    }
    violations
}

fn parse_target_row(
    val: &Value,
    idx: usize,
    ceilings: McuFleetBeaconsCeilings,
) -> Result<McuFleetBeaconsRow, String> {
    let ctx = format!("targets[{idx}]");
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let label = obj
        .get("label")
        .or_else(|| obj.get("target"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("target-{idx}"));

    let online_nodes = req_u64(obj, "online_nodes", &ctx)?;
    let stale_nodes = req_u64(obj, "stale_nodes", &ctx)?;
    let ok_nodes = req_u64(obj, "ok_nodes", &ctx)?;
    let warn_nodes = req_u64(obj, "warn_nodes", &ctx)?;
    let degraded_nodes = req_u64(obj, "degraded_nodes", &ctx)?;
    let critical_nodes = req_u64(obj, "critical_nodes", &ctx)?;
    let worst_node_hash = parse_u32_hex_or_int(obj, "worst_node_hash", &ctx)?;
    let worst_loop_max_us = req_u64(obj, "worst_loop_max_us", &ctx)?;
    let worst_det_max_us = req_u64(obj, "worst_det_max_us", &ctx)?;
    let fleet_health_score_permille = req_u64(obj, "fleet_health_score_permille", &ctx)?;
    let total_beacons_ingested = opt_u64(obj, "total_beacons_ingested", &ctx)?.unwrap_or(0);
    let total_seq_gaps = opt_u64(obj, "total_seq_gaps", &ctx)?.unwrap_or(0);
    let total_out_of_order = opt_u64(obj, "total_out_of_order", &ctx)?.unwrap_or(0);
    let decode_errors = opt_u64(obj, "decode_errors", &ctx)?.unwrap_or(0);
    let stale_evictions = opt_u64(obj, "stale_evictions", &ctx)?.unwrap_or(0);

    let loop_val = obj
        .get("loop_max_us")
        .ok_or_else(|| format!("{ctx}.loop_max_us is missing"))?;
    let loop_max_us = parse_u64_dist(loop_val, &format!("{ctx}.loop_max_us"))?;

    let temp_val = obj
        .get("temp_c_x10")
        .ok_or_else(|| format!("{ctx}.temp_c_x10 is missing"))?;
    let temp_c_x10 = parse_temp_dist(temp_val, &format!("{ctx}.temp_c_x10"))?;

    let mut nodes = parse_nodes(obj, &ctx)?;
    nodes.sort_by_key(|n| n.node_id_hash);

    let worst_overall = match obj.get("worst_overall") {
        Some(Value::String(s)) => parse_verdict(s, &format!("{ctx}.worst_overall"))?,
        Some(_) => return Err(format!("{ctx}.worst_overall must be a string")),
        None => nodes
            .iter()
            .filter(|n| !n.stale)
            .map(|n| n.overall_verdict)
            .max()
            .unwrap_or(RollupVerdict::Ok),
    };

    let mut row = McuFleetBeaconsRow {
        label,
        online_nodes,
        stale_nodes,
        ok_nodes,
        warn_nodes,
        degraded_nodes,
        critical_nodes,
        worst_overall,
        worst_node_hash,
        worst_node_hash_hex: fmt_node_hash_hex(worst_node_hash),
        worst_loop_max_us,
        worst_det_max_us,
        fleet_health_score_permille,
        total_beacons_ingested,
        total_seq_gaps,
        total_out_of_order,
        decode_errors,
        stale_evictions,
        loop_max_us,
        temp_c_x10,
        nodes,
        passed: false,
        violations: Vec::new(),
    };
    validate_row_invariants(&row, &ctx)?;
    let viols = evaluate_row_violations(&row, ceilings);
    row.passed = viols.is_empty();
    row.violations = viols;
    Ok(row)
}

/// Evaluates raw Daedalus `/v1/fleet/beacons` JSON (single object, `{ "targets": [...] }`, or
/// `[...]`) against `ceilings` into a deterministic [`McuFleetBeaconsGateReport`].
pub fn evaluate_mcu_fleet_beacons_gate(
    product: &str,
    raw_json: &[u8],
    ceilings: McuFleetBeaconsCeilings,
) -> Result<McuFleetBeaconsGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".into());
    }
    validate_ceilings(ceilings)?;

    let val: Value = serde_json::from_slice(raw_json)
        .map_err(|e| format!("parsing fleet-beacons telemetry JSON: {e}"))?;
    reject_fleet_beacons_forbidden_min_keys(&val, "")?;

    let target_vals: Vec<&Value> = match &val {
        Value::Array(arr) => {
            if arr.is_empty() {
                return Err("fleet-beacons telemetry array must be non-empty".into());
            }
            arr.iter().collect()
        }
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
        _ => {
            return Err("fleet-beacons telemetry JSON must be an object or array".into());
        }
    };

    let mut targets = Vec::with_capacity(target_vals.len());
    for (idx, tval) in target_vals.iter().enumerate() {
        targets.push(parse_target_row(tval, idx, ceilings)?);
    }
    targets.sort_by(|a, b| a.label.cmp(&b.label));

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_overall = RollupVerdict::Ok;
    let mut floor_online_nodes = u64::MAX;
    let mut total_online_nodes = 0u64;
    let mut total_stale_nodes = 0u64;
    let mut total_ok_nodes = 0u64;
    let mut total_warn_nodes = 0u64;
    let mut total_degraded_nodes = 0u64;
    let mut total_critical_nodes = 0u64;
    let mut floor_score = u64::MAX;
    let mut worst_loop_max_us = 0u64;
    let mut worst_det_max_us = 0u64;
    let mut worst_temp: Option<i64> = None;
    let mut total_seq_gaps = 0u64;
    let mut total_out_of_order = 0u64;
    let mut total_decode_errors = 0u64;
    let mut violations = Vec::new();

    for row in &targets {
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            violations.extend(row.violations.iter().cloned());
        }
        if row.worst_overall > worst_overall {
            worst_overall = row.worst_overall;
        }
        floor_online_nodes = floor_online_nodes.min(row.online_nodes);
        total_online_nodes = total_online_nodes.saturating_add(row.online_nodes);
        total_stale_nodes = total_stale_nodes.saturating_add(row.stale_nodes);
        total_ok_nodes = total_ok_nodes.saturating_add(row.ok_nodes);
        total_warn_nodes = total_warn_nodes.saturating_add(row.warn_nodes);
        total_degraded_nodes = total_degraded_nodes.saturating_add(row.degraded_nodes);
        total_critical_nodes = total_critical_nodes.saturating_add(row.critical_nodes);
        floor_score = floor_score.min(row.fleet_health_score_permille);
        worst_loop_max_us = worst_loop_max_us.max(row.worst_loop_max_us);
        worst_det_max_us = worst_det_max_us.max(row.worst_det_max_us);
        if row.temp_c_x10.samples > 0 {
            worst_temp = Some(match worst_temp {
                Some(prev) => prev.max(row.temp_c_x10.max),
                None => row.temp_c_x10.max,
            });
        }
        total_seq_gaps = total_seq_gaps.saturating_add(row.total_seq_gaps);
        total_out_of_order = total_out_of_order.saturating_add(row.total_out_of_order);
        total_decode_errors = total_decode_errors.saturating_add(row.decode_errors);
    }
    if floor_online_nodes == u64::MAX {
        floor_online_nodes = 0;
    }
    if floor_score == u64::MAX {
        floor_score = 0;
    }
    let worst_temp_max_c_x10 = worst_temp.unwrap_or(BEACON_TEMP_NA_X10);

    let pass = failed_targets == 0;
    Ok(McuFleetBeaconsGateReport {
        format: MCU_FLEET_BEACONS_GATE_FORMAT.into(),
        version: MCU_FLEET_BEACONS_GATE_VERSION,
        product: product.to_string(),
        pass,
        passed: pass,
        verified: pass,
        ceilings,
        target_count: targets.len(),
        passed_targets,
        failed_targets,
        worst_overall,
        floor_online_nodes,
        total_online_nodes,
        total_stale_nodes,
        total_ok_nodes,
        total_warn_nodes,
        total_degraded_nodes,
        total_critical_nodes,
        floor_fleet_health_score_permille: floor_score,
        worst_loop_max_us,
        worst_det_max_us,
        worst_temp_max_c_x10,
        total_seq_gaps,
        total_out_of_order,
        total_decode_errors,
        targets,
        violations,
    })
}

/// Renders a deterministic Markdown summary of [`McuFleetBeaconsGateReport`].
pub fn render_mcu_fleet_beacons_gate_markdown(report: &McuFleetBeaconsGateReport) -> String {
    let mut md = String::new();
    let status = if report.pass { "PASS" } else { "FAIL" };
    let _ = writeln!(
        md,
        "# MCU Fleet Health Beacons Gate — {} ({status})\n",
        report.product
    );
    let _ = writeln!(
        md,
        "- **Targets:** {}/{} passed",
        report.passed_targets, report.target_count
    );
    let _ = writeln!(
        md,
        "- **Worst Overall:** `{}`",
        report.worst_overall.as_str()
    );
    let _ = writeln!(
        md,
        "- **Fleet Nodes:** {} online ({} stale), OK/Warn/Deg/Crit = {}/{}/{}/{}",
        report.total_online_nodes,
        report.total_stale_nodes,
        report.total_ok_nodes,
        report.total_warn_nodes,
        report.total_degraded_nodes,
        report.total_critical_nodes
    );
    let _ = writeln!(
        md,
        "- **Worst Telemetry:** score floor {}, loop max {} us, det max {} us, temp max {}, gaps/ooo/err = {}/{}/{}",
        fmt_rollup_permille_pct(report.floor_fleet_health_score_permille),
        report.worst_loop_max_us,
        report.worst_det_max_us,
        fmt_beacon_temp_c_x10(report.worst_temp_max_c_x10),
        report.total_seq_gaps,
        report.total_out_of_order,
        report.total_decode_errors
    );
    let _ = writeln!(
        md,
        "- **Policy Ceilings:** required_online_nodes={}, required_fleet_health_score_permille={} ({}), max_worst_loop_max_us={} us, max_worst_det_max_us={} us, require_zero_critical_nodes={}\n",
        report.ceilings.required_online_nodes,
        report.ceilings.required_fleet_health_score_permille,
        fmt_rollup_permille_pct(report.ceilings.required_fleet_health_score_permille),
        report.ceilings.max_worst_loop_max_us,
        report.ceilings.max_worst_det_max_us,
        report.ceilings.require_zero_critical_nodes
    );

    let _ = writeln!(
        md,
        "| Target | Overall | Online/Stale | OK/W/D/C | Score | Worst Node | Loop p50/p99/max (us) | Det max (us) | Temp p50/max | Gaps/OOO/Err | Status |"
    );
    let _ = writeln!(md, "|---|---|---:|---:|---:|---|---:|---:|---|---:|---|");
    for t in &report.targets {
        let _ = writeln!(
            md,
            "| `{}` | `{}` | {}/{} | {}/{}/{}/{} | {} | `{}` | {}/{}/{} | {} | {}/{} | {}/{}/{} | {} |",
            t.label,
            t.worst_overall.as_str(),
            t.online_nodes,
            t.stale_nodes,
            t.ok_nodes,
            t.warn_nodes,
            t.degraded_nodes,
            t.critical_nodes,
            fmt_rollup_permille_pct(t.fleet_health_score_permille),
            t.worst_node_hash_hex,
            t.loop_max_us.p50,
            t.loop_max_us.p99,
            t.loop_max_us.max,
            t.worst_det_max_us,
            fmt_beacon_temp_c_x10(t.temp_c_x10.p50),
            fmt_beacon_temp_c_x10(t.temp_c_x10.max),
            t.total_seq_gaps,
            t.total_out_of_order,
            t.decode_errors,
            if t.passed { "PASS" } else { "FAIL" }
        );
    }

    let _ = writeln!(md, "\n## Peer Nodes\n");
    let _ = writeln!(
        md,
        "| Target | Node Hash | State | Age (ms) | Verdict | Score | Mask | FPS | Loop p50/p99/max (us) | Det p50/max (us) | Temp | SRAM | Seq/Rx/Gaps |"
    );
    let _ = writeln!(
        md,
        "|---|---|---|---:|---|---:|---|---:|---:|---:|---|---:|---:|"
    );
    for t in &report.targets {
        for n in &t.nodes {
            let _ = writeln!(
                md,
                "| `{}` | `{}` | {} | {} | `{}` | {} | `{}` | {}.{} | {}/{}/{} | {}/{} | {} | {} | {}/{}/{} |",
                t.label,
                n.node_id_hash_hex,
                if n.stale { "stale" } else { "online" },
                n.age_ms,
                n.overall_verdict.as_str(),
                fmt_rollup_permille_pct(n.health_score_permille),
                n.active_subsystem_mask_hex,
                n.fps_x10 / 10,
                n.fps_x10 % 10,
                n.loop_p50_us,
                n.loop_p99_us,
                n.loop_max_us,
                n.det_p50_us,
                n.det_max_us,
                fmt_beacon_temp_c_x10(n.temp_c_x10),
                fmt_rollup_permille_pct(n.sram_util_permille),
                n.seq,
                n.beacons_received,
                n.seq_gaps
            );
        }
    }

    if !report.violations.is_empty() {
        let _ = writeln!(md, "\n## Policy Violations\n");
        for v in &report.violations {
            let _ = writeln!(md, "- {v}");
        }
    }
    md
}

/// Fail-closed offline verifier for serialized [`McuFleetBeaconsGateReport`] JSON bytes.
pub fn verify_mcu_fleet_beacons_gate_bytes(
    raw_json: &[u8],
    ceilings: McuFleetBeaconsCeilings,
) -> Result<McuFleetBeaconsGateVerifyReport, String> {
    validate_ceilings(ceilings)?;

    let val: Value = serde_json::from_slice(raw_json)
        .map_err(|e| format!("parsing fleet-beacons gate receipt JSON: {e}"))?;
    reject_fleet_beacons_forbidden_min_keys(&val, "")?;

    let report: McuFleetBeaconsGateReport = serde_json::from_value(val)
        .map_err(|e| format!("deserializing fleet-beacons gate receipt: {e}"))?;

    if report.format != MCU_FLEET_BEACONS_GATE_FORMAT {
        return Err(format!(
            "unexpected format `{}` (expected `{MCU_FLEET_BEACONS_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_FLEET_BEACONS_GATE_VERSION {
        return Err(format!(
            "unsupported schema version {} (expected {MCU_FLEET_BEACONS_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("receipt `product` must be non-empty".into());
    }
    if report.targets.is_empty() {
        return Err("receipt `targets` must be non-empty".into());
    }
    if report.target_count != report.targets.len() {
        return Err(format!(
            "receipt target_count ({}) does not match targets.len() ({})",
            report.target_count,
            report.targets.len()
        ));
    }

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_overall = RollupVerdict::Ok;
    let mut floor_online_nodes = u64::MAX;
    let mut total_online_nodes = 0u64;
    let mut total_stale_nodes = 0u64;
    let mut total_ok_nodes = 0u64;
    let mut total_warn_nodes = 0u64;
    let mut total_degraded_nodes = 0u64;
    let mut total_critical_nodes = 0u64;
    let mut floor_score = u64::MAX;
    let mut worst_loop_max_us = 0u64;
    let mut worst_det_max_us = 0u64;
    let mut worst_temp: Option<i64> = None;
    let mut total_seq_gaps = 0u64;
    let mut total_out_of_order = 0u64;
    let mut total_decode_errors = 0u64;
    let mut policy_violations = Vec::new();

    for (idx, row) in report.targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        validate_row_invariants(row, &ctx)?;
        if idx > 0 && report.targets[idx - 1].label > row.label {
            return Err("receipt targets are not deterministically sorted by label".into());
        }
        let stored_viols = evaluate_row_violations(row, report.ceilings);
        let expected_row_pass = stored_viols.is_empty();
        if row.passed != expected_row_pass {
            return Err(format!(
                "receipt {ctx} (`{}`) passed={} contradicts recomputed policy outcome ({expected_row_pass})",
                row.label, row.passed
            ));
        }
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
        }
        policy_violations.extend(evaluate_row_violations(row, ceilings));

        if row.worst_overall > worst_overall {
            worst_overall = row.worst_overall;
        }
        floor_online_nodes = floor_online_nodes.min(row.online_nodes);
        total_online_nodes = total_online_nodes.saturating_add(row.online_nodes);
        total_stale_nodes = total_stale_nodes.saturating_add(row.stale_nodes);
        total_ok_nodes = total_ok_nodes.saturating_add(row.ok_nodes);
        total_warn_nodes = total_warn_nodes.saturating_add(row.warn_nodes);
        total_degraded_nodes = total_degraded_nodes.saturating_add(row.degraded_nodes);
        total_critical_nodes = total_critical_nodes.saturating_add(row.critical_nodes);
        floor_score = floor_score.min(row.fleet_health_score_permille);
        worst_loop_max_us = worst_loop_max_us.max(row.worst_loop_max_us);
        worst_det_max_us = worst_det_max_us.max(row.worst_det_max_us);
        if row.temp_c_x10.samples > 0 {
            worst_temp = Some(match worst_temp {
                Some(prev) => prev.max(row.temp_c_x10.max),
                None => row.temp_c_x10.max,
            });
        }
        total_seq_gaps = total_seq_gaps.saturating_add(row.total_seq_gaps);
        total_out_of_order = total_out_of_order.saturating_add(row.total_out_of_order);
        total_decode_errors = total_decode_errors.saturating_add(row.decode_errors);
    }
    if floor_online_nodes == u64::MAX {
        floor_online_nodes = 0;
    }
    if floor_score == u64::MAX {
        floor_score = 0;
    }
    let worst_temp_max_c_x10 = worst_temp.unwrap_or(BEACON_TEMP_NA_X10);

    if report.passed_targets != passed_targets || report.failed_targets != failed_targets {
        return Err(format!(
            "receipt passed/failed counts ({}/{}) do not match recomputed ({passed_targets}/{failed_targets})",
            report.passed_targets, report.failed_targets
        ));
    }
    if report.worst_overall != worst_overall
        || report.floor_online_nodes != floor_online_nodes
        || report.total_online_nodes != total_online_nodes
        || report.total_stale_nodes != total_stale_nodes
        || report.total_ok_nodes != total_ok_nodes
        || report.total_warn_nodes != total_warn_nodes
        || report.total_degraded_nodes != total_degraded_nodes
        || report.total_critical_nodes != total_critical_nodes
        || report.floor_fleet_health_score_permille != floor_score
        || report.worst_loop_max_us != worst_loop_max_us
        || report.worst_det_max_us != worst_det_max_us
        || report.worst_temp_max_c_x10 != worst_temp_max_c_x10
        || report.total_seq_gaps != total_seq_gaps
        || report.total_out_of_order != total_out_of_order
        || report.total_decode_errors != total_decode_errors
    {
        return Err("receipt summary aggregates do not match recomputed target rows".into());
    }

    let expected_report_pass = failed_targets == 0;
    if report.pass != expected_report_pass
        || report.passed != expected_report_pass
        || report.verified != expected_report_pass
    {
        return Err(format!(
            "receipt pass/passed/verified flags ({}/{}/{}) contradict recomputed outcome ({expected_report_pass})",
            report.pass, report.passed, report.verified
        ));
    }
    if !report.pass {
        return Err(format!(
            "fleet-beacons gate receipt is failing: {}",
            report.violations.join("; ")
        ));
    }
    if !policy_violations.is_empty() {
        return Err(format!(
            "fleet-beacons verifier policy violation: {}",
            policy_violations.join("; ")
        ));
    }

    let receipt_sha256 = Digest::of_bytes(raw_json).hex();
    Ok(McuFleetBeaconsGateVerifyReport {
        format: MCU_FLEET_BEACONS_GATE_VERIFY_FORMAT.into(),
        version: MCU_FLEET_BEACONS_GATE_VERIFY_VERSION,
        product: report.product,
        pass: true,
        passed: true,
        verified: true,
        receipt_sha256,
        ceilings,
        target_count: report.target_count,
        worst_overall,
        floor_online_nodes,
        total_online_nodes,
        total_stale_nodes,
        total_ok_nodes,
        total_warn_nodes,
        total_degraded_nodes,
        total_critical_nodes,
        floor_fleet_health_score_permille: floor_score,
        worst_loop_max_us,
        worst_det_max_us,
        worst_temp_max_c_x10,
        total_seq_gaps,
        total_out_of_order,
        total_decode_errors,
    })
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod 0644 {}: {e}", path.display()))
}

fn resolve_artifact_file(
    store: &Store,
    art: &Artifact,
    label: &str,
) -> Result<(gaia_store::ObjectRef, std::path::PathBuf), String> {
    let obj = art
        .object
        .object_ref()
        .ok_or_else(|| format!("`{label}` artifact is not in the store"))?;
    let p = store.path(&obj);
    if p.is_file() {
        return Ok((obj, p));
    }
    if p.is_dir() {
        let mut files = Vec::new();
        for ent in
            std::fs::read_dir(&p).map_err(|e| format!("reading `{label}` artifact dir: {e}"))?
        {
            let ent = ent.map_err(|e| format!("`{label}` dir entry: {e}"))?;
            let ep = ent.path();
            if ep.is_file() {
                files.push(ep);
            }
        }
        files.sort();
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

/// Daedalus node `gaia.report.mcu-fleet-beacons-gate`.
#[node(
    id = "gaia.report.mcu-fleet-beacons-gate",
    inputs(
        store,
        telemetry,
        product,
        required_online_nodes,
        required_fleet_health_score_permille,
        max_worst_loop_max_us,
        max_worst_det_max_us,
        require_zero_critical_nodes,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_fleet_beacons_gate(
    store: &str,
    telemetry: Artifact,
    product: &str,
    required_online_nodes: i64,
    required_fleet_health_score_permille: i64,
    max_worst_loop_max_us: i64,
    max_worst_det_max_us: i64,
    require_zero_critical_nodes: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NODE_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NODE_NAME, msg);
    let (tel_obj, tel_path) =
        resolve_artifact_file(&store, &telemetry, "telemetry").map_err(fail)?;
    let req_online = u64::try_from(required_online_nodes)
        .map_err(|_| fail("required_online_nodes must be >= 0".into()))?;
    let req_score = u64::try_from(required_fleet_health_score_permille)
        .map_err(|_| fail("required_fleet_health_score_permille must be >= 0".into()))?;
    let max_loop = u64::try_from(max_worst_loop_max_us)
        .map_err(|_| fail("max_worst_loop_max_us must be >= 0".into()))?;
    let max_det = u64::try_from(max_worst_det_max_us)
        .map_err(|_| fail("max_worst_det_max_us must be >= 0".into()))?;
    let ceilings = McuFleetBeaconsCeilings {
        required_online_nodes: req_online,
        required_fleet_health_score_permille: req_score,
        max_worst_loop_max_us: max_loop,
        max_worst_det_max_us: max_det,
        require_zero_critical_nodes,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NODE_NAME, RECIPE_VERSION)
        .input("telemetry", tel_obj.digest)
        .config("product", product)
        .config("required_online_nodes", req_online.to_string())
        .config(
            "required_fleet_health_score_permille",
            req_score.to_string(),
        )
        .config("max_worst_loop_max_us", max_loop.to_string())
        .config("max_worst_det_max_us", max_det.to_string())
        .config(
            "require_zero_critical_nodes",
            if require_zero_critical_nodes {
                "1"
            } else {
                "0"
            },
        )
        .config(
            "fail_on_violation",
            if fail_on_violation { "1" } else { "0" },
        )
        .finish();

    let made = Step::new(&store, cx, REPORT_NODE_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let raw = std::fs::read(&tel_path)
                .map_err(|e| fail(format!("reading telemetry artifact: {e}")))?;
            let report = evaluate_mcu_fleet_beacons_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "mcu-fleet-beacons-gate failed: {}",
                    report.violations.join("; ")
                )));
            }
            let json_bytes = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing report JSON: {e}")))?;
            let md = render_mcu_fleet_beacons_gate_markdown(&report);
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
            kind: ArtifactKind::parse("markdown"),
            object: made.outputs["summary"].into(),
        },
    ))
}

/// Daedalus node `gaia.check.mcu-fleet-beacons-gate`.
#[node(
    id = "gaia.check.mcu-fleet-beacons-gate",
    inputs(
        store,
        report,
        required_online_nodes,
        required_fleet_health_score_permille,
        max_worst_loop_max_us,
        max_worst_det_max_us,
        require_zero_critical_nodes
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_fleet_beacons_gate(
    store: &str,
    report: Artifact,
    required_online_nodes: i64,
    required_fleet_health_score_permille: i64,
    max_worst_loop_max_us: i64,
    max_worst_det_max_us: i64,
    require_zero_critical_nodes: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(VERIFY_NODE_NAME))?;
    let fail = |msg: String| StepError::body(VERIFY_NODE_NAME, msg);
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;
    let req_online = u64::try_from(required_online_nodes)
        .map_err(|_| fail("required_online_nodes must be >= 0".into()))?;
    let req_score = u64::try_from(required_fleet_health_score_permille)
        .map_err(|_| fail("required_fleet_health_score_permille must be >= 0".into()))?;
    let max_loop = u64::try_from(max_worst_loop_max_us)
        .map_err(|_| fail("max_worst_loop_max_us must be >= 0".into()))?;
    let max_det = u64::try_from(max_worst_det_max_us)
        .map_err(|_| fail("max_worst_det_max_us must be >= 0".into()))?;
    let ceilings = McuFleetBeaconsCeilings {
        required_online_nodes: req_online,
        required_fleet_health_score_permille: req_score,
        max_worst_loop_max_us: max_loop,
        max_worst_det_max_us: max_det,
        require_zero_critical_nodes,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(VERIFY_NODE_NAME, RECIPE_VERSION)
        .input("report", rep_obj.digest)
        .config("required_online_nodes", req_online.to_string())
        .config(
            "required_fleet_health_score_permille",
            req_score.to_string(),
        )
        .config("max_worst_loop_max_us", max_loop.to_string())
        .config("max_worst_det_max_us", max_det.to_string())
        .config(
            "require_zero_critical_nodes",
            if require_zero_critical_nodes {
                "1"
            } else {
                "0"
            },
        )
        .finish();

    let made = Step::new(&store, cx, VERIFY_NODE_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw =
                std::fs::read(&rep_path).map_err(|e| fail(format!("reading gate receipt: {e}")))?;
            let verified = verify_mcu_fleet_beacons_gate_bytes(&raw, ceilings).map_err(fail)?;
            let bytes = serde_json::to_vec_pretty(&verified)
                .map_err(|e| fail(format!("serializing verify receipt: {e}")))?;
            write_file_0644(&work.dir().join(VERIFY_FILE), &bytes).map_err(fail)?;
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

    fn sample_daedalus_fleet_beacons_json() -> Value {
        serde_json::from_str(
            r#"{
            "online_nodes": 3,
            "stale_nodes": 0,
            "ok_nodes": 3,
            "warn_nodes": 0,
            "degraded_nodes": 0,
            "critical_nodes": 0,
            "worst_overall": "ok",
            "worst_node_hash": 287454020,
            "worst_loop_max_us": 16800,
            "worst_det_max_us": 6200,
            "fleet_health_score_permille": 1000,
            "total_beacons_ingested": 360,
            "total_seq_gaps": 0,
            "total_out_of_order": 0,
            "decode_errors": 0,
            "stale_evictions": 0,
            "loop_max_us": {
                "samples": 3,
                "avg": 15200,
                "p50": 15200,
                "p90": 16800,
                "p99": 16800,
                "max": 16800
            },
            "temp_c_x10": {
                "samples": 3,
                "avg": 510,
                "p50": 510,
                "p90": 545,
                "p99": 545,
                "max": 545
            },
            "nodes": [
                {
                    "node_id_hash": 287454020,
                    "stale": false,
                    "age_ms": 120,
                    "seq": 120,
                    "beacons_received": 120,
                    "seq_gaps": 0,
                    "out_of_order": 0,
                    "overall_verdict": "ok",
                    "health_score_permille": 1000,
                    "active_subsystem_mask": 65535,
                    "verdict_packed": 0,
                    "fps_x10": 600,
                    "det_p50_us": 4200,
                    "det_max_us": 6200,
                    "loop_p50_us": 12400,
                    "loop_p99_us": 15900,
                    "loop_max_us": 16800,
                    "temp_c_x10": 545,
                    "sram_util_permille": 520,
                    "active_tags": 3
                },
                {
                    "node_id_hash": 573785173,
                    "stale": false,
                    "age_ms": 140,
                    "seq": 120,
                    "beacons_received": 120,
                    "seq_gaps": 0,
                    "out_of_order": 0,
                    "overall_verdict": "ok",
                    "health_score_permille": 1000,
                    "active_subsystem_mask": 65535,
                    "verdict_packed": 0,
                    "fps_x10": 600,
                    "det_p50_us": 3900,
                    "det_max_us": 5600,
                    "loop_p50_us": 11800,
                    "loop_p99_us": 14600,
                    "loop_max_us": 15200,
                    "temp_c_x10": 510,
                    "sram_util_permille": 490,
                    "active_tags": 2
                },
                {
                    "node_id_hash": 860116326,
                    "stale": false,
                    "age_ms": 180,
                    "seq": 120,
                    "beacons_received": 120,
                    "seq_gaps": 0,
                    "out_of_order": 0,
                    "overall_verdict": "ok",
                    "health_score_permille": 1000,
                    "active_subsystem_mask": 65535,
                    "verdict_packed": 0,
                    "fps_x10": 600,
                    "det_p50_us": 3600,
                    "det_max_us": 5100,
                    "loop_p50_us": 10900,
                    "loop_p99_us": 13100,
                    "loop_max_us": 13600,
                    "temp_c_x10": 475,
                    "sram_util_permille": 470,
                    "active_tags": 2
                }
            ]
        }"#,
        )
        .expect("sample fleet beacons json")
    }

    fn strict_ceilings() -> McuFleetBeaconsCeilings {
        McuFleetBeaconsCeilings {
            required_online_nodes: 2,
            required_fleet_health_score_permille: 900,
            max_worst_loop_max_us: 33333,
            max_worst_det_max_us: 12000,
            require_zero_critical_nodes: true,
        }
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_subzero_temp_fleet_beacons_reproducibly() {
        let raw = serde_json::to_vec_pretty(&sample_daedalus_fleet_beacons_json())
            .expect("serialize sample");
        let rep_a =
            evaluate_mcu_fleet_beacons_gate("unit-prod", &raw, strict_ceilings()).expect("eval a");
        let rep_b =
            evaluate_mcu_fleet_beacons_gate("unit-prod", &raw, strict_ceilings()).expect("eval b");
        assert_eq!(rep_a, rep_b);
        assert!(rep_a.pass);
        assert_eq!(rep_a.worst_overall, RollupVerdict::Ok);
        assert_eq!(rep_a.floor_online_nodes, 3);
        assert_eq!(rep_a.total_stale_nodes, 0);
        assert_eq!(rep_a.floor_fleet_health_score_permille, 1000);
        assert_eq!(rep_a.worst_loop_max_us, 16800);
        assert_eq!(rep_a.worst_det_max_us, 6200);
        assert_eq!(rep_a.worst_temp_max_c_x10, 545);

        let bytes = serde_json::to_vec_pretty(&rep_a).expect("ser rep");
        let ver =
            verify_mcu_fleet_beacons_gate_bytes(&bytes, strict_ceilings()).expect("verify ok");
        assert!(ver.verified);
        assert_eq!(ver.format, MCU_FLEET_BEACONS_GATE_VERIFY_FORMAT);
        assert_eq!(ver.worst_loop_max_us, 16800);
        assert_eq!(ver.worst_det_max_us, 6200);

        let md = render_mcu_fleet_beacons_gate_markdown(&rep_a);
        assert!(md.contains("MCU Fleet Health Beacons Gate"));
        assert!(md.contains("0x11223344"));

        // Sub-zero signed temperature (-5.0 C) + N/A node + multi-target wrapper.
        let mut subzero = sample_daedalus_fleet_beacons_json();
        subzero["nodes"][2]["temp_c_x10"] = serde_json::json!(-50);
        subzero["nodes"][1]["temp_c_x10"] = serde_json::json!(BEACON_TEMP_NA_X10);
        subzero["temp_c_x10"] = serde_json::json!({
            "samples": 2,
            "avg": 248,
            "p50": -50,
            "p90": 545,
            "p99": 545,
            "max": 545
        });
        let multi = serde_json::json!({ "targets": [subzero] });
        let rep_sub = evaluate_mcu_fleet_beacons_gate(
            "unit-prod",
            &serde_json::to_vec(&multi).expect("ser"),
            strict_ceilings(),
        )
        .expect("subzero + NA temp must pass");
        assert!(rep_sub.pass);
        assert_eq!(rep_sub.targets[0].temp_c_x10.samples, 2);
        assert_eq!(fmt_beacon_temp_c_x10(-50), "-5.0C");
        assert_eq!(fmt_beacon_temp_c_x10(BEACON_TEMP_NA_X10), "n/a");
    }

    #[test]
    fn fails_closed_on_min_keys_monotonicity_invariants_and_all_five_policy_thresholds() {
        // 1. Forbidden `min` key anywhere.
        let mut bad_min = sample_daedalus_fleet_beacons_json();
        bad_min["loop_max_us"]["min"] = serde_json::json!(9000);
        let err = evaluate_mcu_fleet_beacons_gate(
            "unit-prod",
            &serde_json::to_vec(&bad_min).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Non-monotonic signed temperature window.
        let mut bad_win = sample_daedalus_fleet_beacons_json();
        bad_win["temp_c_x10"]["p90"] = serde_json::json!(600);
        let err = evaluate_mcu_fleet_beacons_gate(
            "unit-prod",
            &serde_json::to_vec(&bad_win).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("non-monotonic temp window must fail");
        assert!(err.contains("not monotonic"), "{err}");

        // 3. Online/stale node count contradiction.
        let mut bad_cnt = sample_daedalus_fleet_beacons_json();
        bad_cnt["online_nodes"] = serde_json::json!(2);
        let err = evaluate_mcu_fleet_beacons_gate(
            "unit-prod",
            &serde_json::to_vec(&bad_cnt).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("online count mismatch must fail");
        assert!(err.contains("contradict nodes[]"), "{err}");

        // 4. All 5 policy thresholds fail closed.
        let bad_pol: Value = serde_json::from_str(
            r#"{
            "online_nodes": 1,
            "stale_nodes": 1,
            "ok_nodes": 0,
            "warn_nodes": 0,
            "degraded_nodes": 0,
            "critical_nodes": 1,
            "worst_overall": "critical",
            "worst_node_hash": 3735928559,
            "worst_loop_max_us": 42000,
            "worst_det_max_us": 18000,
            "fleet_health_score_permille": 600,
            "total_beacons_ingested": 20,
            "total_seq_gaps": 2,
            "total_out_of_order": 0,
            "decode_errors": 1,
            "stale_evictions": 0,
            "loop_max_us": { "samples": 1, "avg": 42000, "p50": 42000, "p90": 42000, "p99": 42000, "max": 42000 },
            "temp_c_x10": { "samples": 1, "avg": 820, "p50": 820, "p90": 820, "p99": 820, "max": 820 },
            "nodes": [
                {
                    "node_id_hash": 3735928559,
                    "stale": false,
                    "age_ms": 100,
                    "seq": 15,
                    "beacons_received": 10,
                    "seq_gaps": 2,
                    "out_of_order": 0,
                    "overall_verdict": "critical",
                    "health_score_permille": 600,
                    "active_subsystem_mask": 65535,
                    "verdict_packed": 3,
                    "fps_x10": 238,
                    "det_p50_us": 9000,
                    "det_max_us": 18000,
                    "loop_p50_us": 24000,
                    "loop_p99_us": 39000,
                    "loop_max_us": 42000,
                    "temp_c_x10": 820,
                    "sram_util_permille": 910,
                    "active_tags": 1
                },
                {
                    "node_id_hash": 4277009102,
                    "stale": true,
                    "age_ms": 9500,
                    "seq": 10,
                    "beacons_received": 10,
                    "seq_gaps": 0,
                    "out_of_order": 0,
                    "overall_verdict": "ok",
                    "health_score_permille": 1000,
                    "active_subsystem_mask": 65535,
                    "verdict_packed": 0,
                    "fps_x10": 600,
                    "det_p50_us": 4000,
                    "det_max_us": 5000,
                    "loop_p50_us": 11000,
                    "loop_p99_us": 13000,
                    "loop_max_us": 14000,
                    "temp_c_x10": 480,
                    "sram_util_permille": 450,
                    "active_tags": 1
                }
            ]
        }"#,
        )
        .expect("bad_pol json");
        let rep = evaluate_mcu_fleet_beacons_gate(
            "unit-prod",
            &serde_json::to_vec(&bad_pol).expect("ser"),
            strict_ceilings(),
        )
        .expect("eval returns failing report");
        assert!(!rep.pass);
        let joined = rep.violations.join("; ");
        assert!(joined.contains("required_online_nodes"), "{joined}");
        assert!(
            joined.contains("required_fleet_health_score_permille"),
            "{joined}"
        );
        assert!(joined.contains("max_worst_loop_max_us"), "{joined}");
        assert!(joined.contains("max_worst_det_max_us"), "{joined}");
        assert!(joined.contains("require_zero_critical_nodes"), "{joined}");

        let ver_err = verify_mcu_fleet_beacons_gate_bytes(
            &serde_json::to_vec(&rep).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("verifier must reject failing receipt");
        assert!(ver_err.contains("failing"), "{ver_err}");
    }
}
