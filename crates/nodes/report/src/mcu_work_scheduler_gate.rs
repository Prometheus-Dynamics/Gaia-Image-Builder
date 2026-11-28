//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU Anti-Collision Periodic Work Scheduler Gate
//! (`gaia.report.mcu-work-scheduler-gate` + fail-closed `gaia.check.mcu-work-scheduler-gate`).
//!
//! Aligned directly with Daedalus `McuFrameWorkScheduler` / `write_work_scheduler_json`:
//! ingests verbatim Daedalus single-object JSON as well as multi-target `{ "targets": [...] }`
//! and `[...]` arrays carrying:
//! - `health`: `"balanced" | "deferred" | "starvation_override" | "overloaded"` (optional)
//! - `frames_planned`, `heavy_collisions_avoided` (or `heavy_collisions_prevented`),
//!   `total_deadline_overrides` (or `deadline_overrides`), `total_grants` (or `jobs_granted`),
//!   `total_deferrals` (or `jobs_deferred`)
//! - Monotonic `AVG / P50 / P90 / P99 / MAX` (+ `lifetime_max`) windows for `headroom_us` and
//!   `defer_age_frames` (or `deferral_age_frames`)
//! - Per-job `jobs: [{ id?, tag/name, cadence_frames, max_defer_frames, priority, ewma_cost_us,
//!   last_actual_us?, max_actual_us?, grants/runs, deferrals, deadline_overrides, max_defer_age? }]`
//!
//! Enforces `max_deadline_overrides`, `max_deferral_p99_frames`, `max_deferral_max_frames`,
//! `max_job_ewma_cost_us`, monotonic distribution windows, exact count & per-job invariants,
//! and fail-closed rejection of any `min` / `min_*` / `*_min` key.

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

const REPORT_NODE_NAME: &str = "gaia.report.mcu-work-scheduler-gate";
const VERIFY_NODE_NAME: &str = "gaia.check.mcu-work-scheduler-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-work-scheduler-gate.json";
const SUMMARY_FILE: &str = "mcu-work-scheduler-gate.md";
const VERIFY_FILE: &str = "mcu-work-scheduler-gate-verify.json";

/// Schema identifier of [`McuWorkSchedulerGateReport`].
pub const MCU_WORK_SCHEDULER_GATE_FORMAT: &str = "gaia.mcu-work-scheduler-gate";
/// Schema version of [`McuWorkSchedulerGateReport`].
pub const MCU_WORK_SCHEDULER_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuWorkSchedulerGateVerifyReport`].
pub const MCU_WORK_SCHEDULER_GATE_VERIFY_FORMAT: &str = "gaia.mcu-work-scheduler-gate-verify";
/// Schema version of [`McuWorkSchedulerGateVerifyReport`].
pub const MCU_WORK_SCHEDULER_GATE_VERIFY_VERSION: u32 = 1;

/// Non-latching health classification matching Daedalus `WorkSchedulerHealth`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkSchedulerHealth {
    Balanced,
    Deferred,
    StarvationOverride,
    Overloaded,
}

impl WorkSchedulerHealth {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Deferred => "deferred",
            Self::StarvationOverride => "starvation_override",
            Self::Overloaded => "overloaded",
        }
    }

    fn parse(raw: &str, ctx: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "balanced" => Ok(Self::Balanced),
            "deferred" => Ok(Self::Deferred),
            "starvation_override" => Ok(Self::StarvationOverride),
            "overloaded" => Ok(Self::Overloaded),
            other => Err(format!(
                "{ctx} health `{other}` is unsupported (expected balanced|deferred|starvation_override|overloaded)"
            )),
        }
    }
}

/// Rolling `AVG / P50 / P90 / P99 / MAX` + `lifetime_max` distribution window (strictly omitting `min`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkDistWindow {
    pub samples: u64,
    pub avg: u64,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
    pub lifetime_max: u64,
}

/// One validated periodic job row inside [`McuWorkSchedulerRow`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkJobRow {
    pub id: u8,
    pub tag: String,
    pub cadence_frames: u64,
    pub max_defer_frames: u64,
    pub priority: u8,
    pub ewma_cost_us: u64,
    pub last_actual_us: u64,
    pub max_actual_us: u64,
    pub grants: u64,
    pub deferrals: u64,
    pub deadline_overrides: u64,
    pub max_defer_age: u64,
}

/// Active policy thresholds enforced by `gaia.report.mcu-work-scheduler-gate` and
/// `gaia.check.mcu-work-scheduler-gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuWorkSchedulerCeilings {
    /// Maximum permitted deadline overrides per target (`0` requires zero overrides).
    pub max_deadline_overrides: u64,
    /// Maximum permitted P99 deferral age in frames (`0` requires zero P99 deferral age).
    pub max_deferral_p99_frames: u64,
    /// Maximum permitted MAX deferral age in frames (`0` requires zero MAX deferral age).
    pub max_deferral_max_frames: u64,
    /// Maximum permitted per-job EWMA cost in microseconds (`0` disables).
    pub max_job_ewma_cost_us: u64,
}

/// One validated target row inside [`McuWorkSchedulerGateReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuWorkSchedulerRow {
    pub label: String,
    pub health: WorkSchedulerHealth,
    pub job_count: u64,
    pub frames_planned: u64,
    pub windows_completed: u64,
    pub last_grant_mask: u64,
    pub last_remaining_headroom_us: u64,
    pub total_grants: u64,
    pub total_deferrals: u64,
    pub total_deadline_overrides: u64,
    pub heavy_collisions_avoided: u64,
    pub window_deferrals: u64,
    pub window_deadline_overrides: u64,
    pub headroom_us: WorkDistWindow,
    pub defer_age_frames: WorkDistWindow,
    pub worst_job_ewma_cost_us: u64,
    pub jobs: Vec<WorkJobRow>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.report.mcu-work-scheduler-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuWorkSchedulerGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub ceilings: McuWorkSchedulerCeilings,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_health: WorkSchedulerHealth,
    pub total_frames_planned: u64,
    pub total_grants: u64,
    pub total_deferrals: u64,
    pub total_deadline_overrides: u64,
    pub total_heavy_collisions_avoided: u64,
    pub worst_deadline_overrides: u64,
    pub worst_deferral_p99_frames: u64,
    pub worst_deferral_max_frames: u64,
    pub worst_job_ewma_cost_us: u64,
    pub floor_headroom_p50_us: u64,
    pub targets: Vec<McuWorkSchedulerRow>,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.check.mcu-work-scheduler-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuWorkSchedulerGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub receipt_sha256: String,
    pub ceilings: McuWorkSchedulerCeilings,
    pub target_count: usize,
    pub worst_health: WorkSchedulerHealth,
    pub total_frames_planned: u64,
    pub total_grants: u64,
    pub total_deferrals: u64,
    pub total_deadline_overrides: u64,
    pub total_heavy_collisions_avoided: u64,
    pub worst_deadline_overrides: u64,
    pub worst_deferral_p99_frames: u64,
    pub worst_deferral_max_frames: u64,
    pub worst_job_ewma_cost_us: u64,
    pub floor_headroom_p50_us: u64,
}

/// Recursively rejects any `min` / `min_*` / `*_min` JSON key anywhere in a work-scheduler payload.
pub fn reject_work_scheduler_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)
}

fn req_u64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    let val = obj
        .get(key)
        .ok_or_else(|| format!("{ctx}.{key} is missing"))?;
    val.as_u64()
        .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer"))
}

fn req_u64_either(
    obj: &serde_json::Map<String, Value>,
    primary: &str,
    alias: &str,
    ctx: &str,
) -> Result<u64, String> {
    match (obj.get(primary), obj.get(alias)) {
        (Some(a), Some(b)) => {
            let va = a
                .as_u64()
                .ok_or_else(|| format!("{ctx}.{primary} must be a non-negative integer"))?;
            let vb = b
                .as_u64()
                .ok_or_else(|| format!("{ctx}.{alias} must be a non-negative integer"))?;
            if va != vb {
                return Err(format!(
                    "{ctx}.{primary} ({va}) contradicts {ctx}.{alias} ({vb})"
                ));
            }
            Ok(va)
        }
        (Some(a), None) => a
            .as_u64()
            .ok_or_else(|| format!("{ctx}.{primary} must be a non-negative integer")),
        (None, Some(b)) => b
            .as_u64()
            .ok_or_else(|| format!("{ctx}.{alias} must be a non-negative integer")),
        (None, None) => Err(format!("{ctx}.{primary} (or `{alias}`) is missing")),
    }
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

fn parse_dist_window(val: &Value, ctx: &str) -> Result<WorkDistWindow, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let samples = req_u64(obj, "samples", ctx)?;
    let avg = req_u64(obj, "avg", ctx)?;
    let p50 = req_u64(obj, "p50", ctx)?;
    let p90 = req_u64(obj, "p90", ctx)?;
    let p99 = req_u64(obj, "p99", ctx)?;
    let max = req_u64(obj, "max", ctx)?;
    let lifetime_max = opt_u64(obj, "lifetime_max", ctx)?.unwrap_or(max);
    let win = WorkDistWindow {
        samples,
        avg,
        p50,
        p90,
        p99,
        max,
        lifetime_max,
    };
    validate_dist_window(&win, ctx)?;
    Ok(win)
}

fn validate_dist_window(w: &WorkDistWindow, ctx: &str) -> Result<(), String> {
    if w.samples == 0 {
        if w.avg != 0 || w.p50 != 0 || w.p90 != 0 || w.p99 != 0 || w.max != 0 {
            return Err(format!(
                "{ctx} has samples=0 but non-zero distribution stats (avg={}, p50={}, p90={}, p99={}, max={})",
                w.avg, w.p50, w.p90, w.p99, w.max
            ));
        }
        return Ok(());
    }
    if !(w.p50 <= w.p90 && w.p90 <= w.p99 && w.p99 <= w.max && w.max <= w.lifetime_max) {
        return Err(format!(
            "{ctx} distribution window is not monotonic (p50={} <= p90={} <= p99={} <= max={} <= lifetime_max={})",
            w.p50, w.p90, w.p99, w.max, w.lifetime_max
        ));
    }
    if w.avg > w.max {
        return Err(format!("{ctx}.avg ({}) exceeds max ({})", w.avg, w.max));
    }
    Ok(())
}

fn parse_jobs(obj: &serde_json::Map<String, Value>, ctx: &str) -> Result<Vec<WorkJobRow>, String> {
    let arr = obj
        .get("jobs")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{ctx}.jobs missing or not an array"))?;
    if arr.is_empty() {
        return Err(format!("{ctx}.jobs must contain at least one periodic job"));
    }

    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let jctx = format!("{ctx}.jobs[{idx}]");
        let jobj = item
            .as_object()
            .ok_or_else(|| format!("{jctx} must be a JSON object"))?;
        let id_u64 = match opt_u64(jobj, "id", &jctx)? {
            Some(v) => v,
            None => idx as u64,
        };
        let id = u8::try_from(id_u64)
            .map_err(|_| format!("{jctx}.id ({id_u64}) exceeds u8 range 0..=255"))?;

        let tag_opt = jobj
            .get("tag")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let name_opt = jobj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let tag = match (tag_opt, name_opt) {
            (Some(t), Some(n)) if t != n => {
                return Err(format!(
                    "{jctx}.tag (`{t}`) contradicts {jctx}.name (`{n}`)"
                ));
            }
            (Some(t), _) => t.to_string(),
            (None, Some(n)) => n.to_string(),
            (None, None) => {
                return Err(format!("{jctx} missing non-empty `tag` (or `name`) field"));
            }
        };

        let cadence_frames = req_u64(jobj, "cadence_frames", &jctx)?;
        let max_defer_frames = req_u64(jobj, "max_defer_frames", &jctx)?;
        let prio_u64 = req_u64(jobj, "priority", &jctx)?;
        let priority = u8::try_from(prio_u64)
            .map_err(|_| format!("{jctx}.priority ({prio_u64}) exceeds u8 range 0..=255"))?;
        let ewma_cost_us = req_u64(jobj, "ewma_cost_us", &jctx)?;
        let last_actual_us = opt_u64(jobj, "last_actual_us", &jctx)?.unwrap_or(0);
        let max_actual_us = opt_u64(jobj, "max_actual_us", &jctx)?.unwrap_or(last_actual_us);
        let grants = req_u64_either(jobj, "grants", "runs", &jctx)?;
        let deferrals = req_u64(jobj, "deferrals", &jctx)?;
        let deadline_overrides = req_u64(jobj, "deadline_overrides", &jctx)?;
        let max_defer_age = opt_u64(jobj, "max_defer_age", &jctx)?.unwrap_or(0);

        out.push(WorkJobRow {
            id,
            tag,
            cadence_frames,
            max_defer_frames,
            priority,
            ewma_cost_us,
            last_actual_us,
            max_actual_us,
            grants,
            deferrals,
            deadline_overrides,
            max_defer_age,
        });
    }
    Ok(out)
}

fn validate_row_invariants(row: &McuWorkSchedulerRow, ctx: &str) -> Result<(), String> {
    if row.label.trim().is_empty() {
        return Err(format!("{ctx}.label must be non-empty"));
    }
    if row.frames_planned == 0 {
        return Err(format!("{ctx}.frames_planned must be >= 1"));
    }
    if row.jobs.is_empty() {
        return Err(format!("{ctx}.jobs must contain at least one periodic job"));
    }
    if row.job_count != row.jobs.len() as u64 {
        return Err(format!(
            "{ctx}.job_count ({}) does not match jobs.len() ({})",
            row.job_count,
            row.jobs.len()
        ));
    }

    validate_dist_window(&row.headroom_us, &format!("{ctx}.headroom_us"))?;
    validate_dist_window(&row.defer_age_frames, &format!("{ctx}.defer_age_frames"))?;

    if row.headroom_us.samples == 0 {
        return Err(format!(
            "{ctx}.headroom_us.samples must be >= 1 when frames_planned ({}) > 0",
            row.frames_planned
        ));
    }
    if row.headroom_us.samples > row.frames_planned {
        return Err(format!(
            "{ctx}.headroom_us.samples ({}) exceeds frames_planned ({})",
            row.headroom_us.samples, row.frames_planned
        ));
    }
    if row.defer_age_frames.samples > row.total_deferrals {
        return Err(format!(
            "{ctx}.defer_age_frames.samples ({}) exceeds total_deferrals ({})",
            row.defer_age_frames.samples, row.total_deferrals
        ));
    }
    if row.total_deferrals == 0 && row.defer_age_frames.samples != 0 {
        return Err(format!(
            "{ctx}.defer_age_frames.samples ({}) must be 0 when total_deferrals == 0",
            row.defer_age_frames.samples
        ));
    }
    if row.heavy_collisions_avoided > row.total_deferrals {
        return Err(format!(
            "{ctx}.heavy_collisions_avoided ({}) exceeds total_deferrals ({})",
            row.heavy_collisions_avoided, row.total_deferrals
        ));
    }
    if row.window_deferrals > row.total_deferrals {
        return Err(format!(
            "{ctx}.window_deferrals ({}) exceeds total_deferrals ({})",
            row.window_deferrals, row.total_deferrals
        ));
    }
    if row.window_deadline_overrides > row.total_deadline_overrides {
        return Err(format!(
            "{ctx}.window_deadline_overrides ({}) exceeds total_deadline_overrides ({})",
            row.window_deadline_overrides, row.total_deadline_overrides
        ));
    }

    let mut seen_ids = BTreeSet::new();
    let mut sum_grants = 0u64;
    let mut sum_deferrals = 0u64;
    let mut sum_overrides = 0u64;
    let mut worst_ewma = 0u64;

    for (idx, job) in row.jobs.iter().enumerate() {
        let jctx = format!("{ctx}.jobs[{idx}]");
        if job.tag.trim().is_empty() {
            return Err(format!("{jctx}.tag must be non-empty"));
        }
        if !seen_ids.insert(job.id) {
            return Err(format!(
                "{jctx} duplicate job id {} (`{}`)",
                job.id, job.tag
            ));
        }
        if job.cadence_frames == 0 {
            return Err(format!("{jctx}.cadence_frames must be >= 1"));
        }
        if job.last_actual_us > job.max_actual_us {
            return Err(format!(
                "{jctx}.last_actual_us ({}) exceeds max_actual_us ({})",
                job.last_actual_us, job.max_actual_us
            ));
        }
        if job.deadline_overrides > job.grants {
            return Err(format!(
                "{jctx}.deadline_overrides ({}) exceeds grants ({})",
                job.deadline_overrides, job.grants
            ));
        }
        if job.deferrals == 0 && job.max_defer_age != 0 {
            return Err(format!(
                "{jctx}.max_defer_age ({}) must be 0 when deferrals == 0",
                job.max_defer_age
            ));
        }
        if job.max_defer_age > row.defer_age_frames.lifetime_max {
            return Err(format!(
                "{jctx}.max_defer_age ({}) exceeds defer_age_frames.lifetime_max ({})",
                job.max_defer_age, row.defer_age_frames.lifetime_max
            ));
        }
        sum_grants = sum_grants.saturating_add(job.grants);
        sum_deferrals = sum_deferrals.saturating_add(job.deferrals);
        sum_overrides = sum_overrides.saturating_add(job.deadline_overrides);
        worst_ewma = worst_ewma.max(job.ewma_cost_us);
    }

    if sum_grants != row.total_grants {
        return Err(format!(
            "{ctx}.total_grants ({}) contradicts sum(jobs.grants) ({sum_grants})",
            row.total_grants
        ));
    }
    if sum_deferrals != row.total_deferrals {
        return Err(format!(
            "{ctx}.total_deferrals ({}) contradicts sum(jobs.deferrals) ({sum_deferrals})",
            row.total_deferrals
        ));
    }
    if sum_overrides != row.total_deadline_overrides {
        return Err(format!(
            "{ctx}.total_deadline_overrides ({}) contradicts sum(jobs.deadline_overrides) ({sum_overrides})",
            row.total_deadline_overrides
        ));
    }
    if worst_ewma != row.worst_job_ewma_cost_us {
        return Err(format!(
            "{ctx}.worst_job_ewma_cost_us ({}) contradicts max(jobs.ewma_cost_us) ({worst_ewma})",
            row.worst_job_ewma_cost_us
        ));
    }

    match row.health {
        WorkSchedulerHealth::Balanced => {}
        WorkSchedulerHealth::Deferred => {
            if row.total_deferrals == 0 {
                return Err(format!(
                    "{ctx}.health is `deferred` but total_deferrals == 0"
                ));
            }
        }
        WorkSchedulerHealth::StarvationOverride => {
            if row.total_deadline_overrides == 0 {
                return Err(format!(
                    "{ctx}.health is `starvation_override` but total_deadline_overrides == 0"
                ));
            }
        }
        WorkSchedulerHealth::Overloaded => {
            if row.total_deadline_overrides == 0 && row.total_deferrals == 0 {
                return Err(format!(
                    "{ctx}.health is `overloaded` but both total_deadline_overrides and total_deferrals are 0"
                ));
            }
        }
    }

    Ok(())
}

fn evaluate_row_violations(
    row: &McuWorkSchedulerRow,
    ceilings: McuWorkSchedulerCeilings,
) -> Vec<String> {
    let mut violations = Vec::new();
    if row.total_deadline_overrides > ceilings.max_deadline_overrides {
        violations.push(format!(
            "{}: total_deadline_overrides {} > max_deadline_overrides {}",
            row.label, row.total_deadline_overrides, ceilings.max_deadline_overrides
        ));
    }
    if row.defer_age_frames.p99 > ceilings.max_deferral_p99_frames {
        violations.push(format!(
            "{}: defer_age_frames.p99 {} > max_deferral_p99_frames {}",
            row.label, row.defer_age_frames.p99, ceilings.max_deferral_p99_frames
        ));
    }
    if row.defer_age_frames.max > ceilings.max_deferral_max_frames {
        violations.push(format!(
            "{}: defer_age_frames.max {} > max_deferral_max_frames {}",
            row.label, row.defer_age_frames.max, ceilings.max_deferral_max_frames
        ));
    }
    if ceilings.max_job_ewma_cost_us > 0
        && row.worst_job_ewma_cost_us > ceilings.max_job_ewma_cost_us
    {
        violations.push(format!(
            "{}: worst_job_ewma_cost_us {} us > max_job_ewma_cost_us {} us",
            row.label, row.worst_job_ewma_cost_us, ceilings.max_job_ewma_cost_us
        ));
    }
    violations
}

fn parse_target_row(
    val: &Value,
    idx: usize,
    ceilings: McuWorkSchedulerCeilings,
) -> Result<McuWorkSchedulerRow, String> {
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

    let frames_planned = req_u64(obj, "frames_planned", &ctx)?;
    let windows_completed = opt_u64(obj, "windows_completed", &ctx)?.unwrap_or(0);
    let last_grant_mask = opt_u64(obj, "last_grant_mask", &ctx)?.unwrap_or(0);
    let last_remaining_headroom_us = opt_u64(obj, "last_remaining_headroom_us", &ctx)?.unwrap_or(0);
    let total_grants = req_u64_either(obj, "total_grants", "jobs_granted", &ctx)?;
    let total_deferrals = req_u64_either(obj, "total_deferrals", "jobs_deferred", &ctx)?;
    let total_deadline_overrides =
        req_u64_either(obj, "total_deadline_overrides", "deadline_overrides", &ctx)?;
    let heavy_collisions_avoided = req_u64_either(
        obj,
        "heavy_collisions_avoided",
        "heavy_collisions_prevented",
        &ctx,
    )?;
    let window_deferrals = opt_u64(obj, "window_deferrals", &ctx)?.unwrap_or(0);
    let window_deadline_overrides = opt_u64(obj, "window_deadline_overrides", &ctx)?.unwrap_or(0);

    let headroom_val = obj
        .get("headroom_us")
        .ok_or_else(|| format!("{ctx}.headroom_us is missing"))?;
    let headroom_us = parse_dist_window(headroom_val, &format!("{ctx}.headroom_us"))?;

    let defer_val = match (obj.get("defer_age_frames"), obj.get("deferral_age_frames")) {
        (Some(a), Some(b)) => {
            if a != b {
                return Err(format!(
                    "{ctx}.defer_age_frames contradicts {ctx}.deferral_age_frames"
                ));
            }
            a
        }
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => {
            return Err(format!(
                "{ctx}.defer_age_frames (or `deferral_age_frames`) is missing"
            ));
        }
    };
    let defer_age_frames = parse_dist_window(defer_val, &format!("{ctx}.defer_age_frames"))?;

    let mut jobs = parse_jobs(obj, &ctx)?;
    jobs.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.tag.cmp(&b.tag)));
    let job_count = opt_u64(obj, "job_count", &ctx)?.unwrap_or(jobs.len() as u64);
    let worst_job_ewma_cost_us = jobs.iter().map(|j| j.ewma_cost_us).max().unwrap_or(0);

    let health = match obj.get("health") {
        Some(Value::String(s)) => WorkSchedulerHealth::parse(s, &format!("{ctx}.health"))?,
        Some(_) => return Err(format!("{ctx}.health must be a string")),
        None => {
            if total_deadline_overrides > 0 {
                WorkSchedulerHealth::StarvationOverride
            } else if total_deferrals > 0 {
                WorkSchedulerHealth::Deferred
            } else {
                WorkSchedulerHealth::Balanced
            }
        }
    };

    let mut row = McuWorkSchedulerRow {
        label,
        health,
        job_count,
        frames_planned,
        windows_completed,
        last_grant_mask,
        last_remaining_headroom_us,
        total_grants,
        total_deferrals,
        total_deadline_overrides,
        heavy_collisions_avoided,
        window_deferrals,
        window_deadline_overrides,
        headroom_us,
        defer_age_frames,
        worst_job_ewma_cost_us,
        jobs,
        passed: false,
        violations: Vec::new(),
    };
    validate_row_invariants(&row, &ctx)?;
    let viols = evaluate_row_violations(&row, ceilings);
    row.passed = viols.is_empty();
    row.violations = viols;
    Ok(row)
}

/// Evaluates raw Daedalus work-scheduler JSON (single object, `{ "targets": [...] }`, or `[...]`)
/// against `ceilings` into a deterministic [`McuWorkSchedulerGateReport`].
pub fn evaluate_mcu_work_scheduler_gate(
    product: &str,
    raw_json: &[u8],
    ceilings: McuWorkSchedulerCeilings,
) -> Result<McuWorkSchedulerGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".into());
    }
    let val: Value = serde_json::from_slice(raw_json)
        .map_err(|e| format!("parsing work-scheduler telemetry JSON: {e}"))?;
    reject_work_scheduler_forbidden_min_keys(&val, "")?;

    let target_vals: Vec<&Value> = match &val {
        Value::Array(arr) => {
            if arr.is_empty() {
                return Err("work-scheduler telemetry array must be non-empty".into());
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
            return Err("work-scheduler telemetry JSON must be an object or array".into());
        }
    };

    let mut targets = Vec::with_capacity(target_vals.len());
    for (idx, tval) in target_vals.iter().enumerate() {
        targets.push(parse_target_row(tval, idx, ceilings)?);
    }
    targets.sort_by(|a, b| a.label.cmp(&b.label));

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_health = WorkSchedulerHealth::Balanced;
    let mut total_frames_planned = 0u64;
    let mut total_grants = 0u64;
    let mut total_deferrals = 0u64;
    let mut total_deadline_overrides = 0u64;
    let mut total_heavy_collisions_avoided = 0u64;
    let mut worst_deadline_overrides = 0u64;
    let mut worst_deferral_p99_frames = 0u64;
    let mut worst_deferral_max_frames = 0u64;
    let mut worst_job_ewma_cost_us = 0u64;
    let mut floor_headroom_p50_us = u64::MAX;
    let mut violations = Vec::new();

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
        total_frames_planned = total_frames_planned.saturating_add(row.frames_planned);
        total_grants = total_grants.saturating_add(row.total_grants);
        total_deferrals = total_deferrals.saturating_add(row.total_deferrals);
        total_deadline_overrides =
            total_deadline_overrides.saturating_add(row.total_deadline_overrides);
        total_heavy_collisions_avoided =
            total_heavy_collisions_avoided.saturating_add(row.heavy_collisions_avoided);
        worst_deadline_overrides = worst_deadline_overrides.max(row.total_deadline_overrides);
        worst_deferral_p99_frames = worst_deferral_p99_frames.max(row.defer_age_frames.p99);
        worst_deferral_max_frames = worst_deferral_max_frames.max(row.defer_age_frames.max);
        worst_job_ewma_cost_us = worst_job_ewma_cost_us.max(row.worst_job_ewma_cost_us);
        floor_headroom_p50_us = floor_headroom_p50_us.min(row.headroom_us.p50);
    }
    if floor_headroom_p50_us == u64::MAX {
        floor_headroom_p50_us = 0;
    }

    let pass = failed_targets == 0;
    Ok(McuWorkSchedulerGateReport {
        format: MCU_WORK_SCHEDULER_GATE_FORMAT.into(),
        version: MCU_WORK_SCHEDULER_GATE_VERSION,
        product: product.to_string(),
        pass,
        passed: pass,
        verified: pass,
        ceilings,
        target_count: targets.len(),
        passed_targets,
        failed_targets,
        worst_health,
        total_frames_planned,
        total_grants,
        total_deferrals,
        total_deadline_overrides,
        total_heavy_collisions_avoided,
        worst_deadline_overrides,
        worst_deferral_p99_frames,
        worst_deferral_max_frames,
        worst_job_ewma_cost_us,
        floor_headroom_p50_us,
        targets,
        violations,
    })
}

/// Renders a deterministic Markdown summary of [`McuWorkSchedulerGateReport`].
pub fn render_mcu_work_scheduler_gate_markdown(report: &McuWorkSchedulerGateReport) -> String {
    let mut md = String::new();
    let status = if report.pass { "PASS" } else { "FAIL" };
    let _ = writeln!(
        md,
        "# MCU Anti-Collision Work Scheduler Gate — {} ({status})\n",
        report.product
    );
    let _ = writeln!(
        md,
        "- **Targets:** {}/{} passed",
        report.passed_targets, report.target_count
    );
    let _ = writeln!(md, "- **Worst Health:** `{}`", report.worst_health.as_str());
    let _ = writeln!(
        md,
        "- **Totals:** {} frames planned, {} grants, {} deferrals, {} deadline overrides, {} heavy collisions avoided",
        report.total_frames_planned,
        report.total_grants,
        report.total_deferrals,
        report.total_deadline_overrides,
        report.total_heavy_collisions_avoided
    );
    let _ = writeln!(
        md,
        "- **Worst Telemetry:** overrides {}, deferral age p99={}f / max={}f, job EWMA {} us, floor headroom p50={} us",
        report.worst_deadline_overrides,
        report.worst_deferral_p99_frames,
        report.worst_deferral_max_frames,
        report.worst_job_ewma_cost_us,
        report.floor_headroom_p50_us
    );
    let _ = writeln!(
        md,
        "- **Policy Ceilings:** max_deadline_overrides={}, max_deferral_p99_frames={}, max_deferral_max_frames={}, max_job_ewma_cost_us={} us\n",
        report.ceilings.max_deadline_overrides,
        report.ceilings.max_deferral_p99_frames,
        report.ceilings.max_deferral_max_frames,
        report.ceilings.max_job_ewma_cost_us
    );

    let _ = writeln!(
        md,
        "| Target | Health | Jobs | Frames | Grants | Deferrals | Overrides | Heavy Col Avoided | Headroom p50/p99/max (us) | Defer Age p99/max (f) | Worst EWMA (us) | Status |"
    );
    let _ = writeln!(
        md,
        "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|"
    );
    for t in &report.targets {
        let _ = writeln!(
            md,
            "| `{}` | `{}` | {} | {} | {} | {} | {} | {} | {}/{}/{} | {}/{} | {} | {} |",
            t.label,
            t.health.as_str(),
            t.job_count,
            t.frames_planned,
            t.total_grants,
            t.total_deferrals,
            t.total_deadline_overrides,
            t.heavy_collisions_avoided,
            t.headroom_us.p50,
            t.headroom_us.p99,
            t.headroom_us.max,
            t.defer_age_frames.p99,
            t.defer_age_frames.max,
            t.worst_job_ewma_cost_us,
            if t.passed { "PASS" } else { "FAIL" }
        );
    }

    let _ = writeln!(md, "\n## Periodic Jobs\n");
    let _ = writeln!(
        md,
        "| Target | ID | Job | Cadence (f) | Max Defer (f) | Prio | EWMA (us) | Last/Max Actual (us) | Grants | Deferrals | Overrides | Max Age (f) |"
    );
    let _ = writeln!(
        md,
        "|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|"
    );
    for t in &report.targets {
        for j in &t.jobs {
            let _ = writeln!(
                md,
                "| `{}` | {} | `{}` | {} | {} | {} | {} | {}/{} | {} | {} | {} | {} |",
                t.label,
                j.id,
                j.tag,
                j.cadence_frames,
                j.max_defer_frames,
                j.priority,
                j.ewma_cost_us,
                j.last_actual_us,
                j.max_actual_us,
                j.grants,
                j.deferrals,
                j.deadline_overrides,
                j.max_defer_age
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

/// Fail-closed offline verifier for serialized [`McuWorkSchedulerGateReport`] JSON bytes.
pub fn verify_mcu_work_scheduler_gate_bytes(
    raw_json: &[u8],
    ceilings: McuWorkSchedulerCeilings,
) -> Result<McuWorkSchedulerGateVerifyReport, String> {
    let val: Value = serde_json::from_slice(raw_json)
        .map_err(|e| format!("parsing work-scheduler gate receipt JSON: {e}"))?;
    reject_work_scheduler_forbidden_min_keys(&val, "")?;

    let report: McuWorkSchedulerGateReport = serde_json::from_value(val)
        .map_err(|e| format!("deserializing work-scheduler gate receipt: {e}"))?;

    if report.format != MCU_WORK_SCHEDULER_GATE_FORMAT {
        return Err(format!(
            "unexpected format `{}` (expected `{MCU_WORK_SCHEDULER_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_WORK_SCHEDULER_GATE_VERSION {
        return Err(format!(
            "unsupported schema version {} (expected {MCU_WORK_SCHEDULER_GATE_VERSION})",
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
    let mut worst_health = WorkSchedulerHealth::Balanced;
    let mut total_frames_planned = 0u64;
    let mut total_grants = 0u64;
    let mut total_deferrals = 0u64;
    let mut total_deadline_overrides = 0u64;
    let mut total_heavy_collisions_avoided = 0u64;
    let mut worst_deadline_overrides = 0u64;
    let mut worst_deferral_p99_frames = 0u64;
    let mut worst_deferral_max_frames = 0u64;
    let mut worst_job_ewma_cost_us = 0u64;
    let mut floor_headroom_p50_us = u64::MAX;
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
        total_frames_planned = total_frames_planned.saturating_add(row.frames_planned);
        total_grants = total_grants.saturating_add(row.total_grants);
        total_deferrals = total_deferrals.saturating_add(row.total_deferrals);
        total_deadline_overrides =
            total_deadline_overrides.saturating_add(row.total_deadline_overrides);
        total_heavy_collisions_avoided =
            total_heavy_collisions_avoided.saturating_add(row.heavy_collisions_avoided);
        worst_deadline_overrides = worst_deadline_overrides.max(row.total_deadline_overrides);
        worst_deferral_p99_frames = worst_deferral_p99_frames.max(row.defer_age_frames.p99);
        worst_deferral_max_frames = worst_deferral_max_frames.max(row.defer_age_frames.max);
        worst_job_ewma_cost_us = worst_job_ewma_cost_us.max(row.worst_job_ewma_cost_us);
        floor_headroom_p50_us = floor_headroom_p50_us.min(row.headroom_us.p50);
    }
    if floor_headroom_p50_us == u64::MAX {
        floor_headroom_p50_us = 0;
    }

    if report.passed_targets != passed_targets || report.failed_targets != failed_targets {
        return Err(format!(
            "receipt passed/failed counts ({}/{}) do not match recomputed ({passed_targets}/{failed_targets})",
            report.passed_targets, report.failed_targets
        ));
    }
    if report.worst_health != worst_health
        || report.total_frames_planned != total_frames_planned
        || report.total_grants != total_grants
        || report.total_deferrals != total_deferrals
        || report.total_deadline_overrides != total_deadline_overrides
        || report.total_heavy_collisions_avoided != total_heavy_collisions_avoided
        || report.worst_deadline_overrides != worst_deadline_overrides
        || report.worst_deferral_p99_frames != worst_deferral_p99_frames
        || report.worst_deferral_max_frames != worst_deferral_max_frames
        || report.worst_job_ewma_cost_us != worst_job_ewma_cost_us
        || report.floor_headroom_p50_us != floor_headroom_p50_us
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
            "work-scheduler gate receipt is failing: {}",
            report.violations.join("; ")
        ));
    }
    if !policy_violations.is_empty() {
        return Err(format!(
            "work-scheduler verifier policy violation: {}",
            policy_violations.join("; ")
        ));
    }

    let receipt_sha256 = Digest::of_bytes(raw_json).hex();
    Ok(McuWorkSchedulerGateVerifyReport {
        format: MCU_WORK_SCHEDULER_GATE_VERIFY_FORMAT.into(),
        version: MCU_WORK_SCHEDULER_GATE_VERIFY_VERSION,
        product: report.product,
        pass: true,
        passed: true,
        verified: true,
        receipt_sha256,
        ceilings,
        target_count: report.target_count,
        worst_health,
        total_frames_planned,
        total_grants,
        total_deferrals,
        total_deadline_overrides,
        total_heavy_collisions_avoided,
        worst_deadline_overrides,
        worst_deferral_p99_frames,
        worst_deferral_max_frames,
        worst_job_ewma_cost_us,
        floor_headroom_p50_us,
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

/// Daedalus node `gaia.report.mcu-work-scheduler-gate`.
#[node(
    id = "gaia.report.mcu-work-scheduler-gate",
    inputs(
        store,
        telemetry,
        product,
        max_deadline_overrides,
        max_deferral_p99_frames,
        max_deferral_max_frames,
        max_job_ewma_cost_us,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_work_scheduler_gate(
    store: &str,
    telemetry: Artifact,
    product: &str,
    max_deadline_overrides: i64,
    max_deferral_p99_frames: i64,
    max_deferral_max_frames: i64,
    max_job_ewma_cost_us: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NODE_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NODE_NAME, msg);
    let (tel_obj, tel_path) =
        resolve_artifact_file(&store, &telemetry, "telemetry").map_err(fail)?;
    let max_ovr = u64::try_from(max_deadline_overrides)
        .map_err(|_| fail("max_deadline_overrides must be >= 0".into()))?;
    let max_def_p99 = u64::try_from(max_deferral_p99_frames)
        .map_err(|_| fail("max_deferral_p99_frames must be >= 0".into()))?;
    let max_def_max = u64::try_from(max_deferral_max_frames)
        .map_err(|_| fail("max_deferral_max_frames must be >= 0".into()))?;
    let max_ewma = u64::try_from(max_job_ewma_cost_us)
        .map_err(|_| fail("max_job_ewma_cost_us must be >= 0".into()))?;
    let ceilings = McuWorkSchedulerCeilings {
        max_deadline_overrides: max_ovr,
        max_deferral_p99_frames: max_def_p99,
        max_deferral_max_frames: max_def_max,
        max_job_ewma_cost_us: max_ewma,
    };

    let key = KeyBuilder::new(REPORT_NODE_NAME, RECIPE_VERSION)
        .input("telemetry", tel_obj.digest)
        .config("product", product)
        .config("max_deadline_overrides", max_ovr.to_string())
        .config("max_deferral_p99_frames", max_def_p99.to_string())
        .config("max_deferral_max_frames", max_def_max.to_string())
        .config("max_job_ewma_cost_us", max_ewma.to_string())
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
            let report = evaluate_mcu_work_scheduler_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "mcu-work-scheduler-gate failed: {}",
                    report.violations.join("; ")
                )));
            }
            let json_bytes = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing report JSON: {e}")))?;
            let md = render_mcu_work_scheduler_gate_markdown(&report);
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

/// Daedalus node `gaia.check.mcu-work-scheduler-gate`.
#[node(
    id = "gaia.check.mcu-work-scheduler-gate",
    inputs(
        store,
        report,
        max_deadline_overrides,
        max_deferral_p99_frames,
        max_deferral_max_frames,
        max_job_ewma_cost_us
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_work_scheduler_gate(
    store: &str,
    report: Artifact,
    max_deadline_overrides: i64,
    max_deferral_p99_frames: i64,
    max_deferral_max_frames: i64,
    max_job_ewma_cost_us: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(VERIFY_NODE_NAME))?;
    let fail = |msg: String| StepError::body(VERIFY_NODE_NAME, msg);
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;
    let max_ovr = u64::try_from(max_deadline_overrides)
        .map_err(|_| fail("max_deadline_overrides must be >= 0".into()))?;
    let max_def_p99 = u64::try_from(max_deferral_p99_frames)
        .map_err(|_| fail("max_deferral_p99_frames must be >= 0".into()))?;
    let max_def_max = u64::try_from(max_deferral_max_frames)
        .map_err(|_| fail("max_deferral_max_frames must be >= 0".into()))?;
    let max_ewma = u64::try_from(max_job_ewma_cost_us)
        .map_err(|_| fail("max_job_ewma_cost_us must be >= 0".into()))?;
    let ceilings = McuWorkSchedulerCeilings {
        max_deadline_overrides: max_ovr,
        max_deferral_p99_frames: max_def_p99,
        max_deferral_max_frames: max_def_max,
        max_job_ewma_cost_us: max_ewma,
    };

    let key = KeyBuilder::new(VERIFY_NODE_NAME, RECIPE_VERSION)
        .input("report", rep_obj.digest)
        .config("max_deadline_overrides", max_ovr.to_string())
        .config("max_deferral_p99_frames", max_def_p99.to_string())
        .config("max_deferral_max_frames", max_def_max.to_string())
        .config("max_job_ewma_cost_us", max_ewma.to_string())
        .finish();

    let made = Step::new(&store, cx, VERIFY_NODE_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw =
                std::fs::read(&rep_path).map_err(|e| fail(format!("reading gate receipt: {e}")))?;
            let verified = verify_mcu_work_scheduler_gate_bytes(&raw, ceilings).map_err(fail)?;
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

    fn sample_daedalus_work_scheduler_json() -> Value {
        serde_json::json!({
            "health": "balanced",
            "job_count": 4,
            "frames_planned": 120,
            "windows_completed": 1,
            "last_grant_mask": 5,
            "last_remaining_headroom_us": 3400,
            "total_grants": 144,
            "total_deferrals": 12,
            "total_deadline_overrides": 0,
            "heavy_collisions_avoided": 6,
            "window_deferrals": 12,
            "window_deadline_overrides": 0,
            "headroom_us": {
                "samples": 120,
                "avg": 3420,
                "p50": 3400,
                "p90": 4100,
                "p99": 4600,
                "max": 5200,
                "lifetime_max": 5200
            },
            "defer_age_frames": {
                "samples": 12,
                "avg": 1,
                "p50": 1,
                "p90": 1,
                "p99": 1,
                "max": 2,
                "lifetime_max": 2
            },
            "jobs": [
                {
                    "id": 0,
                    "tag": "ae",
                    "cadence_frames": 2,
                    "max_defer_frames": 4,
                    "priority": 220,
                    "ewma_cost_us": 420,
                    "last_actual_us": 410,
                    "max_actual_us": 480,
                    "grants": 60,
                    "deferrals": 0,
                    "deadline_overrides": 0,
                    "max_defer_age": 0
                },
                {
                    "id": 1,
                    "tag": "touch",
                    "cadence_frames": 3,
                    "max_defer_frames": 6,
                    "priority": 180,
                    "ewma_cost_us": 310,
                    "last_actual_us": 300,
                    "max_actual_us": 360,
                    "grants": 36,
                    "deferrals": 2,
                    "deadline_overrides": 0,
                    "max_defer_age": 1
                },
                {
                    "id": 2,
                    "tag": "hud",
                    "cadence_frames": 4,
                    "max_defer_frames": 6,
                    "priority": 160,
                    "ewma_cost_us": 1950,
                    "last_actual_us": 1920,
                    "max_actual_us": 2100,
                    "grants": 28,
                    "deferrals": 4,
                    "deadline_overrides": 0,
                    "max_defer_age": 2
                },
                {
                    "id": 3,
                    "tag": "jpeg",
                    "cadence_frames": 6,
                    "max_defer_frames": 8,
                    "priority": 140,
                    "ewma_cost_us": 2200,
                    "last_actual_us": 2180,
                    "max_actual_us": 2450,
                    "grants": 20,
                    "deferrals": 6,
                    "deadline_overrides": 0,
                    "max_defer_age": 2
                }
            ]
        })
    }

    fn strict_ceilings() -> McuWorkSchedulerCeilings {
        McuWorkSchedulerCeilings {
            max_deadline_overrides: 0,
            max_deferral_p99_frames: 2,
            max_deferral_max_frames: 4,
            max_job_ewma_cost_us: 4000,
        }
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_alias_work_scheduler_reproducibly() {
        let raw = serde_json::to_vec_pretty(&sample_daedalus_work_scheduler_json())
            .expect("serialize sample");
        let rep_a =
            evaluate_mcu_work_scheduler_gate("unit-prod", &raw, strict_ceilings()).expect("eval a");
        let rep_b =
            evaluate_mcu_work_scheduler_gate("unit-prod", &raw, strict_ceilings()).expect("eval b");
        assert_eq!(rep_a, rep_b);
        assert!(rep_a.pass);
        assert_eq!(rep_a.worst_health, WorkSchedulerHealth::Balanced);
        assert_eq!(rep_a.total_frames_planned, 120);
        assert_eq!(rep_a.total_grants, 144);
        assert_eq!(rep_a.total_deferrals, 12);
        assert_eq!(rep_a.total_deadline_overrides, 0);
        assert_eq!(rep_a.total_heavy_collisions_avoided, 6);
        assert_eq!(rep_a.worst_deferral_p99_frames, 1);
        assert_eq!(rep_a.worst_deferral_max_frames, 2);
        assert_eq!(rep_a.worst_job_ewma_cost_us, 2200);
        assert_eq!(rep_a.floor_headroom_p50_us, 3400);

        let bytes = serde_json::to_vec_pretty(&rep_a).expect("ser rep");
        let ver =
            verify_mcu_work_scheduler_gate_bytes(&bytes, strict_ceilings()).expect("verify ok");
        assert!(ver.verified);
        assert_eq!(ver.format, MCU_WORK_SCHEDULER_GATE_VERIFY_FORMAT);
        assert_eq!(ver.worst_job_ewma_cost_us, 2200);

        let md = render_mcu_work_scheduler_gate_markdown(&rep_a);
        assert!(md.contains("MCU Anti-Collision Work Scheduler Gate"));
        assert!(md.contains("`jpeg`"));

        // Alias schema variant (`jobs_granted`, `jobs_deferred`, `deadline_overrides`,
        // `heavy_collisions_prevented`, `deferral_age_frames`, `jobs[].name`, `jobs[].runs`).
        let alias = serde_json::json!({
            "targets": [{
                "label": "node-b",
                "frames_planned": 60,
                "heavy_collisions_prevented": 2,
                "deadline_overrides": 0,
                "jobs_granted": 40,
                "jobs_deferred": 4,
                "headroom_us": { "samples": 60, "avg": 3000, "p50": 2900, "p90": 3400, "p99": 3800, "max": 4000 },
                "deferral_age_frames": { "samples": 4, "avg": 1, "p50": 1, "p90": 1, "p99": 1, "max": 1 },
                "jobs": [
                    { "name": "ae", "cadence_frames": 2, "max_defer_frames": 4, "priority": 200, "ewma_cost_us": 500, "runs": 30, "deferrals": 0, "deadline_overrides": 0 },
                    { "name": "hud", "cadence_frames": 6, "max_defer_frames": 6, "priority": 140, "ewma_cost_us": 1800, "runs": 10, "deferrals": 4, "deadline_overrides": 0 }
                ]
            }]
        });
        let alias_bytes = serde_json::to_vec(&alias).expect("ser alias");
        let rep_alias =
            evaluate_mcu_work_scheduler_gate("unit-prod", &alias_bytes, strict_ceilings())
                .expect("eval alias");
        assert!(rep_alias.pass);
        assert_eq!(rep_alias.targets[0].label, "node-b");
        assert_eq!(rep_alias.targets[0].health, WorkSchedulerHealth::Deferred);
        assert_eq!(rep_alias.total_heavy_collisions_avoided, 2);
    }

    #[test]
    fn fails_closed_on_min_keys_monotonicity_invariants_and_policy_violations() {
        // 1. Forbidden `min` key anywhere in payload.
        let mut bad_min = sample_daedalus_work_scheduler_json();
        bad_min["headroom_us"]["min"] = serde_json::json!(1200);
        let err = evaluate_mcu_work_scheduler_gate(
            "unit-prod",
            &serde_json::to_vec(&bad_min).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Non-monotonic distribution window.
        let mut bad_win = sample_daedalus_work_scheduler_json();
        bad_win["headroom_us"]["p90"] = serde_json::json!(4900);
        let err = evaluate_mcu_work_scheduler_gate(
            "unit-prod",
            &serde_json::to_vec(&bad_win).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("non-monotonic window must fail");
        assert!(err.contains("not monotonic"), "{err}");

        // 3. Job grants sum contradiction.
        let mut bad_sum = sample_daedalus_work_scheduler_json();
        bad_sum["total_grants"] = serde_json::json!(999);
        let err = evaluate_mcu_work_scheduler_gate(
            "unit-prod",
            &serde_json::to_vec(&bad_sum).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("grants sum mismatch must fail");
        assert!(err.contains("contradicts sum(jobs.grants)"), "{err}");

        // 4. All 4 policy threshold violations trigger cleanly and verifier rejects.
        let mut bad_pol = sample_daedalus_work_scheduler_json();
        bad_pol["health"] = serde_json::json!("overloaded");
        bad_pol["total_deadline_overrides"] = serde_json::json!(2);
        bad_pol["window_deadline_overrides"] = serde_json::json!(2);
        bad_pol["defer_age_frames"] = serde_json::json!({
            "samples": 12,
            "avg": 3,
            "p50": 3,
            "p90": 4,
            "p99": 5,
            "max": 6,
            "lifetime_max": 6
        });
        bad_pol["jobs"][3]["ewma_cost_us"] = serde_json::json!(5500);
        bad_pol["jobs"][3]["deadline_overrides"] = serde_json::json!(2);
        bad_pol["jobs"][3]["max_defer_age"] = serde_json::json!(6);
        let rep = evaluate_mcu_work_scheduler_gate(
            "unit-prod",
            &serde_json::to_vec(&bad_pol).expect("ser"),
            strict_ceilings(),
        )
        .expect("eval returns failing report");
        assert!(!rep.pass);
        let joined = rep.violations.join("; ");
        assert!(joined.contains("max_deadline_overrides"), "{joined}");
        assert!(joined.contains("max_deferral_p99_frames"), "{joined}");
        assert!(joined.contains("max_deferral_max_frames"), "{joined}");
        assert!(joined.contains("max_job_ewma_cost_us"), "{joined}");

        let ver_err = verify_mcu_work_scheduler_gate_bytes(
            &serde_json::to_vec(&rep).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("verifier must reject failing receipt");
        assert!(ver_err.contains("failing"), "{ver_err}");
    }
}
