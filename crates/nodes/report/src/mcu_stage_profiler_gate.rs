//! Pure-Rust, zero-`unsafe`, zero-external-tool Multi-Stage Pipeline Latency Profiler &
//! Worst-Frame Spike Attribution Gate (`gaia.report.mcu-stage-profiler-gate` + fail-closed
//! `gaia.check.mcu-stage-profiler-gate`).
//!
//! Aligned directly with Daedalus `McuPipelineStageProfiler` / `write_stage_profiler_json`:
//! ingests rolling `AVG / P50 / P90 / P99 / MAX` microsecond distributions for end-to-end
//! `total` frame time and each registered pipeline stage (`wait`, `ppa`, `det`, `ovl`, `jpeg`,
//! `eth`, `com`, `vs`, ...), together with `spike_threshold_us`, `spike_count`, and the exact
//! `worst_frame` spike attribution record (`frame_idx`, `total_us`, `dominant_stage`,
//! `dominant_stage_us`, `dominant_share_permille`, `unaccounted_us`, and per-stage durations).
//!
//! Enforces:
//! - Hard worst-case ceilings: `max_total_p99_us`, `max_total_max_us`, `max_spike_count`, and
//!   `max_unaccounted_us`.
//! - Monotonic `P50 <= P90 <= P99 <= MAX`, `AVG <= MAX`, and `MAX <= lifetime_max_us` invariants
//!   across `total` and every registered stage.
//! - Cross-field spike & attribution invariants (`worst_frame.total_us <= total.max_us`,
//!   `dominant_stage` consistency, `unaccounted_us == total_us.saturating_sub(sum(stage_us))`,
//!   and `spike_threshold_us` vs `spike_count` consistency).
//! - Fail-closed rejection of any forbidden `min` / `min_*` / `*_min` key anywhere in the
//!   JSON telemetry or receipt.

use std::collections::{BTreeMap, BTreeSet};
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
use crate::mcu_link_health_gate::fmt_rtt_compact;

const REPORT_NAME: &str = "gaia.report.mcu-stage-profiler-gate";
const CHECK_NAME: &str = "gaia.check.mcu-stage-profiler-gate";
const RECIPE_VERSION: u32 = 1;

/// Schema identifier for `stage-profiler-gate.json`.
pub const MCU_STAGE_PROFILER_GATE_FORMAT: &str = "gaia.mcu-stage-profiler-gate";
/// Schema version for `stage-profiler-gate.json`.
pub const MCU_STAGE_PROFILER_GATE_VERSION: u32 = 1;
/// Schema identifier for `stage-profiler-gate-verify.json`.
pub const MCU_STAGE_PROFILER_GATE_VERIFY_FORMAT: &str = "gaia.mcu-stage-profiler-gate-verify";
/// Schema version for `stage-profiler-gate-verify.json`.
pub const MCU_STAGE_PROFILER_GATE_VERIFY_VERSION: u32 = 1;

const REPORT_FILE: &str = "stage-profiler-gate.json";
const SUMMARY_FILE: &str = "stage-profiler-gate.md";
const VERIFY_FILE: &str = "stage-profiler-gate-verify.json";

/// Monotonic microsecond latency window (`AVG / P50 / P90 / P99 / MAX` + `lifetime_max_us`,
/// strictly omitting `min`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageProfilerWindowUs {
    pub avg_us: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    pub lifetime_max_us: u64,
}

/// Rolling microsecond latency summary for one registered pipeline stage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuStageProfileEntry {
    pub tag: String,
    pub avg_us: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    pub lifetime_max_us: u64,
}

/// Exact single-stage microsecond duration captured on the worst frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorstFrameStageSample {
    pub tag: String,
    pub us: u64,
}

/// Exact spike-attribution snapshot for the single worst `total_us` frame in the window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuWorstFrameProfile {
    pub frame_idx: u64,
    pub total_us: u64,
    pub dominant_stage: String,
    pub dominant_stage_us: u64,
    pub dominant_share_permille: u64,
    pub unaccounted_us: u64,
    pub stage_us: Vec<WorstFrameStageSample>,
}

/// Policy ceilings enforced by `gaia.report.mcu-stage-profiler-gate` and
/// `gaia.check.mcu-stage-profiler-gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuStageProfilerCeilings {
    /// Ceiling on `total.p99_us` (`0` disables).
    pub max_total_p99_us: u64,
    /// Hard ceiling on `total.max_us` and `worst_frame.total_us` (`0` disables).
    pub max_total_max_us: u64,
    /// Maximum allowed `spike_count` per target (`0` enforces zero spikes).
    pub max_spike_count: u64,
    /// Ceiling on `worst_frame.unaccounted_us` (`0` disables).
    pub max_unaccounted_us: u64,
}

/// Per-target evaluated multi-stage profiler row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuStageProfilerRow {
    pub label: String,
    pub total: StageProfilerWindowUs,
    pub spike_threshold_us: u64,
    pub spike_count: u64,
    pub stage_count: usize,
    pub stages: Vec<McuStageProfileEntry>,
    pub worst_frame: McuWorstFrameProfile,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Full structured report emitted as `stage-profiler-gate.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuStageProfilerGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub ceilings: McuStageProfilerCeilings,
    pub worst_total_p99_us: u64,
    pub worst_total_max_us: u64,
    pub worst_lifetime_max_us: u64,
    pub total_spike_count: u64,
    pub worst_unaccounted_us: u64,
    pub worst_dominant_stage: String,
    pub worst_dominant_stage_us: u64,
    pub worst_dominant_share_permille: u64,
    pub targets: Vec<McuStageProfilerRow>,
    pub violations: Vec<String>,
}

/// Offline verification receipt emitted as `stage-profiler-gate-verify.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuStageProfilerGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub worst_total_p99_us: u64,
    pub worst_total_max_us: u64,
    pub worst_lifetime_max_us: u64,
    pub total_spike_count: u64,
    pub worst_unaccounted_us: u64,
    pub worst_dominant_stage: String,
    pub worst_dominant_stage_us: u64,
    pub worst_dominant_share_permille: u64,
    pub ceilings: McuStageProfilerCeilings,
    pub receipt_sha256: String,
}

fn write_file_0644(path: &Path, data: &[u8]) -> Result<(), String> {
    std::fs::write(path, data).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod 0644 {}: {e}", path.display()))
}

fn resolve_artifact_file(path: &Path) -> Result<std::path::PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if path.is_dir() {
        let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(path)
            .map_err(|e| format!("reading artifact directory {}: {e}", path.display()))?
            .filter_map(|e| e.ok().map(|d| d.path()))
            .filter(|p| p.is_file())
            .collect();
        entries.sort();
        if let Some(first) = entries.into_iter().next() {
            return Ok(first);
        }
    }
    Err(format!(
        "artifact path {} does not contain a readable file",
        path.display()
    ))
}

fn require_u64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx} missing required non-negative integer `{key}`"))
}

fn validate_window_invariants(w: StageProfilerWindowUs, ctx: &str) -> Result<(), String> {
    if !(w.p50_us <= w.p90_us && w.p90_us <= w.p99_us && w.p99_us <= w.max_us) {
        return Err(format!(
            "{ctx} latency window is not monotonic (p50={} p90={} p99={} max={})",
            w.p50_us, w.p90_us, w.p99_us, w.max_us
        ));
    }
    if w.avg_us > w.max_us {
        return Err(format!(
            "{ctx} avg_us ({}) exceeds max_us ({})",
            w.avg_us, w.max_us
        ));
    }
    if w.lifetime_max_us < w.max_us {
        return Err(format!(
            "{ctx} lifetime_max_us ({}) is below max_us ({})",
            w.lifetime_max_us, w.max_us
        ));
    }
    Ok(())
}

fn parse_window(val: &Value, ctx: &str) -> Result<StageProfilerWindowUs, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let avg_us = require_u64(obj, "avg_us", ctx)?;
    let p50_us = require_u64(obj, "p50_us", ctx)?;
    let p90_us = require_u64(obj, "p90_us", ctx)?;
    let p99_us = require_u64(obj, "p99_us", ctx)?;
    let max_us = require_u64(obj, "max_us", ctx)?;
    let lifetime_max_us = match obj.get("lifetime_max_us") {
        None => max_us,
        Some(v) => v
            .as_u64()
            .ok_or_else(|| format!("{ctx}.lifetime_max_us must be a non-negative integer"))?,
    };
    let w = StageProfilerWindowUs {
        avg_us,
        p50_us,
        p90_us,
        p99_us,
        max_us,
        lifetime_max_us,
    };
    validate_window_invariants(w, ctx)?;
    Ok(w)
}

fn parse_stage_entry(val: &Value, ctx: &str) -> Result<McuStageProfileEntry, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let tag = obj
        .get("tag")
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{ctx} missing required non-empty string `tag` (or `name`)"))?
        .to_string();
    let w = parse_window(val, ctx)?;
    Ok(McuStageProfileEntry {
        tag,
        avg_us: w.avg_us,
        p50_us: w.p50_us,
        p90_us: w.p90_us,
        p99_us: w.p99_us,
        max_us: w.max_us,
        lifetime_max_us: w.lifetime_max_us,
    })
}

fn parse_worst_frame(
    val: &Value,
    stages: &[McuStageProfileEntry],
    ctx: &str,
) -> Result<McuWorstFrameProfile, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    if let Some(valid_val) = obj.get("valid") {
        let valid = valid_val
            .as_bool()
            .ok_or_else(|| format!("{ctx}.valid must be a boolean"))?;
        if !valid {
            return Err(format!(
                "{ctx}.valid is false (at least one profiled frame is required)"
            ));
        }
    }
    let frame_idx = require_u64(obj, "frame_idx", ctx)?;
    let total_us = require_u64(obj, "total_us", ctx)?;
    let dominant_stage = obj
        .get("dominant_stage")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx} missing required string `dominant_stage`"))?
        .trim()
        .to_string();
    let dominant_stage_us = require_u64(obj, "dominant_stage_us", ctx)?;
    let dominant_share_permille = require_u64(obj, "dominant_share_permille", ctx)?;
    let unaccounted_us = require_u64(obj, "unaccounted_us", ctx)?;

    // Support Daedalus `write_stage_profiler_json` verbatim (`stages: [{idx?, name|tag, us}]`),
    // compact positional array (`stage_us: [u64, ...]`), object map (`stage_us: {tag: u64}`),
    // or array of `{tag|name, us}` objects (`stage_us: [{tag, us}]`).
    let stage_us: Vec<WorstFrameStageSample> = if let Some(raw_su) = obj.get("stage_us") {
        match raw_su {
            Value::Array(arr) => {
                if arr.iter().all(Value::is_u64) {
                    if arr.len() != stages.len() {
                        return Err(format!(
                            "{ctx}.stage_us length ({}) does not match stages length ({})",
                            arr.len(),
                            stages.len()
                        ));
                    }
                    arr.iter()
                        .zip(stages.iter())
                        .map(|(v, st)| WorstFrameStageSample {
                            tag: st.tag.clone(),
                            us: v.as_u64().unwrap_or(0),
                        })
                        .collect()
                } else {
                    let mut out = Vec::with_capacity(arr.len());
                    for (idx, item) in arr.iter().enumerate() {
                        let ictx = format!("{ctx}.stage_us[{idx}]");
                        let iobj = item
                            .as_object()
                            .ok_or_else(|| format!("{ictx} must be an integer or object"))?;
                        let tag = iobj
                            .get("tag")
                            .or_else(|| iobj.get("name"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| format!("{ictx} missing non-empty `tag` (or `name`)"))?
                            .to_string();
                        let us = require_u64(iobj, "us", &ictx)?;
                        out.push(WorstFrameStageSample { tag, us });
                    }
                    out
                }
            }
            Value::Object(map) => {
                let mut out = Vec::with_capacity(map.len());
                // Preserve registered stage order first, then any remaining keys sorted.
                let mut used = BTreeSet::new();
                for st in stages {
                    if let Some(v) = map.get(&st.tag) {
                        let us = v.as_u64().ok_or_else(|| {
                            format!("{ctx}.stage_us.{} must be a non-negative integer", st.tag)
                        })?;
                        used.insert(st.tag.as_str());
                        out.push(WorstFrameStageSample {
                            tag: st.tag.clone(),
                            us,
                        });
                    }
                }
                for (k, v) in map {
                    if !used.contains(k.as_str()) {
                        let us = v.as_u64().ok_or_else(|| {
                            format!("{ctx}.stage_us.{k} must be a non-negative integer")
                        })?;
                        out.push(WorstFrameStageSample {
                            tag: k.trim().to_string(),
                            us,
                        });
                    }
                }
                out
            }
            _ => {
                return Err(format!("{ctx}.stage_us must be an array or JSON object"));
            }
        }
    } else if let Some(raw_st) = obj.get("stages") {
        let arr = raw_st
            .as_array()
            .ok_or_else(|| format!("{ctx}.stages must be an array"))?;
        let mut out = Vec::with_capacity(arr.len());
        for (idx, item) in arr.iter().enumerate() {
            let ictx = format!("{ctx}.stages[{idx}]");
            let iobj = item
                .as_object()
                .ok_or_else(|| format!("{ictx} must be a JSON object"))?;
            let tag = iobj
                .get("tag")
                .or_else(|| iobj.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("{ictx} missing non-empty `name` (or `tag`)"))?
                .to_string();
            let us = require_u64(iobj, "us", &ictx)?;
            out.push(WorstFrameStageSample { tag, us });
        }
        out
    } else {
        return Err(format!(
            "{ctx} missing required `stage_us` or `stages` breakdown"
        ));
    };

    Ok(McuWorstFrameProfile {
        frame_idx,
        total_us,
        dominant_stage,
        dominant_stage_us,
        dominant_share_permille,
        unaccounted_us,
        stage_us,
    })
}

fn validate_row_invariants(row: &McuStageProfilerRow, ctx: &str) -> Result<(), String> {
    validate_window_invariants(row.total, &format!("{ctx}.total"))?;

    if row.stage_count != row.stages.len() {
        return Err(format!(
            "{ctx}.stage_count ({}) does not match stages.len() ({})",
            row.stage_count,
            row.stages.len()
        ));
    }

    let mut stage_max_by_tag: BTreeMap<&str, u64> = BTreeMap::new();
    for (idx, st) in row.stages.iter().enumerate() {
        let sctx = format!("{ctx}.stages[{idx}]");
        if st.tag.trim().is_empty() {
            return Err(format!("{sctx}.tag must be non-empty"));
        }
        validate_window_invariants(
            StageProfilerWindowUs {
                avg_us: st.avg_us,
                p50_us: st.p50_us,
                p90_us: st.p90_us,
                p99_us: st.p99_us,
                max_us: st.max_us,
                lifetime_max_us: st.lifetime_max_us,
            },
            &sctx,
        )?;
        if stage_max_by_tag
            .insert(st.tag.as_str(), st.max_us)
            .is_some()
        {
            return Err(format!("{ctx} has duplicate stage tag `{}`", st.tag));
        }
    }

    let wf = &row.worst_frame;
    if wf.dominant_share_permille > 1000 {
        return Err(format!(
            "{ctx}.worst_frame.dominant_share_permille ({}) exceeds 1000",
            wf.dominant_share_permille
        ));
    }
    if wf.unaccounted_us > wf.total_us {
        return Err(format!(
            "{ctx}.worst_frame.unaccounted_us ({}) exceeds worst_frame.total_us ({})",
            wf.unaccounted_us, wf.total_us
        ));
    }
    if wf.total_us > row.total.max_us {
        return Err(format!(
            "{ctx}.worst_frame.total_us ({}) exceeds total.max_us ({})",
            wf.total_us, row.total.max_us
        ));
    }

    if row.spike_threshold_us > 0 {
        if row.total.max_us > row.spike_threshold_us && row.spike_count == 0 {
            return Err(format!(
                "{ctx}.total.max_us ({}) exceeds spike_threshold_us ({}) while spike_count == 0",
                row.total.max_us, row.spike_threshold_us
            ));
        }
        if row.spike_count > 0 && row.total.max_us <= row.spike_threshold_us {
            return Err(format!(
                "{ctx}.spike_count ({}) > 0 while total.max_us ({}) <= spike_threshold_us ({})",
                row.spike_count, row.total.max_us, row.spike_threshold_us
            ));
        }
    }

    let mut seen_wf_tags = BTreeSet::new();
    let mut sum_stage_us = 0u64;
    let mut max_stage_us = 0u64;
    let mut dom_found = false;
    for (idx, s) in wf.stage_us.iter().enumerate() {
        let sctx = format!("{ctx}.worst_frame.stage_us[{idx}]");
        if s.tag.trim().is_empty() {
            return Err(format!("{sctx}.tag must be non-empty"));
        }
        if !seen_wf_tags.insert(s.tag.as_str()) {
            return Err(format!(
                "{ctx}.worst_frame.stage_us has duplicate tag `{}`",
                s.tag
            ));
        }
        if let Some(&st_max) = stage_max_by_tag.get(s.tag.as_str()) {
            if s.us > st_max {
                return Err(format!(
                    "{ctx}.worst_frame stage `{}` ({} us) exceeds stage max_us ({} us)",
                    s.tag, s.us, st_max
                ));
            }
        } else if !row.stages.is_empty() {
            return Err(format!(
                "{ctx}.worst_frame references unknown stage `{}` not present in `stages`",
                s.tag
            ));
        }
        sum_stage_us = sum_stage_us.saturating_add(s.us);
        max_stage_us = max_stage_us.max(s.us);
        if s.tag == wf.dominant_stage {
            dom_found = true;
            if s.us != wf.dominant_stage_us {
                return Err(format!(
                    "{ctx}.worst_frame.dominant_stage_us ({}) does not match stage `{}` duration ({})",
                    wf.dominant_stage_us, s.tag, s.us
                ));
            }
        }
    }

    if !row.stages.is_empty() && wf.stage_us.len() != row.stages.len() {
        return Err(format!(
            "{ctx}.worst_frame.stage_us count ({}) does not match stages count ({})",
            wf.stage_us.len(),
            row.stages.len()
        ));
    }

    if !wf.stage_us.is_empty() {
        if wf.dominant_stage.is_empty() {
            return Err(format!(
                "{ctx}.worst_frame.dominant_stage must be non-empty when stages are present"
            ));
        }
        if !dom_found {
            return Err(format!(
                "{ctx}.worst_frame.dominant_stage `{}` not found in worst_frame.stage_us",
                wf.dominant_stage
            ));
        }
        if wf.dominant_stage_us < max_stage_us {
            return Err(format!(
                "{ctx}.worst_frame.dominant_stage `{}` ({} us) is smaller than max stage duration ({} us)",
                wf.dominant_stage, wf.dominant_stage_us, max_stage_us
            ));
        }
        let expected_unaccounted = wf.total_us.saturating_sub(sum_stage_us);
        if wf.unaccounted_us != expected_unaccounted {
            return Err(format!(
                "{ctx}.worst_frame.unaccounted_us ({}) does not match total_us - sum(stage_us) ({expected_unaccounted})",
                wf.unaccounted_us
            ));
        }
    } else if wf.dominant_stage_us > 0 {
        return Err(format!(
            "{ctx}.worst_frame.dominant_stage_us ({}) > 0 while stage_us is empty",
            wf.dominant_stage_us
        ));
    }

    Ok(())
}

fn evaluate_row_violations(
    row: &McuStageProfilerRow,
    ceilings: McuStageProfilerCeilings,
) -> Vec<String> {
    let mut viols = Vec::new();
    let lbl = &row.label;
    if ceilings.max_total_p99_us > 0 && row.total.p99_us > ceilings.max_total_p99_us {
        viols.push(format!(
            "target `{lbl}` total.p99_us ({} us) exceeds max_total_p99_us ({} us)",
            row.total.p99_us, ceilings.max_total_p99_us
        ));
    }
    if ceilings.max_total_max_us > 0 && row.total.max_us > ceilings.max_total_max_us {
        let dom = if row.worst_frame.dominant_stage.is_empty() {
            "none"
        } else {
            row.worst_frame.dominant_stage.as_str()
        };
        viols.push(format!(
            "target `{lbl}` total.max_us ({} us, worst frame #{} dominant `{dom}` {} us) exceeds max_total_max_us ({} us)",
            row.total.max_us,
            row.worst_frame.frame_idx,
            row.worst_frame.dominant_stage_us,
            ceilings.max_total_max_us
        ));
    }
    if row.spike_count > ceilings.max_spike_count {
        viols.push(format!(
            "target `{lbl}` spike_count ({}) exceeds max_spike_count ({})",
            row.spike_count, ceilings.max_spike_count
        ));
    }
    if ceilings.max_unaccounted_us > 0
        && row.worst_frame.unaccounted_us > ceilings.max_unaccounted_us
    {
        viols.push(format!(
            "target `{lbl}` worst_frame.unaccounted_us ({} us) exceeds max_unaccounted_us ({} us)",
            row.worst_frame.unaccounted_us, ceilings.max_unaccounted_us
        ));
    }
    viols
}

/// Rejects any forbidden `min` / `min_*` / `*_min` key recursively across a JSON value.
pub fn reject_stage_profiler_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)
}

/// Formats a permille value (`0..=1000`) as 1-decimal percentage (e.g. `613` -> `"61.3%"`).
pub fn fmt_share_permille_pct(permille: u64) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
}

/// Evaluates raw multi-stage profiler telemetry JSON (accepting Daedalus's verbatim single-object
/// `write_stage_profiler_json` output as well as multi-target `{ "targets": [...] }` or `[...]`)
/// into a deterministic [`McuStageProfilerGateReport`] and Markdown summary.
pub fn evaluate_mcu_stage_profiler_gate(
    product: &str,
    raw_json: &[u8],
    ceilings: McuStageProfilerCeilings,
) -> Result<(McuStageProfilerGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".to_string());
    }
    let val: Value = serde_json::from_slice(raw_json)
        .map_err(|e| format!("parsing stage-profiler telemetry JSON: {e}"))?;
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
                "stage-profiler telemetry JSON must be an object, array, or `{ \"targets\": [...] }`"
                    .to_string(),
            );
        }
    };
    if raw_targets.is_empty() {
        return Err("stage-profiler telemetry JSON contains zero targets".to_string());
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
            None if single_obj_mode => "pipeline".to_string(),
            None => {
                return Err(format!("{ctx} missing required non-empty string `label`"));
            }
        };
        if !seen_labels.insert(label.clone()) {
            return Err(format!("duplicate target label `{label}`"));
        }

        let total = parse_window(
            obj.get("total")
                .ok_or_else(|| format!("{ctx} missing required object `total`"))?,
            &format!("{ctx}.total"),
        )?;
        let spike_threshold_us = require_u64(obj, "spike_threshold_us", &ctx)?;
        let spike_count = require_u64(obj, "spike_count", &ctx)?;

        let raw_stages = obj
            .get("stages")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{ctx} missing required array `stages`"))?;
        let mut stages = Vec::with_capacity(raw_stages.len());
        for (sidx, sval) in raw_stages.iter().enumerate() {
            stages.push(parse_stage_entry(sval, &format!("{ctx}.stages[{sidx}]"))?);
        }

        let worst_frame = parse_worst_frame(
            obj.get("worst_frame")
                .ok_or_else(|| format!("{ctx} missing required object `worst_frame`"))?,
            &stages,
            &format!("{ctx}.worst_frame"),
        )?;

        let mut row = McuStageProfilerRow {
            label,
            total,
            spike_threshold_us,
            spike_count,
            stage_count: stages.len(),
            stages,
            worst_frame,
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

    let mut worst_total_p99_us = 0u64;
    let mut worst_total_max_us = 0u64;
    let mut worst_lifetime_max_us = 0u64;
    let mut total_spike_count = 0u64;
    let mut worst_unaccounted_us = 0u64;
    let mut worst_frame_total_seen: Option<u64> = None;
    let mut worst_dominant_stage = String::new();
    let mut worst_dominant_stage_us = 0u64;
    let mut worst_dominant_share_permille = 0u64;
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut all_violations = Vec::new();

    for row in &rows {
        worst_total_p99_us = worst_total_p99_us.max(row.total.p99_us);
        worst_total_max_us = worst_total_max_us.max(row.total.max_us);
        worst_lifetime_max_us = worst_lifetime_max_us.max(row.total.lifetime_max_us);
        total_spike_count = total_spike_count.saturating_add(row.spike_count);
        worst_unaccounted_us = worst_unaccounted_us.max(row.worst_frame.unaccounted_us);
        let take_dom = match worst_frame_total_seen {
            None => true,
            Some(prev) => row.worst_frame.total_us > prev,
        };
        if take_dom {
            worst_frame_total_seen = Some(row.worst_frame.total_us);
            worst_dominant_stage = row.worst_frame.dominant_stage.clone();
            worst_dominant_stage_us = row.worst_frame.dominant_stage_us;
            worst_dominant_share_permille = row.worst_frame.dominant_share_permille;
        }
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            all_violations.extend(row.violations.iter().cloned());
        }
    }

    let pass = all_violations.is_empty();
    let report = McuStageProfilerGateReport {
        format: MCU_STAGE_PROFILER_GATE_FORMAT.to_string(),
        version: MCU_STAGE_PROFILER_GATE_VERSION,
        product: product.to_string(),
        pass,
        passed: pass,
        verified: pass,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        ceilings,
        worst_total_p99_us,
        worst_total_max_us,
        worst_lifetime_max_us,
        total_spike_count,
        worst_unaccounted_us,
        worst_dominant_stage,
        worst_dominant_stage_us,
        worst_dominant_share_permille,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_stage_profiler_gate_markdown(&report);
    Ok((report, md))
}

/// Renders [`McuStageProfilerGateReport`] as deterministic, zero-`min` Markdown.
pub fn render_mcu_stage_profiler_gate_markdown(report: &McuStageProfilerGateReport) -> String {
    let mut out = String::new();
    let badge = if report.pass { "PASS" } else { "FAIL" };
    let dom = if report.worst_dominant_stage.is_empty() {
        "none"
    } else {
        report.worst_dominant_stage.as_str()
    };
    let _ = writeln!(
        out,
        "# Multi-Stage Pipeline Latency Profiler & Spike Attribution Gate: `{}`",
        report.product
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- **Verdict:** `{badge}` ({}/{} targets passed, {} spikes, worst p99 `{}`, max `{}`, lifetime max `{}`)",
        report.passed_targets,
        report.target_count,
        report.total_spike_count,
        fmt_rtt_compact(report.worst_total_p99_us),
        fmt_rtt_compact(report.worst_total_max_us),
        fmt_rtt_compact(report.worst_lifetime_max_us)
    );
    let _ = writeln!(
        out,
        "- **Worst-Frame Dominant Stage:** `{dom}` (`{}`, {}), worst unaccounted `{}`",
        fmt_rtt_compact(report.worst_dominant_stage_us),
        fmt_share_permille_pct(report.worst_dominant_share_permille),
        fmt_rtt_compact(report.worst_unaccounted_us)
    );
    let _ = writeln!(
        out,
        "- **Policy:** max_total_p99_us=`{}`, max_total_max_us=`{}`, max_spike_count=`{}`, max_unaccounted_us=`{}`",
        report.ceilings.max_total_p99_us,
        report.ceilings.max_total_max_us,
        report.ceilings.max_spike_count,
        report.ceilings.max_unaccounted_us
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Total AVG / P50 / P90 / P99 / MAX (us) | Lifetime MAX | Spikes (Thresh) | Worst Frame | Dominant Stage | Unaccounted | Status |"
    );
    let _ = writeln!(out, "| --- | ---: | ---: | ---: | --- | --- | ---: | --- |");
    for row in &report.targets {
        let rdom = if row.worst_frame.dominant_stage.is_empty() {
            "none"
        } else {
            row.worst_frame.dominant_stage.as_str()
        };
        let _ = writeln!(
            out,
            "| `{}` | {} / {} / {} / {} / {} | {} us | {} ({} us) | #{} ({} us) | `{}` ({} us, {}) | {} us | {} |",
            row.label,
            row.total.avg_us,
            row.total.p50_us,
            row.total.p90_us,
            row.total.p99_us,
            row.total.max_us,
            row.total.lifetime_max_us,
            row.spike_count,
            row.spike_threshold_us,
            row.worst_frame.frame_idx,
            row.worst_frame.total_us,
            rdom,
            row.worst_frame.dominant_stage_us,
            fmt_share_permille_pct(row.worst_frame.dominant_share_permille),
            row.worst_frame.unaccounted_us,
            if row.passed { "PASS" } else { "FAIL" }
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Stage | AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us) | Lifetime MAX (us) | Worst Frame (us) |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );
    for row in &report.targets {
        let wf_map: BTreeMap<&str, u64> = row
            .worst_frame
            .stage_us
            .iter()
            .map(|s| (s.tag.as_str(), s.us))
            .collect();
        for st in &row.stages {
            let wf_us = wf_map.get(st.tag.as_str()).copied().unwrap_or(0);
            let _ = writeln!(
                out,
                "| `{}` | `{}` | {} | {} | {} | {} | {} | {} | {} |",
                row.label,
                st.tag,
                st.avg_us,
                st.p50_us,
                st.p90_us,
                st.p99_us,
                st.max_us,
                st.lifetime_max_us,
                wf_us
            );
        }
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

/// Independently verifies a serialized `stage-profiler-gate.json` receipt fail-closed
/// against caller-supplied policy ceilings and all latency/attribution/zero-`min` invariants.
pub fn verify_mcu_stage_profiler_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuStageProfilerCeilings,
) -> Result<McuStageProfilerGateVerifyReport, String> {
    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing {REPORT_FILE} receipt JSON: {e}"))?;
    reject_forbidden_min_keys(&raw_val, "")?;

    let report: McuStageProfilerGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("decoding {REPORT_FILE} receipt: {e}"))?;

    if report.format != MCU_STAGE_PROFILER_GATE_FORMAT {
        return Err(format!(
            "unexpected receipt format `{}`, expected `{MCU_STAGE_PROFILER_GATE_FORMAT}`",
            report.format
        ));
    }
    if report.version != MCU_STAGE_PROFILER_GATE_VERSION {
        return Err(format!(
            "unexpected receipt version {}, expected {MCU_STAGE_PROFILER_GATE_VERSION}",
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
            "stage-profiler gate receipt is not passing: {}",
            report.violations.join("; ")
        ));
    }
    if !report.violations.is_empty() {
        return Err("passing receipt must have empty `violations`".to_string());
    }

    let mut prev_label: Option<&str> = None;
    let mut calc_worst_p99 = 0u64;
    let mut calc_worst_max = 0u64;
    let mut calc_worst_lt_max = 0u64;
    let mut calc_total_spikes = 0u64;
    let mut calc_worst_unacc = 0u64;
    let mut calc_wf_total: Option<u64> = None;
    let mut calc_dom_stage = String::new();
    let mut calc_dom_us = 0u64;
    let mut calc_dom_share = 0u64;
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
                "stage-profiler verification failed: {}",
                viols.join("; ")
            ));
        }
        if !row.passed || !row.violations.is_empty() {
            return Err(format!(
                "{ctx} (`{}`) is marked failed inside passing receipt",
                row.label
            ));
        }

        calc_worst_p99 = calc_worst_p99.max(row.total.p99_us);
        calc_worst_max = calc_worst_max.max(row.total.max_us);
        calc_worst_lt_max = calc_worst_lt_max.max(row.total.lifetime_max_us);
        calc_total_spikes = calc_total_spikes.saturating_add(row.spike_count);
        calc_worst_unacc = calc_worst_unacc.max(row.worst_frame.unaccounted_us);
        let take_dom = match calc_wf_total {
            None => true,
            Some(prev) => row.worst_frame.total_us > prev,
        };
        if take_dom {
            calc_wf_total = Some(row.worst_frame.total_us);
            calc_dom_stage = row.worst_frame.dominant_stage.clone();
            calc_dom_us = row.worst_frame.dominant_stage_us;
            calc_dom_share = row.worst_frame.dominant_share_permille;
        }
        calc_passed += 1;
    }

    if report.passed_targets != calc_passed || report.failed_targets != 0 {
        return Err(format!(
            "passed_targets/failed_targets ({}/{}) mismatch computed ({calc_passed}/0)",
            report.passed_targets, report.failed_targets
        ));
    }
    if report.worst_total_p99_us != calc_worst_p99 {
        return Err(format!(
            "worst_total_p99_us ({}) != computed ({calc_worst_p99})",
            report.worst_total_p99_us
        ));
    }
    if report.worst_total_max_us != calc_worst_max {
        return Err(format!(
            "worst_total_max_us ({}) != computed ({calc_worst_max})",
            report.worst_total_max_us
        ));
    }
    if report.worst_lifetime_max_us != calc_worst_lt_max {
        return Err(format!(
            "worst_lifetime_max_us ({}) != computed ({calc_worst_lt_max})",
            report.worst_lifetime_max_us
        ));
    }
    if report.total_spike_count != calc_total_spikes {
        return Err(format!(
            "total_spike_count ({}) != computed ({calc_total_spikes})",
            report.total_spike_count
        ));
    }
    if report.worst_unaccounted_us != calc_worst_unacc {
        return Err(format!(
            "worst_unaccounted_us ({}) != computed ({calc_worst_unacc})",
            report.worst_unaccounted_us
        ));
    }
    if report.worst_dominant_stage != calc_dom_stage
        || report.worst_dominant_stage_us != calc_dom_us
        || report.worst_dominant_share_permille != calc_dom_share
    {
        return Err(format!(
            "worst_dominant_stage summary (`{}`, {} us, {}) != computed (`{calc_dom_stage}`, {calc_dom_us} us, {calc_dom_share})",
            report.worst_dominant_stage,
            report.worst_dominant_stage_us,
            report.worst_dominant_share_permille
        ));
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuStageProfilerGateVerifyReport {
        format: MCU_STAGE_PROFILER_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_STAGE_PROFILER_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: report.product,
        target_count: report.target_count,
        worst_total_p99_us: report.worst_total_p99_us,
        worst_total_max_us: report.worst_total_max_us,
        worst_lifetime_max_us: report.worst_lifetime_max_us,
        total_spike_count: report.total_spike_count,
        worst_unaccounted_us: report.worst_unaccounted_us,
        worst_dominant_stage: report.worst_dominant_stage,
        worst_dominant_stage_us: report.worst_dominant_stage_us,
        worst_dominant_share_permille: report.worst_dominant_share_permille,
        ceilings,
        receipt_sha256,
    })
}

/// Evaluates multi-stage pipeline latency profiler JSON and emits deterministic
/// `stage-profiler-gate.json` (`gaia.mcu-stage-profiler-gate` v1) and `stage-profiler-gate.md`.
#[node(
    id = "gaia.report.mcu-stage-profiler-gate",
    inputs(
        store,
        stage_profiler_json,
        product,
        max_total_p99_us,
        max_total_max_us,
        max_spike_count,
        max_unaccounted_us,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_stage_profiler_gate(
    store: &str,
    stage_profiler_json: Artifact,
    product: &str,
    max_total_p99_us: i64,
    max_total_max_us: i64,
    max_spike_count: i64,
    max_unaccounted_us: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    if max_total_p99_us < 0 {
        return Err(fail("`max_total_p99_us` must be >= 0".into()));
    }
    if max_total_max_us < 0 {
        return Err(fail("`max_total_max_us` must be >= 0".into()));
    }
    if max_spike_count < 0 {
        return Err(fail("`max_spike_count` must be >= 0".into()));
    }
    if max_unaccounted_us < 0 {
        return Err(fail("`max_unaccounted_us` must be >= 0".into()));
    }
    let ceilings = McuStageProfilerCeilings {
        max_total_p99_us: max_total_p99_us as u64,
        max_total_max_us: max_total_max_us as u64,
        max_spike_count: max_spike_count as u64,
        max_unaccounted_us: max_unaccounted_us as u64,
    };

    let in_obj = stage_profiler_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`stage_profiler_json` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("stage_profiler_json", in_obj.digest)
        .config("product", product.trim())
        .config("max_total_p99_us", ceilings.max_total_p99_us.to_string())
        .config("max_total_max_us", ceilings.max_total_max_us.to_string())
        .config("max_spike_count", ceilings.max_spike_count.to_string())
        .config(
            "max_unaccounted_us",
            ceilings.max_unaccounted_us.to_string(),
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
                .map_err(|e| fail(format!("reading stage-profiler telemetry JSON: {e}")))?;
            let (report, md) =
                evaluate_mcu_stage_profiler_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "MCU stage-profiler gate failed for `{}`: {}",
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

/// Fail-closed offline verifier for `stage-profiler-gate.json` (`gaia.mcu-stage-profiler-gate` v1).
#[node(
    id = "gaia.check.mcu-stage-profiler-gate",
    inputs(
        store,
        receipt,
        max_total_p99_us,
        max_total_max_us,
        max_spike_count,
        max_unaccounted_us
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_stage_profiler_gate(
    store: &str,
    receipt: Artifact,
    max_total_p99_us: i64,
    max_total_max_us: i64,
    max_spike_count: i64,
    max_unaccounted_us: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    if max_total_p99_us < 0 {
        return Err(fail("`max_total_p99_us` must be >= 0".into()));
    }
    if max_total_max_us < 0 {
        return Err(fail("`max_total_max_us` must be >= 0".into()));
    }
    if max_spike_count < 0 {
        return Err(fail("`max_spike_count` must be >= 0".into()));
    }
    if max_unaccounted_us < 0 {
        return Err(fail("`max_unaccounted_us` must be >= 0".into()));
    }
    let ceilings = McuStageProfilerCeilings {
        max_total_p99_us: max_total_p99_us as u64,
        max_total_max_us: max_total_max_us as u64,
        max_spike_count: max_spike_count as u64,
        max_unaccounted_us: max_unaccounted_us as u64,
    };

    let in_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", in_obj.digest)
        .config("max_total_p99_us", ceilings.max_total_p99_us.to_string())
        .config("max_total_max_us", ceilings.max_total_max_us.to_string())
        .config("max_spike_count", ceilings.max_spike_count.to_string())
        .config(
            "max_unaccounted_us",
            ceilings.max_unaccounted_us.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let in_file = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let bytes = std::fs::read(&in_file)
                .map_err(|e| fail(format!("reading stage-profiler receipt: {e}")))?;
            let verify = verify_mcu_stage_profiler_gate_bytes(&bytes, ceilings).map_err(fail)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn default_ceilings() -> McuStageProfilerCeilings {
        McuStageProfilerCeilings {
            max_total_p99_us: 28_000,
            max_total_max_us: 33_333,
            max_spike_count: 0,
            max_unaccounted_us: 2_000,
        }
    }

    fn clean_daedalus_payload() -> Value {
        json!({
            "frames": 120,
            "window_samples": 120,
            "windows_completed": 1,
            "spike_threshold_us": 40_000,
            "spike_count": 0,
            "lifetime_spike_count": 0,
            "total": {
                "samples": 120,
                "avg_us": 17_400,
                "p50_us": 17_100,
                "p90_us": 18_000,
                "p99_us": 18_500,
                "max_us": 21_200,
                "lifetime_max_us": 22_400
            },
            "worst_frame": {
                "valid": true,
                "frame_idx": 84,
                "total_us": 21_200,
                "dominant_stage_idx": 2,
                "dominant_stage": "det",
                "dominant_stage_us": 13_000,
                "dominant_share_permille": 613,
                "unaccounted_us": 600,
                "stages": [
                    { "idx": 0, "name": "wait", "us": 2_200 },
                    { "idx": 1, "name": "ppa", "us": 1_100 },
                    { "idx": 2, "name": "det", "us": 13_000 },
                    { "idx": 3, "name": "ovl", "us": 700 },
                    { "idx": 4, "name": "jpeg", "us": 2_100 },
                    { "idx": 5, "name": "eth", "us": 900 },
                    { "idx": 6, "name": "com", "us": 350 },
                    { "idx": 7, "name": "vs", "us": 250 }
                ]
            },
            "stages": [
                { "idx": 0, "name": "wait", "samples": 120, "avg_us": 1_400, "p50_us": 1_300, "p90_us": 1_800, "p99_us": 2_000, "max_us": 2_400, "lifetime_max_us": 2_600 },
                { "idx": 1, "name": "ppa", "samples": 120, "avg_us": 900, "p50_us": 900, "p90_us": 1_000, "p99_us": 1_050, "max_us": 1_200, "lifetime_max_us": 1_250 },
                { "idx": 2, "name": "det", "samples": 120, "avg_us": 11_200, "p50_us": 11_000, "p90_us": 12_100, "p99_us": 12_600, "max_us": 13_200, "lifetime_max_us": 13_800 },
                { "idx": 3, "name": "ovl", "samples": 120, "avg_us": 550, "p50_us": 540, "p90_us": 620, "p99_us": 680, "max_us": 750, "lifetime_max_us": 800 },
                { "idx": 4, "name": "jpeg", "samples": 120, "avg_us": 1_800, "p50_us": 1_750, "p90_us": 1_950, "p99_us": 2_050, "max_us": 2_200, "lifetime_max_us": 2_300 },
                { "idx": 5, "name": "eth", "samples": 120, "avg_us": 720, "p50_us": 700, "p90_us": 820, "p99_us": 880, "max_us": 950, "lifetime_max_us": 1_000 },
                { "idx": 6, "name": "com", "samples": 120, "avg_us": 280, "p50_us": 270, "p90_us": 310, "p99_us": 340, "max_us": 380, "lifetime_max_us": 400 },
                { "idx": 7, "name": "vs", "samples": 120, "avg_us": 190, "p50_us": 185, "p90_us": 220, "p99_us": 240, "max_us": 260, "lifetime_max_us": 290 }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_daedalus_stage_profiler_json_reproducibly() {
        let raw = serde_json::to_vec(&clean_daedalus_payload()).expect("serialize clean payload");
        let (rep_a, md_a) =
            evaluate_mcu_stage_profiler_gate("demo-pipeline", &raw, default_ceilings())
                .expect("evaluate a");
        let (rep_b, md_b) =
            evaluate_mcu_stage_profiler_gate("demo-pipeline", &raw, default_ceilings())
                .expect("evaluate b");
        assert_eq!(rep_a, rep_b);
        assert_eq!(md_a, md_b);
        assert!(rep_a.pass && rep_a.passed && rep_a.verified);
        assert_eq!(rep_a.target_count, 1);
        assert_eq!(rep_a.targets[0].label, "pipeline");
        assert_eq!(rep_a.worst_total_p99_us, 18_500);
        assert_eq!(rep_a.worst_total_max_us, 21_200);
        assert_eq!(rep_a.worst_lifetime_max_us, 22_400);
        assert_eq!(rep_a.total_spike_count, 0);
        assert_eq!(rep_a.worst_unaccounted_us, 600);
        assert_eq!(rep_a.worst_dominant_stage, "det");
        assert_eq!(rep_a.worst_dominant_stage_us, 13_000);
        assert_eq!(rep_a.worst_dominant_share_permille, 613);
        assert!(md_a.contains("`det` (`13.0ms`, 61.3%)"), "{md_a}");

        let bytes = serde_json::to_vec_pretty(&rep_a).expect("serialize receipt");
        let receipt_val: Value = serde_json::from_slice(&bytes).expect("parse receipt");
        reject_forbidden_min_keys(&receipt_val, "").expect("zero min keys");

        let ver = verify_mcu_stage_profiler_gate_bytes(&bytes, default_ceilings())
            .expect("verify receipt");
        assert!(ver.pass && ver.verified);
        assert_eq!(ver.worst_dominant_stage, "det");
        assert_eq!(ver.worst_dominant_share_permille, 613);

        // Also accept compact multi-target schema with `tag` and `stage_us` array.
        let compact = json!({
            "targets": [
                {
                    "label": "cam-b",
                    "total": { "avg_us": 14000, "p50_us": 13800, "p90_us": 15000, "p99_us": 16000, "max_us": 17000 },
                    "spike_threshold_us": 30000,
                    "spike_count": 0,
                    "stages": [
                        { "tag": "wait", "avg_us": 2000, "p50_us": 1900, "p90_us": 2200, "p99_us": 2400, "max_us": 2500 },
                        { "tag": "det", "avg_us": 11500, "p50_us": 11200, "p90_us": 12200, "p99_us": 13000, "max_us": 14000 }
                    ],
                    "worst_frame": {
                        "frame_idx": 12,
                        "total_us": 17000,
                        "dominant_stage": "det",
                        "dominant_stage_us": 14000,
                        "dominant_share_permille": 823,
                        "unaccounted_us": 500,
                        "stage_us": [2500, 14000]
                    }
                },
                {
                    "label": "cam-a",
                    "total": { "avg_us": 12000, "p50_us": 11900, "p90_us": 12500, "p99_us": 13000, "max_us": 14000 },
                    "spike_threshold_us": 30000,
                    "spike_count": 0,
                    "stages": [
                        { "tag": "det", "avg_us": 11500, "p50_us": 11400, "p90_us": 12000, "p99_us": 12500, "max_us": 13500 }
                    ],
                    "worst_frame": {
                        "frame_idx": 7,
                        "total_us": 14000,
                        "dominant_stage": "det",
                        "dominant_stage_us": 13500,
                        "dominant_share_permille": 964,
                        "unaccounted_us": 500,
                        "stage_us": { "det": 13500 }
                    }
                }
            ]
        });
        let (crep, _) = evaluate_mcu_stage_profiler_gate(
            "demo-multi",
            &serde_json::to_vec(&compact).expect("serialize compact"),
            default_ceilings(),
        )
        .expect("evaluate compact");
        assert!(crep.pass);
        assert_eq!(crep.targets[0].label, "cam-a");
        assert_eq!(crep.targets[1].label, "cam-b");
        assert_eq!(crep.worst_total_max_us, 17_000);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_spike_policy_violations() {
        // 1. Forbidden `min` key rejected.
        let mut bad_min = clean_daedalus_payload();
        bad_min["total"]["min_us"] = json!(9_000);
        let err = evaluate_mcu_stage_profiler_gate(
            "demo",
            &serde_json::to_vec(&bad_min).expect("serialize bad_min"),
            default_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Non-monotonic stage window rejected.
        let mut bad_mono = clean_daedalus_payload();
        bad_mono["stages"][2]["p99_us"] = json!(14_000);
        let err = evaluate_mcu_stage_profiler_gate(
            "demo",
            &serde_json::to_vec(&bad_mono).expect("serialize bad_mono"),
            default_ceilings(),
        )
        .expect_err("non-monotonic stage must fail");
        assert!(err.contains("not monotonic"), "{err}");

        // 3. Unaccounted overhead mismatch rejected.
        let mut bad_unacc = clean_daedalus_payload();
        bad_unacc["worst_frame"]["unaccounted_us"] = json!(100);
        let err = evaluate_mcu_stage_profiler_gate(
            "demo",
            &serde_json::to_vec(&bad_unacc).expect("serialize bad_unacc"),
            default_ceilings(),
        )
        .expect_err("unaccounted mismatch must fail");
        assert!(err.contains("unaccounted_us (100) does not match"), "{err}");

        // 4. Hidden `wait` stall spike triggers p99, max, spike_count, and unaccounted violations.
        let mut spike = clean_daedalus_payload();
        spike["spike_count"] = json!(1);
        spike["total"]["p99_us"] = json!(35_000);
        spike["total"]["max_us"] = json!(150_000);
        spike["total"]["lifetime_max_us"] = json!(150_000);
        spike["stages"][0]["max_us"] = json!(124_000);
        spike["stages"][0]["lifetime_max_us"] = json!(124_000);
        spike["stages"][2]["max_us"] = json!(20_000);
        spike["stages"][2]["lifetime_max_us"] = json!(20_000);
        spike["worst_frame"] = json!({
            "valid": true,
            "frame_idx": 5,
            "total_us": 150_000,
            "dominant_stage_idx": 0,
            "dominant_stage": "wait",
            "dominant_stage_us": 124_000,
            "dominant_share_permille": 826,
            "unaccounted_us": 2_500,
            "stages": [
                { "idx": 0, "name": "wait", "us": 124_000 },
                { "idx": 1, "name": "ppa", "us": 1_000 },
                { "idx": 2, "name": "det", "us": 19_500 },
                { "idx": 3, "name": "ovl", "us": 500 },
                { "idx": 4, "name": "jpeg", "us": 1_200 },
                { "idx": 5, "name": "eth", "us": 700 },
                { "idx": 6, "name": "com", "us": 350 },
                { "idx": 7, "name": "vs", "us": 250 }
            ]
        });
        let (rep, _) = evaluate_mcu_stage_profiler_gate(
            "demo",
            &serde_json::to_vec(&spike).expect("serialize spike"),
            default_ceilings(),
        )
        .expect("evaluate spike");
        assert!(!rep.pass);
        assert_eq!(rep.worst_dominant_stage, "wait");
        assert!(rep.violations.iter().any(|v| v.contains("total.p99_us")));
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("total.max_us") && v.contains("dominant `wait`"))
        );
        assert!(rep.violations.iter().any(|v| v.contains("spike_count")));
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("worst_frame.unaccounted_us"))
        );

        // 5. Verifier rejects stricter ceiling even on a passing receipt.
        let (ok_rep, _) = evaluate_mcu_stage_profiler_gate(
            "demo",
            &serde_json::to_vec(&clean_daedalus_payload()).expect("serialize ok"),
            default_ceilings(),
        )
        .expect("evaluate ok");
        let ok_bytes = serde_json::to_vec(&ok_rep).expect("serialize ok_rep");
        let stricter = McuStageProfilerCeilings {
            max_total_p99_us: 15_000,
            ..default_ceilings()
        };
        let err = verify_mcu_stage_profiler_gate_bytes(&ok_bytes, stricter)
            .expect_err("stricter ceiling must fail");
        assert!(err.contains("total.p99_us"), "{err}");
    }
}
