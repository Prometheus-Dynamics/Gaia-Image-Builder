//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU Concurrent DMA Bus Contention & Underrun Gate
//! (`gaia.report.mcu-dma-contention-gate` + fail-closed `gaia.check.mcu-dma-contention-gate`).
//!
//! Aligned directly with Daedalus `McuDmaBusContentionMonitor` / `write_dma_contention_json`:
//! ingests verbatim Daedalus single-object JSON as well as multi-target `{ "targets": [...] }`
//! and `[...]` arrays carrying:
//! - `health`: `"clear" | "contended" | "saturated" | "underrun"`
//! - `bus_budget_kib_per_s`, `dominant_channel`, `underruns`, `timeouts` (+ lifetime totals)
//! - Monotonic `AVG / P50 / P90 / P99 / MAX` + `lifetime_max` windows for `stall_us` and
//!   `bus_util_permille` (strictly omitting any `min` key)
//! - Per-channel `channels: [{ idx, name, window_kib / bytes, window_peak_stall_us / stall_us,
//!   lifetime_peak_stall_us, underruns, timeouts, lifetime_underruns, lifetime_timeouts }]`.
//!
//! Enforces `max_bus_util_p99_permille`, `max_stall_p99_us`, `max_stall_max_us`,
//! `require_zero_underruns`, `require_zero_timeouts`, monotonic windows, channel/health
//! invariants, and fail-closed rejection of any `min` / `min_*` / `*_min` key.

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

const REPORT_NODE_NAME: &str = "gaia.report.mcu-dma-contention-gate";
const VERIFY_NODE_NAME: &str = "gaia.check.mcu-dma-contention-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-dma-contention-gate.json";
const SUMMARY_FILE: &str = "mcu-dma-contention-gate.md";
const VERIFY_FILE: &str = "mcu-dma-contention-gate-verify.json";

/// Schema identifier of [`McuDmaContentionGateReport`].
pub const MCU_DMA_CONTENTION_GATE_FORMAT: &str = "gaia.mcu-dma-contention-gate";
/// Schema version of [`McuDmaContentionGateReport`].
pub const MCU_DMA_CONTENTION_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuDmaContentionGateVerifyReport`].
pub const MCU_DMA_CONTENTION_GATE_VERIFY_FORMAT: &str = "gaia.mcu-dma-contention-gate-verify";
/// Schema version of [`McuDmaContentionGateVerifyReport`].
pub const MCU_DMA_CONTENTION_GATE_VERIFY_VERSION: u32 = 1;

/// DMA bus contention health state matching Daedalus `DmaBusHealth`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DmaBusHealthState {
    Clear,
    Contended,
    Saturated,
    Underrun,
}

impl DmaBusHealthState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::Contended => "contended",
            Self::Saturated => "saturated",
            Self::Underrun => "underrun",
        }
    }

    fn parse(raw: &str, ctx: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "clear" => Ok(Self::Clear),
            "contended" => Ok(Self::Contended),
            "saturated" => Ok(Self::Saturated),
            "underrun" => Ok(Self::Underrun),
            other => Err(format!(
                "{ctx}.health `{other}` is unsupported (expected clear|contended|saturated|underrun)"
            )),
        }
    }
}

/// Rolling `AVG / P50 / P90 / P99 / MAX` + `lifetime_max` distribution summary, strictly
/// omitting `min`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DmaDistRow {
    pub samples: u64,
    pub avg: u64,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
    pub lifetime_max: u64,
}

/// Per-channel DMA transfer, stall, underrun, and timeout record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DmaChannelRow {
    pub idx: u64,
    pub name: String,
    pub window_kib: u64,
    pub window_peak_stall_us: u64,
    pub lifetime_peak_stall_us: u64,
    pub underruns: u64,
    pub timeouts: u64,
    pub lifetime_underruns: u64,
    pub lifetime_timeouts: u64,
}

/// Active policy thresholds enforced by `gaia.report.mcu-dma-contention-gate` and
/// `gaia.check.mcu-dma-contention-gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuDmaContentionCeilings {
    /// Ceiling on rolling `bus_util_permille.p99` (`0..=1000`, `0` disables).
    pub max_bus_util_p99_permille: u64,
    /// Ceiling on rolling `stall_us.p99` in microseconds (`0` disables).
    pub max_stall_p99_us: u64,
    /// Ceiling on rolling `stall_us.max` in microseconds (`0` disables).
    pub max_stall_max_us: u64,
    /// When `true`, rejects any rolling or lifetime DMA underrun.
    pub require_zero_underruns: bool,
    /// When `true`, rejects any rolling or lifetime DMA timeout.
    pub require_zero_timeouts: bool,
}

/// One validated target row inside [`McuDmaContentionGateReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuDmaContentionRow {
    pub label: String,
    pub health: DmaBusHealthState,
    pub bus_budget_kib_per_s: u64,
    pub window_samples: u64,
    pub windows_completed: u64,
    pub frames: u64,
    pub last_kib_per_s: u64,
    pub peak_kib_per_s: u64,
    pub lifetime_peak_kib_per_s: u64,
    pub last_util_permille: u64,
    pub peak_util_permille: u64,
    pub underruns: u64,
    pub timeouts: u64,
    pub lifetime_underruns: u64,
    pub lifetime_timeouts: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dominant_channel_idx: Option<u64>,
    pub dominant_channel: String,
    pub stall_us: DmaDistRow,
    pub bus_util_permille: DmaDistRow,
    pub channels: Vec<DmaChannelRow>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.report.mcu-dma-contention-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuDmaContentionGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub ceilings: McuDmaContentionCeilings,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_health: DmaBusHealthState,
    pub worst_bus_util_p99_permille: u64,
    pub worst_bus_util_max_permille: u64,
    pub worst_stall_p99_us: u64,
    pub worst_stall_max_us: u64,
    pub worst_peak_kib_per_s: u64,
    pub total_frames: u64,
    pub total_underruns: u64,
    pub total_timeouts: u64,
    pub total_lifetime_underruns: u64,
    pub total_lifetime_timeouts: u64,
    pub targets: Vec<McuDmaContentionRow>,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.check.mcu-dma-contention-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuDmaContentionGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub receipt_sha256: String,
    pub ceilings: McuDmaContentionCeilings,
    pub target_count: usize,
    pub worst_health: DmaBusHealthState,
    pub worst_bus_util_p99_permille: u64,
    pub worst_bus_util_max_permille: u64,
    pub worst_stall_p99_us: u64,
    pub worst_stall_max_us: u64,
    pub worst_peak_kib_per_s: u64,
    pub total_frames: u64,
    pub total_underruns: u64,
    pub total_timeouts: u64,
    pub total_lifetime_underruns: u64,
    pub total_lifetime_timeouts: u64,
}

/// Formats permille (`0..=1000`) as one-decimal percentage (`32.0%`).
pub fn fmt_dma_permille_pct(pm: u64) -> String {
    format!("{}.{}%", pm / 10, pm % 10)
}

/// Recursively rejects any `min`, `min_*`, or `*_min` key anywhere in a JSON tree.
pub fn reject_dma_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)
}

fn validate_ceilings(c: McuDmaContentionCeilings) -> Result<(), String> {
    if c.max_bus_util_p99_permille > 1000 {
        return Err(format!(
            "max_bus_util_p99_permille ({}) must be in 0..=1000",
            c.max_bus_util_p99_permille
        ));
    }
    if c.max_stall_p99_us > 0 && c.max_stall_max_us > 0 && c.max_stall_p99_us > c.max_stall_max_us {
        return Err(format!(
            "max_stall_p99_us ({}) exceeds max_stall_max_us ({})",
            c.max_stall_p99_us, c.max_stall_max_us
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
    max_cap: Option<u64>,
) -> Result<DmaDistRow, String> {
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
    let row = DmaDistRow {
        samples,
        avg,
        p50,
        p90,
        p99,
        max,
        lifetime_max,
    };
    validate_dist_invariants(row, &wctx, max_cap)?;
    Ok(row)
}

fn validate_dist_invariants(d: DmaDistRow, ctx: &str, max_cap: Option<u64>) -> Result<(), String> {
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
    if let Some(cap) = max_cap
        && (d.max > cap || d.lifetime_max > cap)
    {
        return Err(format!(
            "{ctx} values exceed {cap} (max={}, lifetime_max={})",
            d.max, d.lifetime_max
        ));
    }
    Ok(())
}

fn parse_channel_row(val: &Value, default_idx: usize, ctx: &str) -> Result<DmaChannelRow, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let idx = opt_u64(obj, "idx", default_idx as u64).map_err(|e| format!("{ctx}: {e}"))?;
    let name = obj
        .get("name")
        .or_else(|| obj.get("tag"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .ok_or_else(|| format!("{ctx} missing non-empty string `name`"))?;
    let window_kib = if obj.contains_key("window_kib") {
        req_u64(obj, "window_kib", ctx)?
    } else if obj.contains_key("bytes") {
        req_u64(obj, "bytes", ctx)? >> 10
    } else {
        0
    };
    let window_peak_stall_us = if obj.contains_key("window_peak_stall_us") {
        req_u64(obj, "window_peak_stall_us", ctx)?
    } else if obj.contains_key("stall_us") {
        req_u64(obj, "stall_us", ctx)?
    } else {
        0
    };
    let lifetime_peak_stall_us = opt_u64(obj, "lifetime_peak_stall_us", window_peak_stall_us)
        .map_err(|e| format!("{ctx}: {e}"))?;
    let underruns = opt_u64(obj, "underruns", 0).map_err(|e| format!("{ctx}: {e}"))?;
    let timeouts = opt_u64(obj, "timeouts", 0).map_err(|e| format!("{ctx}: {e}"))?;
    let lifetime_underruns =
        opt_u64(obj, "lifetime_underruns", underruns).map_err(|e| format!("{ctx}: {e}"))?;
    let lifetime_timeouts =
        opt_u64(obj, "lifetime_timeouts", timeouts).map_err(|e| format!("{ctx}: {e}"))?;

    let row = DmaChannelRow {
        idx,
        name,
        window_kib,
        window_peak_stall_us,
        lifetime_peak_stall_us,
        underruns,
        timeouts,
        lifetime_underruns,
        lifetime_timeouts,
    };
    validate_channel_invariants(&row, ctx)?;
    Ok(row)
}

fn validate_channel_invariants(ch: &DmaChannelRow, ctx: &str) -> Result<(), String> {
    if ch.name.trim().is_empty() {
        return Err(format!("{ctx}.name must be non-empty"));
    }
    if ch.window_peak_stall_us > ch.lifetime_peak_stall_us {
        return Err(format!(
            "{ctx}.window_peak_stall_us ({}) exceeds lifetime_peak_stall_us ({})",
            ch.window_peak_stall_us, ch.lifetime_peak_stall_us
        ));
    }
    if ch.underruns > ch.lifetime_underruns {
        return Err(format!(
            "{ctx}.underruns ({}) exceeds lifetime_underruns ({})",
            ch.underruns, ch.lifetime_underruns
        ));
    }
    if ch.timeouts > ch.lifetime_timeouts {
        return Err(format!(
            "{ctx}.timeouts ({}) exceeds lifetime_timeouts ({})",
            ch.timeouts, ch.lifetime_timeouts
        ));
    }
    Ok(())
}

fn parse_target_row(val: &Value, idx: usize) -> Result<McuDmaContentionRow, String> {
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
    let health = DmaBusHealthState::parse(health_raw, &ctx)?;

    let bus_budget_kib_per_s = req_u64(obj, "bus_budget_kib_per_s", &ctx)?;
    let stall_us = parse_dist_window(obj, "stall_us", &ctx, None)?;
    let bus_util_permille = parse_dist_window(obj, "bus_util_permille", &ctx, Some(1000))?;

    let frames = opt_u64(obj, "frames", stall_us.samples).map_err(|e| format!("{ctx}: {e}"))?;
    let window_samples =
        opt_u64(obj, "window_samples", frames).map_err(|e| format!("{ctx}: {e}"))?;
    let windows_completed =
        opt_u64(obj, "windows_completed", 0).map_err(|e| format!("{ctx}: {e}"))?;

    let last_kib_per_s = opt_u64(obj, "last_kib_per_s", 0).map_err(|e| format!("{ctx}: {e}"))?;
    let peak_kib_per_s =
        opt_u64(obj, "peak_kib_per_s", last_kib_per_s).map_err(|e| format!("{ctx}: {e}"))?;
    let lifetime_peak_kib_per_s = opt_u64(obj, "lifetime_peak_kib_per_s", peak_kib_per_s)
        .map_err(|e| format!("{ctx}: {e}"))?;

    let last_util_permille = opt_u64(obj, "last_util_permille", bus_util_permille.p50)
        .map_err(|e| format!("{ctx}: {e}"))?;
    let peak_util_permille = opt_u64(obj, "peak_util_permille", bus_util_permille.max)
        .map_err(|e| format!("{ctx}: {e}"))?;

    let underruns = req_u64(obj, "underruns", &ctx)?;
    let timeouts = req_u64(obj, "timeouts", &ctx)?;
    let lifetime_underruns =
        opt_u64(obj, "lifetime_underruns", underruns).map_err(|e| format!("{ctx}: {e}"))?;
    let lifetime_timeouts =
        opt_u64(obj, "lifetime_timeouts", timeouts).map_err(|e| format!("{ctx}: {e}"))?;

    let dominant_channel_idx = match obj.get("dominant_channel_idx") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| format!("{ctx}.dominant_channel_idx must be null or u64"))?,
        ),
    };
    let dominant_channel = match obj.get("dominant_channel") {
        None | Some(Value::Null) => String::new(),
        Some(v) => v
            .as_str()
            .ok_or_else(|| format!("{ctx}.dominant_channel must be a string"))?
            .trim()
            .to_string(),
    };

    let channels = match obj.get("channels") {
        None => Vec::new(),
        Some(v) => {
            let arr = v
                .as_array()
                .ok_or_else(|| format!("{ctx}.channels must be a JSON array"))?;
            let mut out = Vec::with_capacity(arr.len());
            for (cidx, cval) in arr.iter().enumerate() {
                out.push(parse_channel_row(
                    cval,
                    cidx,
                    &format!("{ctx}.channels[{cidx}]"),
                )?);
            }
            out
        }
    };

    let row = McuDmaContentionRow {
        label,
        health,
        bus_budget_kib_per_s,
        window_samples,
        windows_completed,
        frames,
        last_kib_per_s,
        peak_kib_per_s,
        lifetime_peak_kib_per_s,
        last_util_permille,
        peak_util_permille,
        underruns,
        timeouts,
        lifetime_underruns,
        lifetime_timeouts,
        dominant_channel_idx,
        dominant_channel,
        stall_us,
        bus_util_permille,
        channels,
        passed: false,
        violations: Vec::new(),
    };
    validate_row_invariants(&row, &ctx)?;
    Ok(row)
}

fn validate_row_invariants(row: &McuDmaContentionRow, ctx: &str) -> Result<(), String> {
    if row.label.trim().is_empty() {
        return Err(format!("{ctx}.label must be non-empty"));
    }
    if row.frames == 0 {
        return Err(format!(
            "{ctx}.frames must be > 0 (at least one DMA contention frame is required)"
        ));
    }
    if row.last_util_permille > 1000 || row.peak_util_permille > 1000 {
        return Err(format!(
            "{ctx} utilization permille exceeds 1000 (last={}, peak={})",
            row.last_util_permille, row.peak_util_permille
        ));
    }
    if row.peak_kib_per_s > row.lifetime_peak_kib_per_s {
        return Err(format!(
            "{ctx}.peak_kib_per_s ({}) exceeds lifetime_peak_kib_per_s ({})",
            row.peak_kib_per_s, row.lifetime_peak_kib_per_s
        ));
    }
    if row.underruns > row.lifetime_underruns {
        return Err(format!(
            "{ctx}.underruns ({}) exceeds lifetime_underruns ({})",
            row.underruns, row.lifetime_underruns
        ));
    }
    if row.timeouts > row.lifetime_timeouts {
        return Err(format!(
            "{ctx}.timeouts ({}) exceeds lifetime_timeouts ({})",
            row.timeouts, row.lifetime_timeouts
        ));
    }

    validate_dist_invariants(row.stall_us, &format!("{ctx}.stall_us"), None)?;
    validate_dist_invariants(
        row.bus_util_permille,
        &format!("{ctx}.bus_util_permille"),
        Some(1000),
    )?;

    if row.stall_us.samples != row.frames || row.bus_util_permille.samples != row.frames {
        return Err(format!(
            "{ctx} distribution sample counts (stall_us={}, bus_util_permille={}) must match frames ({})",
            row.stall_us.samples, row.bus_util_permille.samples, row.frames
        ));
    }

    let mut seen_names = BTreeSet::new();
    let mut sum_ch_ur = 0u64;
    let mut sum_ch_to = 0u64;
    for (cidx, ch) in row.channels.iter().enumerate() {
        let cctx = format!("{ctx}.channels[{cidx}]");
        validate_channel_invariants(ch, &cctx)?;
        if !seen_names.insert(ch.name.clone()) {
            return Err(format!(
                "{ctx} contains duplicate DMA channel `{}`",
                ch.name
            ));
        }
        if ch.window_peak_stall_us > row.stall_us.max {
            return Err(format!(
                "{cctx}.window_peak_stall_us ({}) exceeds aggregate stall_us.max ({})",
                ch.window_peak_stall_us, row.stall_us.max
            ));
        }
        sum_ch_ur = sum_ch_ur.saturating_add(ch.underruns);
        sum_ch_to = sum_ch_to.saturating_add(ch.timeouts);
    }
    if !row.channels.is_empty() {
        if sum_ch_ur > row.underruns {
            return Err(format!(
                "{ctx} sum of channel underruns ({sum_ch_ur}) exceeds target underruns ({})",
                row.underruns
            ));
        }
        if sum_ch_to > row.timeouts {
            return Err(format!(
                "{ctx} sum of channel timeouts ({sum_ch_to}) exceeds target timeouts ({})",
                row.timeouts
            ));
        }
    }

    if let Some(didx) = row.dominant_channel_idx
        && !row.channels.is_empty()
    {
        if (didx as usize) >= row.channels.len() {
            return Err(format!(
                "{ctx}.dominant_channel_idx ({didx}) out of range for {} channel(s)",
                row.channels.len()
            ));
        }
        if !row.dominant_channel.is_empty()
            && row.channels[didx as usize].name != row.dominant_channel
        {
            return Err(format!(
                "{ctx}.dominant_channel (`{}`) does not match channels[{didx}].name (`{}`)",
                row.dominant_channel, row.channels[didx as usize].name
            ));
        }
    }

    if row.health == DmaBusHealthState::Underrun && row.underruns == 0 && row.timeouts == 0 {
        return Err(format!(
            "{ctx}.health is `underrun` but underruns and timeouts are both 0"
        ));
    }
    Ok(())
}

fn evaluate_row_violations(
    row: &McuDmaContentionRow,
    ceilings: McuDmaContentionCeilings,
) -> Vec<String> {
    let mut viols = Vec::new();
    let lbl = &row.label;
    if ceilings.max_bus_util_p99_permille > 0
        && row.bus_util_permille.p99 > ceilings.max_bus_util_p99_permille
    {
        viols.push(format!(
            "target `{lbl}` bus_util_permille.p99 ({}, {}) exceeds max_bus_util_p99_permille ({}, {})",
            row.bus_util_permille.p99,
            fmt_dma_permille_pct(row.bus_util_permille.p99),
            ceilings.max_bus_util_p99_permille,
            fmt_dma_permille_pct(ceilings.max_bus_util_p99_permille)
        ));
    }
    if ceilings.max_stall_p99_us > 0 && row.stall_us.p99 > ceilings.max_stall_p99_us {
        viols.push(format!(
            "target `{lbl}` stall_us.p99 ({} us) exceeds max_stall_p99_us ({} us)",
            row.stall_us.p99, ceilings.max_stall_p99_us
        ));
    }
    if ceilings.max_stall_max_us > 0 && row.stall_us.max > ceilings.max_stall_max_us {
        viols.push(format!(
            "target `{lbl}` stall_us.max ({} us) exceeds max_stall_max_us ({} us)",
            row.stall_us.max, ceilings.max_stall_max_us
        ));
    }
    if ceilings.require_zero_underruns
        && (row.underruns > 0
            || row.lifetime_underruns > 0
            || row
                .channels
                .iter()
                .any(|c| c.underruns > 0 || c.lifetime_underruns > 0))
    {
        viols.push(format!(
            "target `{lbl}` recorded DMA underruns (window={}, lifetime={}) with require_zero_underruns=true",
            row.underruns, row.lifetime_underruns
        ));
    }
    if ceilings.require_zero_timeouts
        && (row.timeouts > 0
            || row.lifetime_timeouts > 0
            || row
                .channels
                .iter()
                .any(|c| c.timeouts > 0 || c.lifetime_timeouts > 0))
    {
        viols.push(format!(
            "target `{lbl}` recorded DMA timeouts (window={}, lifetime={}) with require_zero_timeouts=true",
            row.timeouts, row.lifetime_timeouts
        ));
    }
    viols
}

/// Evaluates raw MCU DMA bus contention JSON (accepting Daedalus's verbatim single-object
/// `write_dma_contention_json` output as well as multi-target `{ "targets": [...] }` / `[...]`)
/// into a deterministic [`McuDmaContentionGateReport`] and Markdown summary.
pub fn evaluate_mcu_dma_contention_gate(
    product: &str,
    telemetry_bytes: &[u8],
    ceilings: McuDmaContentionCeilings,
) -> Result<(McuDmaContentionGateReport, String), String> {
    if product.trim().is_empty() {
        return Err("product must be non-empty".into());
    }
    validate_ceilings(ceilings)?;

    let root: Value = serde_json::from_slice(telemetry_bytes)
        .map_err(|e| format!("failed to parse MCU DMA contention telemetry JSON: {e}"))?;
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
                "MCU DMA contention telemetry JSON must be an object or array of target objects"
                    .into(),
            );
        }
    };

    if raw_targets.is_empty() {
        return Err("MCU DMA contention telemetry JSON must contain at least one target".into());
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
    let mut worst_health = DmaBusHealthState::Clear;
    let mut worst_bus_util_p99_permille = 0u64;
    let mut worst_bus_util_max_permille = 0u64;
    let mut worst_stall_p99_us = 0u64;
    let mut worst_stall_max_us = 0u64;
    let mut worst_peak_kib_per_s = 0u64;
    let mut total_frames = 0u64;
    let mut total_underruns = 0u64;
    let mut total_timeouts = 0u64;
    let mut total_lifetime_underruns = 0u64;
    let mut total_lifetime_timeouts = 0u64;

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
        worst_bus_util_p99_permille = worst_bus_util_p99_permille.max(row.bus_util_permille.p99);
        worst_bus_util_max_permille = worst_bus_util_max_permille.max(row.bus_util_permille.max);
        worst_stall_p99_us = worst_stall_p99_us.max(row.stall_us.p99);
        worst_stall_max_us = worst_stall_max_us.max(row.stall_us.max);
        worst_peak_kib_per_s = worst_peak_kib_per_s.max(row.peak_kib_per_s);
        total_frames = total_frames.saturating_add(row.frames);
        total_underruns = total_underruns.saturating_add(row.underruns);
        total_timeouts = total_timeouts.saturating_add(row.timeouts);
        total_lifetime_underruns = total_lifetime_underruns.saturating_add(row.lifetime_underruns);
        total_lifetime_timeouts = total_lifetime_timeouts.saturating_add(row.lifetime_timeouts);
    }

    let pass = failed_targets == 0 && violations.is_empty();
    let report = McuDmaContentionGateReport {
        format: MCU_DMA_CONTENTION_GATE_FORMAT.into(),
        version: MCU_DMA_CONTENTION_GATE_VERSION,
        product: product.into(),
        pass,
        passed: pass,
        verified: pass,
        ceilings,
        target_count: targets.len(),
        passed_targets,
        failed_targets,
        worst_health,
        worst_bus_util_p99_permille,
        worst_bus_util_max_permille,
        worst_stall_p99_us,
        worst_stall_max_us,
        worst_peak_kib_per_s,
        total_frames,
        total_underruns,
        total_timeouts,
        total_lifetime_underruns,
        total_lifetime_timeouts,
        targets,
        violations,
    };

    let md = render_mcu_dma_contention_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic PR-ready Markdown summary for [`McuDmaContentionGateReport`].
pub fn render_mcu_dma_contention_gate_markdown(r: &McuDmaContentionGateReport) -> String {
    let mut md = String::new();
    let badge = if r.pass { "PASS" } else { "FAIL" };
    let _ = writeln!(md, "# MCU DMA Bus Contention & Underrun Gate — {badge}\n");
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
        "- **Worst Bus Util:** P99 {} / MAX {} (peak {} KiB/s)",
        fmt_dma_permille_pct(r.worst_bus_util_p99_permille),
        fmt_dma_permille_pct(r.worst_bus_util_max_permille),
        r.worst_peak_kib_per_s
    );
    let _ = writeln!(
        md,
        "- **Worst Stall:** P99 {} us / MAX {} us",
        r.worst_stall_p99_us, r.worst_stall_max_us
    );
    let _ = writeln!(
        md,
        "- **Fault Totals:** {} underruns ({} lifetime), {} timeouts ({} lifetime) across {} frames",
        r.total_underruns,
        r.total_lifetime_underruns,
        r.total_timeouts,
        r.total_lifetime_timeouts,
        r.total_frames
    );
    let _ = writeln!(
        md,
        "- **Policy Ceilings:** max_bus_util_p99_permille={} ({}), max_stall_p99_us={} us, max_stall_max_us={} us, require_zero_underruns={}, require_zero_timeouts={}\n",
        r.ceilings.max_bus_util_p99_permille,
        fmt_dma_permille_pct(r.ceilings.max_bus_util_p99_permille),
        r.ceilings.max_stall_p99_us,
        r.ceilings.max_stall_max_us,
        r.ceilings.require_zero_underruns,
        r.ceilings.require_zero_timeouts
    );

    let _ = writeln!(
        md,
        "| Target | Health | Budget (KiB/s) | Util (P50 / P99 / MAX) | Stall us (P50 / P99 / MAX) | Dominant | Underruns | Timeouts | Status |"
    );
    let _ = writeln!(md, "|---|---|---|---|---|---|---|---|---|");
    for t in &r.targets {
        let st = if t.passed { "PASS" } else { "FAIL" };
        let dom = if t.dominant_channel.is_empty() {
            "none"
        } else {
            &t.dominant_channel
        };
        let _ = writeln!(
            md,
            "| `{}` | `{}` | {} | {} / {} / {} | {} / {} / {} | `{}` | {} | {} | {} |",
            t.label,
            t.health.as_str(),
            t.bus_budget_kib_per_s,
            fmt_dma_permille_pct(t.bus_util_permille.p50),
            fmt_dma_permille_pct(t.bus_util_permille.p99),
            fmt_dma_permille_pct(t.bus_util_permille.max),
            t.stall_us.p50,
            t.stall_us.p99,
            t.stall_us.max,
            dom,
            t.underruns,
            t.timeouts,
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

/// Fail-closed offline verifier for a [`McuDmaContentionGateReport`] JSON byte slice.
pub fn verify_mcu_dma_contention_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuDmaContentionCeilings,
) -> Result<McuDmaContentionGateVerifyReport, String> {
    validate_ceilings(ceilings)?;

    let raw: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("failed to parse DMA contention gate receipt JSON: {e}"))?;
    reject_forbidden_min_keys(&raw, "")?;

    let report: McuDmaContentionGateReport = serde_json::from_value(raw)
        .map_err(|e| format!("failed to decode McuDmaContentionGateReport: {e}"))?;

    if report.format != MCU_DMA_CONTENTION_GATE_FORMAT {
        return Err(format!(
            "unexpected receipt format `{}` (expected `{}`)",
            report.format, MCU_DMA_CONTENTION_GATE_FORMAT
        ));
    }
    if report.version != MCU_DMA_CONTENTION_GATE_VERSION {
        return Err(format!(
            "unexpected receipt version {} (expected {})",
            report.version, MCU_DMA_CONTENTION_GATE_VERSION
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

    let mut worst_health = DmaBusHealthState::Clear;
    let mut worst_util_p99 = 0u64;
    let mut worst_util_max = 0u64;
    let mut worst_stall_p99 = 0u64;
    let mut worst_stall_max = 0u64;
    let mut worst_peak_kib = 0u64;
    let mut total_frames = 0u64;
    let mut total_ur = 0u64;
    let mut total_to = 0u64;
    let mut total_life_ur = 0u64;
    let mut total_life_to = 0u64;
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
        policy_violations.extend(evaluate_row_violations(row, ceilings));

        if row.health > worst_health {
            worst_health = row.health;
        }
        worst_util_p99 = worst_util_p99.max(row.bus_util_permille.p99);
        worst_util_max = worst_util_max.max(row.bus_util_permille.max);
        worst_stall_p99 = worst_stall_p99.max(row.stall_us.p99);
        worst_stall_max = worst_stall_max.max(row.stall_us.max);
        worst_peak_kib = worst_peak_kib.max(row.peak_kib_per_s);
        total_frames = total_frames.saturating_add(row.frames);
        total_ur = total_ur.saturating_add(row.underruns);
        total_to = total_to.saturating_add(row.timeouts);
        total_life_ur = total_life_ur.saturating_add(row.lifetime_underruns);
        total_life_to = total_life_to.saturating_add(row.lifetime_timeouts);
    }

    if report.passed_targets != passed_targets || report.failed_targets != failed_targets {
        return Err(format!(
            "receipt passed/failed counts ({}/{}) do not match recomputed ({passed_targets}/{failed_targets})",
            report.passed_targets, report.failed_targets
        ));
    }
    if report.worst_health != worst_health
        || report.worst_bus_util_p99_permille != worst_util_p99
        || report.worst_bus_util_max_permille != worst_util_max
        || report.worst_stall_p99_us != worst_stall_p99
        || report.worst_stall_max_us != worst_stall_max
        || report.worst_peak_kib_per_s != worst_peak_kib
        || report.total_frames != total_frames
        || report.total_underruns != total_ur
        || report.total_timeouts != total_to
        || report.total_lifetime_underruns != total_life_ur
        || report.total_lifetime_timeouts != total_life_to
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
            "DMA contention gate receipt failed: {}",
            report.violations.join("; ")
        ));
    }
    if !policy_violations.is_empty() {
        return Err(format!(
            "DMA contention gate verifier rejected receipt under verifier ceilings: {}",
            policy_violations.join("; ")
        ));
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuDmaContentionGateVerifyReport {
        format: MCU_DMA_CONTENTION_GATE_VERIFY_FORMAT.into(),
        version: MCU_DMA_CONTENTION_GATE_VERIFY_VERSION,
        product: report.product,
        pass: true,
        passed: true,
        verified: true,
        receipt_sha256,
        ceilings,
        target_count: report.target_count,
        worst_health,
        worst_bus_util_p99_permille: worst_util_p99,
        worst_bus_util_max_permille: worst_util_max,
        worst_stall_p99_us: worst_stall_p99,
        worst_stall_max_us: worst_stall_max,
        worst_peak_kib_per_s: worst_peak_kib,
        total_frames,
        total_underruns: total_ur,
        total_timeouts: total_to,
        total_lifetime_underruns: total_life_ur,
        total_lifetime_timeouts: total_life_to,
    })
}

/// Evaluates concurrent DMA bus contention telemetry JSON (`write_dma_contention_json`
/// or multi-target array) into a deterministic receipt and Markdown summary.
#[node(
    id = "gaia.report.mcu-dma-contention-gate",
    inputs(
        store,
        telemetry,
        product,
        max_bus_util_p99_permille,
        max_stall_p99_us,
        max_stall_max_us,
        require_zero_underruns,
        require_zero_timeouts,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_dma_contention_gate(
    store: &str,
    telemetry: Artifact,
    product: &str,
    max_bus_util_p99_permille: i64,
    max_stall_p99_us: i64,
    max_stall_max_us: i64,
    require_zero_underruns: bool,
    require_zero_timeouts: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NODE_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NODE_NAME, msg);

    if !(0..=1000).contains(&max_bus_util_p99_permille) {
        return Err(fail(
            "`max_bus_util_p99_permille` must be in 0..=1000".into(),
        ));
    }
    if max_stall_p99_us < 0 {
        return Err(fail("`max_stall_p99_us` must be >= 0".into()));
    }
    if max_stall_max_us < 0 {
        return Err(fail("`max_stall_max_us` must be >= 0".into()));
    }
    let ceilings = McuDmaContentionCeilings {
        max_bus_util_p99_permille: max_bus_util_p99_permille as u64,
        max_stall_p99_us: max_stall_p99_us as u64,
        max_stall_max_us: max_stall_max_us as u64,
        require_zero_underruns,
        require_zero_timeouts,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let in_obj = telemetry
        .object
        .object_ref()
        .ok_or_else(|| fail("`telemetry` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NODE_NAME, RECIPE_VERSION)
        .input("telemetry", in_obj.digest)
        .config("product", product.trim())
        .config(
            "max_bus_util_p99_permille",
            ceilings.max_bus_util_p99_permille.to_string(),
        )
        .config("max_stall_p99_us", ceilings.max_stall_p99_us.to_string())
        .config("max_stall_max_us", ceilings.max_stall_max_us.to_string())
        .config(
            "require_zero_underruns",
            ceilings.require_zero_underruns.to_string(),
        )
        .config(
            "require_zero_timeouts",
            ceilings.require_zero_timeouts.to_string(),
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
                .map_err(|e| fail(format!("reading DMA contention telemetry JSON: {e}")))?;
            let (report, md) =
                evaluate_mcu_dma_contention_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "MCU DMA contention gate failed for `{}`: {}",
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

/// Fail-closed verifier for `gaia.report.mcu-dma-contention-gate` receipts.
#[node(
    id = "gaia.check.mcu-dma-contention-gate",
    inputs(
        store,
        report,
        max_bus_util_p99_permille,
        max_stall_p99_us,
        max_stall_max_us,
        require_zero_underruns,
        require_zero_timeouts
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_dma_contention_gate(
    store: &str,
    report: Artifact,
    max_bus_util_p99_permille: i64,
    max_stall_p99_us: i64,
    max_stall_max_us: i64,
    require_zero_underruns: bool,
    require_zero_timeouts: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(VERIFY_NODE_NAME))?;
    let fail = |msg: String| StepError::body(VERIFY_NODE_NAME, msg);

    if !(0..=1000).contains(&max_bus_util_p99_permille) {
        return Err(fail(
            "`max_bus_util_p99_permille` must be in 0..=1000".into(),
        ));
    }
    if max_stall_p99_us < 0 {
        return Err(fail("`max_stall_p99_us` must be >= 0".into()));
    }
    if max_stall_max_us < 0 {
        return Err(fail("`max_stall_max_us` must be >= 0".into()));
    }
    let ceilings = McuDmaContentionCeilings {
        max_bus_util_p99_permille: max_bus_util_p99_permille as u64,
        max_stall_p99_us: max_stall_p99_us as u64,
        max_stall_max_us: max_stall_max_us as u64,
        require_zero_underruns,
        require_zero_timeouts,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let rc_obj = report
        .object
        .object_ref()
        .ok_or_else(|| fail("`report` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(VERIFY_NODE_NAME, RECIPE_VERSION)
        .input("report", rc_obj.digest)
        .config(
            "max_bus_util_p99_permille",
            ceilings.max_bus_util_p99_permille.to_string(),
        )
        .config("max_stall_p99_us", ceilings.max_stall_p99_us.to_string())
        .config("max_stall_max_us", ceilings.max_stall_max_us.to_string())
        .config(
            "require_zero_underruns",
            ceilings.require_zero_underruns.to_string(),
        )
        .config(
            "require_zero_timeouts",
            ceilings.require_zero_timeouts.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, VERIFY_NODE_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let rc_file = resolve_artifact_file(&store.path(&rc_obj)).map_err(fail)?;
            let bytes = std::fs::read(&rc_file)
                .map_err(|e| fail(format!("reading {REPORT_FILE} receipt: {e}")))?;
            let verify = verify_mcu_dma_contention_gate_bytes(&bytes, ceilings).map_err(fail)?;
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

    fn sample_clear_daedalus_json() -> Value {
        serde_json::json!({
            "health": "clear",
            "bus_budget_kib_per_s": 200000,
            "window_samples": 120,
            "windows_completed": 3,
            "frames": 120,
            "last_kib_per_s": 61438,
            "peak_kib_per_s": 64000,
            "lifetime_peak_kib_per_s": 68000,
            "last_util_permille": 307,
            "peak_util_permille": 320,
            "underruns": 0,
            "timeouts": 0,
            "lifetime_underruns": 0,
            "lifetime_timeouts": 0,
            "dominant_channel_idx": 0,
            "dominant_channel": "csi",
            "stall_us": {
                "samples": 120,
                "avg": 180,
                "p50": 160,
                "p90": 220,
                "p99": 260,
                "max": 300,
                "lifetime_max": 350
            },
            "bus_util_permille": {
                "samples": 120,
                "avg": 305,
                "p50": 307,
                "p90": 315,
                "p99": 320,
                "max": 320,
                "lifetime_max": 340
            },
            "channels": [
                {
                    "idx": 0,
                    "name": "csi",
                    "window_kib": 61440,
                    "window_peak_stall_us": 120,
                    "lifetime_peak_stall_us": 150,
                    "underruns": 0,
                    "timeouts": 0,
                    "lifetime_underruns": 0,
                    "lifetime_timeouts": 0
                },
                {
                    "idx": 1,
                    "name": "ppa",
                    "window_kib": 30720,
                    "window_peak_stall_us": 80,
                    "lifetime_peak_stall_us": 100,
                    "underruns": 0,
                    "timeouts": 0,
                    "lifetime_underruns": 0,
                    "lifetime_timeouts": 0
                },
                {
                    "idx": 2,
                    "name": "dsi",
                    "window_kib": 30720,
                    "window_peak_stall_us": 60,
                    "lifetime_peak_stall_us": 80,
                    "underruns": 0,
                    "timeouts": 0,
                    "lifetime_underruns": 0,
                    "lifetime_timeouts": 0
                },
                {
                    "idx": 3,
                    "name": "emac",
                    "window_kib": 7680,
                    "window_peak_stall_us": 40,
                    "lifetime_peak_stall_us": 60,
                    "underruns": 0,
                    "timeouts": 0,
                    "lifetime_underruns": 0,
                    "lifetime_timeouts": 0
                }
            ]
        })
    }

    fn default_ceilings() -> McuDmaContentionCeilings {
        McuDmaContentionCeilings {
            max_bus_util_p99_permille: 750,
            max_stall_p99_us: 2000,
            max_stall_max_us: 5000,
            require_zero_underruns: true,
            require_zero_timeouts: true,
        }
    }

    #[test]
    fn evaluates_and_verifies_daedalus_dma_contention_json_reproducibly() {
        let single_bytes =
            serde_json::to_vec(&sample_clear_daedalus_json()).expect("serialize single");
        let (rep1, md1) =
            evaluate_mcu_dma_contention_gate("demo-mcu", &single_bytes, default_ceilings())
                .expect("eval single");
        assert!(rep1.pass);
        assert_eq!(rep1.format, MCU_DMA_CONTENTION_GATE_FORMAT);
        assert_eq!(rep1.version, 1);
        assert_eq!(rep1.target_count, 1);
        assert_eq!(rep1.worst_health, DmaBusHealthState::Clear);
        assert_eq!(rep1.worst_bus_util_p99_permille, 320);
        assert_eq!(rep1.worst_stall_p99_us, 260);
        assert_eq!(rep1.worst_stall_max_us, 300);
        assert_eq!(rep1.total_underruns, 0);
        assert_eq!(rep1.total_timeouts, 0);
        assert!(md1.contains("PASS"));
        assert!(md1.contains("32.0%"));
        assert!(md1.contains("260 us"));

        let rep_bytes = serde_json::to_vec_pretty(&rep1).expect("ser rep");
        let rep_val: Value = serde_json::from_slice(&rep_bytes).expect("val rep");
        reject_forbidden_min_keys(&rep_val, "").expect("report must omit min keys");
        let ver = verify_mcu_dma_contention_gate_bytes(&rep_bytes, default_ceilings())
            .expect("verify single");
        assert!(ver.verified);
        assert_eq!(ver.format, MCU_DMA_CONTENTION_GATE_VERIFY_FORMAT);
        assert_eq!(ver.worst_bus_util_p99_permille, 320);
        assert_eq!(ver.worst_stall_p99_us, 260);
        assert_eq!(ver.worst_stall_max_us, 300);
        let ver_val = serde_json::to_value(&ver).expect("ver val");
        reject_forbidden_min_keys(&ver_val, "").expect("verify receipt must omit min keys");

        // Multi-target order independence.
        let mut t_a = sample_clear_daedalus_json();
        t_a["label"] = serde_json::json!("node-a");
        let mut t_b = sample_clear_daedalus_json();
        t_b["label"] = serde_json::json!("node-b");
        t_b["stall_us"]["p99"] = serde_json::json!(450);
        t_b["stall_us"]["max"] = serde_json::json!(600);
        t_b["stall_us"]["lifetime_max"] = serde_json::json!(700);
        t_b["bus_util_permille"]["p99"] = serde_json::json!(480);
        t_b["bus_util_permille"]["max"] = serde_json::json!(500);
        t_b["bus_util_permille"]["lifetime_max"] = serde_json::json!(520);

        let ab = serde_json::to_vec(&serde_json::json!({ "targets": [t_a.clone(), t_b.clone()] }))
            .expect("ser ab");
        let ba = serde_json::to_vec(&serde_json::json!([t_b, t_a])).expect("ser ba");
        let (r_ab, m_ab) =
            evaluate_mcu_dma_contention_gate("demo-mcu", &ab, default_ceilings()).expect("eval ab");
        let (r_ba, m_ba) =
            evaluate_mcu_dma_contention_gate("demo-mcu", &ba, default_ceilings()).expect("eval ba");
        assert_eq!(r_ab, r_ba);
        assert_eq!(m_ab, m_ba);
        assert_eq!(r_ab.worst_bus_util_p99_permille, 480);
        assert_eq!(r_ab.worst_stall_p99_us, 450);
        assert_eq!(r_ab.worst_stall_max_us, 600);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_dma_policy_violations() {
        // 1. Forbidden `min` key rejected anywhere in payload.
        let mut bad_min = sample_clear_daedalus_json();
        bad_min["stall_us"]["min_us"] = serde_json::json!(10);
        let err = evaluate_mcu_dma_contention_gate(
            "demo",
            &serde_json::to_vec(&bad_min).expect("ser"),
            default_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Non-monotonic distribution window rejected.
        let mut bad_mono = sample_clear_daedalus_json();
        bad_mono["stall_us"]["p90"] = serde_json::json!(290);
        let err = evaluate_mcu_dma_contention_gate(
            "demo",
            &serde_json::to_vec(&bad_mono).expect("ser"),
            default_ceilings(),
        )
        .expect_err("non-monotonic must fail");
        assert!(err.contains("not monotonic"), "{err}");

        // 3. Channel peak stall exceeding aggregate stall_us.max rejected.
        let mut bad_ch = sample_clear_daedalus_json();
        bad_ch["channels"][0]["window_peak_stall_us"] = serde_json::json!(500);
        bad_ch["channels"][0]["lifetime_peak_stall_us"] = serde_json::json!(500);
        let err = evaluate_mcu_dma_contention_gate(
            "demo",
            &serde_json::to_vec(&bad_ch).expect("ser"),
            default_ceilings(),
        )
        .expect_err("channel stall > aggregate must fail");
        assert!(err.contains("exceeds aggregate stall_us.max"), "{err}");

        // 4. All 5 policy violations reported together cleanly.
        let mut bad_pol = sample_clear_daedalus_json();
        bad_pol["health"] = serde_json::json!("underrun");
        bad_pol["underruns"] = serde_json::json!(2);
        bad_pol["timeouts"] = serde_json::json!(1);
        bad_pol["lifetime_underruns"] = serde_json::json!(2);
        bad_pol["lifetime_timeouts"] = serde_json::json!(1);
        bad_pol["channels"][3]["underruns"] = serde_json::json!(2);
        bad_pol["channels"][3]["lifetime_underruns"] = serde_json::json!(2);
        bad_pol["channels"][3]["timeouts"] = serde_json::json!(1);
        bad_pol["channels"][3]["lifetime_timeouts"] = serde_json::json!(1);
        bad_pol["bus_util_permille"]["p99"] = serde_json::json!(920);
        bad_pol["bus_util_permille"]["max"] = serde_json::json!(960);
        bad_pol["bus_util_permille"]["lifetime_max"] = serde_json::json!(960);
        bad_pol["stall_us"]["p99"] = serde_json::json!(3200);
        bad_pol["stall_us"]["max"] = serde_json::json!(6400);
        bad_pol["stall_us"]["lifetime_max"] = serde_json::json!(6400);

        let (rep, _) = evaluate_mcu_dma_contention_gate(
            "demo",
            &serde_json::to_vec(&bad_pol).expect("ser"),
            default_ceilings(),
        )
        .expect("eval policy violation");
        assert!(!rep.pass);
        let joined = rep.violations.join(" | ");
        assert!(joined.contains("max_bus_util_p99_permille"), "{joined}");
        assert!(joined.contains("max_stall_p99_us"), "{joined}");
        assert!(joined.contains("max_stall_max_us"), "{joined}");
        assert!(joined.contains("require_zero_underruns"), "{joined}");
        assert!(joined.contains("require_zero_timeouts"), "{joined}");

        // 5. Verifier rejects failed receipt and tampered pass=true receipt.
        let failed_bytes = serde_json::to_vec(&rep).expect("ser");
        assert!(verify_mcu_dma_contention_gate_bytes(&failed_bytes, default_ceilings()).is_err());
        let mut tampered = rep;
        tampered.pass = true;
        tampered.passed = true;
        tampered.verified = true;
        let tampered_bytes = serde_json::to_vec(&tampered).expect("ser");
        let err = verify_mcu_dma_contention_gate_bytes(&tampered_bytes, default_ceilings())
            .expect_err("tampered receipt must fail");
        assert!(
            err.contains("contradict") || err.contains("do not match"),
            "{err}"
        );
    }
}
