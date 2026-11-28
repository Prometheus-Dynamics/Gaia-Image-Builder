//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU SRAM/PSRAM & Stack Memory Headroom Gate
//! (`gaia.report.mcu-memory-headroom-gate` + fail-closed `gaia.check.mcu-memory-headroom-gate`).
//!
//! Aligned directly with Daedalus `McuMemoryHeadroomMonitor` / `write_memory_headroom_json`:
//! ingests verbatim Daedalus single-object JSON as well as multi-target `{ "targets": [...] }` /
//! `[...]` snapshots containing `sram` (total/used/free/largest_free/util_permille/frag_permille
//! and `used_kb` monotonic `AVG/P50/P90/P99/MAX`), optional `psram` (`present: bool`, supporting
//! 0-PSRAM chips cleanly when `present: false` or omitted), per-core `stack` (`util_permille`,
//! `cores`, and `peak_bytes` monotonic `AVG/P50/P90/P99/MAX`), `oom_events`, `lifetime_oom_events`,
//! and `health` (`nominal | tight | critical | exhausted`).
//!
//! Enforces:
//! - `max_sram_util_permille` (`0..=1000`, `0` disables; checked against rolling window peak)
//! - `max_psram_util_permille` (`0..=1000`, `0` disables; checked when `psram.present`)
//! - `max_stack_util_permille` (`0..=1000`, `0` disables; checked against rolling window peak)
//! - `max_heap_frag_permille` (`0..=1000`, `0` disables; checked on SRAM and present PSRAM)
//! - `require_zero_oom_events` (when `true`, rejects any rolling or lifetime OOM event)
//! - Monotonic `P50 <= P90 <= P99 <= MAX`, `AVG <= MAX`, and `MAX <= lifetime_max` invariants
//!   across `sram.used_kb`, `psram.used_kb`, and `stack.peak_bytes`
//! - Exact heap byte/permille/fragmentation/PSRAM-presence and per-core stack consistency checks
//! - Fail-closed rejection of any forbidden `min` / `min_*` / `*_min` key anywhere in JSON

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::mcu_latency_gate::reject_forbidden_min_keys;
use crate::mcu_stage_profiler_gate::fmt_share_permille_pct;

const REPORT_NAME: &str = "gaia.report.mcu-memory-headroom-gate";
const CHECK_NAME: &str = "gaia.check.mcu-memory-headroom-gate";
const RECIPE_VERSION: u32 = 1;

/// Schema identifier for `memory-headroom-gate.json`.
pub const MCU_MEMORY_HEADROOM_GATE_FORMAT: &str = "gaia.mcu-memory-headroom-gate";
/// Schema version for `memory-headroom-gate.json`.
pub const MCU_MEMORY_HEADROOM_GATE_VERSION: u32 = 1;
/// Schema identifier for `memory-headroom-gate-verify.json`.
pub const MCU_MEMORY_HEADROOM_GATE_VERIFY_FORMAT: &str = "gaia.mcu-memory-headroom-gate-verify";
/// Schema version for `memory-headroom-gate-verify.json`.
pub const MCU_MEMORY_HEADROOM_GATE_VERIFY_VERSION: u32 = 1;

const REPORT_FILE: &str = "memory-headroom-gate.json";
const SUMMARY_FILE: &str = "memory-headroom-gate.md";
const VERIFY_FILE: &str = "memory-headroom-gate-verify.json";

/// Overall MCU memory headroom health classification matching Daedalus `MemoryHealth`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryHealthState {
    Nominal,
    Tight,
    Critical,
    Exhausted,
}

impl MemoryHealthState {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "nominal" => Ok(Self::Nominal),
            "tight" => Ok(Self::Tight),
            "critical" => Ok(Self::Critical),
            "exhausted" => Ok(Self::Exhausted),
            other => Err(format!(
                "invalid memory health `{other}` (expected nominal|tight|critical|exhausted)"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::Tight => "tight",
            Self::Critical => "critical",
            Self::Exhausted => "exhausted",
        }
    }
}

/// Monotonic `AVG / P50 / P90 / P99 / MAX` + `lifetime_max` usage distribution (strictly omitting
/// `min`). Units are KiB for SRAM/PSRAM and bytes for stack peak.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryUsageWindow {
    pub avg: u64,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
    pub lifetime_max: u64,
}

/// Validated heap region snapshot (internal SRAM or optional external PSRAM).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryHeapRegion {
    pub present: bool,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub largest_free_bytes: u64,
    pub util_permille: u64,
    pub window_max_util_permille: u64,
    pub frag_permille: u64,
    pub window_max_frag_permille: u64,
    pub used_kb: MemoryUsageWindow,
}

/// Validated per-core stack watermark snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryCoreStack {
    pub core: u64,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub util_permille: u64,
    pub lifetime_peak_bytes: u64,
}

/// Validated stack watermark aggregate across CPU cores.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryStackSummary {
    pub util_permille: u64,
    pub window_max_util_permille: u64,
    pub cores: Vec<MemoryCoreStack>,
    pub peak_bytes: MemoryUsageWindow,
}

/// Policy ceilings enforced by `gaia.report.mcu-memory-headroom-gate` and
/// `gaia.check.mcu-memory-headroom-gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuMemoryHeadroomCeilings {
    /// Hard ceiling on SRAM `window_max_util_permille` (`0..=1000`; `0` disables).
    pub max_sram_util_permille: u64,
    /// Hard ceiling on PSRAM `window_max_util_permille` when `psram.present` (`0..=1000`; `0` disables).
    pub max_psram_util_permille: u64,
    /// Hard ceiling on stack `window_max_util_permille` (`0..=1000`; `0` disables).
    pub max_stack_util_permille: u64,
    /// Hard ceiling on SRAM (and present PSRAM) `window_max_frag_permille` (`0..=1000`; `0` disables).
    pub max_heap_frag_permille: u64,
    /// When `true`, rejects any rolling or lifetime OOM event (`oom_events > 0 || lifetime_oom_events > 0`).
    pub require_zero_oom_events: bool,
}

/// Per-target evaluated memory headroom row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuMemoryHeadroomRow {
    pub label: String,
    pub health: MemoryHealthState,
    pub samples: u64,
    pub oom_events: u64,
    pub lifetime_oom_events: u64,
    pub sram: MemoryHeapRegion,
    pub psram: MemoryHeapRegion,
    pub stack: MemoryStackSummary,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Deterministic report emitted by `gaia.report.mcu-memory-headroom-gate` (`gaia.mcu-memory-headroom-gate` v1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuMemoryHeadroomGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub ceilings: McuMemoryHeadroomCeilings,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub psram_present_targets: usize,
    pub worst_health: MemoryHealthState,
    pub worst_sram_util_permille: u64,
    pub worst_psram_util_permille: u64,
    pub worst_stack_util_permille: u64,
    pub worst_heap_frag_permille: u64,
    pub total_oom_events: u64,
    pub total_lifetime_oom_events: u64,
    pub targets: Vec<McuMemoryHeadroomRow>,
    pub violations: Vec<String>,
}

/// Deterministic verification report emitted by `gaia.check.mcu-memory-headroom-gate`
/// (`gaia.mcu-memory-headroom-gate-verify` v1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuMemoryHeadroomGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub receipt_sha256: String,
    pub ceilings: McuMemoryHeadroomCeilings,
    pub target_count: usize,
    pub psram_present_targets: usize,
    pub worst_health: MemoryHealthState,
    pub worst_sram_util_permille: u64,
    pub worst_psram_util_permille: u64,
    pub worst_stack_util_permille: u64,
    pub worst_heap_frag_permille: u64,
    pub total_oom_events: u64,
    pub total_lifetime_oom_events: u64,
}

fn validate_ceilings(c: McuMemoryHeadroomCeilings) -> Result<(), String> {
    if c.max_sram_util_permille > 1000 {
        return Err(format!(
            "`max_sram_util_permille` ({}) must be in 0..=1000",
            c.max_sram_util_permille
        ));
    }
    if c.max_psram_util_permille > 1000 {
        return Err(format!(
            "`max_psram_util_permille` ({}) must be in 0..=1000",
            c.max_psram_util_permille
        ));
    }
    if c.max_stack_util_permille > 1000 {
        return Err(format!(
            "`max_stack_util_permille` ({}) must be in 0..=1000",
            c.max_stack_util_permille
        ));
    }
    if c.max_heap_frag_permille > 1000 {
        return Err(format!(
            "`max_heap_frag_permille` ({}) must be in 0..=1000",
            c.max_heap_frag_permille
        ));
    }
    Ok(())
}

/// Exact Daedalus 32-bit `permille_u32` formula (including the `>> 10` fast path for values
/// exceeding `u32::MAX / 1000`).
fn daedalus_permille_u32(part: u64, total: u64) -> Option<u64> {
    let part = u32::try_from(part).ok()?;
    let total = u32::try_from(total).ok()?;
    if total == 0 {
        return Some(0);
    }
    if part >= total {
        return Some(1000);
    }
    let val = if part <= (u32::MAX / 1000) {
        (part * 1000) / total
    } else {
        ((part >> 10) * 1000)
            .checked_div(total >> 10)
            .unwrap_or(1000)
    };
    Some(u64::from(val.min(1000)))
}

fn exact_permille_u64(part: u64, total: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    if part >= total {
        return 1000;
    }
    ((u128::from(part) * 1000) / u128::from(total)).min(1000) as u64
}

fn permille_matches(reported: u64, part: u64, total: u64) -> bool {
    let exact = exact_permille_u64(part, total);
    if reported == exact {
        return true;
    }
    if let Some(daed) = daedalus_permille_u32(part, total)
        && reported == daed
    {
        return true;
    }
    false
}

fn frag_permille_matches(reported: u64, total: u64, used: u64, largest_free: u64) -> bool {
    if total == 0 {
        return reported == 0;
    }
    let free = total.saturating_sub(used);
    if free == 0 {
        return reported == 0;
    }
    let lf = largest_free.min(free);
    permille_matches(reported, free - lf, free)
}

fn require_u64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx} missing required non-negative integer `{key}`"))
}

fn optional_u64(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    default: u64,
    ctx: &str,
) -> Result<u64, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer")),
    }
}

fn parse_usage_window(val: &Value, ctx: &str) -> Result<MemoryUsageWindow, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let avg = require_u64(obj, "avg", ctx)?;
    let p50 = require_u64(obj, "p50", ctx)?;
    let p90 = require_u64(obj, "p90", ctx)?;
    let p99 = require_u64(obj, "p99", ctx)?;
    let max = require_u64(obj, "max", ctx)?;
    let lifetime_max = optional_u64(obj, "lifetime_max", max, ctx)?;
    let win = MemoryUsageWindow {
        avg,
        p50,
        p90,
        p99,
        max,
        lifetime_max,
    };
    validate_usage_window_invariants(win, ctx)?;
    Ok(win)
}

fn validate_usage_window_invariants(w: MemoryUsageWindow, ctx: &str) -> Result<(), String> {
    if !(w.p50 <= w.p90 && w.p90 <= w.p99 && w.p99 <= w.max) {
        return Err(format!(
            "{ctx} percentiles not monotonic (p50={} p90={} p99={} max={})",
            w.p50, w.p90, w.p99, w.max
        ));
    }
    if w.avg > w.max {
        return Err(format!("{ctx}.avg ({}) exceeds max ({})", w.avg, w.max));
    }
    if w.max > w.lifetime_max {
        return Err(format!(
            "{ctx}.max ({}) exceeds lifetime_max ({})",
            w.max, w.lifetime_max
        ));
    }
    Ok(())
}

fn parse_heap_region(
    val: Option<&Value>,
    allow_absent: bool,
    ctx: &str,
) -> Result<MemoryHeapRegion, String> {
    let Some(val) = val.filter(|v| !v.is_null()) else {
        if allow_absent {
            return Ok(MemoryHeapRegion::default());
        }
        return Err(format!("{ctx} is required"));
    };
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let total_bytes = require_u64(obj, "total_bytes", ctx)?;
    let explicit_present = match obj.get("present") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_bool()
                .ok_or_else(|| format!("{ctx}.present must be a boolean"))?,
        ),
    };
    let present = explicit_present.unwrap_or(total_bytes > 0);
    if !allow_absent && !present {
        return Err(format!("{ctx} must be present with total_bytes > 0"));
    }
    if let Some(p) = explicit_present
        && p != (total_bytes > 0)
    {
        return Err(format!(
            "{ctx}.present ({p}) disagrees with total_bytes ({total_bytes})"
        ));
    }

    let used_bytes = require_u64(obj, "used_bytes", ctx)?;
    let free_bytes = optional_u64(
        obj,
        "free_bytes",
        total_bytes.saturating_sub(used_bytes),
        ctx,
    )?;
    let largest_free_bytes = require_u64(obj, "largest_free_bytes", ctx)?;
    let util_permille = require_u64(obj, "util_permille", ctx)?;
    let window_max_util_permille =
        optional_u64(obj, "window_max_util_permille", util_permille, ctx)?;
    let frag_permille = require_u64(obj, "frag_permille", ctx)?;
    let window_max_frag_permille =
        optional_u64(obj, "window_max_frag_permille", frag_permille, ctx)?;

    let used_kb = match obj.get("used_kb") {
        None | Some(Value::Null) if !present => MemoryUsageWindow::default(),
        None | Some(Value::Null) => {
            return Err(format!("{ctx} missing required object `used_kb`"));
        }
        Some(v) => parse_usage_window(v, &format!("{ctx}.used_kb"))?,
    };

    let region = MemoryHeapRegion {
        present,
        total_bytes,
        used_bytes,
        free_bytes,
        largest_free_bytes,
        util_permille,
        window_max_util_permille,
        frag_permille,
        window_max_frag_permille,
        used_kb,
    };
    validate_heap_region_invariants(&region, allow_absent, ctx)?;
    Ok(region)
}

fn validate_heap_region_invariants(
    r: &MemoryHeapRegion,
    allow_absent: bool,
    ctx: &str,
) -> Result<(), String> {
    if !allow_absent && !r.present {
        return Err(format!("{ctx} must be present with total_bytes > 0"));
    }
    if r.present != (r.total_bytes > 0) {
        return Err(format!(
            "{ctx}.present ({}) disagrees with total_bytes ({})",
            r.present, r.total_bytes
        ));
    }
    validate_usage_window_invariants(r.used_kb, &format!("{ctx}.used_kb"))?;
    if !r.present {
        if r.used_bytes != 0
            || r.free_bytes != 0
            || r.largest_free_bytes != 0
            || r.util_permille != 0
            || r.window_max_util_permille != 0
            || r.frag_permille != 0
            || r.window_max_frag_permille != 0
            || r.used_kb.max != 0
            || r.used_kb.lifetime_max != 0
        {
            return Err(format!(
                "{ctx} is marked absent (present=false) but has non-zero usage/fragmentation fields"
            ));
        }
        return Ok(());
    }
    if r.used_bytes > r.total_bytes {
        return Err(format!(
            "{ctx}.used_bytes ({}) exceeds total_bytes ({})",
            r.used_bytes, r.total_bytes
        ));
    }
    let expected_free = r.total_bytes - r.used_bytes;
    if r.free_bytes != expected_free {
        return Err(format!(
            "{ctx}.free_bytes ({}) does not equal total_bytes - used_bytes ({expected_free})",
            r.free_bytes
        ));
    }
    if r.largest_free_bytes > r.free_bytes {
        return Err(format!(
            "{ctx}.largest_free_bytes ({}) exceeds free_bytes ({})",
            r.largest_free_bytes, r.free_bytes
        ));
    }
    if r.util_permille > 1000 {
        return Err(format!(
            "{ctx}.util_permille ({}) exceeds 1000",
            r.util_permille
        ));
    }
    if !permille_matches(r.util_permille, r.used_bytes, r.total_bytes) {
        return Err(format!(
            "{ctx}.util_permille ({}) does not match {}/{}",
            r.util_permille, r.used_bytes, r.total_bytes
        ));
    }
    if r.window_max_util_permille > 1000 || r.window_max_util_permille < r.util_permille {
        return Err(format!(
            "{ctx}.window_max_util_permille ({}) must be in {}..=1000",
            r.window_max_util_permille, r.util_permille
        ));
    }
    if r.frag_permille > 1000 {
        return Err(format!(
            "{ctx}.frag_permille ({}) exceeds 1000",
            r.frag_permille
        ));
    }
    if !frag_permille_matches(
        r.frag_permille,
        r.total_bytes,
        r.used_bytes,
        r.largest_free_bytes,
    ) {
        return Err(format!(
            "{ctx}.frag_permille ({}) does not match free={} largest_free={}",
            r.frag_permille, r.free_bytes, r.largest_free_bytes
        ));
    }
    if r.window_max_frag_permille > 1000 || r.window_max_frag_permille < r.frag_permille {
        return Err(format!(
            "{ctx}.window_max_frag_permille ({}) must be in {}..=1000",
            r.window_max_frag_permille, r.frag_permille
        ));
    }
    Ok(())
}

fn parse_stack_summary(val: &Value, ctx: &str) -> Result<MemoryStackSummary, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let util_permille = require_u64(obj, "util_permille", ctx)?;
    let window_max_util_permille =
        optional_u64(obj, "window_max_util_permille", util_permille, ctx)?;
    let cores_arr = obj
        .get("cores")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{ctx} missing required array `cores`"))?;
    let mut cores = Vec::with_capacity(cores_arr.len());
    for (idx, cval) in cores_arr.iter().enumerate() {
        let cctx = format!("{ctx}.cores[{idx}]");
        let cobj = cval
            .as_object()
            .ok_or_else(|| format!("{cctx} must be a JSON object"))?;
        let core = optional_u64(cobj, "core", idx as u64, &cctx)?;
        let total_bytes = require_u64(cobj, "total_bytes", &cctx)?;
        let used_bytes = require_u64(cobj, "used_bytes", &cctx)?;
        let c_util = require_u64(cobj, "util_permille", &cctx)?;
        let lifetime_peak_bytes = optional_u64(cobj, "lifetime_peak_bytes", used_bytes, &cctx)?;
        cores.push(MemoryCoreStack {
            core,
            total_bytes,
            used_bytes,
            util_permille: c_util,
            lifetime_peak_bytes,
        });
    }
    let peak_bytes = parse_usage_window(
        obj.get("peak_bytes")
            .ok_or_else(|| format!("{ctx} missing required object `peak_bytes`"))?,
        &format!("{ctx}.peak_bytes"),
    )?;
    let stack = MemoryStackSummary {
        util_permille,
        window_max_util_permille,
        cores,
        peak_bytes,
    };
    validate_stack_summary_invariants(&stack, ctx)?;
    Ok(stack)
}

fn validate_stack_summary_invariants(s: &MemoryStackSummary, ctx: &str) -> Result<(), String> {
    validate_usage_window_invariants(s.peak_bytes, &format!("{ctx}.peak_bytes"))?;
    if s.cores.is_empty() {
        return Err(format!("{ctx}.cores must not be empty"));
    }
    let mut active_cores = 0usize;
    let mut max_core_util = 0u64;
    let mut seen_core_ids = BTreeSet::new();
    for (idx, c) in s.cores.iter().enumerate() {
        let cctx = format!("{ctx}.cores[{idx}]");
        if !seen_core_ids.insert(c.core) {
            return Err(format!("{ctx} contains duplicate core id {}", c.core));
        }
        if c.total_bytes == 0 {
            if c.used_bytes != 0 || c.util_permille != 0 || c.lifetime_peak_bytes != 0 {
                return Err(format!(
                    "{cctx} has total_bytes=0 but non-zero stack usage/util"
                ));
            }
            continue;
        }
        active_cores += 1;
        if c.used_bytes > c.total_bytes {
            return Err(format!(
                "{cctx}.used_bytes ({}) exceeds total_bytes ({})",
                c.used_bytes, c.total_bytes
            ));
        }
        if c.util_permille > 1000 || !permille_matches(c.util_permille, c.used_bytes, c.total_bytes)
        {
            return Err(format!(
                "{cctx}.util_permille ({}) does not match {}/{}",
                c.util_permille, c.used_bytes, c.total_bytes
            ));
        }
        if c.used_bytes > c.lifetime_peak_bytes {
            return Err(format!(
                "{cctx}.used_bytes ({}) exceeds lifetime_peak_bytes ({})",
                c.used_bytes, c.lifetime_peak_bytes
            ));
        }
        max_core_util = max_core_util.max(c.util_permille);
    }
    if active_cores == 0 {
        return Err(format!("{ctx}.cores must include at least one active core"));
    }
    if s.util_permille != max_core_util {
        return Err(format!(
            "{ctx}.util_permille ({}) does not match max per-core util ({max_core_util})",
            s.util_permille
        ));
    }
    if s.window_max_util_permille > 1000 || s.window_max_util_permille < s.util_permille {
        return Err(format!(
            "{ctx}.window_max_util_permille ({}) must be in {}..=1000",
            s.window_max_util_permille, s.util_permille
        ));
    }
    Ok(())
}

fn validate_row_invariants(row: &McuMemoryHeadroomRow, ctx: &str) -> Result<(), String> {
    if row.samples == 0 {
        return Err(format!("{ctx}.samples must be >= 1"));
    }
    if row.oom_events > row.lifetime_oom_events {
        return Err(format!(
            "{ctx}.oom_events ({}) exceeds lifetime_oom_events ({})",
            row.oom_events, row.lifetime_oom_events
        ));
    }
    if row.health == MemoryHealthState::Nominal && row.oom_events > 0 {
        return Err(format!(
            "{ctx}.health is `nominal` despite non-zero oom_events ({})",
            row.oom_events
        ));
    }
    validate_heap_region_invariants(&row.sram, false, &format!("{ctx}.sram"))?;
    validate_heap_region_invariants(&row.psram, true, &format!("{ctx}.psram"))?;
    validate_stack_summary_invariants(&row.stack, &format!("{ctx}.stack"))?;
    Ok(())
}

fn evaluate_row_violations(
    row: &McuMemoryHeadroomRow,
    ceilings: McuMemoryHeadroomCeilings,
) -> Vec<String> {
    let mut viols = Vec::new();
    let lbl = &row.label;
    if ceilings.max_sram_util_permille > 0
        && row.sram.window_max_util_permille > ceilings.max_sram_util_permille
    {
        viols.push(format!(
            "target `{lbl}` sram.window_max_util_permille ({}, {}) exceeds max_sram_util_permille ({}, {})",
            row.sram.window_max_util_permille,
            fmt_share_permille_pct(row.sram.window_max_util_permille),
            ceilings.max_sram_util_permille,
            fmt_share_permille_pct(ceilings.max_sram_util_permille)
        ));
    }
    if row.psram.present
        && ceilings.max_psram_util_permille > 0
        && row.psram.window_max_util_permille > ceilings.max_psram_util_permille
    {
        viols.push(format!(
            "target `{lbl}` psram.window_max_util_permille ({}, {}) exceeds max_psram_util_permille ({}, {})",
            row.psram.window_max_util_permille,
            fmt_share_permille_pct(row.psram.window_max_util_permille),
            ceilings.max_psram_util_permille,
            fmt_share_permille_pct(ceilings.max_psram_util_permille)
        ));
    }
    if ceilings.max_stack_util_permille > 0
        && row.stack.window_max_util_permille > ceilings.max_stack_util_permille
    {
        viols.push(format!(
            "target `{lbl}` stack.window_max_util_permille ({}, {}) exceeds max_stack_util_permille ({}, {})",
            row.stack.window_max_util_permille,
            fmt_share_permille_pct(row.stack.window_max_util_permille),
            ceilings.max_stack_util_permille,
            fmt_share_permille_pct(ceilings.max_stack_util_permille)
        ));
    }
    if ceilings.max_heap_frag_permille > 0 {
        if row.sram.window_max_frag_permille > ceilings.max_heap_frag_permille {
            viols.push(format!(
                "target `{lbl}` sram.window_max_frag_permille ({}, {}) exceeds max_heap_frag_permille ({}, {})",
                row.sram.window_max_frag_permille,
                fmt_share_permille_pct(row.sram.window_max_frag_permille),
                ceilings.max_heap_frag_permille,
                fmt_share_permille_pct(ceilings.max_heap_frag_permille)
            ));
        }
        if row.psram.present && row.psram.window_max_frag_permille > ceilings.max_heap_frag_permille
        {
            viols.push(format!(
                "target `{lbl}` psram.window_max_frag_permille ({}, {}) exceeds max_heap_frag_permille ({}, {})",
                row.psram.window_max_frag_permille,
                fmt_share_permille_pct(row.psram.window_max_frag_permille),
                ceilings.max_heap_frag_permille,
                fmt_share_permille_pct(ceilings.max_heap_frag_permille)
            ));
        }
    }
    if ceilings.require_zero_oom_events && (row.oom_events > 0 || row.lifetime_oom_events > 0) {
        viols.push(format!(
            "target `{lbl}` recorded OOM events (window={}, lifetime={}) while require_zero_oom_events=true",
            row.oom_events, row.lifetime_oom_events
        ));
    }
    if row.health == MemoryHealthState::Exhausted {
        viols.push(format!("target `{lbl}` health is `exhausted`"));
    }
    viols
}

/// Evaluates raw memory headroom telemetry JSON (accepting Daedalus's verbatim single-object
/// `write_memory_headroom_json` output as well as multi-target `{ "targets": [...] }` / `[...]`)
/// into a deterministic [`McuMemoryHeadroomGateReport`] and Markdown summary.
pub fn evaluate_mcu_memory_headroom_gate(
    product: &str,
    raw_json: &[u8],
    ceilings: McuMemoryHeadroomCeilings,
) -> Result<(McuMemoryHeadroomGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".to_string());
    }
    validate_ceilings(ceilings)?;

    let val: Value = serde_json::from_slice(raw_json)
        .map_err(|e| format!("parsing memory-headroom telemetry JSON: {e}"))?;
    reject_forbidden_min_keys(&val, "")?;

    let (raw_targets, single_obj_mode): (Vec<&Value>, bool) = match &val {
        Value::Array(arr) => (arr.iter().collect(), false),
        Value::Object(map) => {
            if let Some(t) = map.get("targets") {
                let arr = t
                    .as_array()
                    .ok_or_else(|| "`targets` must be a JSON array".to_string())?;
                (arr.iter().collect(), false)
            } else {
                (vec![&val], true)
            }
        }
        _ => {
            return Err(
                "memory-headroom telemetry JSON must be an object, array, or `{ \"targets\": [...] }`"
                    .to_string(),
            );
        }
    };
    if raw_targets.is_empty() {
        return Err("memory-headroom telemetry JSON contains zero targets".to_string());
    }

    let mut rows = Vec::with_capacity(raw_targets.len());
    let mut seen_labels = BTreeSet::new();

    for (idx, tval) in raw_targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        let obj = tval
            .as_object()
            .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
        let label = match obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => s.to_string(),
            None if single_obj_mode => "memory".to_string(),
            None => {
                return Err(format!("{ctx} missing required non-empty string `label`"));
            }
        };
        if !seen_labels.insert(label.clone()) {
            return Err(format!("duplicate target label `{label}`"));
        }

        let health_raw = obj
            .get("health")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx} missing required string `health`"))?;
        let health = MemoryHealthState::parse(health_raw)?;
        let samples = optional_u64(obj, "samples", 1, &ctx)?;
        let oom_events = require_u64(obj, "oom_events", &ctx)?;
        let lifetime_oom_events = optional_u64(obj, "lifetime_oom_events", oom_events, &ctx)?;

        let sram = parse_heap_region(obj.get("sram"), false, &format!("{ctx}.sram"))?;
        let psram = parse_heap_region(obj.get("psram"), true, &format!("{ctx}.psram"))?;
        let stack = parse_stack_summary(
            obj.get("stack")
                .ok_or_else(|| format!("{ctx} missing required object `stack`"))?,
            &format!("{ctx}.stack"),
        )?;

        let mut row = McuMemoryHeadroomRow {
            label,
            health,
            samples,
            oom_events,
            lifetime_oom_events,
            sram,
            psram,
            stack,
            passed: true,
            violations: Vec::new(),
        };
        validate_row_invariants(&row, &ctx)?;
        let viols = evaluate_row_violations(&row, ceilings);
        row.passed = viols.is_empty();
        row.violations = viols;
        rows.push(row);
    }

    rows.sort_by(|a, b| a.label.cmp(&b.label));

    let mut worst_health = MemoryHealthState::Nominal;
    let mut psram_present_targets = 0usize;
    let mut worst_sram_util_permille = 0u64;
    let mut worst_psram_util_permille = 0u64;
    let mut worst_stack_util_permille = 0u64;
    let mut worst_heap_frag_permille = 0u64;
    let mut total_oom_events = 0u64;
    let mut total_lifetime_oom_events = 0u64;
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut all_violations = Vec::new();

    for row in &rows {
        if row.health > worst_health {
            worst_health = row.health;
        }
        worst_sram_util_permille = worst_sram_util_permille.max(row.sram.window_max_util_permille);
        worst_heap_frag_permille = worst_heap_frag_permille.max(row.sram.window_max_frag_permille);
        if row.psram.present {
            psram_present_targets += 1;
            worst_psram_util_permille =
                worst_psram_util_permille.max(row.psram.window_max_util_permille);
            worst_heap_frag_permille =
                worst_heap_frag_permille.max(row.psram.window_max_frag_permille);
        }
        worst_stack_util_permille =
            worst_stack_util_permille.max(row.stack.window_max_util_permille);
        total_oom_events = total_oom_events.saturating_add(row.oom_events);
        total_lifetime_oom_events =
            total_lifetime_oom_events.saturating_add(row.lifetime_oom_events);
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            all_violations.extend(row.violations.iter().cloned());
        }
    }

    let pass = failed_targets == 0;
    let report = McuMemoryHeadroomGateReport {
        format: MCU_MEMORY_HEADROOM_GATE_FORMAT.to_string(),
        version: MCU_MEMORY_HEADROOM_GATE_VERSION,
        product: product.to_string(),
        pass,
        passed: pass,
        verified: pass,
        ceilings,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        psram_present_targets,
        worst_health,
        worst_sram_util_permille,
        worst_psram_util_permille,
        worst_stack_util_permille,
        worst_heap_frag_permille,
        total_oom_events,
        total_lifetime_oom_events,
        targets: rows,
        violations: all_violations,
    };
    let md = render_markdown(&report);
    Ok((report, md))
}

/// Rejects any forbidden `min` / `min_*` / `*_min` key anywhere in a memory-headroom JSON tree.
pub fn reject_memory_headroom_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)
}

/// Renders a deterministic Markdown summary for [`McuMemoryHeadroomGateReport`].
pub fn render_mcu_memory_headroom_gate_markdown(report: &McuMemoryHeadroomGateReport) -> String {
    render_markdown(report)
}

fn render_markdown(report: &McuMemoryHeadroomGateReport) -> String {
    let mut out = String::new();
    let status = if report.pass { "PASS" } else { "FAIL" };
    let psram_summary = if report.psram_present_targets > 0 {
        fmt_share_permille_pct(report.worst_psram_util_permille)
    } else {
        "none".to_string()
    };
    let _ = writeln!(
        out,
        "# MCU SRAM/PSRAM & Stack Memory Headroom Gate — `{}` ({status})",
        report.product
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- **Targets:** {}/{} passed ({} with PSRAM)",
        report.passed_targets, report.target_count, report.psram_present_targets
    );
    let _ = writeln!(
        out,
        "- **Worst Health:** `{}` | **Worst SRAM Util:** {} | **Worst PSRAM Util:** {} | **Worst Stack Util:** {} | **Worst Heap Frag:** {} | **OOM Events (win / life):** {} / {}",
        report.worst_health.as_str(),
        fmt_share_permille_pct(report.worst_sram_util_permille),
        psram_summary,
        fmt_share_permille_pct(report.worst_stack_util_permille),
        fmt_share_permille_pct(report.worst_heap_frag_permille),
        report.total_oom_events,
        report.total_lifetime_oom_events
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Health | SRAM Util / Frag (Max) | PSRAM Util / Frag (Max) | Stack Util (Max) | OOM (win / life) | Status |"
    );
    let _ = writeln!(out, "| --- | --- | --- | --- | --- | ---: | --- |");
    for row in &report.targets {
        let psram_cell = if row.psram.present {
            format!(
                "{} / {}",
                fmt_share_permille_pct(row.psram.window_max_util_permille),
                fmt_share_permille_pct(row.psram.window_max_frag_permille)
            )
        } else {
            "none (0-PSRAM)".to_string()
        };
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {} / {} | {} | {} | {} / {} | {} |",
            row.label,
            row.health.as_str(),
            fmt_share_permille_pct(row.sram.window_max_util_permille),
            fmt_share_permille_pct(row.sram.window_max_frag_permille),
            psram_cell,
            fmt_share_permille_pct(row.stack.window_max_util_permille),
            row.oom_events,
            row.lifetime_oom_events,
            if row.passed { "PASS" } else { "FAIL" }
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Metric | AVG | P50 | P90 | P99 | MAX | Lifetime MAX |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |"
    );
    for row in &report.targets {
        let _ = writeln!(
            out,
            "| `{}` | `sram.used_kb` | {} | {} | {} | {} | {} | {} |",
            row.label,
            row.sram.used_kb.avg,
            row.sram.used_kb.p50,
            row.sram.used_kb.p90,
            row.sram.used_kb.p99,
            row.sram.used_kb.max,
            row.sram.used_kb.lifetime_max
        );
        if row.psram.present {
            let _ = writeln!(
                out,
                "| `{}` | `psram.used_kb` | {} | {} | {} | {} | {} | {} |",
                row.label,
                row.psram.used_kb.avg,
                row.psram.used_kb.p50,
                row.psram.used_kb.p90,
                row.psram.used_kb.p99,
                row.psram.used_kb.max,
                row.psram.used_kb.lifetime_max
            );
        }
        let _ = writeln!(
            out,
            "| `{}` | `stack.peak_bytes` | {} | {} | {} | {} | {} | {} |",
            row.label,
            row.stack.peak_bytes.avg,
            row.stack.peak_bytes.p50,
            row.stack.peak_bytes.p90,
            row.stack.peak_bytes.p99,
            row.stack.peak_bytes.max,
            row.stack.peak_bytes.lifetime_max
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

/// Independently verifies a serialized `memory-headroom-gate.json` receipt fail-closed
/// against caller-supplied policy ceilings and all memory/monotonic/zero-`min` invariants.
pub fn verify_mcu_memory_headroom_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuMemoryHeadroomCeilings,
) -> Result<McuMemoryHeadroomGateVerifyReport, String> {
    validate_ceilings(ceilings)?;
    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing {REPORT_FILE} receipt JSON: {e}"))?;
    reject_forbidden_min_keys(&raw_val, "")?;

    let report: McuMemoryHeadroomGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("decoding {REPORT_FILE} receipt: {e}"))?;

    if report.format != MCU_MEMORY_HEADROOM_GATE_FORMAT {
        return Err(format!(
            "unexpected receipt format `{}`, expected `{MCU_MEMORY_HEADROOM_GATE_FORMAT}`",
            report.format
        ));
    }
    if report.version != MCU_MEMORY_HEADROOM_GATE_VERSION {
        return Err(format!(
            "unexpected receipt version {}, expected {MCU_MEMORY_HEADROOM_GATE_VERSION}",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("receipt `product` must not be empty".to_string());
    }
    if report.targets.is_empty() {
        return Err("receipt `targets` must not be empty".to_string());
    }
    if report.target_count != report.targets.len() {
        return Err(format!(
            "target_count ({}) does not match targets.len() ({})",
            report.target_count,
            report.targets.len()
        ));
    }
    if !(report.pass && report.passed && report.verified) {
        return Err(format!(
            "memory-headroom gate receipt is not passing: {}",
            report.violations.join("; ")
        ));
    }
    if !report.violations.is_empty() {
        return Err("passing receipt must have empty `violations`".to_string());
    }

    let mut prev_label: Option<&str> = None;
    let mut calc_health = MemoryHealthState::Nominal;
    let mut calc_psram_present = 0usize;
    let mut calc_sram_u = 0u64;
    let mut calc_psram_u = 0u64;
    let mut calc_stack_u = 0u64;
    let mut calc_frag = 0u64;
    let mut calc_oom = 0u64;
    let mut calc_life_oom = 0u64;
    let mut calc_passed = 0usize;

    for (idx, row) in report.targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        if row.label.trim().is_empty() {
            return Err(format!("{ctx}.label must not be empty"));
        }
        if let Some(prev) = prev_label
            && row.label.as_str() <= prev
        {
            return Err(format!(
                "targets must be strictly sorted by unique label (`{}` after `{prev}`)",
                row.label
            ));
        }
        prev_label = Some(row.label.as_str());

        validate_row_invariants(row, &ctx)?;
        let viols = evaluate_row_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "memory-headroom verification failed: {}",
                viols.join("; ")
            ));
        }
        if !row.passed || !row.violations.is_empty() {
            return Err(format!(
                "{ctx} (`{}`) is marked failed inside passing receipt",
                row.label
            ));
        }

        if row.health > calc_health {
            calc_health = row.health;
        }
        calc_sram_u = calc_sram_u.max(row.sram.window_max_util_permille);
        calc_frag = calc_frag.max(row.sram.window_max_frag_permille);
        if row.psram.present {
            calc_psram_present += 1;
            calc_psram_u = calc_psram_u.max(row.psram.window_max_util_permille);
            calc_frag = calc_frag.max(row.psram.window_max_frag_permille);
        }
        calc_stack_u = calc_stack_u.max(row.stack.window_max_util_permille);
        calc_oom = calc_oom.saturating_add(row.oom_events);
        calc_life_oom = calc_life_oom.saturating_add(row.lifetime_oom_events);
        calc_passed += 1;
    }

    if report.passed_targets != calc_passed || report.failed_targets != 0 {
        return Err(format!(
            "passed_targets/failed_targets ({}/{}) mismatch computed ({calc_passed}/0)",
            report.passed_targets, report.failed_targets
        ));
    }
    if report.psram_present_targets != calc_psram_present {
        return Err(format!(
            "psram_present_targets ({}) != computed ({calc_psram_present})",
            report.psram_present_targets
        ));
    }
    if report.worst_health != calc_health {
        return Err(format!(
            "worst_health (`{}`) != computed (`{}`)",
            report.worst_health.as_str(),
            calc_health.as_str()
        ));
    }
    if report.worst_sram_util_permille != calc_sram_u {
        return Err(format!(
            "worst_sram_util_permille ({}) != computed ({calc_sram_u})",
            report.worst_sram_util_permille
        ));
    }
    if report.worst_psram_util_permille != calc_psram_u {
        return Err(format!(
            "worst_psram_util_permille ({}) != computed ({calc_psram_u})",
            report.worst_psram_util_permille
        ));
    }
    if report.worst_stack_util_permille != calc_stack_u {
        return Err(format!(
            "worst_stack_util_permille ({}) != computed ({calc_stack_u})",
            report.worst_stack_util_permille
        ));
    }
    if report.worst_heap_frag_permille != calc_frag {
        return Err(format!(
            "worst_heap_frag_permille ({}) != computed ({calc_frag})",
            report.worst_heap_frag_permille
        ));
    }
    if report.total_oom_events != calc_oom {
        return Err(format!(
            "total_oom_events ({}) != computed ({calc_oom})",
            report.total_oom_events
        ));
    }
    if report.total_lifetime_oom_events != calc_life_oom {
        return Err(format!(
            "total_lifetime_oom_events ({}) != computed ({calc_life_oom})",
            report.total_lifetime_oom_events
        ));
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuMemoryHeadroomGateVerifyReport {
        format: MCU_MEMORY_HEADROOM_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_MEMORY_HEADROOM_GATE_VERIFY_VERSION,
        product: report.product,
        pass: true,
        passed: true,
        verified: true,
        receipt_sha256,
        ceilings,
        target_count: report.target_count,
        psram_present_targets: calc_psram_present,
        worst_health: calc_health,
        worst_sram_util_permille: calc_sram_u,
        worst_psram_util_permille: calc_psram_u,
        worst_stack_util_permille: calc_stack_u,
        worst_heap_frag_permille: calc_frag,
        total_oom_events: calc_oom,
        total_lifetime_oom_events: calc_life_oom,
    })
}

/// Evaluates SRAM/PSRAM/stack memory headroom telemetry JSON and emits deterministic
/// `memory-headroom-gate.json` (`gaia.mcu-memory-headroom-gate` v1) and `memory-headroom-gate.md`.
#[node(
    id = "gaia.report.mcu-memory-headroom-gate",
    inputs(
        store,
        memory_headroom_json,
        product,
        max_sram_util_permille,
        max_psram_util_permille,
        max_stack_util_permille,
        max_heap_frag_permille,
        require_zero_oom_events,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_memory_headroom_gate(
    store: &str,
    memory_headroom_json: Artifact,
    product: &str,
    max_sram_util_permille: i64,
    max_psram_util_permille: i64,
    max_stack_util_permille: i64,
    max_heap_frag_permille: i64,
    require_zero_oom_events: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    if !(0..=1000).contains(&max_sram_util_permille) {
        return Err(fail("`max_sram_util_permille` must be in 0..=1000".into()));
    }
    if !(0..=1000).contains(&max_psram_util_permille) {
        return Err(fail("`max_psram_util_permille` must be in 0..=1000".into()));
    }
    if !(0..=1000).contains(&max_stack_util_permille) {
        return Err(fail("`max_stack_util_permille` must be in 0..=1000".into()));
    }
    if !(0..=1000).contains(&max_heap_frag_permille) {
        return Err(fail("`max_heap_frag_permille` must be in 0..=1000".into()));
    }
    let ceilings = McuMemoryHeadroomCeilings {
        max_sram_util_permille: max_sram_util_permille as u64,
        max_psram_util_permille: max_psram_util_permille as u64,
        max_stack_util_permille: max_stack_util_permille as u64,
        max_heap_frag_permille: max_heap_frag_permille as u64,
        require_zero_oom_events,
    };

    let in_obj = memory_headroom_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`memory_headroom_json` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("memory_headroom_json", in_obj.digest)
        .config("product", product.trim())
        .config(
            "max_sram_util_permille",
            ceilings.max_sram_util_permille.to_string(),
        )
        .config(
            "max_psram_util_permille",
            ceilings.max_psram_util_permille.to_string(),
        )
        .config(
            "max_stack_util_permille",
            ceilings.max_stack_util_permille.to_string(),
        )
        .config(
            "max_heap_frag_permille",
            ceilings.max_heap_frag_permille.to_string(),
        )
        .config(
            "require_zero_oom_events",
            ceilings.require_zero_oom_events.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let in_file = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let raw = std::fs::read(&in_file)
                .map_err(|e| fail(format!("reading memory-headroom telemetry JSON: {e}")))?;
            let (report, md) =
                evaluate_mcu_memory_headroom_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "MCU memory-headroom gate failed for `{}`: {}",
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

/// Fail-closed offline verifier for `memory-headroom-gate.json` (`gaia.mcu-memory-headroom-gate` v1).
#[node(
    id = "gaia.check.mcu-memory-headroom-gate",
    inputs(
        store,
        receipt,
        max_sram_util_permille,
        max_psram_util_permille,
        max_stack_util_permille,
        max_heap_frag_permille,
        require_zero_oom_events
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_memory_headroom_gate(
    store: &str,
    receipt: Artifact,
    max_sram_util_permille: i64,
    max_psram_util_permille: i64,
    max_stack_util_permille: i64,
    max_heap_frag_permille: i64,
    require_zero_oom_events: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    if !(0..=1000).contains(&max_sram_util_permille) {
        return Err(fail("`max_sram_util_permille` must be in 0..=1000".into()));
    }
    if !(0..=1000).contains(&max_psram_util_permille) {
        return Err(fail("`max_psram_util_permille` must be in 0..=1000".into()));
    }
    if !(0..=1000).contains(&max_stack_util_permille) {
        return Err(fail("`max_stack_util_permille` must be in 0..=1000".into()));
    }
    if !(0..=1000).contains(&max_heap_frag_permille) {
        return Err(fail("`max_heap_frag_permille` must be in 0..=1000".into()));
    }
    let ceilings = McuMemoryHeadroomCeilings {
        max_sram_util_permille: max_sram_util_permille as u64,
        max_psram_util_permille: max_psram_util_permille as u64,
        max_stack_util_permille: max_stack_util_permille as u64,
        max_heap_frag_permille: max_heap_frag_permille as u64,
        require_zero_oom_events,
    };

    let rc_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", rc_obj.digest)
        .config(
            "max_sram_util_permille",
            ceilings.max_sram_util_permille.to_string(),
        )
        .config(
            "max_psram_util_permille",
            ceilings.max_psram_util_permille.to_string(),
        )
        .config(
            "max_stack_util_permille",
            ceilings.max_stack_util_permille.to_string(),
        )
        .config(
            "max_heap_frag_permille",
            ceilings.max_heap_frag_permille.to_string(),
        )
        .config(
            "require_zero_oom_events",
            ceilings.require_zero_oom_events.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let rc_file = resolve_artifact_file(&store.path(&rc_obj)).map_err(fail)?;
            let bytes = std::fs::read(&rc_file)
                .map_err(|e| fail(format!("reading {REPORT_FILE} receipt: {e}")))?;
            let verify = verify_mcu_memory_headroom_gate_bytes(&bytes, ceilings).map_err(fail)?;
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

    fn sample_daedalus_dual_core_psram_json() -> serde_json::Value {
        serde_json::json!({
            "health": "nominal",
            "samples": 120,
            "window_samples": 120,
            "windows_completed": 1,
            "oom_events": 0,
            "lifetime_oom_events": 0,
            "sram": {
                "total_bytes": 524288,
                "used_bytes": 262144,
                "free_bytes": 262144,
                "largest_free_bytes": 204800,
                "util_permille": 500,
                "window_max_util_permille": 540,
                "frag_permille": 218,
                "window_max_frag_permille": 250,
                "used_kb": {
                    "samples": 120,
                    "avg": 248,
                    "p50": 246,
                    "p90": 262,
                    "p99": 270,
                    "max": 276,
                    "lifetime_max": 280
                }
            },
            "psram": {
                "present": true,
                "total_bytes": 16777216,
                "used_bytes": 4194304,
                "free_bytes": 12582912,
                "largest_free_bytes": 10485760,
                "util_permille": 250,
                "window_max_util_permille": 280,
                "frag_permille": 166,
                "window_max_frag_permille": 190,
                "used_kb": {
                    "samples": 120,
                    "avg": 3950,
                    "p50": 3900,
                    "p90": 4120,
                    "p99": 4300,
                    "max": 4500,
                    "lifetime_max": 4600
                }
            },
            "stack": {
                "util_permille": 468,
                "window_max_util_permille": 500,
                "cores": [
                    {
                        "core": 0,
                        "total_bytes": 32768,
                        "used_bytes": 15360,
                        "util_permille": 468,
                        "lifetime_peak_bytes": 16384
                    },
                    {
                        "core": 1,
                        "total_bytes": 16384,
                        "used_bytes": 6144,
                        "util_permille": 375,
                        "lifetime_peak_bytes": 6656
                    }
                ],
                "peak_bytes": {
                    "samples": 120,
                    "avg": 14800,
                    "p50": 14500,
                    "p90": 15600,
                    "p99": 16000,
                    "max": 16384,
                    "lifetime_max": 16384
                }
            }
        })
    }

    fn sample_daedalus_zero_psram_single_core_json() -> serde_json::Value {
        serde_json::json!({
            "health": "nominal",
            "samples": 120,
            "window_samples": 120,
            "windows_completed": 1,
            "oom_events": 0,
            "lifetime_oom_events": 0,
            "sram": {
                "total_bytes": 524288,
                "used_bytes": 262144,
                "free_bytes": 262144,
                "largest_free_bytes": 229376,
                "util_permille": 500,
                "window_max_util_permille": 520,
                "frag_permille": 125,
                "window_max_frag_permille": 150,
                "used_kb": {
                    "samples": 120,
                    "avg": 250,
                    "p50": 248,
                    "p90": 260,
                    "p99": 264,
                    "max": 266,
                    "lifetime_max": 270
                }
            },
            "psram": {
                "present": false,
                "total_bytes": 0,
                "used_bytes": 0,
                "free_bytes": 0,
                "largest_free_bytes": 0,
                "util_permille": 0,
                "window_max_util_permille": 0,
                "frag_permille": 0,
                "window_max_frag_permille": 0,
                "used_kb": {
                    "samples": 120,
                    "avg": 0,
                    "p50": 0,
                    "p90": 0,
                    "p99": 0,
                    "max": 0,
                    "lifetime_max": 0
                }
            },
            "stack": {
                "util_permille": 437,
                "window_max_util_permille": 468,
                "cores": [
                    {
                        "core": 0,
                        "total_bytes": 16384,
                        "used_bytes": 7168,
                        "util_permille": 437,
                        "lifetime_peak_bytes": 7680
                    },
                    {
                        "core": 1,
                        "total_bytes": 0,
                        "used_bytes": 0,
                        "util_permille": 0,
                        "lifetime_peak_bytes": 0
                    }
                ],
                "peak_bytes": {
                    "samples": 120,
                    "avg": 6900,
                    "p50": 6800,
                    "p90": 7168,
                    "p99": 7400,
                    "max": 7680,
                    "lifetime_max": 7680
                }
            }
        })
    }

    fn default_ceilings() -> McuMemoryHeadroomCeilings {
        McuMemoryHeadroomCeilings {
            max_sram_util_permille: 850,
            max_psram_util_permille: 850,
            max_stack_util_permille: 800,
            max_heap_frag_permille: 350,
            require_zero_oom_events: true,
        }
    }

    #[test]
    fn evaluates_and_verifies_psram_and_zero_psram_daedalus_json_reproducibly() {
        let raw_psram =
            serde_json::to_vec_pretty(&sample_daedalus_dual_core_psram_json()).expect("ser");
        let (rep, md) =
            evaluate_mcu_memory_headroom_gate("mem-demo", &raw_psram, default_ceilings())
                .expect("eval psram");
        assert!(rep.pass && rep.passed && rep.verified);
        assert_eq!(rep.target_count, 1);
        assert_eq!(rep.psram_present_targets, 1);
        assert_eq!(rep.worst_health, MemoryHealthState::Nominal);
        assert_eq!(rep.worst_sram_util_permille, 540);
        assert_eq!(rep.worst_psram_util_permille, 280);
        assert_eq!(rep.worst_stack_util_permille, 500);
        assert_eq!(rep.worst_heap_frag_permille, 250);
        assert_eq!(rep.total_oom_events, 0);
        assert!(md.contains("54.0%"));
        assert!(md.contains("28.0%"));

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("ser rep");
        let rep_val: Value = serde_json::from_slice(&rep_bytes).expect("val");
        reject_forbidden_min_keys(&rep_val, "").expect("report has zero min keys");
        let ver = verify_mcu_memory_headroom_gate_bytes(&rep_bytes, default_ceilings())
            .expect("verify psram");
        assert!(ver.pass && ver.passed && ver.verified);
        assert_eq!(ver.psram_present_targets, 1);

        // 0-PSRAM single-core chip (verbatim Daedalus output) passes cleanly!
        let raw_zero =
            serde_json::to_vec_pretty(&sample_daedalus_zero_psram_single_core_json()).expect("ser");
        let (rep0, md0) =
            evaluate_mcu_memory_headroom_gate("mem-zero-psram", &raw_zero, default_ceilings())
                .expect("eval 0-psram");
        assert!(rep0.pass);
        assert_eq!(rep0.psram_present_targets, 0);
        assert_eq!(rep0.worst_psram_util_permille, 0);
        assert!(md0.contains("none (0-PSRAM)"));
        let rep0_bytes = serde_json::to_vec_pretty(&rep0).expect("ser rep0");
        let ver0 = verify_mcu_memory_headroom_gate_bytes(&rep0_bytes, default_ceilings())
            .expect("verify 0-psram");
        assert_eq!(ver0.psram_present_targets, 0);

        // Multi-target mixed fleet (one PSRAM target + one 0-PSRAM target) across two fresh stores.
        let mut t1 = sample_daedalus_dual_core_psram_json();
        t1["label"] = serde_json::json!("cam-node");
        let mut t2 = sample_daedalus_zero_psram_single_core_json();
        t2["label"] = serde_json::json!("aux-node");
        let multi = serde_json::to_vec_pretty(&serde_json::json!({ "targets": [t1, t2] }))
            .expect("ser multi");

        let tmp = tempfile::tempdir().expect("tmp");
        let multi_path = tmp.path().join("multi.json");
        std::fs::write(&multi_path, &multi).expect("write multi");
        let run = |name: &str| {
            let sdir = tmp.path().join(name);
            let store = Store::open(&sdir).expect("store");
            let obj = store.put_file(&multi_path).expect("put");
            let in_art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: obj.into(),
            };
            let sp = sdir.display().to_string();
            let (r, m) = report_mcu_memory_headroom_gate(
                &sp,
                in_art,
                "fleet-mem",
                850,
                850,
                800,
                350,
                true,
                true,
                &Ctx::new(),
            )
            .expect("report node");
            let v = check_mcu_memory_headroom_gate(
                &sp,
                r.clone(),
                850,
                850,
                800,
                350,
                true,
                &Ctx::new(),
            )
            .expect("check node");
            (
                std::fs::read(r.object.path_in(&store).expect("rp")).expect("read r"),
                std::fs::read(m.object.path_in(&store).expect("mp")).expect("read m"),
                std::fs::read(v.object.path_in(&store).expect("vp")).expect("read v"),
            )
        };
        let (ra, ma, va) = run("store-a");
        let (rb, mb, vb) = run("store-b");
        assert_eq!(ra, rb);
        assert_eq!(ma, mb);
        assert_eq!(va, vb);
        let parsed: McuMemoryHeadroomGateReport = serde_json::from_slice(&ra).expect("parse");
        assert_eq!(parsed.target_count, 2);
        assert_eq!(parsed.psram_present_targets, 1);
        assert_eq!(parsed.targets[0].label, "aux-node");
        assert_eq!(parsed.targets[1].label, "cam-node");
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_memory_policy_violations() {
        // 1. Forbidden min key anywhere in JSON.
        let mut with_min = sample_daedalus_dual_core_psram_json();
        with_min["sram"]["used_kb"]["min"] = serde_json::json!(200);
        let err = evaluate_mcu_memory_headroom_gate(
            "demo",
            &serde_json::to_vec(&with_min).expect("ser"),
            default_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Non-monotonic usage window.
        let mut bad_win = sample_daedalus_dual_core_psram_json();
        bad_win["stack"]["peak_bytes"]["p90"] = serde_json::json!(17000);
        let err = evaluate_mcu_memory_headroom_gate(
            "demo",
            &serde_json::to_vec(&bad_win).expect("ser"),
            default_ceilings(),
        )
        .expect_err("non-monotonic must fail");
        assert!(err.contains("not monotonic"), "{err}");

        // 3. Inconsistent psram.present vs total_bytes.
        let mut bad_psram = sample_daedalus_zero_psram_single_core_json();
        bad_psram["psram"]["present"] = serde_json::json!(true);
        let err = evaluate_mcu_memory_headroom_gate(
            "demo",
            &serde_json::to_vec(&bad_psram).expect("ser"),
            default_ceilings(),
        )
        .expect_err("mismatched present must fail");
        assert!(err.contains("disagrees with total_bytes"), "{err}");

        // 4. Policy violations (SRAM util, PSRAM util, stack util, heap frag, OOM, exhausted).
        let mut bad_pol = sample_daedalus_dual_core_psram_json();
        bad_pol["health"] = serde_json::json!("exhausted");
        bad_pol["oom_events"] = serde_json::json!(1);
        bad_pol["lifetime_oom_events"] = serde_json::json!(2);
        bad_pol["sram"]["window_max_util_permille"] = serde_json::json!(920);
        bad_pol["sram"]["window_max_frag_permille"] = serde_json::json!(450);
        bad_pol["psram"]["window_max_util_permille"] = serde_json::json!(900);
        bad_pol["stack"]["window_max_util_permille"] = serde_json::json!(880);
        let (rep, _) = evaluate_mcu_memory_headroom_gate(
            "demo",
            &serde_json::to_vec(&bad_pol).expect("ser"),
            default_ceilings(),
        )
        .expect("eval returns failing report");
        assert!(!rep.pass);
        assert_eq!(rep.failed_targets, 1);
        let joined = rep.violations.join("; ");
        assert!(joined.contains("sram.window_max_util_permille"), "{joined}");
        assert!(
            joined.contains("psram.window_max_util_permille"),
            "{joined}"
        );
        assert!(
            joined.contains("stack.window_max_util_permille"),
            "{joined}"
        );
        assert!(joined.contains("sram.window_max_frag_permille"), "{joined}");
        assert!(joined.contains("OOM events"), "{joined}");
        assert!(joined.contains("exhausted"), "{joined}");

        // 5. Verifier fails closed on tampered ceiling / receipt.
        let (ok_rep, _) = evaluate_mcu_memory_headroom_gate(
            "demo",
            &serde_json::to_vec(&sample_daedalus_dual_core_psram_json()).expect("ser"),
            default_ceilings(),
        )
        .expect("eval ok");
        let ok_bytes = serde_json::to_vec(&ok_rep).expect("ser");
        let tighter = McuMemoryHeadroomCeilings {
            max_sram_util_permille: 500,
            ..default_ceilings()
        };
        let err = verify_mcu_memory_headroom_gate_bytes(&ok_bytes, tighter)
            .expect_err("tighter verifier must fail");
        assert!(err.contains("sram.window_max_util_permille"), "{err}");
    }
}
