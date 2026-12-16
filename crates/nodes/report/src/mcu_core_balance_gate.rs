//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU Dual-Core Load Balance & Parallel Efficiency
//! Gate (`gaia.report.mcu-core-balance-gate` + fail-closed `gaia.check.mcu-core-balance-gate`).
//!
//! Aligned directly with Daedalus `McuDualCoreBalanceMonitor` / `write_core_balance_json`:
//! ingests verbatim Daedalus single-object JSON as well as multi-target `{ "targets": [...] }`
//! and `[...]` arrays carrying:
//! - `health`: `"balanced" | "skewed" | "starved" | "saturated"`
//! - `parallel_efficiency_permille`, `lifetime_parallel_efficiency_permille`
//! - `window` / `lifetime` counters (`frames`, `saturated_core0_frames`, `saturated_core1_frames`,
//!   `starved_peer_frames`, `skewed_frames`)
//! - Monotonic `AVG / P50 / P90 / P99 / MAX` + `lifetime_max` windows for `core0_permille`,
//!   `core1_permille`, and `imbalance_permille` (strictly omitting any `min` key).
//!
//! Enforces `max_imbalance_p99_permille`, `required_parallel_efficiency_permille`,
//! `max_starved_peer_frames`, `max_saturated_frames`, monotonic windows, count/health invariants,
//! and fail-closed rejection of any `min` / `min_*` / `*_min` key anywhere in the JSON tree.

use crate::mcu_latency_gate::reject_forbidden_min_keys;
use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

const REPORT_NODE_NAME: &str = "gaia.report.mcu-core-balance-gate";
const VERIFY_NODE_NAME: &str = "gaia.check.mcu-core-balance-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-core-balance-gate.json";
const SUMMARY_FILE: &str = "mcu-core-balance-gate.md";
const VERIFY_FILE: &str = "mcu-core-balance-gate-verify.json";

/// Schema identifier of [`McuCoreBalanceGateReport`].
pub const MCU_CORE_BALANCE_GATE_FORMAT: &str = "gaia.mcu-core-balance-gate";
/// Schema version of [`McuCoreBalanceGateReport`].
pub const MCU_CORE_BALANCE_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuCoreBalanceGateVerifyReport`].
pub const MCU_CORE_BALANCE_GATE_VERIFY_FORMAT: &str = "gaia.mcu-core-balance-gate-verify";
/// Schema version of [`McuCoreBalanceGateVerifyReport`].
pub const MCU_CORE_BALANCE_GATE_VERIFY_VERSION: u32 = 1;

/// Dual-core load balance health state matching Daedalus `CoreBalanceHealth`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreBalanceHealthState {
    Balanced,
    Skewed,
    Starved,
    Saturated,
}

impl CoreBalanceHealthState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Skewed => "skewed",
            Self::Starved => "starved",
            Self::Saturated => "saturated",
        }
    }

    fn parse(raw: &str, ctx: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "balanced" => Ok(Self::Balanced),
            "skewed" => Ok(Self::Skewed),
            "starved" => Ok(Self::Starved),
            "saturated" => Ok(Self::Saturated),
            other => Err(format!(
                "{ctx}.health `{other}` is unsupported (expected balanced|skewed|starved|saturated)"
            )),
        }
    }
}

/// Rolling `AVG / P50 / P90 / P99 / MAX` + `lifetime_max` distribution window in permille
/// (`0..=1000`), strictly omitting `min`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreBalanceDistRow {
    pub samples: u64,
    pub avg: u64,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
    pub lifetime_max: u64,
}

/// Saturation, starvation, and skew frame counts over a rolling window or lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreBalanceCountsRow {
    pub frames: u64,
    pub saturated_core0_frames: u64,
    pub saturated_core1_frames: u64,
    pub starved_peer_frames: u64,
    pub skewed_frames: u64,
}

/// Active policy thresholds enforced by `gaia.report.mcu-core-balance-gate` and
/// `gaia.check.mcu-core-balance-gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCoreBalanceCeilings {
    /// Ceiling on `imbalance_permille.p99` (`0..=1000`, `0` disables).
    pub max_imbalance_p99_permille: u64,
    /// Required floor on rolling `parallel_efficiency_permille` (`0..=1000`, `0` disables).
    pub required_parallel_efficiency_permille: u64,
    /// Hard ceiling on rolling `window.starved_peer_frames`.
    pub max_starved_peer_frames: u64,
    /// Hard ceiling on rolling saturated core frames (`saturated_core0_frames + saturated_core1_frames`).
    pub max_saturated_frames: u64,
}

/// One validated target row inside [`McuCoreBalanceGateReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCoreBalanceRow {
    pub label: String,
    pub health: CoreBalanceHealthState,
    pub window_samples: u64,
    pub windows_completed: u64,
    pub parallel_efficiency_permille: u64,
    pub lifetime_parallel_efficiency_permille: u64,
    pub last_core0_permille: u64,
    pub last_core1_permille: u64,
    pub last_imbalance_permille: u64,
    pub last_parallel_efficiency_permille: u64,
    pub window: CoreBalanceCountsRow,
    pub lifetime: CoreBalanceCountsRow,
    pub core0_permille: CoreBalanceDistRow,
    pub core1_permille: CoreBalanceDistRow,
    pub imbalance_permille: CoreBalanceDistRow,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.report.mcu-core-balance-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCoreBalanceGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub ceilings: McuCoreBalanceCeilings,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_health: CoreBalanceHealthState,
    pub floor_parallel_efficiency_permille: u64,
    pub floor_lifetime_parallel_efficiency_permille: u64,
    pub worst_core0_p99_permille: u64,
    pub worst_core0_max_permille: u64,
    pub worst_core1_p99_permille: u64,
    pub worst_core1_max_permille: u64,
    pub worst_imbalance_p99_permille: u64,
    pub worst_imbalance_max_permille: u64,
    pub total_frames: u64,
    pub total_saturated_core0_frames: u64,
    pub total_saturated_core1_frames: u64,
    pub total_saturated_frames: u64,
    pub total_starved_peer_frames: u64,
    pub total_skewed_frames: u64,
    pub targets: Vec<McuCoreBalanceRow>,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.check.mcu-core-balance-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCoreBalanceGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub receipt_sha256: String,
    pub ceilings: McuCoreBalanceCeilings,
    pub target_count: usize,
    pub worst_health: CoreBalanceHealthState,
    pub floor_parallel_efficiency_permille: u64,
    pub floor_lifetime_parallel_efficiency_permille: u64,
    pub worst_core0_p99_permille: u64,
    pub worst_core0_max_permille: u64,
    pub worst_core1_p99_permille: u64,
    pub worst_core1_max_permille: u64,
    pub worst_imbalance_p99_permille: u64,
    pub worst_imbalance_max_permille: u64,
    pub total_frames: u64,
    pub total_saturated_core0_frames: u64,
    pub total_saturated_core1_frames: u64,
    pub total_saturated_frames: u64,
    pub total_starved_peer_frames: u64,
    pub total_skewed_frames: u64,
}

/// Formats permille (`0..=1000`) as one-decimal percentage (`96.0%`).
pub fn fmt_core_balance_permille_pct(pm: u64) -> String {
    format!("{}.{}%", pm / 10, pm % 10)
}

/// Recursively rejects any `min`, `min_*`, or `*_min` key anywhere in a JSON tree.
pub fn reject_core_balance_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)
}

fn validate_ceilings(c: McuCoreBalanceCeilings) -> Result<(), String> {
    if c.max_imbalance_p99_permille > 1000 {
        return Err(format!(
            "max_imbalance_p99_permille ({}) must be in 0..=1000",
            c.max_imbalance_p99_permille
        ));
    }
    if c.required_parallel_efficiency_permille > 1000 {
        return Err(format!(
            "required_parallel_efficiency_permille ({}) must be in 0..=1000",
            c.required_parallel_efficiency_permille
        ));
    }
    Ok(())
}

fn req_u64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx} missing unsigned integer `{key}`"))
}

fn opt_u64(obj: &serde_json::Map<String, Value>, key: &str, default: u64) -> Result<u64, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .ok_or_else(|| format!("field `{key}` must be an unsigned integer")),
    }
}

fn parse_dist_window(
    parent: &serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<CoreBalanceDistRow, String> {
    let wctx = format!("{ctx}.{key}");
    let obj = parent
        .get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{ctx} missing object `{key}`"))?;
    let samples = req_u64(obj, "samples", &wctx)?;
    let avg = req_u64(obj, "avg", &wctx)?;
    let p50 = req_u64(obj, "p50", &wctx)?;
    let p90 = req_u64(obj, "p90", &wctx)?;
    let p99 = req_u64(obj, "p99", &wctx)?;
    let max = req_u64(obj, "max", &wctx)?;
    let lifetime_max = opt_u64(obj, "lifetime_max", max).map_err(|e| format!("{wctx}: {e}"))?;
    let row = CoreBalanceDistRow {
        samples,
        avg,
        p50,
        p90,
        p99,
        max,
        lifetime_max,
    };
    validate_dist_invariants(row, &wctx)?;
    Ok(row)
}

fn validate_dist_invariants(d: CoreBalanceDistRow, ctx: &str) -> Result<(), String> {
    if d.samples == 0 {
        return Err(format!("{ctx}.samples must be > 0"));
    }
    if !(d.p50 <= d.p90 && d.p90 <= d.p99 && d.p99 <= d.max) {
        return Err(format!(
            "{ctx} percentiles are not monotonic (p50={} p90={} p99={} max={})",
            d.p50, d.p90, d.p99, d.max
        ));
    }
    if d.avg > d.max {
        return Err(format!("{ctx}.avg ({}) exceeds max ({})", d.avg, d.max));
    }
    if d.max > d.lifetime_max {
        return Err(format!(
            "{ctx}.max ({}) exceeds lifetime_max ({})",
            d.max, d.lifetime_max
        ));
    }
    if d.max > 1000 || d.lifetime_max > 1000 {
        return Err(format!(
            "{ctx} permille values exceed 1000 (max={}, lifetime_max={})",
            d.max, d.lifetime_max
        ));
    }
    Ok(())
}

fn parse_counts_obj(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<CoreBalanceCountsRow, String> {
    let frames = req_u64(obj, "frames", ctx)?;
    let saturated_core0_frames = req_u64(obj, "saturated_core0_frames", ctx)?;
    let saturated_core1_frames = req_u64(obj, "saturated_core1_frames", ctx)?;
    let starved_peer_frames = req_u64(obj, "starved_peer_frames", ctx)?;
    let skewed_frames = req_u64(obj, "skewed_frames", ctx)?;
    Ok(CoreBalanceCountsRow {
        frames,
        saturated_core0_frames,
        saturated_core1_frames,
        starved_peer_frames,
        skewed_frames,
    })
}

fn parse_target_row(val: &Value, idx: usize) -> Result<McuCoreBalanceRow, String> {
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
        .map(String::from)
        .unwrap_or_else(|| format!("target-{idx}"));

    let health_raw = obj
        .get("health")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx} missing string `health`"))?;
    let health = CoreBalanceHealthState::parse(health_raw, &ctx)?;

    let parallel_efficiency_permille = req_u64(obj, "parallel_efficiency_permille", &ctx)?;
    let lifetime_parallel_efficiency_permille = opt_u64(
        obj,
        "lifetime_parallel_efficiency_permille",
        parallel_efficiency_permille,
    )
    .map_err(|e| format!("{ctx}: {e}"))?;

    let core0_permille = parse_dist_window(obj, "core0_permille", &ctx)?;
    let core1_permille = parse_dist_window(obj, "core1_permille", &ctx)?;
    let imbalance_permille = parse_dist_window(obj, "imbalance_permille", &ctx)?;

    let window = if let Some(w_val) = obj.get("window") {
        let w_obj = w_val
            .as_object()
            .ok_or_else(|| format!("{ctx}.window must be a JSON object"))?;
        parse_counts_obj(w_obj, &format!("{ctx}.window"))?
    } else {
        // Fallback for flattened count payloads without a nested `window` object.
        let frames = opt_u64(obj, "frames", imbalance_permille.samples)
            .map_err(|e| format!("{ctx}: {e}"))?;
        let saturated_core0_frames = req_u64(obj, "saturated_core0_frames", &ctx)?;
        let saturated_core1_frames = req_u64(obj, "saturated_core1_frames", &ctx)?;
        let starved_peer_frames = req_u64(obj, "starved_peer_frames", &ctx)?;
        let skewed_frames = req_u64(obj, "skewed_frames", &ctx)?;
        CoreBalanceCountsRow {
            frames,
            saturated_core0_frames,
            saturated_core1_frames,
            starved_peer_frames,
            skewed_frames,
        }
    };

    let lifetime = if let Some(l_val) = obj.get("lifetime") {
        let l_obj = l_val
            .as_object()
            .ok_or_else(|| format!("{ctx}.lifetime must be a JSON object"))?;
        parse_counts_obj(l_obj, &format!("{ctx}.lifetime"))?
    } else {
        window
    };

    let window_samples =
        opt_u64(obj, "window_samples", window.frames).map_err(|e| format!("{ctx}: {e}"))?;
    let windows_completed =
        opt_u64(obj, "windows_completed", 0).map_err(|e| format!("{ctx}: {e}"))?;
    let last_core0_permille = opt_u64(obj, "last_core0_permille", core0_permille.p50)
        .map_err(|e| format!("{ctx}: {e}"))?;
    let last_core1_permille = opt_u64(obj, "last_core1_permille", core1_permille.p50)
        .map_err(|e| format!("{ctx}: {e}"))?;
    let last_imbalance_permille = opt_u64(obj, "last_imbalance_permille", imbalance_permille.p50)
        .map_err(|e| format!("{ctx}: {e}"))?;
    let last_parallel_efficiency_permille = opt_u64(
        obj,
        "last_parallel_efficiency_permille",
        parallel_efficiency_permille,
    )
    .map_err(|e| format!("{ctx}: {e}"))?;

    let row = McuCoreBalanceRow {
        label,
        health,
        window_samples,
        windows_completed,
        parallel_efficiency_permille,
        lifetime_parallel_efficiency_permille,
        last_core0_permille,
        last_core1_permille,
        last_imbalance_permille,
        last_parallel_efficiency_permille,
        window,
        lifetime,
        core0_permille,
        core1_permille,
        imbalance_permille,
        passed: false,
        violations: Vec::new(),
    };
    validate_row_invariants(&row, &ctx)?;
    Ok(row)
}

fn validate_counts_bounds(c: CoreBalanceCountsRow, ctx: &str) -> Result<(), String> {
    if c.frames == 0 {
        return Err(format!(
            "{ctx}.frames must be > 0 (at least one core-balance frame is required)"
        ));
    }
    if c.saturated_core0_frames > c.frames {
        return Err(format!(
            "{ctx}.saturated_core0_frames ({}) exceeds frames ({})",
            c.saturated_core0_frames, c.frames
        ));
    }
    if c.saturated_core1_frames > c.frames {
        return Err(format!(
            "{ctx}.saturated_core1_frames ({}) exceeds frames ({})",
            c.saturated_core1_frames, c.frames
        ));
    }
    if c.starved_peer_frames > c.frames {
        return Err(format!(
            "{ctx}.starved_peer_frames ({}) exceeds frames ({})",
            c.starved_peer_frames, c.frames
        ));
    }
    if c.skewed_frames > c.frames {
        return Err(format!(
            "{ctx}.skewed_frames ({}) exceeds frames ({})",
            c.skewed_frames, c.frames
        ));
    }
    Ok(())
}

fn validate_row_invariants(row: &McuCoreBalanceRow, ctx: &str) -> Result<(), String> {
    if row.label.trim().is_empty() {
        return Err(format!("{ctx}.label must be non-empty"));
    }
    if row.parallel_efficiency_permille > 1000 {
        return Err(format!(
            "{ctx}.parallel_efficiency_permille ({}) exceeds 1000",
            row.parallel_efficiency_permille
        ));
    }
    if row.lifetime_parallel_efficiency_permille > 1000 {
        return Err(format!(
            "{ctx}.lifetime_parallel_efficiency_permille ({}) exceeds 1000",
            row.lifetime_parallel_efficiency_permille
        ));
    }
    if row.last_core0_permille > 1000
        || row.last_core1_permille > 1000
        || row.last_imbalance_permille > 1000
        || row.last_parallel_efficiency_permille > 1000
    {
        return Err(format!("{ctx} last_* permille value exceeds 1000"));
    }

    validate_counts_bounds(row.window, &format!("{ctx}.window"))?;
    validate_counts_bounds(row.lifetime, &format!("{ctx}.lifetime"))?;
    if row.lifetime.frames < row.window.frames {
        return Err(format!(
            "{ctx}.lifetime.frames ({}) < window.frames ({})",
            row.lifetime.frames, row.window.frames
        ));
    }
    if row.lifetime.saturated_core0_frames < row.window.saturated_core0_frames {
        return Err(format!(
            "{ctx}.lifetime.saturated_core0_frames ({}) < window.saturated_core0_frames ({})",
            row.lifetime.saturated_core0_frames, row.window.saturated_core0_frames
        ));
    }
    if row.lifetime.saturated_core1_frames < row.window.saturated_core1_frames {
        return Err(format!(
            "{ctx}.lifetime.saturated_core1_frames ({}) < window.saturated_core1_frames ({})",
            row.lifetime.saturated_core1_frames, row.window.saturated_core1_frames
        ));
    }
    if row.lifetime.starved_peer_frames < row.window.starved_peer_frames {
        return Err(format!(
            "{ctx}.lifetime.starved_peer_frames ({}) < window.starved_peer_frames ({})",
            row.lifetime.starved_peer_frames, row.window.starved_peer_frames
        ));
    }
    if row.lifetime.skewed_frames < row.window.skewed_frames {
        return Err(format!(
            "{ctx}.lifetime.skewed_frames ({}) < window.skewed_frames ({})",
            row.lifetime.skewed_frames, row.window.skewed_frames
        ));
    }

    validate_dist_invariants(row.core0_permille, &format!("{ctx}.core0_permille"))?;
    validate_dist_invariants(row.core1_permille, &format!("{ctx}.core1_permille"))?;
    validate_dist_invariants(row.imbalance_permille, &format!("{ctx}.imbalance_permille"))?;

    if row.core0_permille.samples != row.window.frames
        || row.core1_permille.samples != row.window.frames
        || row.imbalance_permille.samples != row.window.frames
    {
        return Err(format!(
            "{ctx} distribution sample counts (core0={}, core1={}, imbalance={}) must match window.frames ({})",
            row.core0_permille.samples,
            row.core1_permille.samples,
            row.imbalance_permille.samples,
            row.window.frames
        ));
    }

    if row.health == CoreBalanceHealthState::Saturated
        && row.window.saturated_core0_frames == 0
        && row.window.saturated_core1_frames == 0
    {
        return Err(format!(
            "{ctx}.health is `saturated` but window saturated_core0_frames and saturated_core1_frames are both 0"
        ));
    }
    if row.health == CoreBalanceHealthState::Starved && row.window.starved_peer_frames == 0 {
        return Err(format!(
            "{ctx}.health is `starved` but window.starved_peer_frames is 0"
        ));
    }
    Ok(())
}

fn row_total_saturated_frames(row: &McuCoreBalanceRow) -> u64 {
    row.window
        .saturated_core0_frames
        .saturating_add(row.window.saturated_core1_frames)
}

fn evaluate_row_violations(
    row: &McuCoreBalanceRow,
    ceilings: McuCoreBalanceCeilings,
) -> Vec<String> {
    let mut viols = Vec::new();
    let lbl = &row.label;
    if ceilings.max_imbalance_p99_permille > 0
        && row.imbalance_permille.p99 > ceilings.max_imbalance_p99_permille
    {
        viols.push(format!(
            "target `{lbl}` imbalance_permille.p99 ({}, {}) exceeds max_imbalance_p99_permille ({}, {})",
            row.imbalance_permille.p99,
            fmt_core_balance_permille_pct(row.imbalance_permille.p99),
            ceilings.max_imbalance_p99_permille,
            fmt_core_balance_permille_pct(ceilings.max_imbalance_p99_permille)
        ));
    }
    if ceilings.required_parallel_efficiency_permille > 0
        && row.parallel_efficiency_permille < ceilings.required_parallel_efficiency_permille
    {
        viols.push(format!(
            "target `{lbl}` parallel_efficiency_permille ({}, {}) below required_parallel_efficiency_permille ({}, {})",
            row.parallel_efficiency_permille,
            fmt_core_balance_permille_pct(row.parallel_efficiency_permille),
            ceilings.required_parallel_efficiency_permille,
            fmt_core_balance_permille_pct(ceilings.required_parallel_efficiency_permille)
        ));
    }
    if row.window.starved_peer_frames > ceilings.max_starved_peer_frames {
        viols.push(format!(
            "target `{lbl}` starved_peer_frames ({}) exceeds max_starved_peer_frames ({})",
            row.window.starved_peer_frames, ceilings.max_starved_peer_frames
        ));
    }
    let total_sat = row_total_saturated_frames(row);
    if total_sat > ceilings.max_saturated_frames {
        viols.push(format!(
            "target `{lbl}` saturated frames (core0={}, core1={}, total={total_sat}) exceeds max_saturated_frames ({})",
            row.window.saturated_core0_frames,
            row.window.saturated_core1_frames,
            ceilings.max_saturated_frames
        ));
    }
    viols
}

/// Evaluates raw MCU dual-core balance JSON (accepting Daedalus's verbatim single-object
/// `write_core_balance_json` output as well as multi-target `{ "targets": [...] }` / `[...]`)
/// into a deterministic [`McuCoreBalanceGateReport`] and Markdown summary.
pub fn evaluate_mcu_core_balance_gate(
    product: &str,
    telemetry_bytes: &[u8],
    ceilings: McuCoreBalanceCeilings,
) -> Result<(McuCoreBalanceGateReport, String), String> {
    if product.trim().is_empty() {
        return Err("product must be non-empty".into());
    }
    validate_ceilings(ceilings)?;

    let root: Value = serde_json::from_slice(telemetry_bytes)
        .map_err(|e| format!("failed to parse MCU core-balance telemetry JSON: {e}"))?;
    reject_forbidden_min_keys(&root, "")?;

    let raw_targets: Vec<&Value> = match &root {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(map) => {
            if let Some(t) = map.get("targets") {
                t.as_array()
                    .ok_or_else(|| "`targets` must be a JSON array".to_string())?
                    .iter()
                    .collect()
            } else {
                vec![&root]
            }
        }
        _ => {
            return Err(
                "MCU core-balance telemetry JSON must be an object or array of target objects"
                    .into(),
            );
        }
    };

    if raw_targets.is_empty() {
        return Err("MCU core-balance telemetry JSON must contain at least one target".into());
    }

    let mut targets = Vec::with_capacity(raw_targets.len());
    for (idx, val) in raw_targets.iter().enumerate() {
        let mut row = parse_target_row(val, idx)?;
        let viols = evaluate_row_violations(&row, ceilings);
        row.passed = viols.is_empty();
        row.violations = viols;
        targets.push(row);
    }

    targets.sort_by(|a, b| a.label.cmp(&b.label));

    let mut violations = Vec::new();
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_health = CoreBalanceHealthState::Balanced;
    let mut floor_parallel_efficiency_permille = u64::MAX;
    let mut floor_lifetime_parallel_efficiency_permille = u64::MAX;
    let mut worst_core0_p99_permille = 0u64;
    let mut worst_core0_max_permille = 0u64;
    let mut worst_core1_p99_permille = 0u64;
    let mut worst_core1_max_permille = 0u64;
    let mut worst_imbalance_p99_permille = 0u64;
    let mut worst_imbalance_max_permille = 0u64;
    let mut total_frames = 0u64;
    let mut total_saturated_core0_frames = 0u64;
    let mut total_saturated_core1_frames = 0u64;
    let mut total_saturated_frames = 0u64;
    let mut total_starved_peer_frames = 0u64;
    let mut total_skewed_frames = 0u64;

    for row in &targets {
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            violations.extend(row.violations.iter().cloned());
        }
        if row.health > worst_health {
            worst_health = row.health;
        }
        floor_parallel_efficiency_permille =
            floor_parallel_efficiency_permille.min(row.parallel_efficiency_permille);
        floor_lifetime_parallel_efficiency_permille = floor_lifetime_parallel_efficiency_permille
            .min(row.lifetime_parallel_efficiency_permille);
        worst_core0_p99_permille = worst_core0_p99_permille.max(row.core0_permille.p99);
        worst_core0_max_permille = worst_core0_max_permille.max(row.core0_permille.max);
        worst_core1_p99_permille = worst_core1_p99_permille.max(row.core1_permille.p99);
        worst_core1_max_permille = worst_core1_max_permille.max(row.core1_permille.max);
        worst_imbalance_p99_permille = worst_imbalance_p99_permille.max(row.imbalance_permille.p99);
        worst_imbalance_max_permille = worst_imbalance_max_permille.max(row.imbalance_permille.max);
        total_frames = total_frames.saturating_add(row.window.frames);
        total_saturated_core0_frames =
            total_saturated_core0_frames.saturating_add(row.window.saturated_core0_frames);
        total_saturated_core1_frames =
            total_saturated_core1_frames.saturating_add(row.window.saturated_core1_frames);
        total_saturated_frames =
            total_saturated_frames.saturating_add(row_total_saturated_frames(row));
        total_starved_peer_frames =
            total_starved_peer_frames.saturating_add(row.window.starved_peer_frames);
        total_skewed_frames = total_skewed_frames.saturating_add(row.window.skewed_frames);
    }

    let pass = failed_targets == 0 && violations.is_empty();
    let report = McuCoreBalanceGateReport {
        format: MCU_CORE_BALANCE_GATE_FORMAT.into(),
        version: MCU_CORE_BALANCE_GATE_VERSION,
        product: product.into(),
        pass,
        passed: pass,
        verified: pass,
        ceilings,
        target_count: targets.len(),
        passed_targets,
        failed_targets,
        worst_health,
        floor_parallel_efficiency_permille,
        floor_lifetime_parallel_efficiency_permille,
        worst_core0_p99_permille,
        worst_core0_max_permille,
        worst_core1_p99_permille,
        worst_core1_max_permille,
        worst_imbalance_p99_permille,
        worst_imbalance_max_permille,
        total_frames,
        total_saturated_core0_frames,
        total_saturated_core1_frames,
        total_saturated_frames,
        total_starved_peer_frames,
        total_skewed_frames,
        targets,
        violations,
    };

    let md = render_mcu_core_balance_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic PR-ready Markdown summary for [`McuCoreBalanceGateReport`].
pub fn render_mcu_core_balance_gate_markdown(r: &McuCoreBalanceGateReport) -> String {
    let mut md = String::new();
    let badge = if r.pass { "PASS" } else { "FAIL" };
    let _ = writeln!(
        md,
        "# MCU Dual-Core Load Balance & Parallel Efficiency Gate — {badge}\n"
    );
    let _ = writeln!(md, "- **Product:** `{}`", r.product);
    let _ = writeln!(
        md,
        "- **Targets:** {}/{} passed (worst health: `{}`)",
        r.passed_targets,
        r.target_count,
        r.worst_health.as_str()
    );
    let _ = writeln!(
        md,
        "- **Parallel Efficiency Floor:** {} window / {} lifetime",
        fmt_core_balance_permille_pct(r.floor_parallel_efficiency_permille),
        fmt_core_balance_permille_pct(r.floor_lifetime_parallel_efficiency_permille)
    );
    let _ = writeln!(
        md,
        "- **Worst Core Utilization:** core0 P99 {} / MAX {}, core1 P99 {} / MAX {}",
        fmt_core_balance_permille_pct(r.worst_core0_p99_permille),
        fmt_core_balance_permille_pct(r.worst_core0_max_permille),
        fmt_core_balance_permille_pct(r.worst_core1_p99_permille),
        fmt_core_balance_permille_pct(r.worst_core1_max_permille)
    );
    let _ = writeln!(
        md,
        "- **Worst Imbalance:** P99 {} / MAX {}",
        fmt_core_balance_permille_pct(r.worst_imbalance_p99_permille),
        fmt_core_balance_permille_pct(r.worst_imbalance_max_permille)
    );
    let _ = writeln!(
        md,
        "- **Totals:** {} frames, {} starved peer, {} saturated (C0: {}, C1: {}), {} skewed",
        r.total_frames,
        r.total_starved_peer_frames,
        r.total_saturated_frames,
        r.total_saturated_core0_frames,
        r.total_saturated_core1_frames,
        r.total_skewed_frames
    );
    let _ = writeln!(
        md,
        "- **Policy Ceilings:** max_imbalance_p99_permille={} ({}), required_parallel_efficiency_permille={} ({}), max_starved_peer_frames={}, max_saturated_frames={}\n",
        r.ceilings.max_imbalance_p99_permille,
        fmt_core_balance_permille_pct(r.ceilings.max_imbalance_p99_permille),
        r.ceilings.required_parallel_efficiency_permille,
        fmt_core_balance_permille_pct(r.ceilings.required_parallel_efficiency_permille),
        r.ceilings.max_starved_peer_frames,
        r.ceilings.max_saturated_frames
    );

    let _ = writeln!(
        md,
        "| Target | Health | Eff (Win / Life) | Core0 (P50 / P99 / MAX) | Core1 (P50 / P99 / MAX) | Imbalance (P50 / P99 / MAX) | Sat (C0/C1) | Starved | Skewed | Status |"
    );
    let _ = writeln!(md, "|---|---|---|---|---|---|---|---|---|---|");
    for t in &r.targets {
        let st = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            md,
            "| `{}` | `{}` | {} / {} | {} / {} / {} | {} / {} / {} | {} / {} / {} | {}/{} | {} | {} | {} |",
            t.label,
            t.health.as_str(),
            fmt_core_balance_permille_pct(t.parallel_efficiency_permille),
            fmt_core_balance_permille_pct(t.lifetime_parallel_efficiency_permille),
            fmt_core_balance_permille_pct(t.core0_permille.p50),
            fmt_core_balance_permille_pct(t.core0_permille.p99),
            fmt_core_balance_permille_pct(t.core0_permille.max),
            fmt_core_balance_permille_pct(t.core1_permille.p50),
            fmt_core_balance_permille_pct(t.core1_permille.p99),
            fmt_core_balance_permille_pct(t.core1_permille.max),
            fmt_core_balance_permille_pct(t.imbalance_permille.p50),
            fmt_core_balance_permille_pct(t.imbalance_permille.p99),
            fmt_core_balance_permille_pct(t.imbalance_permille.max),
            t.window.saturated_core0_frames,
            t.window.saturated_core1_frames,
            t.window.starved_peer_frames,
            t.window.skewed_frames,
            st
        );
    }

    if !r.violations.is_empty() {
        let _ = writeln!(md, "\n## Violations\n");
        for v in &r.violations {
            let _ = writeln!(md, "- {v}");
        }
    }
    md
}

/// Fail-closed offline verifier for a [`McuCoreBalanceGateReport`] JSON byte slice.
pub fn verify_mcu_core_balance_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuCoreBalanceCeilings,
) -> Result<McuCoreBalanceGateVerifyReport, String> {
    validate_ceilings(ceilings)?;

    let raw: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("failed to parse core-balance gate receipt JSON: {e}"))?;
    reject_forbidden_min_keys(&raw, "")?;

    let report: McuCoreBalanceGateReport = serde_json::from_value(raw)
        .map_err(|e| format!("failed to decode McuCoreBalanceGateReport: {e}"))?;

    if report.format != MCU_CORE_BALANCE_GATE_FORMAT {
        return Err(format!(
            "unexpected receipt format `{}` (expected `{}`)",
            report.format, MCU_CORE_BALANCE_GATE_FORMAT
        ));
    }
    if report.version != MCU_CORE_BALANCE_GATE_VERSION {
        return Err(format!(
            "unexpected receipt version {} (expected {})",
            report.version, MCU_CORE_BALANCE_GATE_VERSION
        ));
    }
    if report.product.trim().is_empty() {
        return Err("receipt product must be non-empty".into());
    }
    if report.targets.is_empty() {
        return Err("receipt must contain at least one target".into());
    }
    if report.target_count != report.targets.len() {
        return Err(format!(
            "receipt target_count ({}) != targets.len() ({})",
            report.target_count,
            report.targets.len()
        ));
    }

    let mut worst_health = CoreBalanceHealthState::Balanced;
    let mut floor_eff = u64::MAX;
    let mut floor_life_eff = u64::MAX;
    let mut worst_c0_p99 = 0u64;
    let mut worst_c0_max = 0u64;
    let mut worst_c1_p99 = 0u64;
    let mut worst_c1_max = 0u64;
    let mut worst_imb_p99 = 0u64;
    let mut worst_imb_max = 0u64;
    let mut total_frames = 0u64;
    let mut total_sat0 = 0u64;
    let mut total_sat1 = 0u64;
    let mut total_sat = 0u64;
    let mut total_starved = 0u64;
    let mut total_skewed = 0u64;
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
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
        let check_viols = evaluate_row_violations(row, ceilings);
        policy_violations.extend(check_viols);

        if row.health > worst_health {
            worst_health = row.health;
        }
        floor_eff = floor_eff.min(row.parallel_efficiency_permille);
        floor_life_eff = floor_life_eff.min(row.lifetime_parallel_efficiency_permille);
        worst_c0_p99 = worst_c0_p99.max(row.core0_permille.p99);
        worst_c0_max = worst_c0_max.max(row.core0_permille.max);
        worst_c1_p99 = worst_c1_p99.max(row.core1_permille.p99);
        worst_c1_max = worst_c1_max.max(row.core1_permille.max);
        worst_imb_p99 = worst_imb_p99.max(row.imbalance_permille.p99);
        worst_imb_max = worst_imb_max.max(row.imbalance_permille.max);
        total_frames = total_frames.saturating_add(row.window.frames);
        total_sat0 = total_sat0.saturating_add(row.window.saturated_core0_frames);
        total_sat1 = total_sat1.saturating_add(row.window.saturated_core1_frames);
        total_sat = total_sat.saturating_add(row_total_saturated_frames(row));
        total_starved = total_starved.saturating_add(row.window.starved_peer_frames);
        total_skewed = total_skewed.saturating_add(row.window.skewed_frames);
    }

    if report.passed_targets != passed_targets || report.failed_targets != failed_targets {
        return Err(format!(
            "receipt passed/failed counts ({}/{}) do not match recomputed ({passed_targets}/{failed_targets})",
            report.passed_targets, report.failed_targets
        ));
    }
    if report.worst_health != worst_health
        || report.floor_parallel_efficiency_permille != floor_eff
        || report.floor_lifetime_parallel_efficiency_permille != floor_life_eff
        || report.worst_core0_p99_permille != worst_c0_p99
        || report.worst_core0_max_permille != worst_c0_max
        || report.worst_core1_p99_permille != worst_c1_p99
        || report.worst_core1_max_permille != worst_c1_max
        || report.worst_imbalance_p99_permille != worst_imb_p99
        || report.worst_imbalance_max_permille != worst_imb_max
        || report.total_frames != total_frames
        || report.total_saturated_core0_frames != total_sat0
        || report.total_saturated_core1_frames != total_sat1
        || report.total_saturated_frames != total_sat
        || report.total_starved_peer_frames != total_starved
        || report.total_skewed_frames != total_skewed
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
            "core-balance gate receipt failed: {}",
            report.violations.join("; ")
        ));
    }
    if !policy_violations.is_empty() {
        return Err(format!(
            "core-balance gate verifier rejected receipt under verifier ceilings: {}",
            policy_violations.join("; ")
        ));
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuCoreBalanceGateVerifyReport {
        format: MCU_CORE_BALANCE_GATE_VERIFY_FORMAT.into(),
        version: MCU_CORE_BALANCE_GATE_VERIFY_VERSION,
        product: report.product,
        pass: true,
        passed: true,
        verified: true,
        receipt_sha256,
        ceilings,
        target_count: report.target_count,
        worst_health,
        floor_parallel_efficiency_permille: floor_eff,
        floor_lifetime_parallel_efficiency_permille: floor_life_eff,
        worst_core0_p99_permille: worst_c0_p99,
        worst_core0_max_permille: worst_c0_max,
        worst_core1_p99_permille: worst_c1_p99,
        worst_core1_max_permille: worst_c1_max,
        worst_imbalance_p99_permille: worst_imb_p99,
        worst_imbalance_max_permille: worst_imb_max,
        total_frames,
        total_saturated_core0_frames: total_sat0,
        total_saturated_core1_frames: total_sat1,
        total_saturated_frames: total_sat,
        total_starved_peer_frames: total_starved,
        total_skewed_frames: total_skewed,
    })
}

/// Evaluates dual-core load balance & parallel efficiency telemetry JSON (`write_core_balance_json`
/// or multi-target array) into a deterministic receipt and Markdown summary.
#[node(
    id = "gaia.report.mcu-core-balance-gate",
    inputs(
        store,
        telemetry,
        product,
        max_imbalance_p99_permille,
        required_parallel_efficiency_permille,
        max_starved_peer_frames,
        max_saturated_frames,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_core_balance_gate(
    store: &str,
    telemetry: Artifact,
    product: &str,
    max_imbalance_p99_permille: i64,
    required_parallel_efficiency_permille: i64,
    max_starved_peer_frames: i64,
    max_saturated_frames: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NODE_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NODE_NAME, msg);

    if !(0..=1000).contains(&max_imbalance_p99_permille) {
        return Err(fail(
            "`max_imbalance_p99_permille` must be in 0..=1000".into(),
        ));
    }
    if !(0..=1000).contains(&required_parallel_efficiency_permille) {
        return Err(fail(
            "`required_parallel_efficiency_permille` must be in 0..=1000".into(),
        ));
    }
    if max_starved_peer_frames < 0 {
        return Err(fail("`max_starved_peer_frames` must be >= 0".into()));
    }
    if max_saturated_frames < 0 {
        return Err(fail("`max_saturated_frames` must be >= 0".into()));
    }
    let ceilings = McuCoreBalanceCeilings {
        max_imbalance_p99_permille: max_imbalance_p99_permille as u64,
        required_parallel_efficiency_permille: required_parallel_efficiency_permille as u64,
        max_starved_peer_frames: max_starved_peer_frames as u64,
        max_saturated_frames: max_saturated_frames as u64,
    };

    let in_obj = telemetry
        .object
        .object_ref()
        .ok_or_else(|| fail("`telemetry` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NODE_NAME, RECIPE_VERSION)
        .input("telemetry", in_obj.digest)
        .config("product", product.trim())
        .config(
            "max_imbalance_p99_permille",
            ceilings.max_imbalance_p99_permille.to_string(),
        )
        .config(
            "required_parallel_efficiency_permille",
            ceilings.required_parallel_efficiency_permille.to_string(),
        )
        .config(
            "max_starved_peer_frames",
            ceilings.max_starved_peer_frames.to_string(),
        )
        .config(
            "max_saturated_frames",
            ceilings.max_saturated_frames.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .finish();

    let made = Step::new(&store, cx, REPORT_NODE_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let in_file = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let raw = std::fs::read(&in_file)
                .map_err(|e| fail(format!("reading core-balance telemetry JSON: {e}")))?;
            let (report, md) =
                evaluate_mcu_core_balance_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "MCU core-balance gate failed for `{}`: {}",
                    report.product,
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            write_file_0644(&work.dir().join(REPORT_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), md.as_bytes()).map_err(fail)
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

/// Fail-closed verifier for `gaia.report.mcu-core-balance-gate` receipts.
#[node(
    id = "gaia.check.mcu-core-balance-gate",
    inputs(
        store,
        report,
        max_imbalance_p99_permille,
        required_parallel_efficiency_permille,
        max_starved_peer_frames,
        max_saturated_frames
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_core_balance_gate(
    store: &str,
    report: Artifact,
    max_imbalance_p99_permille: i64,
    required_parallel_efficiency_permille: i64,
    max_starved_peer_frames: i64,
    max_saturated_frames: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(VERIFY_NODE_NAME))?;
    let fail = |msg: String| StepError::body(VERIFY_NODE_NAME, msg);

    if !(0..=1000).contains(&max_imbalance_p99_permille) {
        return Err(fail(
            "`max_imbalance_p99_permille` must be in 0..=1000".into(),
        ));
    }
    if !(0..=1000).contains(&required_parallel_efficiency_permille) {
        return Err(fail(
            "`required_parallel_efficiency_permille` must be in 0..=1000".into(),
        ));
    }
    if max_starved_peer_frames < 0 {
        return Err(fail("`max_starved_peer_frames` must be >= 0".into()));
    }
    if max_saturated_frames < 0 {
        return Err(fail("`max_saturated_frames` must be >= 0".into()));
    }
    let ceilings = McuCoreBalanceCeilings {
        max_imbalance_p99_permille: max_imbalance_p99_permille as u64,
        required_parallel_efficiency_permille: required_parallel_efficiency_permille as u64,
        max_starved_peer_frames: max_starved_peer_frames as u64,
        max_saturated_frames: max_saturated_frames as u64,
    };

    let rc_obj = report
        .object
        .object_ref()
        .ok_or_else(|| fail("`report` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(VERIFY_NODE_NAME, RECIPE_VERSION)
        .input("report", rc_obj.digest)
        .config(
            "max_imbalance_p99_permille",
            ceilings.max_imbalance_p99_permille.to_string(),
        )
        .config(
            "required_parallel_efficiency_permille",
            ceilings.required_parallel_efficiency_permille.to_string(),
        )
        .config(
            "max_starved_peer_frames",
            ceilings.max_starved_peer_frames.to_string(),
        )
        .config(
            "max_saturated_frames",
            ceilings.max_saturated_frames.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, VERIFY_NODE_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let rc_file = resolve_artifact_file(&store.path(&rc_obj)).map_err(fail)?;
            let bytes = std::fs::read(&rc_file)
                .map_err(|e| fail(format!("reading {REPORT_FILE} receipt: {e}")))?;
            let verify = verify_mcu_core_balance_gate_bytes(&bytes, ceilings).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&verify)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            write_file_0644(&work.dir().join(VERIFY_FILE), &json).map_err(fail)
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("report"),
        object: made.outputs["report"].into(),
    })
}

fn resolve_artifact_file(p: &Path) -> Result<std::path::PathBuf, String> {
    if p.is_file() {
        return Ok(p.to_path_buf());
    }
    if p.is_dir() {
        let mut files = Vec::new();
        for ent in std::fs::read_dir(p).map_err(|e| format!("reading artifact directory: {e}"))? {
            let ent = ent.map_err(|e| format!("dir entry: {e}"))?;
            let ep = ent.path();
            if ep.is_file() {
                files.push(ep);
            }
        }
        files.sort();
        if files.len() == 1 {
            return Ok(files.remove(0));
        }
        return Err(format!(
            "artifact directory expected 1 file, found {}",
            files.len()
        ));
    }
    Err("artifact path does not exist".to_string())
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod 0644 {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_balanced_daedalus_json() -> Value {
        serde_json::json!({
            "health": "balanced",
            "window_samples": 120,
            "windows_completed": 3,
            "parallel_efficiency_permille": 960,
            "lifetime_parallel_efficiency_permille": 950,
            "last_core0_permille": 520,
            "last_core1_permille": 480,
            "last_imbalance_permille": 76,
            "last_parallel_efficiency_permille": 961,
            "window": {
                "frames": 120,
                "saturated_core0_frames": 0,
                "saturated_core1_frames": 0,
                "starved_peer_frames": 0,
                "skewed_frames": 0
            },
            "lifetime": {
                "frames": 360,
                "saturated_core0_frames": 0,
                "saturated_core1_frames": 0,
                "starved_peer_frames": 0,
                "skewed_frames": 0
            },
            "core0_permille": {
                "samples": 120,
                "avg": 510,
                "p50": 508,
                "p90": 535,
                "p99": 550,
                "max": 560,
                "lifetime_max": 580
            },
            "core1_permille": {
                "samples": 120,
                "avg": 490,
                "p50": 488,
                "p90": 515,
                "p99": 530,
                "max": 540,
                "lifetime_max": 560
            },
            "imbalance_permille": {
                "samples": 120,
                "avg": 42,
                "p50": 40,
                "p90": 72,
                "p99": 88,
                "max": 100,
                "lifetime_max": 120
            }
        })
    }

    fn default_ceilings() -> McuCoreBalanceCeilings {
        McuCoreBalanceCeilings {
            max_imbalance_p99_permille: 350,
            required_parallel_efficiency_permille: 750,
            max_starved_peer_frames: 0,
            max_saturated_frames: 0,
        }
    }

    #[test]
    fn evaluates_and_verifies_daedalus_core_balance_json_reproducibly() {
        let single_bytes =
            serde_json::to_vec(&sample_balanced_daedalus_json()).expect("serialize single");
        let (rep1, md1) =
            evaluate_mcu_core_balance_gate("demo-mcu", &single_bytes, default_ceilings())
                .expect("eval single");
        assert!(rep1.pass);
        assert_eq!(rep1.format, MCU_CORE_BALANCE_GATE_FORMAT);
        assert_eq!(rep1.version, 1);
        assert_eq!(rep1.target_count, 1);
        assert_eq!(rep1.worst_health, CoreBalanceHealthState::Balanced);
        assert_eq!(rep1.floor_parallel_efficiency_permille, 960);
        assert_eq!(rep1.worst_imbalance_p99_permille, 88);
        assert_eq!(rep1.total_starved_peer_frames, 0);
        assert_eq!(rep1.total_saturated_frames, 0);
        assert!(md1.contains("PASS"));
        assert!(md1.contains("96.0%"));
        assert!(md1.contains("8.8%"));

        // Verify emitted receipt has zero forbidden `min` keys and passes verifier.
        let rep_bytes = serde_json::to_vec_pretty(&rep1).expect("ser rep");
        let rep_val: Value = serde_json::from_slice(&rep_bytes).expect("val rep");
        reject_forbidden_min_keys(&rep_val, "").expect("report must omit min keys");
        let ver = verify_mcu_core_balance_gate_bytes(&rep_bytes, default_ceilings())
            .expect("verify single");
        assert!(ver.verified);
        assert_eq!(ver.format, MCU_CORE_BALANCE_GATE_VERIFY_FORMAT);
        assert_eq!(ver.floor_parallel_efficiency_permille, 960);
        assert_eq!(ver.worst_imbalance_p99_permille, 88);
        let ver_val = serde_json::to_value(&ver).expect("ver val");
        reject_forbidden_min_keys(&ver_val, "").expect("verify receipt must omit min keys");

        // Multi-target order independence.
        let mut t_a = sample_balanced_daedalus_json();
        t_a["label"] = serde_json::json!("node-a");
        let mut t_b = sample_balanced_daedalus_json();
        t_b["label"] = serde_json::json!("node-b");
        t_b["parallel_efficiency_permille"] = serde_json::json!(920);
        t_b["imbalance_permille"]["p99"] = serde_json::json!(140);
        t_b["imbalance_permille"]["max"] = serde_json::json!(160);
        t_b["imbalance_permille"]["lifetime_max"] = serde_json::json!(180);

        let ab = serde_json::to_vec(&serde_json::json!({ "targets": [t_a.clone(), t_b.clone()] }))
            .expect("ser ab");
        let ba = serde_json::to_vec(&serde_json::json!([t_b, t_a])).expect("ser ba");
        let (r_ab, m_ab) =
            evaluate_mcu_core_balance_gate("demo-mcu", &ab, default_ceilings()).expect("eval ab");
        let (r_ba, m_ba) =
            evaluate_mcu_core_balance_gate("demo-mcu", &ba, default_ceilings()).expect("eval ba");
        assert_eq!(r_ab, r_ba);
        assert_eq!(m_ab, m_ba);
        assert_eq!(r_ab.floor_parallel_efficiency_permille, 920);
        assert_eq!(r_ab.worst_imbalance_p99_permille, 140);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_core_balance_policy_violations() {
        // 1. Forbidden `min` key rejected anywhere in payload.
        let mut bad_min = sample_balanced_daedalus_json();
        bad_min["core0_permille"]["min"] = serde_json::json!(450);
        let err = evaluate_mcu_core_balance_gate(
            "demo",
            &serde_json::to_vec(&bad_min).expect("ser"),
            default_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Non-monotonic distribution window rejected.
        let mut bad_mono = sample_balanced_daedalus_json();
        bad_mono["core1_permille"]["p90"] = serde_json::json!(545);
        let err = evaluate_mcu_core_balance_gate(
            "demo",
            &serde_json::to_vec(&bad_mono).expect("ser"),
            default_ceilings(),
        )
        .expect_err("non-monotonic must fail");
        assert!(err.contains("not monotonic"), "{err}");

        // 3. Permille > 1000 rejected.
        let mut bad_pm = sample_balanced_daedalus_json();
        bad_pm["parallel_efficiency_permille"] = serde_json::json!(1001);
        let err = evaluate_mcu_core_balance_gate(
            "demo",
            &serde_json::to_vec(&bad_pm).expect("ser"),
            default_ceilings(),
        )
        .expect_err("permille > 1000 must fail");
        assert!(err.contains("exceeds 1000"), "{err}");

        // 4. Inconsistent health (`starved` with 0 starved_peer_frames) rejected.
        let mut bad_health = sample_balanced_daedalus_json();
        bad_health["health"] = serde_json::json!("starved");
        let err = evaluate_mcu_core_balance_gate(
            "demo",
            &serde_json::to_vec(&bad_health).expect("ser"),
            default_ceilings(),
        )
        .expect_err("inconsistent starved health must fail");
        assert!(err.contains("starved_peer_frames is 0"), "{err}");

        // 5. All 4 policy violations reported together cleanly.
        let mut bad_pol = sample_balanced_daedalus_json();
        bad_pol["health"] = serde_json::json!("saturated");
        bad_pol["parallel_efficiency_permille"] = serde_json::json!(700);
        bad_pol["lifetime_parallel_efficiency_permille"] = serde_json::json!(700);
        bad_pol["window"]["saturated_core0_frames"] = serde_json::json!(14);
        bad_pol["window"]["starved_peer_frames"] = serde_json::json!(30);
        bad_pol["window"]["skewed_frames"] = serde_json::json!(40);
        bad_pol["lifetime"]["saturated_core0_frames"] = serde_json::json!(14);
        bad_pol["lifetime"]["starved_peer_frames"] = serde_json::json!(30);
        bad_pol["lifetime"]["skewed_frames"] = serde_json::json!(40);
        bad_pol["imbalance_permille"]["p99"] = serde_json::json!(600);
        bad_pol["imbalance_permille"]["max"] = serde_json::json!(620);
        bad_pol["imbalance_permille"]["lifetime_max"] = serde_json::json!(620);

        let (rep, _) = evaluate_mcu_core_balance_gate(
            "demo",
            &serde_json::to_vec(&bad_pol).expect("ser"),
            default_ceilings(),
        )
        .expect("eval policy violation");
        assert!(!rep.pass);
        let joined = rep.violations.join(" | ");
        assert!(joined.contains("max_imbalance_p99_permille"), "{joined}");
        assert!(
            joined.contains("required_parallel_efficiency_permille"),
            "{joined}"
        );
        assert!(joined.contains("max_starved_peer_frames"), "{joined}");
        assert!(joined.contains("max_saturated_frames"), "{joined}");

        // 6. Verifier rejects failed receipt and also rejects tampered pass=true receipt.
        let failed_bytes = serde_json::to_vec(&rep).expect("ser");
        assert!(verify_mcu_core_balance_gate_bytes(&failed_bytes, default_ceilings()).is_err());
        let mut tampered = rep;
        tampered.pass = true;
        tampered.passed = true;
        tampered.verified = true;
        let tampered_bytes = serde_json::to_vec(&tampered).expect("ser");
        let err = verify_mcu_core_balance_gate_bytes(&tampered_bytes, default_ceilings())
            .expect_err("tampered receipt must fail");
        assert!(
            err.contains("contradict") || err.contains("do not match"),
            "{err}"
        );
    }
}
