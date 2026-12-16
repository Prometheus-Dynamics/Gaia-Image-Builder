//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU Hard Worst-Case `MAX` Latency SLA Guard Gate
//! (`gaia.report.mcu-max-latency-sla-gate` + fail-closed `gaia.check.mcu-max-latency-sla-gate`).
//!
//! Aligned directly with Daedalus `McuMaxLatencyGuard` / `write_latency_guard_json`:
//! ingests verbatim Daedalus single-object JSON as well as multi-target `{ "targets": [...] }` /
//! `[...]` snapshots containing `loop_max_budget_us`, `compliance_permille`,
//! `lifetime_compliance_permille`, `verdict` (`compliant | margin_tight | breached |
//! chronic_breach`), `action` / `recommended_action` (`none | defer_telemetry | skip_preview |
//! shed_auxiliary | step_down_mode`), `worst_offender_stage`, and per-stage `stages` (`name`/`tag`,
//! `max_budget_us`, `window_max_us`, `lifetime_max_us`, `breach_count`,
//! `consecutive_breach_streak`, `worst_breach_excess_us`).
//!
//! Enforces:
//! - `required_compliance_permille` (`0..=1000`, `0` disables; checked against rolling compliance)
//! - `max_breach_count` (strict rolling ceiling on loop `breach_frames` and per-stage `breach_count`)
//! - `max_consecutive_breach_streak` (strict ceiling on rolling `max_breach_streak` and per-stage
//!   `consecutive_breach_streak`)
//! - `require_no_chronic_breach` (when `true`, rejects `verdict == chronic_breach`)
//! - Exact per-stage and loop worst-case `MAX` excess invariants (`worst_breach_excess_us ==
//!   window_max_us.saturating_sub(max_budget_us)` when `max_budget_us > 0`, `window_max_us <=
//!   lifetime_max_us`, and verdict/breach consistency)
//! - Fail-closed rejection of any `min`, `min_*`, or `*_min` key anywhere in inputs or receipts.

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

const REPORT_NAME: &str = "gaia.report.mcu-max-latency-sla-gate";
const CHECK_NAME: &str = "gaia.check.mcu-max-latency-sla-gate";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "mcu-max-latency-sla-gate.json";
const SUMMARY_FILE: &str = "mcu-max-latency-sla-gate.md";
const VERIFY_FILE: &str = "mcu-max-latency-sla-gate-verify.json";

/// Schema identifier of [`McuMaxLatencySlaGateReport`].
pub const MCU_MAX_LATENCY_SLA_GATE_FORMAT: &str = "gaia.mcu-max-latency-sla-gate";
/// Schema version of [`McuMaxLatencySlaGateReport`].
pub const MCU_MAX_LATENCY_SLA_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuMaxLatencySlaGateVerifyReport`].
pub const MCU_MAX_LATENCY_SLA_GATE_VERIFY_FORMAT: &str = "gaia.mcu-max-latency-sla-gate-verify";
/// Schema version of [`McuMaxLatencySlaGateVerifyReport`].
pub const MCU_MAX_LATENCY_SLA_GATE_VERIFY_VERSION: u32 = 1;

/// Rolling worst-case `MAX` latency SLA compliance verdict, ordered healthiest to worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LatencySlaVerdictState {
    Compliant = 0,
    MarginTight = 1,
    Breached = 2,
    ChronicBreach = 3,
}

impl LatencySlaVerdictState {
    /// Canonical lowercase JSON string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compliant => "compliant",
            Self::MarginTight => "margin_tight",
            Self::Breached => "breached",
            Self::ChronicBreach => "chronic_breach",
        }
    }

    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "compliant" => Ok(Self::Compliant),
            "margin_tight" => Ok(Self::MarginTight),
            "breached" => Ok(Self::Breached),
            "chronic_breach" => Ok(Self::ChronicBreach),
            other => Err(format!(
                "invalid latency SLA verdict `{other}` (expected `compliant`, `margin_tight`, `breached`, or `chronic_breach`)"
            )),
        }
    }
}

/// Ordered hysteresis-protected throttle action emitted by Daedalus `McuMaxLatencyGuard`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LatencySlaActionState {
    None = 0,
    DeferTelemetry = 1,
    SkipPreview = 2,
    ShedAuxiliary = 3,
    StepDownMode = 4,
}

impl LatencySlaActionState {
    /// Canonical lowercase JSON string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::DeferTelemetry => "defer_telemetry",
            Self::SkipPreview => "skip_preview",
            Self::ShedAuxiliary => "shed_auxiliary",
            Self::StepDownMode => "step_down_mode",
        }
    }

    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "none" => Ok(Self::None),
            "defer_telemetry" => Ok(Self::DeferTelemetry),
            "skip_preview" => Ok(Self::SkipPreview),
            "shed_auxiliary" => Ok(Self::ShedAuxiliary),
            "step_down_mode" => Ok(Self::StepDownMode),
            other => Err(format!(
                "invalid latency SLA action `{other}` (expected `none`, `defer_telemetry`, `skip_preview`, `shed_auxiliary`, or `step_down_mode`)"
            )),
        }
    }
}

/// Per-stage worst-case `MAX` budget & breach snapshot entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatencySlaStageRow {
    pub idx: u64,
    pub tag: String,
    pub max_budget_us: u64,
    pub window_max_us: u64,
    pub lifetime_max_us: u64,
    pub breach_count: u64,
    pub lifetime_breach_count: u64,
    pub consecutive_breach_streak: u64,
    pub worst_breach_excess_us: u64,
}

/// Enforced policy ceilings for `gaia.report.mcu-max-latency-sla-gate` and
/// `gaia.check.mcu-max-latency-sla-gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuMaxLatencySlaCeilings {
    /// Minimum required rolling `compliance_permille` (`0..=1000`, `0` disables).
    pub required_compliance_permille: u64,
    /// Maximum allowed rolling `breach_frames` and per-stage `breach_count` (`0` = zero breaches).
    pub max_breach_count: u64,
    /// Maximum allowed rolling `max_breach_streak` and per-stage `consecutive_breach_streak`.
    pub max_consecutive_breach_streak: u64,
    /// When `true`, rejects `verdict == chronic_breach`.
    pub require_no_chronic_breach: bool,
}

/// Evaluated per-target MCU max-latency SLA guard row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuMaxLatencySlaRow {
    pub label: String,
    pub verdict: LatencySlaVerdictState,
    pub recommended_action: LatencySlaActionState,
    pub loop_max_budget_us: u64,
    pub window_samples: u64,
    pub windows_completed: u64,
    pub compliance_permille: u64,
    pub lifetime_compliance_permille: u64,
    pub frames: u64,
    pub breach_frames: u64,
    pub lifetime_frames: u64,
    pub lifetime_breach_frames: u64,
    pub loop_window_max_us: u64,
    pub loop_lifetime_max_us: u64,
    pub loop_worst_excess_us: u64,
    pub max_breach_streak: u64,
    pub clean_streak: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worst_offender_idx: Option<u64>,
    pub worst_offender_stage: String,
    pub stages: Vec<LatencySlaStageRow>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.report.mcu-max-latency-sla-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuMaxLatencySlaGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub ceilings: McuMaxLatencySlaCeilings,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_verdict: LatencySlaVerdictState,
    pub worst_recommended_action: LatencySlaActionState,
    pub floor_compliance_permille: u64,
    pub floor_lifetime_compliance_permille: u64,
    pub total_frames: u64,
    pub total_breach_frames: u64,
    pub total_stage_breach_count: u64,
    pub worst_consecutive_breach_streak: u64,
    pub worst_loop_window_max_us: u64,
    pub worst_loop_excess_us: u64,
    pub worst_stage_excess_us: u64,
    pub targets: Vec<McuMaxLatencySlaRow>,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.check.mcu-max-latency-sla-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuMaxLatencySlaGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub receipt_sha256: String,
    pub ceilings: McuMaxLatencySlaCeilings,
    pub target_count: usize,
    pub worst_verdict: LatencySlaVerdictState,
    pub worst_recommended_action: LatencySlaActionState,
    pub floor_compliance_permille: u64,
    pub floor_lifetime_compliance_permille: u64,
    pub total_frames: u64,
    pub total_breach_frames: u64,
    pub total_stage_breach_count: u64,
    pub worst_consecutive_breach_streak: u64,
    pub worst_loop_window_max_us: u64,
    pub worst_loop_excess_us: u64,
    pub worst_stage_excess_us: u64,
}

/// Formats permille (`0..=1000`) as one-decimal percentage (`100.0%`).
pub fn fmt_permille_pct(pm: u64) -> String {
    format!("{}.{}%", pm / 10, pm % 10)
}

/// Formats microseconds compactly using pure integer arithmetic (`850 us` or `24.80 ms`).
pub fn fmt_us_compact(us: u64) -> String {
    if us < 1_000 {
        format!("{us} us")
    } else {
        let hundredths_ms = us / 10;
        format!("{}.{:02} ms", hundredths_ms / 100, hundredths_ms % 100)
    }
}

fn is_forbidden_min_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower == "min" || lower.starts_with("min_") || lower.ends_with("_min")
}

/// Recursively rejects any `min`, `min_*`, or `*_min` key anywhere in a JSON payload.
pub fn reject_sla_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` metric key `{child}` (MCU max-latency SLA gate enforces worst-case MAX budgets only)"
                    ));
                }
                reject_sla_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                reject_sla_forbidden_min_keys(item, &format!("{path}[{i}]"))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_ceilings(ceilings: McuMaxLatencySlaCeilings) -> Result<(), String> {
    if ceilings.required_compliance_permille > 1000 {
        return Err(format!(
            "required_compliance_permille ({}) exceeds 1000",
            ceilings.required_compliance_permille
        ));
    }
    Ok(())
}

fn require_u64(obj: &Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx} missing or invalid non-negative integer `{key}`"))
}

fn optional_u64(
    obj: &Map<String, Value>,
    key: &str,
    default_val: u64,
    ctx: &str,
) -> Result<u64, String> {
    match obj.get(key) {
        None => Ok(default_val),
        Some(v) => v
            .as_u64()
            .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer")),
    }
}

fn parse_stage(val: &Value, default_idx: usize, ctx: &str) -> Result<LatencySlaStageRow, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let idx = optional_u64(obj, "idx", default_idx as u64, ctx)?;
    let tag = obj
        .get("tag")
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{ctx} missing required non-empty string `tag`/`name`"))?
        .to_string();
    let max_budget_us = require_u64(obj, "max_budget_us", ctx)?;
    let window_max_us = require_u64(obj, "window_max_us", ctx)?;
    let lifetime_max_us = optional_u64(obj, "lifetime_max_us", window_max_us, ctx)?;
    let breach_count = require_u64(obj, "breach_count", ctx)?;
    let lifetime_breach_count = optional_u64(obj, "lifetime_breach_count", breach_count, ctx)?;
    let consecutive_breach_streak = require_u64(obj, "consecutive_breach_streak", ctx)?;
    let worst_breach_excess_us = require_u64(obj, "worst_breach_excess_us", ctx)?;

    let stage = LatencySlaStageRow {
        idx,
        tag,
        max_budget_us,
        window_max_us,
        lifetime_max_us,
        breach_count,
        lifetime_breach_count,
        consecutive_breach_streak,
        worst_breach_excess_us,
    };
    validate_stage_invariants(&stage, ctx)?;
    Ok(stage)
}

fn validate_stage_invariants(st: &LatencySlaStageRow, ctx: &str) -> Result<(), String> {
    if st.tag.trim().is_empty() {
        return Err(format!("{ctx}.tag must be non-empty"));
    }
    if st.window_max_us > st.lifetime_max_us {
        return Err(format!(
            "{ctx}.window_max_us ({}) exceeds lifetime_max_us ({})",
            st.window_max_us, st.lifetime_max_us
        ));
    }
    if st.breach_count > st.lifetime_breach_count {
        return Err(format!(
            "{ctx}.breach_count ({}) exceeds lifetime_breach_count ({})",
            st.breach_count, st.lifetime_breach_count
        ));
    }
    if st.consecutive_breach_streak > st.lifetime_breach_count {
        return Err(format!(
            "{ctx}.consecutive_breach_streak ({}) exceeds lifetime_breach_count ({})",
            st.consecutive_breach_streak, st.lifetime_breach_count
        ));
    }
    if st.max_budget_us == 0 {
        if st.breach_count > 0
            || st.lifetime_breach_count > 0
            || st.consecutive_breach_streak > 0
            || st.worst_breach_excess_us > 0
        {
            return Err(format!(
                "{ctx} has max_budget_us=0 but non-zero breach/excess counters"
            ));
        }
    } else if st.window_max_us > st.max_budget_us {
        let expected_excess = st.window_max_us - st.max_budget_us;
        if st.worst_breach_excess_us != expected_excess {
            return Err(format!(
                "{ctx}.worst_breach_excess_us ({}) != window_max_us - max_budget_us ({expected_excess})",
                st.worst_breach_excess_us
            ));
        }
        if st.breach_count == 0 {
            return Err(format!(
                "{ctx}.window_max_us ({}) exceeds max_budget_us ({}) but breach_count is 0",
                st.window_max_us, st.max_budget_us
            ));
        }
    } else {
        if st.worst_breach_excess_us != 0 {
            return Err(format!(
                "{ctx}.worst_breach_excess_us ({}) must be 0 when window_max_us ({}) <= max_budget_us ({})",
                st.worst_breach_excess_us, st.window_max_us, st.max_budget_us
            ));
        }
        if st.breach_count != 0 {
            return Err(format!(
                "{ctx}.breach_count ({}) must be 0 when window_max_us ({}) <= max_budget_us ({})",
                st.breach_count, st.window_max_us, st.max_budget_us
            ));
        }
    }
    Ok(())
}

fn validate_row_invariants(row: &McuMaxLatencySlaRow, ctx: &str) -> Result<(), String> {
    if row.label.trim().is_empty() {
        return Err(format!("{ctx}.label must be non-empty"));
    }
    if row.compliance_permille > 1000 {
        return Err(format!(
            "{ctx}.compliance_permille ({}) exceeds 1000",
            row.compliance_permille
        ));
    }
    if row.lifetime_compliance_permille > 1000 {
        return Err(format!(
            "{ctx}.lifetime_compliance_permille ({}) exceeds 1000",
            row.lifetime_compliance_permille
        ));
    }
    if row.frames == 0 {
        return Err(format!(
            "{ctx}.frames must be > 0 (at least one latency SLA frame is required)"
        ));
    }
    if row.breach_frames > row.frames {
        return Err(format!(
            "{ctx}.breach_frames ({}) exceeds frames ({})",
            row.breach_frames, row.frames
        ));
    }
    if row.lifetime_frames < row.frames {
        return Err(format!(
            "{ctx}.lifetime_frames ({}) < frames ({})",
            row.lifetime_frames, row.frames
        ));
    }
    if row.lifetime_breach_frames < row.breach_frames {
        return Err(format!(
            "{ctx}.lifetime_breach_frames ({}) < breach_frames ({})",
            row.lifetime_breach_frames, row.breach_frames
        ));
    }
    if row.lifetime_breach_frames > row.lifetime_frames {
        return Err(format!(
            "{ctx}.lifetime_breach_frames ({}) exceeds lifetime_frames ({})",
            row.lifetime_breach_frames, row.lifetime_frames
        ));
    }
    if row.max_breach_streak > row.lifetime_breach_frames {
        return Err(format!(
            "{ctx}.max_breach_streak ({}) exceeds lifetime_breach_frames ({})",
            row.max_breach_streak, row.lifetime_breach_frames
        ));
    }
    if row.loop_window_max_us > row.loop_lifetime_max_us {
        return Err(format!(
            "{ctx}.loop_window_max_us ({}) exceeds loop_lifetime_max_us ({})",
            row.loop_window_max_us, row.loop_lifetime_max_us
        ));
    }
    if row.loop_max_budget_us > 0 {
        if row.loop_window_max_us > row.loop_max_budget_us {
            let expected = row.loop_window_max_us - row.loop_max_budget_us;
            if row.loop_worst_excess_us != expected {
                return Err(format!(
                    "{ctx}.loop_worst_excess_us ({}) != loop_window_max_us - loop_max_budget_us ({expected})",
                    row.loop_worst_excess_us
                ));
            }
            if row.breach_frames == 0 {
                return Err(format!(
                    "{ctx}.loop_window_max_us ({}) exceeds loop_max_budget_us ({}) but breach_frames is 0",
                    row.loop_window_max_us, row.loop_max_budget_us
                ));
            }
        } else if row.loop_worst_excess_us != 0 {
            return Err(format!(
                "{ctx}.loop_worst_excess_us ({}) must be 0 when loop_window_max_us ({}) <= loop_max_budget_us ({})",
                row.loop_worst_excess_us, row.loop_window_max_us, row.loop_max_budget_us
            ));
        }
    } else if row.loop_worst_excess_us != 0 {
        return Err(format!(
            "{ctx}.loop_worst_excess_us ({}) must be 0 when loop_max_budget_us=0",
            row.loop_worst_excess_us
        ));
    }

    let mut any_stage_breach = false;
    let mut seen_tags = BTreeSet::new();
    for (sidx, st) in row.stages.iter().enumerate() {
        let sctx = format!("{ctx}.stages[{sidx}]");
        validate_stage_invariants(st, &sctx)?;
        if !seen_tags.insert(st.tag.clone()) {
            return Err(format!("{ctx} contains duplicate stage tag `{}`", st.tag));
        }
        if st.breach_count > row.frames {
            return Err(format!(
                "{sctx}.breach_count ({}) exceeds target frames ({})",
                st.breach_count, row.frames
            ));
        }
        if st.breach_count > 0 {
            any_stage_breach = true;
        }
    }

    if let Some(oidx) = row.worst_offender_idx {
        if (oidx as usize) >= row.stages.len() {
            return Err(format!(
                "{ctx}.worst_offender_idx ({oidx}) out of range for {} stage(s)",
                row.stages.len()
            ));
        }
        if !row.worst_offender_stage.is_empty()
            && row.stages[oidx as usize].tag != row.worst_offender_stage
        {
            return Err(format!(
                "{ctx}.worst_offender_stage (`{}`) does not match stages[{oidx}].tag (`{}`)",
                row.worst_offender_stage, row.stages[oidx as usize].tag
            ));
        }
    }

    let has_breach = row.breach_frames > 0 || any_stage_breach || row.compliance_permille < 1000;
    match row.verdict {
        LatencySlaVerdictState::Compliant | LatencySlaVerdictState::MarginTight => {
            if has_breach {
                return Err(format!(
                    "{ctx}.verdict is `{}` despite breaches or compliance_permille ({}) < 1000",
                    row.verdict.as_str(),
                    row.compliance_permille
                ));
            }
        }
        LatencySlaVerdictState::Breached | LatencySlaVerdictState::ChronicBreach => {
            if !has_breach {
                return Err(format!(
                    "{ctx}.verdict is `{}` but zero breaches and compliance_permille == 1000",
                    row.verdict.as_str()
                ));
            }
        }
    }
    Ok(())
}

fn row_max_stage_breach_count(row: &McuMaxLatencySlaRow) -> u64 {
    row.stages.iter().map(|s| s.breach_count).max().unwrap_or(0)
}

fn row_total_stage_breach_count(row: &McuMaxLatencySlaRow) -> u64 {
    row.stages
        .iter()
        .fold(0u64, |acc, s| acc.saturating_add(s.breach_count))
}

fn row_effective_max_streak(row: &McuMaxLatencySlaRow) -> u64 {
    let stage_max = row
        .stages
        .iter()
        .map(|s| s.consecutive_breach_streak)
        .max()
        .unwrap_or(0);
    row.max_breach_streak.max(stage_max)
}

fn evaluate_row_violations(
    row: &McuMaxLatencySlaRow,
    ceilings: McuMaxLatencySlaCeilings,
) -> Vec<String> {
    let mut viols = Vec::new();
    let lbl = &row.label;
    if ceilings.required_compliance_permille > 0
        && row.compliance_permille < ceilings.required_compliance_permille
    {
        viols.push(format!(
            "target `{lbl}` compliance_permille ({}, {}) below required_compliance_permille ({}, {})",
            row.compliance_permille,
            fmt_permille_pct(row.compliance_permille),
            ceilings.required_compliance_permille,
            fmt_permille_pct(ceilings.required_compliance_permille)
        ));
    }
    let worst_breach = row.breach_frames.max(row_max_stage_breach_count(row));
    if worst_breach > ceilings.max_breach_count {
        viols.push(format!(
            "target `{lbl}` breach count (frames={}, stage_max={}) exceeds max_breach_count ({})",
            row.breach_frames,
            row_max_stage_breach_count(row),
            ceilings.max_breach_count
        ));
    }
    let eff_streak = row_effective_max_streak(row);
    if eff_streak > ceilings.max_consecutive_breach_streak {
        viols.push(format!(
            "target `{lbl}` consecutive_breach_streak ({eff_streak}) exceeds max_consecutive_breach_streak ({})",
            ceilings.max_consecutive_breach_streak
        ));
    }
    if ceilings.require_no_chronic_breach && row.verdict == LatencySlaVerdictState::ChronicBreach {
        viols.push(format!(
            "target `{lbl}` verdict is `chronic_breach` with require_no_chronic_breach=true (action=`{}`, offender=`{}`)",
            row.recommended_action.as_str(),
            row.worst_offender_stage
        ));
    }
    viols
}

/// Evaluates raw MCU max-latency SLA guard JSON (accepting Daedalus's verbatim single-object
/// `write_latency_guard_json` output as well as multi-target `{ "targets": [...] }` / `[...]`)
/// into a deterministic [`McuMaxLatencySlaGateReport`] and Markdown summary.
pub fn evaluate_mcu_max_latency_sla_gate(
    product: &str,
    raw_bytes: &[u8],
    ceilings: McuMaxLatencySlaCeilings,
) -> Result<(McuMaxLatencySlaGateReport, String), String> {
    if product.trim().is_empty() {
        return Err("product must be non-empty".to_string());
    }
    validate_ceilings(ceilings)?;

    let root: Value = serde_json::from_slice(raw_bytes)
        .map_err(|e| format!("max-latency SLA JSON parse failed: {e}"))?;
    reject_sla_forbidden_min_keys(&root, "")?;

    let target_values: Vec<&Value> = match &root {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(map) => {
            if let Some(arr) = map.get("targets").and_then(Value::as_array) {
                arr.iter().collect()
            } else {
                vec![&root]
            }
        }
        _ => {
            return Err(
                "max-latency SLA JSON must be an object, `{ \"targets\": [...] }`, or `[...]`"
                    .to_string(),
            );
        }
    };
    if target_values.is_empty() {
        return Err("max-latency SLA input contains zero targets".to_string());
    }

    let mut seen_labels = BTreeSet::new();
    let mut rows = Vec::with_capacity(target_values.len());
    for (idx, tv) in target_values.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        let obj = tv
            .as_object()
            .ok_or_else(|| format!("{ctx} must be a JSON object"))?;

        let label = obj
            .get("label")
            .or_else(|| obj.get("target"))
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if target_values.len() == 1 {
                    product.trim().to_string()
                } else {
                    format!("target-{idx}")
                }
            });
        if !seen_labels.insert(label.clone()) {
            return Err(format!("duplicate max-latency SLA target label `{label}`"));
        }

        let verdict_raw = obj
            .get("verdict")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx} missing required string `verdict`"))?;
        let verdict = LatencySlaVerdictState::parse(verdict_raw)?;

        let action_raw = obj
            .get("recommended_action")
            .or_else(|| obj.get("action"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                format!("{ctx} missing required string `action` / `recommended_action`")
            })?;
        let recommended_action = LatencySlaActionState::parse(action_raw)?;

        let loop_max_budget_us = require_u64(obj, "loop_max_budget_us", &ctx)?;
        let window_samples = optional_u64(obj, "window_samples", 0, &ctx)?;
        let windows_completed = optional_u64(obj, "windows_completed", 0, &ctx)?;
        let compliance_permille = require_u64(obj, "compliance_permille", &ctx)?;
        let lifetime_compliance_permille = optional_u64(
            obj,
            "lifetime_compliance_permille",
            compliance_permille,
            &ctx,
        )?;
        let frames = optional_u64(obj, "frames", window_samples, &ctx)?;
        let stages_val = obj
            .get("stages")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{ctx} missing required array `stages`"))?;
        let mut stages = Vec::with_capacity(stages_val.len());
        for (sidx, sv) in stages_val.iter().enumerate() {
            stages.push(parse_stage(sv, sidx, &format!("{ctx}.stages[{sidx}]"))?);
        }
        let default_breaches = stages.iter().map(|s| s.breach_count).max().unwrap_or(0);
        let breach_frames = optional_u64(obj, "breach_frames", default_breaches, &ctx)?;
        let lifetime_frames = optional_u64(obj, "lifetime_frames", frames, &ctx)?;
        let lifetime_breach_frames =
            optional_u64(obj, "lifetime_breach_frames", breach_frames, &ctx)?;
        let loop_window_max_us = optional_u64(obj, "loop_window_max_us", 0, &ctx)?;
        let loop_lifetime_max_us =
            optional_u64(obj, "loop_lifetime_max_us", loop_window_max_us, &ctx)?;
        let default_loop_excess = if loop_max_budget_us > 0 {
            loop_window_max_us.saturating_sub(loop_max_budget_us)
        } else {
            0
        };
        let loop_worst_excess_us =
            optional_u64(obj, "loop_worst_excess_us", default_loop_excess, &ctx)?;
        let default_streak = stages
            .iter()
            .map(|s| s.consecutive_breach_streak)
            .max()
            .unwrap_or(0);
        let max_breach_streak = optional_u64(obj, "max_breach_streak", default_streak, &ctx)?;
        let clean_streak = optional_u64(obj, "clean_streak", 0, &ctx)?;

        let worst_offender_idx = match obj.get("worst_offender_idx") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_u64()
                    .ok_or_else(|| format!("{ctx}.worst_offender_idx must be null or u64"))?,
            ),
        };
        let worst_offender_stage = match obj.get("worst_offender_stage") {
            None | Some(Value::Null) => String::new(),
            Some(v) => v
                .as_str()
                .ok_or_else(|| format!("{ctx}.worst_offender_stage must be a string or null"))?
                .trim()
                .to_string(),
        };

        let mut row = McuMaxLatencySlaRow {
            label,
            verdict,
            recommended_action,
            loop_max_budget_us,
            window_samples,
            windows_completed,
            compliance_permille,
            lifetime_compliance_permille,
            frames,
            breach_frames,
            lifetime_frames,
            lifetime_breach_frames,
            loop_window_max_us,
            loop_lifetime_max_us,
            loop_worst_excess_us,
            max_breach_streak,
            clean_streak,
            worst_offender_idx,
            worst_offender_stage,
            stages,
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

    let mut worst_verdict = LatencySlaVerdictState::Compliant;
    let mut worst_recommended_action = LatencySlaActionState::None;
    let mut floor_compliance_permille = u64::MAX;
    let mut floor_lifetime_compliance_permille = u64::MAX;
    let mut total_frames = 0u64;
    let mut total_breach_frames = 0u64;
    let mut total_stage_breach_count = 0u64;
    let mut worst_consecutive_breach_streak = 0u64;
    let mut worst_loop_window_max_us = 0u64;
    let mut worst_loop_excess_us = 0u64;
    let mut worst_stage_excess_us = 0u64;
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut all_violations = Vec::new();

    for row in &rows {
        if row.verdict > worst_verdict {
            worst_verdict = row.verdict;
        }
        if row.recommended_action > worst_recommended_action {
            worst_recommended_action = row.recommended_action;
        }
        floor_compliance_permille = floor_compliance_permille.min(row.compliance_permille);
        floor_lifetime_compliance_permille =
            floor_lifetime_compliance_permille.min(row.lifetime_compliance_permille);
        total_frames = total_frames.saturating_add(row.frames);
        total_breach_frames = total_breach_frames.saturating_add(row.breach_frames);
        total_stage_breach_count =
            total_stage_breach_count.saturating_add(row_total_stage_breach_count(row));
        worst_consecutive_breach_streak =
            worst_consecutive_breach_streak.max(row_effective_max_streak(row));
        worst_loop_window_max_us = worst_loop_window_max_us.max(row.loop_window_max_us);
        worst_loop_excess_us = worst_loop_excess_us.max(row.loop_worst_excess_us);
        for st in &row.stages {
            worst_stage_excess_us = worst_stage_excess_us.max(st.worst_breach_excess_us);
        }
        if row.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            all_violations.extend(row.violations.iter().cloned());
        }
    }
    if floor_compliance_permille == u64::MAX {
        floor_compliance_permille = 0;
    }
    if floor_lifetime_compliance_permille == u64::MAX {
        floor_lifetime_compliance_permille = 0;
    }

    let pass = failed_targets == 0 && all_violations.is_empty();
    let report = McuMaxLatencySlaGateReport {
        format: MCU_MAX_LATENCY_SLA_GATE_FORMAT.to_string(),
        version: MCU_MAX_LATENCY_SLA_GATE_VERSION,
        product: product.trim().to_string(),
        pass,
        passed: pass,
        verified: pass,
        ceilings,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        worst_verdict,
        worst_recommended_action,
        floor_compliance_permille,
        floor_lifetime_compliance_permille,
        total_frames,
        total_breach_frames,
        total_stage_breach_count,
        worst_consecutive_breach_streak,
        worst_loop_window_max_us,
        worst_loop_excess_us,
        worst_stage_excess_us,
        targets: rows,
        violations: all_violations,
    };

    let md = render_mcu_max_latency_sla_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic, host-path-free Markdown scorecard for [`McuMaxLatencySlaGateReport`]
/// (strictly omitting any `min` columns).
pub fn render_mcu_max_latency_sla_gate_markdown(r: &McuMaxLatencySlaGateReport) -> String {
    let mut md = String::new();
    let status = if r.pass { "PASS" } else { "FAIL" };
    let _ = writeln!(
        md,
        "# MCU Hard Worst-Case MAX Latency SLA Gate — {}",
        r.product
    );
    let _ = writeln!(md);
    let _ = writeln!(
        md,
        "- **Status:** {status} ({}/{} targets passing, worst verdict `{}`, action `{}`)",
        r.passed_targets,
        r.target_count,
        r.worst_verdict.as_str(),
        r.worst_recommended_action.as_str()
    );
    let _ = writeln!(
        md,
        "- **Compliance Floor:** rolling {} (`{}` permille), lifetime {} (`{}` permille)",
        fmt_permille_pct(r.floor_compliance_permille),
        r.floor_compliance_permille,
        fmt_permille_pct(r.floor_lifetime_compliance_permille),
        r.floor_lifetime_compliance_permille
    );
    let _ = writeln!(
        md,
        "- **Breaches & Streaks ({} frames):** loop_breach_frames={}, stage_breaches={}, worst_streak={}, worst_loop_max={} (+{} excess), worst_stage_excess=+{}",
        r.total_frames,
        r.total_breach_frames,
        r.total_stage_breach_count,
        r.worst_consecutive_breach_streak,
        fmt_us_compact(r.worst_loop_window_max_us),
        fmt_us_compact(r.worst_loop_excess_us),
        fmt_us_compact(r.worst_stage_excess_us)
    );
    let _ = writeln!(
        md,
        "- **Ceilings:** required_compliance_permille={}, max_breach_count={}, max_consecutive_breach_streak={}, require_no_chronic_breach={}",
        r.ceilings.required_compliance_permille,
        r.ceilings.max_breach_count,
        r.ceilings.max_consecutive_breach_streak,
        r.ceilings.require_no_chronic_breach
    );
    let _ = writeln!(md);
    let _ = writeln!(
        md,
        "| Target | Verdict | Action | Budget | Loop MAX | Compliance | Breaches | Streak | Offender | Status |"
    );
    let _ = writeln!(
        md,
        "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- |"
    );
    for t in &r.targets {
        let offender = if t.worst_offender_stage.is_empty() {
            "-"
        } else {
            &t.worst_offender_stage
        };
        let _ = writeln!(
            md,
            "| `{}` | `{}` | `{}` | {} | {} | {} | {} | {} | `{}` | {} |",
            t.label,
            t.verdict.as_str(),
            t.recommended_action.as_str(),
            fmt_us_compact(t.loop_max_budget_us),
            fmt_us_compact(t.loop_window_max_us),
            fmt_permille_pct(t.compliance_permille),
            t.breach_frames,
            row_effective_max_streak(t),
            offender,
            if t.passed { "PASS" } else { "FAIL" }
        );
    }
    if r.targets.iter().any(|t| !t.stages.is_empty()) {
        let _ = writeln!(md);
        let _ = writeln!(md, "## Per-Stage Worst-Case MAX Budgets");
        let _ = writeln!(md);
        let _ = writeln!(
            md,
            "| Target | Stage | Budget (us) | Window MAX (us) | Lifetime MAX (us) | Breaches | Streak | Worst Excess (us) |"
        );
        let _ = writeln!(
            md,
            "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |"
        );
        for t in &r.targets {
            for st in &t.stages {
                let _ = writeln!(
                    md,
                    "| `{}` | `{}` | {} | {} | {} | {} | {} | {} |",
                    t.label,
                    st.tag,
                    st.max_budget_us,
                    st.window_max_us,
                    st.lifetime_max_us,
                    st.breach_count,
                    st.consecutive_breach_streak,
                    st.worst_breach_excess_us
                );
            }
        }
    }
    if !r.violations.is_empty() {
        let _ = writeln!(md);
        let _ = writeln!(md, "## Violations");
        let _ = writeln!(md);
        for v in &r.violations {
            let _ = writeln!(md, "- {v}");
        }
    }
    md
}

/// Fail-closed verification of a `gaia.mcu-max-latency-sla-gate` JSON receipt against verifier ceilings.
pub fn verify_mcu_max_latency_sla_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuMaxLatencySlaCeilings,
) -> Result<McuMaxLatencySlaGateVerifyReport, String> {
    validate_ceilings(ceilings)?;

    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("max-latency SLA gate receipt JSON parse failed: {e}"))?;
    reject_sla_forbidden_min_keys(&raw_val, "")?;

    let report: McuMaxLatencySlaGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("max-latency SLA gate receipt schema mismatch: {e}"))?;

    if report.format != MCU_MAX_LATENCY_SLA_GATE_FORMAT {
        return Err(format!(
            "unexpected format `{}` (expected `{MCU_MAX_LATENCY_SLA_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_MAX_LATENCY_SLA_GATE_VERSION {
        return Err(format!(
            "unexpected version {} (expected {MCU_MAX_LATENCY_SLA_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("receipt product must be non-empty".to_string());
    }
    if report.targets.is_empty() || report.target_count != report.targets.len() {
        return Err(format!(
            "target_count ({}) does not match non-empty targets length ({})",
            report.target_count,
            report.targets.len()
        ));
    }
    if !report.pass || !report.passed || !report.verified || !report.violations.is_empty() {
        return Err(format!(
            "max-latency SLA gate receipt is not passing (pass={}, passed={}, verified={}, violations={})",
            report.pass,
            report.passed,
            report.verified,
            report.violations.len()
        ));
    }

    let mut seen_labels = BTreeSet::new();
    let mut calc_worst_verdict = LatencySlaVerdictState::Compliant;
    let mut calc_worst_action = LatencySlaActionState::None;
    let mut calc_floor_comp = u64::MAX;
    let mut calc_floor_life_comp = u64::MAX;
    let mut calc_frames = 0u64;
    let mut calc_breaches = 0u64;
    let mut calc_stage_breaches = 0u64;
    let mut calc_streak = 0u64;
    let mut calc_loop_max = 0u64;
    let mut calc_loop_excess = 0u64;
    let mut calc_stage_excess = 0u64;
    let mut calc_passed = 0usize;

    for (idx, row) in report.targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        if !seen_labels.insert(row.label.clone()) {
            return Err(format!("duplicate target label `{}` in receipt", row.label));
        }
        validate_row_invariants(row, &ctx)?;
        if !row.passed || !row.violations.is_empty() {
            return Err(format!(
                "{ctx} (`{}`) is marked failed inside a passing receipt",
                row.label
            ));
        }
        let viols = evaluate_row_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "verifier ceiling violation(s): {}",
                viols.join("; ")
            ));
        }

        if row.verdict > calc_worst_verdict {
            calc_worst_verdict = row.verdict;
        }
        if row.recommended_action > calc_worst_action {
            calc_worst_action = row.recommended_action;
        }
        calc_floor_comp = calc_floor_comp.min(row.compliance_permille);
        calc_floor_life_comp = calc_floor_life_comp.min(row.lifetime_compliance_permille);
        calc_frames = calc_frames.saturating_add(row.frames);
        calc_breaches = calc_breaches.saturating_add(row.breach_frames);
        calc_stage_breaches = calc_stage_breaches.saturating_add(row_total_stage_breach_count(row));
        calc_streak = calc_streak.max(row_effective_max_streak(row));
        calc_loop_max = calc_loop_max.max(row.loop_window_max_us);
        calc_loop_excess = calc_loop_excess.max(row.loop_worst_excess_us);
        for st in &row.stages {
            calc_stage_excess = calc_stage_excess.max(st.worst_breach_excess_us);
        }
        calc_passed += 1;
    }
    if calc_floor_comp == u64::MAX {
        calc_floor_comp = 0;
    }
    if calc_floor_life_comp == u64::MAX {
        calc_floor_life_comp = 0;
    }

    if report.passed_targets != calc_passed || report.failed_targets != 0 {
        return Err(format!(
            "passed_targets/failed_targets ({}/{}) != computed ({calc_passed}/0)",
            report.passed_targets, report.failed_targets
        ));
    }
    if report.worst_verdict != calc_worst_verdict {
        return Err(format!(
            "worst_verdict (`{}`) != computed (`{}`)",
            report.worst_verdict.as_str(),
            calc_worst_verdict.as_str()
        ));
    }
    if report.worst_recommended_action != calc_worst_action {
        return Err(format!(
            "worst_recommended_action (`{}`) != computed (`{}`)",
            report.worst_recommended_action.as_str(),
            calc_worst_action.as_str()
        ));
    }
    if report.floor_compliance_permille != calc_floor_comp {
        return Err(format!(
            "floor_compliance_permille ({}) != computed ({calc_floor_comp})",
            report.floor_compliance_permille
        ));
    }
    if report.floor_lifetime_compliance_permille != calc_floor_life_comp {
        return Err(format!(
            "floor_lifetime_compliance_permille ({}) != computed ({calc_floor_life_comp})",
            report.floor_lifetime_compliance_permille
        ));
    }
    if report.total_frames != calc_frames {
        return Err(format!(
            "total_frames ({}) != computed ({calc_frames})",
            report.total_frames
        ));
    }
    if report.total_breach_frames != calc_breaches {
        return Err(format!(
            "total_breach_frames ({}) != computed ({calc_breaches})",
            report.total_breach_frames
        ));
    }
    if report.total_stage_breach_count != calc_stage_breaches {
        return Err(format!(
            "total_stage_breach_count ({}) != computed ({calc_stage_breaches})",
            report.total_stage_breach_count
        ));
    }
    if report.worst_consecutive_breach_streak != calc_streak {
        return Err(format!(
            "worst_consecutive_breach_streak ({}) != computed ({calc_streak})",
            report.worst_consecutive_breach_streak
        ));
    }
    if report.worst_loop_window_max_us != calc_loop_max {
        return Err(format!(
            "worst_loop_window_max_us ({}) != computed ({calc_loop_max})",
            report.worst_loop_window_max_us
        ));
    }
    if report.worst_loop_excess_us != calc_loop_excess {
        return Err(format!(
            "worst_loop_excess_us ({}) != computed ({calc_loop_excess})",
            report.worst_loop_excess_us
        ));
    }
    if report.worst_stage_excess_us != calc_stage_excess {
        return Err(format!(
            "worst_stage_excess_us ({}) != computed ({calc_stage_excess})",
            report.worst_stage_excess_us
        ));
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuMaxLatencySlaGateVerifyReport {
        format: MCU_MAX_LATENCY_SLA_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_MAX_LATENCY_SLA_GATE_VERIFY_VERSION,
        product: report.product,
        pass: true,
        passed: true,
        verified: true,
        receipt_sha256,
        ceilings,
        target_count: report.target_count,
        worst_verdict: report.worst_verdict,
        worst_recommended_action: report.worst_recommended_action,
        floor_compliance_permille: report.floor_compliance_permille,
        floor_lifetime_compliance_permille: report.floor_lifetime_compliance_permille,
        total_frames: report.total_frames,
        total_breach_frames: report.total_breach_frames,
        total_stage_breach_count: report.total_stage_breach_count,
        worst_consecutive_breach_streak: report.worst_consecutive_breach_streak,
        worst_loop_window_max_us: report.worst_loop_window_max_us,
        worst_loop_excess_us: report.worst_loop_excess_us,
        worst_stage_excess_us: report.worst_stage_excess_us,
    })
}

/// Evaluates MCU worst-case `MAX` latency SLA guard JSON and emits deterministic
/// `mcu-max-latency-sla-gate.json` (`gaia.mcu-max-latency-sla-gate` v1) and
/// `mcu-max-latency-sla-gate.md`.
#[node(
    id = "gaia.report.mcu-max-latency-sla-gate",
    inputs(
        store,
        telemetry,
        product,
        required_compliance_permille,
        max_breach_count,
        max_consecutive_breach_streak,
        require_no_chronic_breach,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_max_latency_sla_gate(
    store: &str,
    telemetry: Artifact,
    product: &str,
    required_compliance_permille: i64,
    max_breach_count: i64,
    max_consecutive_breach_streak: i64,
    require_no_chronic_breach: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    if !(0..=1000).contains(&required_compliance_permille) {
        return Err(fail(
            "`required_compliance_permille` must be in 0..=1000".into(),
        ));
    }
    if max_breach_count < 0 {
        return Err(fail("`max_breach_count` must be >= 0".into()));
    }
    if max_consecutive_breach_streak < 0 {
        return Err(fail("`max_consecutive_breach_streak` must be >= 0".into()));
    }
    let ceilings = McuMaxLatencySlaCeilings {
        required_compliance_permille: required_compliance_permille as u64,
        max_breach_count: max_breach_count as u64,
        max_consecutive_breach_streak: max_consecutive_breach_streak as u64,
        require_no_chronic_breach,
    };

    let in_obj = telemetry
        .object
        .object_ref()
        .ok_or_else(|| fail("`telemetry` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("telemetry", in_obj.digest)
        .config("product", product.trim())
        .config(
            "required_compliance_permille",
            ceilings.required_compliance_permille.to_string(),
        )
        .config("max_breach_count", ceilings.max_breach_count.to_string())
        .config(
            "max_consecutive_breach_streak",
            ceilings.max_consecutive_breach_streak.to_string(),
        )
        .config(
            "require_no_chronic_breach",
            ceilings.require_no_chronic_breach.to_string(),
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
                .map_err(|e| fail(format!("reading max-latency SLA JSON: {e}")))?;
            let (report, md) =
                evaluate_mcu_max_latency_sla_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "MCU max-latency SLA gate failed for `{}`: {}",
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

/// Fail-closed offline verifier for `mcu-max-latency-sla-gate.json`
/// (`gaia.mcu-max-latency-sla-gate` v1).
#[node(
    id = "gaia.check.mcu-max-latency-sla-gate",
    inputs(
        store,
        report,
        required_compliance_permille,
        max_breach_count,
        max_consecutive_breach_streak,
        require_no_chronic_breach
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_max_latency_sla_gate(
    store: &str,
    report: Artifact,
    required_compliance_permille: i64,
    max_breach_count: i64,
    max_consecutive_breach_streak: i64,
    require_no_chronic_breach: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    if !(0..=1000).contains(&required_compliance_permille) {
        return Err(fail(
            "`required_compliance_permille` must be in 0..=1000".into(),
        ));
    }
    if max_breach_count < 0 {
        return Err(fail("`max_breach_count` must be >= 0".into()));
    }
    if max_consecutive_breach_streak < 0 {
        return Err(fail("`max_consecutive_breach_streak` must be >= 0".into()));
    }
    let ceilings = McuMaxLatencySlaCeilings {
        required_compliance_permille: required_compliance_permille as u64,
        max_breach_count: max_breach_count as u64,
        max_consecutive_breach_streak: max_consecutive_breach_streak as u64,
        require_no_chronic_breach,
    };

    let rc_obj = report
        .object
        .object_ref()
        .ok_or_else(|| fail("`report` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("report", rc_obj.digest)
        .config(
            "required_compliance_permille",
            ceilings.required_compliance_permille.to_string(),
        )
        .config("max_breach_count", ceilings.max_breach_count.to_string())
        .config(
            "max_consecutive_breach_streak",
            ceilings.max_consecutive_breach_streak.to_string(),
        )
        .config(
            "require_no_chronic_breach",
            ceilings.require_no_chronic_breach.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let rc_file = resolve_artifact_file(&store.path(&rc_obj)).map_err(fail)?;
            let bytes = std::fs::read(&rc_file)
                .map_err(|e| fail(format!("reading {REPORT_FILE} receipt: {e}")))?;
            let verify = verify_mcu_max_latency_sla_gate_bytes(&bytes, ceilings).map_err(fail)?;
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

    fn sample_daedalus_compliant_json() -> Value {
        serde_json::json!({
            "verdict": "compliant",
            "action": "none",
            "loop_max_budget_us": 33333,
            "window_samples": 120,
            "windows_completed": 3,
            "compliance_permille": 1000,
            "lifetime_compliance_permille": 1000,
            "frames": 120,
            "breach_frames": 0,
            "lifetime_frames": 360,
            "lifetime_breach_frames": 0,
            "loop_window_max_us": 24800,
            "loop_lifetime_max_us": 26200,
            "loop_worst_excess_us": 0,
            "max_breach_streak": 0,
            "clean_streak": 120,
            "worst_offender_idx": null,
            "worst_offender_stage": "",
            "stages": [
                {
                    "idx": 0,
                    "name": "wait",
                    "max_budget_us": 4000,
                    "window_max_us": 1500,
                    "lifetime_max_us": 1800,
                    "breach_count": 0,
                    "lifetime_breach_count": 0,
                    "consecutive_breach_streak": 0,
                    "worst_breach_excess_us": 0
                },
                {
                    "idx": 1,
                    "name": "det",
                    "max_budget_us": 20000,
                    "window_max_us": 14200,
                    "lifetime_max_us": 15000,
                    "breach_count": 0,
                    "lifetime_breach_count": 0,
                    "consecutive_breach_streak": 0,
                    "worst_breach_excess_us": 0
                },
                {
                    "idx": 2,
                    "name": "jpeg",
                    "max_budget_us": 4000,
                    "window_max_us": 2100,
                    "lifetime_max_us": 2400,
                    "breach_count": 0,
                    "lifetime_breach_count": 0,
                    "consecutive_breach_streak": 0,
                    "worst_breach_excess_us": 0
                },
                {
                    "idx": 3,
                    "name": "eth",
                    "max_budget_us": 3000,
                    "window_max_us": 950,
                    "lifetime_max_us": 1100,
                    "breach_count": 0,
                    "lifetime_breach_count": 0,
                    "consecutive_breach_streak": 0,
                    "worst_breach_excess_us": 0
                }
            ]
        })
    }

    fn strict_ceilings() -> McuMaxLatencySlaCeilings {
        McuMaxLatencySlaCeilings {
            required_compliance_permille: 1000,
            max_breach_count: 0,
            max_consecutive_breach_streak: 0,
            require_no_chronic_breach: true,
        }
    }

    #[test]
    fn evaluates_and_verifies_daedalus_latency_guard_json_reproducibly() {
        let raw = serde_json::to_vec(&sample_daedalus_compliant_json()).expect("ser");
        let (rep, md) = evaluate_mcu_max_latency_sla_gate("sla-unit", &raw, strict_ceilings())
            .expect("compliant eval");
        assert!(rep.pass && rep.passed && rep.verified);
        assert_eq!(rep.worst_verdict, LatencySlaVerdictState::Compliant);
        assert_eq!(rep.worst_recommended_action, LatencySlaActionState::None);
        assert_eq!(rep.floor_compliance_permille, 1000);
        assert_eq!(rep.total_frames, 120);
        assert_eq!(rep.total_breach_frames, 0);
        assert_eq!(rep.worst_loop_window_max_us, 24800);
        assert!(md.contains("MCU Hard Worst-Case MAX Latency SLA Gate"));
        assert!(!md.to_ascii_lowercase().contains("| min"));

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("ser rep");
        let ver =
            verify_mcu_max_latency_sla_gate_bytes(&rep_bytes, strict_ceilings()).expect("verify");
        assert!(ver.pass && ver.passed && ver.verified);
        assert_eq!(ver.floor_compliance_permille, 1000);

        // Multi-target fleet order-independent cross-store reproducibility
        let mut t1 = sample_daedalus_compliant_json();
        t1["label"] = serde_json::json!("node-a");
        let mut t2 = sample_daedalus_compliant_json();
        t2["label"] = serde_json::json!("node-b");
        t2["verdict"] = serde_json::json!("margin_tight");
        t2["loop_window_max_us"] = serde_json::json!(29000);
        t2["loop_lifetime_max_us"] = serde_json::json!(29000);
        t2["worst_offender_idx"] = serde_json::json!(1);
        t2["worst_offender_stage"] = serde_json::json!("det");
        t2["stages"][1]["window_max_us"] = serde_json::json!(18000);
        t2["stages"][1]["lifetime_max_us"] = serde_json::json!(18000);

        let multi_ab =
            serde_json::to_vec_pretty(&serde_json::json!({ "targets": [t1.clone(), t2.clone()] }))
                .expect("ser ab");
        let multi_ba =
            serde_json::to_vec_pretty(&serde_json::json!({ "targets": [t2, t1] })).expect("ser ba");

        let tmp = tempfile::tempdir().expect("tmp");
        let p_ab = tmp.path().join("ab.json");
        let p_ba = tmp.path().join("ba.json");
        std::fs::write(&p_ab, &multi_ab).expect("w ab");
        std::fs::write(&p_ba, &multi_ba).expect("w ba");

        let run = |name: &str, p: &Path| {
            let sdir = tmp.path().join(name);
            let store = Store::open(&sdir).expect("store");
            let obj = store.put_file(p).expect("put");
            let in_art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: obj.into(),
            };
            let sp = sdir.display().to_string();
            let cx = Ctx::new();
            let (r, m) = report_mcu_max_latency_sla_gate(
                &sp,
                in_art,
                "fleet-sla",
                1000,
                0,
                0,
                true,
                true,
                &cx,
            )
            .expect("report");
            let v = check_mcu_max_latency_sla_gate(&sp, r.clone(), 1000, 0, 0, true, &cx)
                .expect("check");
            let rb = std::fs::read(r.object.path_in(&store).expect("rp")).expect("rb");
            let mb = std::fs::read(m.object.path_in(&store).expect("mp")).expect("mb");
            let vb = std::fs::read(v.object.path_in(&store).expect("vp")).expect("vb");
            (rb, mb, vb)
        };

        let (r1, m1, v1) = run("s1", &p_ab);
        let (r2, m2, v2) = run("s2", &p_ba);
        assert_eq!(r1, r2, "order-independent report bytes must match");
        assert_eq!(m1, m2, "order-independent markdown bytes must match");
        assert_eq!(v1, v2, "order-independent verify bytes must match");
    }

    #[test]
    fn fails_closed_on_min_keys_excess_invariants_and_sla_policy_violations() {
        // 1. Forbidden `min` key rejected
        let mut with_min = sample_daedalus_compliant_json();
        with_min["stages"][0]["min_us"] = serde_json::json!(200);
        let err = evaluate_mcu_max_latency_sla_gate(
            "sla",
            &serde_json::to_vec(&with_min).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "got: {err}");

        // 2. Per-stage excess mismatch rejected
        let mut bad_excess = sample_daedalus_compliant_json();
        bad_excess["verdict"] = serde_json::json!("breached");
        bad_excess["breach_frames"] = serde_json::json!(1);
        bad_excess["lifetime_breach_frames"] = serde_json::json!(1);
        bad_excess["stages"][0]["window_max_us"] = serde_json::json!(6500);
        bad_excess["stages"][0]["lifetime_max_us"] = serde_json::json!(6500);
        bad_excess["stages"][0]["breach_count"] = serde_json::json!(1);
        bad_excess["stages"][0]["lifetime_breach_count"] = serde_json::json!(1);
        bad_excess["stages"][0]["worst_breach_excess_us"] = serde_json::json!(1000); // wrong: 6500-4000=2500
        let err = evaluate_mcu_max_latency_sla_gate(
            "sla",
            &serde_json::to_vec(&bad_excess).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("bad excess must fail");
        assert!(err.contains("worst_breach_excess_us"), "got: {err}");

        // 3. Chronic breach + compliance drop + streak + breach_count policy violations
        let mut chronic = sample_daedalus_compliant_json();
        chronic["verdict"] = serde_json::json!("chronic_breach");
        chronic["action"] = serde_json::json!("step_down_mode");
        chronic["compliance_permille"] = serde_json::json!(750);
        chronic["lifetime_compliance_permille"] = serde_json::json!(900);
        chronic["breach_frames"] = serde_json::json!(3);
        chronic["lifetime_breach_frames"] = serde_json::json!(3);
        chronic["loop_window_max_us"] = serde_json::json!(50000);
        chronic["loop_lifetime_max_us"] = serde_json::json!(50000);
        chronic["loop_worst_excess_us"] = serde_json::json!(16667);
        chronic["max_breach_streak"] = serde_json::json!(3);
        chronic["worst_offender_idx"] = serde_json::json!(0);
        chronic["worst_offender_stage"] = serde_json::json!("wait");
        chronic["stages"][0]["window_max_us"] = serde_json::json!(20000);
        chronic["stages"][0]["lifetime_max_us"] = serde_json::json!(20000);
        chronic["stages"][0]["breach_count"] = serde_json::json!(3);
        chronic["stages"][0]["lifetime_breach_count"] = serde_json::json!(3);
        chronic["stages"][0]["consecutive_breach_streak"] = serde_json::json!(3);
        chronic["stages"][0]["worst_breach_excess_us"] = serde_json::json!(16000);

        let (rep, _) = evaluate_mcu_max_latency_sla_gate(
            "sla",
            &serde_json::to_vec(&chronic).expect("ser"),
            strict_ceilings(),
        )
        .expect("eval produces failing report");
        assert!(!rep.pass && !rep.passed && !rep.verified);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("required_compliance_permille"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_breach_count"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_consecutive_breach_streak"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("require_no_chronic_breach"))
        );

        // 4. Tighter verifier ceiling rejects a passing receipt
        let loose = McuMaxLatencySlaCeilings {
            required_compliance_permille: 700,
            max_breach_count: 5,
            max_consecutive_breach_streak: 5,
            require_no_chronic_breach: false,
        };
        let (loose_rep, _) = evaluate_mcu_max_latency_sla_gate(
            "sla",
            &serde_json::to_vec(&chronic).expect("ser"),
            loose,
        )
        .expect("loose eval");
        assert!(loose_rep.pass);
        let loose_bytes = serde_json::to_vec_pretty(&loose_rep).expect("ser");
        let err = verify_mcu_max_latency_sla_gate_bytes(&loose_bytes, strict_ceilings())
            .expect_err("tighter verifier must reject");
        assert!(err.contains("verifier ceiling violation"), "got: {err}");
    }
}
