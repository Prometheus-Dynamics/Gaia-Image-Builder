//! Deterministic MCU vision pacing receipt gate (`gaia.report.mcu-vision-pacing-gate`)
//! and offline fail-closed verifier (`gaia.check.mcu-vision-pacing-gate`).
//!
//! Ingests verbatim Daedalus `/v1/vision/pacing-receipt` JSON receipts
//! (`McuVisionPacingReceipt` / `write_vision_pacing_receipt_json`, single object,
//! `{ "targets": [...] }`, or `[...]` array payloads), validates `overall`
//! (`locked` | `headroom_tight` | `slipping`), `active_mask <= 0x03`,
//! `current_period_us > 0`, monotonic `loop_p99_us <= loop_max_us` and
//! `det_p99_us <= det_max_us`, exact `headroom_us == current_period_us - loop_p99_us`,
//! valid `recommended_action` (`hold` | `speed_up` | `back_off`) with `hold` VTS
//! parity, canonical stage tags, and enforces headroom, loop-max, det-max,
//! spike-count, and pacing-action policies. Strictly rejects any `min` / `min_*` /
//! `*_min` key.

use std::collections::BTreeSet;
use std::path::Path;

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError};
use gaia_store::Store;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MCU_VISION_PACING_GATE_FORMAT: &str = "gaia.mcu-vision-pacing-gate";
pub const MCU_VISION_PACING_GATE_VERIFY_FORMAT: &str = "gaia.mcu-vision-pacing-gate-verify";
pub const MCU_VISION_PACING_GATE_VERSION: u32 = 1;

const REPORT_NAME: &str = "gaia.report.mcu-vision-pacing-gate";
const CHECK_NAME: &str = "gaia.check.mcu-vision-pacing-gate";
const RECIPE_VERSION: u32 = 1;
const DVP1_MAX_US: u32 = 0x00FF_FFFF;
const VISION_PACING_MASK_ALL: u8 = 0x03;
const VISION_PACING_TAG_LEN: usize = 8;
const EXPECTED_ENDPOINT: &str = "/v1/vision/pacing-receipt";

/// Declarative thresholds enforced by `gaia.report.mcu-vision-pacing-gate`
/// and independently re-verified by `gaia.check.mcu-vision-pacing-gate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuVisionPacingPolicy {
    /// When `true`, only `overall == "locked"` passes (`headroom_tight` and `slipping` fail).
    /// When `false`, `locked` and `headroom_tight` pass while `slipping` still fails.
    pub require_locked: bool,
    /// Required floor on active monitor count (`active_mask.count_ones()`, 0..=2; 0 disables).
    pub required_active_monitors: u8,
    /// Required floor on `headroom_us` (`current_period_us - loop_p99_us`, in microseconds).
    pub required_headroom_us: i32,
    /// Maximum permitted `loop_max_us` (0 disables).
    pub max_loop_us: u32,
    /// Maximum permitted `det_max_us` (0 disables).
    pub max_det_us: u32,
    /// Maximum permitted `spike_frame_count` per target.
    pub max_spike_frame_count: u16,
    /// When `true`, `recommended_action == "back_off"` fails the gate.
    pub forbid_back_off: bool,
}

impl Default for McuVisionPacingPolicy {
    fn default() -> Self {
        Self {
            require_locked: true,
            required_active_monitors: 2,
            required_headroom_us: 2_000,
            max_loop_us: 33_333,
            max_det_us: 12_000,
            max_spike_frame_count: 0,
            forbid_back_off: true,
        }
    }
}

/// Evaluated summary of one `/v1/vision/pacing-receipt` target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuVisionPacingTargetSummary {
    pub target: String,
    pub passed: bool,
    pub overall: String,
    pub active_mask: u8,
    pub active_monitors: u8,
    pub current_vts: u16,
    pub current_period_us: u32,
    pub recommended_action: String,
    pub recommended_vts: u16,
    pub dominant_stage_tag: String,
    pub worst_spike_stage_tag: String,
    pub loop_p99_us: u32,
    pub loop_max_us: u32,
    pub det_p99_us: u32,
    pub det_max_us: u32,
    pub headroom_us: i32,
    pub spike_frame_count: u16,
    pub violations: Vec<String>,
}

/// Deterministic `gaia.mcu-vision-pacing-gate` v1 report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuVisionPacingGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub telemetry_sha256: String,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_overall: String,
    pub worst_action: String,
    pub floor_active_monitors: u8,
    pub floor_headroom_us: i32,
    pub worst_loop_p99_us: u32,
    pub worst_loop_max_us: u32,
    pub worst_det_p99_us: u32,
    pub worst_det_max_us: u32,
    pub total_spike_frames: u64,
    pub max_target_spike_frames: u16,
    pub policy: McuVisionPacingPolicy,
    pub targets: Vec<McuVisionPacingTargetSummary>,
    pub violations: Vec<String>,
}

/// Deterministic `gaia.mcu-vision-pacing-gate-verify` v1 receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuVisionPacingGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub verified: bool,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub target_count: usize,
    pub worst_overall: String,
    pub worst_action: String,
    pub floor_active_monitors: u8,
    pub floor_headroom_us: i32,
    pub worst_loop_max_us: u32,
    pub worst_det_max_us: u32,
    pub total_spike_frames: u64,
    pub policy: McuVisionPacingPolicy,
    pub violations: Vec<String>,
}

/// Recursively rejects any forbidden `min` / `min_*` / `*_min` key inside a
/// JSON payload.
pub fn reject_vision_pacing_forbidden_min_keys(v: &Value, path: &str) -> Result<(), String> {
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                let lower = k.to_ascii_lowercase();
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if lower == "min" || lower.starts_with("min_") || lower.ends_with("_min") {
                    return Err(format!(
                        "vision pacing payload contains forbidden `min` key `{child}`"
                    ));
                }
                reject_vision_pacing_forbidden_min_keys(val, &child)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                reject_vision_pacing_forbidden_min_keys(item, &format!("{path}[{i}]"))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_policy(policy: &McuVisionPacingPolicy) -> Result<(), String> {
    if policy.required_active_monitors > 2 {
        return Err(format!(
            "required_active_monitors {} exceeds 2",
            policy.required_active_monitors
        ));
    }
    if policy.max_loop_us > DVP1_MAX_US {
        return Err(format!(
            "max_loop_us {} exceeds DVP1 max {DVP1_MAX_US}",
            policy.max_loop_us
        ));
    }
    if policy.max_det_us > DVP1_MAX_US {
        return Err(format!(
            "max_det_us {} exceeds DVP1 max {DVP1_MAX_US}",
            policy.max_det_us
        ));
    }
    Ok(())
}

fn verdict_rank(verdict: &str) -> Option<u8> {
    match verdict {
        "locked" => Some(0),
        "headroom_tight" => Some(1),
        "slipping" => Some(2),
        _ => None,
    }
}

fn action_rank(action: &str) -> Option<u8> {
    match action {
        "hold" => Some(0),
        "speed_up" => Some(1),
        "back_off" => Some(2),
        _ => None,
    }
}

fn is_valid_stage_tag(tag: &str) -> bool {
    tag.len() <= VISION_PACING_TAG_LEN
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn req_str<'a>(
    obj: &'a serde_json::Map<String, Value>,
    field: &str,
    ctx: &str,
) -> Result<&'a str, String> {
    obj.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}: missing or non-string `{field}`"))
}

fn req_u16(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<u16, String> {
    let raw = obj
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u16 `{field}`"))?;
    u16::try_from(raw).map_err(|_| format!("{ctx}: `{field}` value {raw} out of u16 range"))
}

fn req_u32(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<u32, String> {
    let raw = obj
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u32 `{field}`"))?;
    u32::try_from(raw).map_err(|_| format!("{ctx}: `{field}` value {raw} out of u32 range"))
}

fn req_i32(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<i32, String> {
    let raw = obj
        .get(field)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("{ctx}: missing or non-i32 `{field}`"))?;
    i32::try_from(raw).map_err(|_| format!("{ctx}: `{field}` value {raw} out of i32 range"))
}

fn req_mask2(obj: &serde_json::Map<String, Value>, field: &str, ctx: &str) -> Result<u8, String> {
    let val = obj
        .get(field)
        .ok_or_else(|| format!("{ctx}: missing `{field}`"))?;
    let raw: u64 = if let Some(n) = val.as_u64() {
        n
    } else if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        let hex = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .ok_or_else(|| format!("{ctx}: `{field}` string `{s}` must be 0x-prefixed hex"))?;
        u64::from_str_radix(hex, 16).map_err(|_| format!("{ctx}: `{field}` invalid hex `{s}`"))?
    } else {
        return Err(format!("{ctx}: `{field}` must be integer or 0x hex string"));
    };
    if raw > u64::from(VISION_PACING_MASK_ALL) {
        return Err(format!(
            "{ctx}: `{field}` 0x{raw:02x} exceeds 2-monitor range 0x03"
        ));
    }
    Ok(raw as u8)
}

fn parse_target_name(
    obj: &serde_json::Map<String, Value>,
    fallback: &str,
) -> Result<String, String> {
    if let Some(val) = obj.get("target").or_else(|| obj.get("name")) {
        let s = val
            .as_str()
            .ok_or_else(|| format!("target `{fallback}`: `target`/`name` must be a string"))?
            .trim();
        if s.is_empty() {
            return Err(format!("target `{fallback}`: `target` must be non-empty"));
        }
        return Ok(s.to_string());
    }
    Ok(fallback.to_string())
}

fn evaluate_one_target(
    obj: &serde_json::Map<String, Value>,
    fallback_name: &str,
    policy: &McuVisionPacingPolicy,
) -> Result<McuVisionPacingTargetSummary, String> {
    let target = parse_target_name(obj, fallback_name)?;
    let ctx = format!("target `{target}`");

    if let Some(ep_val) = obj.get("endpoint") {
        let ep = ep_val
            .as_str()
            .ok_or_else(|| format!("{ctx}: `endpoint` must be a string"))?;
        if ep != EXPECTED_ENDPOINT {
            return Err(format!(
                "{ctx}: unexpected `endpoint` `{ep}` (expected `{EXPECTED_ENDPOINT}`)"
            ));
        }
    }

    let overall = req_str(obj, "overall", &ctx)?.to_string();
    if verdict_rank(&overall).is_none() {
        return Err(format!(
            "{ctx}: invalid `overall` verdict `{overall}` (expected locked|headroom_tight|slipping)"
        ));
    }
    let active_mask = req_mask2(obj, "active_mask", &ctx)?;
    let active_monitors = active_mask.count_ones() as u8;
    let current_vts = req_u16(obj, "current_vts", &ctx)?;
    let current_period_us = req_u32(obj, "current_period_us", &ctx)?;
    let recommended_action = req_str(obj, "recommended_action", &ctx)?.to_string();
    if action_rank(&recommended_action).is_none() {
        return Err(format!(
            "{ctx}: invalid `recommended_action` `{recommended_action}` (expected hold|speed_up|back_off)"
        ));
    }
    let recommended_vts = req_u16(obj, "recommended_vts", &ctx)?;
    if recommended_action == "hold" && recommended_vts != current_vts {
        return Err(format!(
            "{ctx}: `recommended_action` is `hold` but recommended_vts({recommended_vts}) != current_vts({current_vts})"
        ));
    }

    let dominant_stage_tag = req_str(obj, "dominant_stage_tag", &ctx)?.to_string();
    if !is_valid_stage_tag(&dominant_stage_tag) {
        return Err(format!(
            "{ctx}: invalid `dominant_stage_tag` `{dominant_stage_tag}` (expected 0..=8 ASCII [A-Za-z0-9_-])"
        ));
    }
    let worst_spike_stage_tag = req_str(obj, "worst_spike_stage_tag", &ctx)?.to_string();
    if !is_valid_stage_tag(&worst_spike_stage_tag) {
        return Err(format!(
            "{ctx}: invalid `worst_spike_stage_tag` `{worst_spike_stage_tag}` (expected 0..=8 ASCII [A-Za-z0-9_-])"
        ));
    }

    let loop_p99_us = req_u32(obj, "loop_p99_us", &ctx)?;
    let loop_max_us = req_u32(obj, "loop_max_us", &ctx)?;
    let det_p99_us = req_u32(obj, "det_p99_us", &ctx)?;
    let det_max_us = req_u32(obj, "det_max_us", &ctx)?;
    let headroom_us = req_i32(obj, "headroom_us", &ctx)?;
    let spike_frame_count = req_u16(obj, "spike_frame_count", &ctx)?;

    // Strict Daedalus DVP1 & monotonicity invariants.
    if current_period_us == 0 {
        return Err(format!("{ctx}: `current_period_us` must be > 0"));
    }
    if current_period_us > DVP1_MAX_US
        || loop_p99_us > DVP1_MAX_US
        || loop_max_us > DVP1_MAX_US
        || det_p99_us > DVP1_MAX_US
        || det_max_us > DVP1_MAX_US
    {
        return Err(format!(
            "{ctx}: microsecond field exceeds 24-bit DVP1 limit {DVP1_MAX_US}"
        ));
    }
    if loop_p99_us > loop_max_us {
        return Err(format!(
            "{ctx}: non-monotonic loop timings: loop_p99_us({loop_p99_us}) > loop_max_us({loop_max_us})"
        ));
    }
    if det_p99_us > det_max_us {
        return Err(format!(
            "{ctx}: non-monotonic det timings: det_p99_us({det_p99_us}) > det_max_us({det_max_us})"
        ));
    }
    let expected_headroom = (current_period_us as i32) - (loop_p99_us as i32);
    if headroom_us != expected_headroom {
        return Err(format!(
            "{ctx}: `headroom_us` is {headroom_us} but current_period_us({current_period_us}) - loop_p99_us({loop_p99_us}) = {expected_headroom}"
        ));
    }

    // Policy evaluation (fail-closed).
    let mut violations = Vec::new();
    if overall == "slipping" {
        violations.push(format!(
            "{ctx}: overall verdict is `slipping` (headroom_us={headroom_us}, loop_max_us={loop_max_us})"
        ));
    } else if policy.require_locked && overall != "locked" {
        violations.push(format!(
            "{ctx}: require_locked violated (overall=`{overall}`, expected `locked`)"
        ));
    }
    if policy.required_active_monitors > 0 && active_monitors < policy.required_active_monitors {
        violations.push(format!(
            "{ctx}: active_monitors {active_monitors} (mask 0x{active_mask:02x}) < required_active_monitors {}",
            policy.required_active_monitors
        ));
    }
    if headroom_us < policy.required_headroom_us {
        violations.push(format!(
            "{ctx}: headroom_us {headroom_us} < required_headroom_us {}",
            policy.required_headroom_us
        ));
    }
    if policy.max_loop_us > 0 && loop_max_us > policy.max_loop_us {
        violations.push(format!(
            "{ctx}: loop_max_us {loop_max_us} > max_loop_us {}",
            policy.max_loop_us
        ));
    }
    if policy.max_det_us > 0 && det_max_us > policy.max_det_us {
        violations.push(format!(
            "{ctx}: det_max_us {det_max_us} > max_det_us {}",
            policy.max_det_us
        ));
    }
    if spike_frame_count > policy.max_spike_frame_count {
        violations.push(format!(
            "{ctx}: spike_frame_count {spike_frame_count} > max_spike_frame_count {}",
            policy.max_spike_frame_count
        ));
    }
    if policy.forbid_back_off && recommended_action == "back_off" {
        violations.push(format!(
            "{ctx}: forbid_back_off violated (recommended_action=`back_off`, recommended_vts={recommended_vts})"
        ));
    }

    Ok(McuVisionPacingTargetSummary {
        target,
        passed: violations.is_empty(),
        overall,
        active_mask,
        active_monitors,
        current_vts,
        current_period_us,
        recommended_action,
        recommended_vts,
        dominant_stage_tag,
        worst_spike_stage_tag,
        loop_p99_us,
        loop_max_us,
        det_p99_us,
        det_max_us,
        headroom_us,
        spike_frame_count,
        violations,
    })
}

/// Evaluates raw `/v1/vision/pacing-receipt` JSON bytes (`single object`,
/// `{ "targets": [...] }`, or `[...]`) against `policy`.
pub fn evaluate_mcu_vision_pacing_payload(
    product: &str,
    raw: &[u8],
    policy: McuVisionPacingPolicy,
) -> Result<McuVisionPacingGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("product must be non-empty".into());
    }
    validate_policy(&policy)?;

    let root: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing vision pacing receipt JSON: {e}"))?;
    reject_vision_pacing_forbidden_min_keys(&root, "")?;

    let mut targets = Vec::new();
    match &root {
        Value::Object(map) => {
            if let Some(arr_val) = map.get("targets") {
                let arr = arr_val
                    .as_array()
                    .ok_or_else(|| "`targets` must be a JSON array".to_string())?;
                if arr.is_empty() {
                    return Err("`targets` array must be non-empty".into());
                }
                for (idx, item) in arr.iter().enumerate() {
                    let obj = item
                        .as_object()
                        .ok_or_else(|| format!("targets[{idx}] must be a JSON object"))?;
                    targets.push(evaluate_one_target(obj, &format!("target-{idx}"), &policy)?);
                }
            } else {
                targets.push(evaluate_one_target(map, "default", &policy)?);
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                return Err("vision pacing receipt JSON array must be non-empty".into());
            }
            for (idx, item) in arr.iter().enumerate() {
                let obj = item
                    .as_object()
                    .ok_or_else(|| format!("entry[{idx}] must be a JSON object"))?;
                targets.push(evaluate_one_target(obj, &format!("target-{idx}"), &policy)?);
            }
        }
        _ => {
            return Err(
                "vision pacing receipt JSON must be an object, `{ targets: [...] }`, or array"
                    .into(),
            );
        }
    }

    let mut seen_names = BTreeSet::new();
    for t in &targets {
        if !seen_names.insert(t.target.clone()) {
            return Err(format!("duplicate vision pacing target `{}`", t.target));
        }
    }
    targets.sort_by(|a, b| a.target.cmp(&b.target));

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_overall = "locked".to_string();
    let mut worst_overall_rank = 0u8;
    let mut worst_action = "hold".to_string();
    let mut worst_action_rank = 0u8;
    let mut floor_active_monitors = u8::MAX;
    let mut floor_headroom_us = i32::MAX;
    let mut worst_loop_p99_us = 0u32;
    let mut worst_loop_max_us = 0u32;
    let mut worst_det_p99_us = 0u32;
    let mut worst_det_max_us = 0u32;
    let mut total_spike_frames = 0u64;
    let mut max_target_spike_frames = 0u16;
    let mut violations = Vec::new();

    for t in &targets {
        if t.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
            violations.extend(t.violations.iter().cloned());
        }
        let ov_rank = verdict_rank(&t.overall).unwrap_or(2);
        if ov_rank > worst_overall_rank {
            worst_overall_rank = ov_rank;
            worst_overall = t.overall.clone();
        }
        let ac_rank = action_rank(&t.recommended_action).unwrap_or(2);
        if ac_rank > worst_action_rank {
            worst_action_rank = ac_rank;
            worst_action = t.recommended_action.clone();
        }
        floor_active_monitors = floor_active_monitors.min(t.active_monitors);
        floor_headroom_us = floor_headroom_us.min(t.headroom_us);
        worst_loop_p99_us = worst_loop_p99_us.max(t.loop_p99_us);
        worst_loop_max_us = worst_loop_max_us.max(t.loop_max_us);
        worst_det_p99_us = worst_det_p99_us.max(t.det_p99_us);
        worst_det_max_us = worst_det_max_us.max(t.det_max_us);
        total_spike_frames += u64::from(t.spike_frame_count);
        max_target_spike_frames = max_target_spike_frames.max(t.spike_frame_count);
    }

    let telemetry_sha256 = Digest::of_bytes(raw).hex();
    let report = McuVisionPacingGateReport {
        format: MCU_VISION_PACING_GATE_FORMAT.into(),
        version: MCU_VISION_PACING_GATE_VERSION,
        product: product.to_string(),
        passed: failed_targets == 0,
        telemetry_sha256,
        target_count: targets.len(),
        passed_targets,
        failed_targets,
        worst_overall,
        worst_action,
        floor_active_monitors,
        floor_headroom_us,
        worst_loop_p99_us,
        worst_loop_max_us,
        worst_det_p99_us,
        worst_det_max_us,
        total_spike_frames,
        max_target_spike_frames,
        policy,
        targets,
        violations,
    };

    let report_val = serde_json::to_value(&report)
        .map_err(|e| format!("serializing vision pacing report for key audit: {e}"))?;
    reject_vision_pacing_forbidden_min_keys(&report_val, "")?;
    Ok(report)
}

/// Renders a deterministic human-readable Markdown summary for a
/// `gaia.mcu-vision-pacing-gate` report (strictly zero `min` tokens).
pub fn render_mcu_vision_pacing_markdown(report: &McuVisionPacingGateReport) -> String {
    let mut md = String::new();
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    md.push_str(&format!(
        "# MCU Vision Pacing Receipt Gate — {} ({})\n\n",
        report.product, verdict
    ));
    md.push_str(&format!(
        "- **Overall**: `{}` (worst action: `{}`)\n",
        report.worst_overall, report.worst_action
    ));
    md.push_str(&format!(
        "- **Floor Headroom**: `{} us` (required `>= {} us`)\n",
        report.floor_headroom_us, report.policy.required_headroom_us
    ));
    md.push_str(&format!(
        "- **Loop Latency**: P99 `{} us`, MAX `{} us` (cap `<= {} us`)\n",
        report.worst_loop_p99_us, report.worst_loop_max_us, report.policy.max_loop_us
    ));
    md.push_str(&format!(
        "- **Detect Latency**: P99 `{} us`, MAX `{} us` (cap `<= {} us`)\n",
        report.worst_det_p99_us, report.worst_det_max_us, report.policy.max_det_us
    ));
    md.push_str(&format!(
        "- **Spike Frames**: `{}` total (max per target `{}`, cap `<= {}`)\n",
        report.total_spike_frames,
        report.max_target_spike_frames,
        report.policy.max_spike_frame_count
    ));
    md.push_str(&format!(
        "- **Active Monitors**: floor `{}/2` (required `>= {}/2`)\n",
        report.floor_active_monitors, report.policy.required_active_monitors
    ));
    md.push_str(&format!(
        "- **Telemetry SHA-256**: `{}`\n\n",
        report.telemetry_sha256
    ));
    md.push_str(
        "| Target | Status | Overall | Action (VTS) | Period (us) | Headroom (us) | Loop P99/MAX (us) | Det P99/MAX (us) | Dominant | Spike Stage | Spikes |\n",
    );
    md.push_str("| --- | --- | --- | --- | ---: | ---: | --- | --- | --- | --- | ---: |\n");
    for t in &report.targets {
        let dom = if t.dominant_stage_tag.is_empty() {
            "-"
        } else {
            t.dominant_stage_tag.as_str()
        };
        let spk = if t.worst_spike_stage_tag.is_empty() {
            "-"
        } else {
            t.worst_spike_stage_tag.as_str()
        };
        md.push_str(&format!(
            "| `{}` | {} | `{}` | `{}` ({}->{}) | {} | {} | {}/{} | {}/{} | `{}` | `{}` | {} |\n",
            t.target,
            if t.passed { "PASS" } else { "FAIL" },
            t.overall,
            t.recommended_action,
            t.current_vts,
            t.recommended_vts,
            t.current_period_us,
            t.headroom_us,
            t.loop_p99_us,
            t.loop_max_us,
            t.det_p99_us,
            t.det_max_us,
            dom,
            spk,
            t.spike_frame_count
        ));
    }
    if !report.violations.is_empty() {
        md.push_str("\n## Violations\n\n");
        for v in &report.violations {
            md.push_str(&format!("- {v}\n"));
        }
    }
    md
}

/// Independently verifies a serialized `gaia.mcu-vision-pacing-gate` v1 report
/// against `policy`, catching tampering, timing/headroom/tag/action/mask
/// inconsistency, forbidden `min` keys, or policy violations.
pub fn verify_mcu_vision_pacing_gate_report(
    raw: &[u8],
    policy: McuVisionPacingPolicy,
) -> Result<McuVisionPacingGateVerifyReceipt, String> {
    validate_policy(&policy)?;
    let root: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing vision pacing gate report JSON: {e}"))?;
    reject_vision_pacing_forbidden_min_keys(&root, "")?;

    let report: McuVisionPacingGateReport = serde_json::from_value(root)
        .map_err(|e| format!("decoding vision pacing gate report: {e}"))?;
    if report.format != MCU_VISION_PACING_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_VISION_PACING_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_VISION_PACING_GATE_VERSION {
        return Err(format!(
            "unsupported report version {} (expected {MCU_VISION_PACING_GATE_VERSION})",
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
        return Err("report `telemetry_sha256` must be 64 hex chars".into());
    }
    if report.targets.is_empty() || report.target_count != report.targets.len() {
        return Err(format!(
            "report target_count {} does not match targets.len() {}",
            report.target_count,
            report.targets.len()
        ));
    }

    let mut seen_names = BTreeSet::new();
    let mut prev_name: Option<&str> = None;
    let mut calc_passed = 0usize;
    let mut calc_failed = 0usize;
    let mut calc_worst_overall = "locked".to_string();
    let mut calc_worst_overall_rank = 0u8;
    let mut calc_worst_action = "hold".to_string();
    let mut calc_worst_action_rank = 0u8;
    let mut calc_floor_active = u8::MAX;
    let mut calc_floor_headroom = i32::MAX;
    let mut calc_worst_loop_p99 = 0u32;
    let mut calc_worst_loop_max = 0u32;
    let mut calc_worst_det_p99 = 0u32;
    let mut calc_worst_det_max = 0u32;
    let mut calc_total_spikes = 0u64;
    let mut calc_max_spikes = 0u16;
    let mut policy_violations = Vec::new();

    for t in &report.targets {
        if !seen_names.insert(t.target.as_str()) {
            return Err(format!("duplicate target `{}` in report", t.target));
        }
        if let Some(prev) = prev_name
            && t.target.as_str() < prev
        {
            return Err(format!(
                "targets are not sorted canonically (`{}` after `{prev}`)",
                t.target
            ));
        }
        prev_name = Some(t.target.as_str());

        let ctx = format!("target `{}`", t.target);
        let ov_rank = verdict_rank(&t.overall)
            .ok_or_else(|| format!("{ctx}: invalid overall `{}`", t.overall))?;
        let ac_rank = action_rank(&t.recommended_action)
            .ok_or_else(|| format!("{ctx}: invalid action `{}`", t.recommended_action))?;
        if t.recommended_action == "hold" && t.recommended_vts != t.current_vts {
            return Err(format!(
                "{ctx}: action `hold` has mismatched VTS {} != {}",
                t.recommended_vts, t.current_vts
            ));
        }
        if t.active_mask > VISION_PACING_MASK_ALL {
            return Err(format!(
                "{ctx}: active_mask 0x{:02x} exceeds 0x03",
                t.active_mask
            ));
        }
        if t.active_monitors != t.active_mask.count_ones() as u8 {
            return Err(format!(
                "{ctx}: active_monitors {} != popcount(0x{:02x})",
                t.active_monitors, t.active_mask
            ));
        }
        if !is_valid_stage_tag(&t.dominant_stage_tag) {
            return Err(format!(
                "{ctx}: invalid dominant_stage_tag `{}`",
                t.dominant_stage_tag
            ));
        }
        if !is_valid_stage_tag(&t.worst_spike_stage_tag) {
            return Err(format!(
                "{ctx}: invalid worst_spike_stage_tag `{}`",
                t.worst_spike_stage_tag
            ));
        }
        if t.current_period_us == 0
            || t.current_period_us > DVP1_MAX_US
            || t.loop_p99_us > DVP1_MAX_US
            || t.loop_max_us > DVP1_MAX_US
            || t.det_p99_us > DVP1_MAX_US
            || t.det_max_us > DVP1_MAX_US
            || t.loop_p99_us > t.loop_max_us
            || t.det_p99_us > t.det_max_us
        {
            return Err(format!("{ctx}: invalid or non-monotonic timing fields"));
        }
        let expected_hdrm = (t.current_period_us as i32) - (t.loop_p99_us as i32);
        if t.headroom_us != expected_hdrm {
            return Err(format!(
                "{ctx}: headroom_us {} != current_period_us - loop_p99_us ({expected_hdrm})",
                t.headroom_us
            ));
        }

        if t.passed {
            calc_passed += 1;
        } else {
            calc_failed += 1;
        }
        if ov_rank > calc_worst_overall_rank {
            calc_worst_overall_rank = ov_rank;
            calc_worst_overall = t.overall.clone();
        }
        if ac_rank > calc_worst_action_rank {
            calc_worst_action_rank = ac_rank;
            calc_worst_action = t.recommended_action.clone();
        }
        calc_floor_active = calc_floor_active.min(t.active_monitors);
        calc_floor_headroom = calc_floor_headroom.min(t.headroom_us);
        calc_worst_loop_p99 = calc_worst_loop_p99.max(t.loop_p99_us);
        calc_worst_loop_max = calc_worst_loop_max.max(t.loop_max_us);
        calc_worst_det_p99 = calc_worst_det_p99.max(t.det_p99_us);
        calc_worst_det_max = calc_worst_det_max.max(t.det_max_us);
        calc_total_spikes += u64::from(t.spike_frame_count);
        calc_max_spikes = calc_max_spikes.max(t.spike_frame_count);

        // Independently enforce verifier's policy.
        if t.overall == "slipping" {
            policy_violations.push(format!("{ctx}: overall verdict is `slipping`"));
        } else if policy.require_locked && t.overall != "locked" {
            policy_violations.push(format!(
                "{ctx}: require_locked violated (overall=`{}`)",
                t.overall
            ));
        }
        if policy.required_active_monitors > 0
            && t.active_monitors < policy.required_active_monitors
        {
            policy_violations.push(format!(
                "{ctx}: active_monitors {} < required_active_monitors {}",
                t.active_monitors, policy.required_active_monitors
            ));
        }
        if t.headroom_us < policy.required_headroom_us {
            policy_violations.push(format!(
                "{ctx}: headroom_us {} < required_headroom_us {}",
                t.headroom_us, policy.required_headroom_us
            ));
        }
        if policy.max_loop_us > 0 && t.loop_max_us > policy.max_loop_us {
            policy_violations.push(format!(
                "{ctx}: loop_max_us {} > max_loop_us {}",
                t.loop_max_us, policy.max_loop_us
            ));
        }
        if policy.max_det_us > 0 && t.det_max_us > policy.max_det_us {
            policy_violations.push(format!(
                "{ctx}: det_max_us {} > max_det_us {}",
                t.det_max_us, policy.max_det_us
            ));
        }
        if t.spike_frame_count > policy.max_spike_frame_count {
            policy_violations.push(format!(
                "{ctx}: spike_frame_count {} > max_spike_frame_count {}",
                t.spike_frame_count, policy.max_spike_frame_count
            ));
        }
        if policy.forbid_back_off && t.recommended_action == "back_off" {
            policy_violations.push(format!("{ctx}: forbid_back_off violated"));
        }
    }

    if report.passed_targets != calc_passed
        || report.failed_targets != calc_failed
        || report.passed != (calc_failed == 0)
        || report.worst_overall != calc_worst_overall
        || report.worst_action != calc_worst_action
        || report.floor_active_monitors != calc_floor_active
        || report.floor_headroom_us != calc_floor_headroom
        || report.worst_loop_p99_us != calc_worst_loop_p99
        || report.worst_loop_max_us != calc_worst_loop_max
        || report.worst_det_p99_us != calc_worst_det_p99
        || report.worst_det_max_us != calc_worst_det_max
        || report.total_spike_frames != calc_total_spikes
        || report.max_target_spike_frames != calc_max_spikes
    {
        return Err(
            "report rollups do not match recomputed target metrics (tamper detected)".into(),
        );
    }

    if !report.passed {
        return Err(format!(
            "vision pacing gate report did not pass: {}",
            report.violations.join("; ")
        ));
    }
    if !policy_violations.is_empty() {
        return Err(format!(
            "vision pacing gate report violates verifier policy: {}",
            policy_violations.join("; ")
        ));
    }

    Ok(McuVisionPacingGateVerifyReceipt {
        format: MCU_VISION_PACING_GATE_VERIFY_FORMAT.into(),
        version: MCU_VISION_PACING_GATE_VERSION,
        product: report.product,
        verified: true,
        report_sha256: Digest::of_bytes(raw).hex(),
        telemetry_sha256: report.telemetry_sha256,
        target_count: report.target_count,
        worst_overall: calc_worst_overall,
        worst_action: calc_worst_action,
        floor_active_monitors: calc_floor_active,
        floor_headroom_us: calc_floor_headroom,
        worst_loop_max_us: calc_worst_loop_max,
        worst_det_max_us: calc_worst_det_max,
        total_spike_frames: calc_total_spikes,
        policy,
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

#[allow(clippy::too_many_arguments)]
fn parse_policy_inputs(
    require_locked: bool,
    required_active_monitors: i64,
    required_headroom_us: i64,
    max_loop_us: i64,
    max_det_us: i64,
    max_spike_frame_count: i64,
    forbid_back_off: bool,
) -> Result<McuVisionPacingPolicy, String> {
    let policy = McuVisionPacingPolicy {
        require_locked,
        required_active_monitors: u8::try_from(required_active_monitors)
            .map_err(|_| format!("invalid required_active_monitors {required_active_monitors}"))?,
        required_headroom_us: i32::try_from(required_headroom_us)
            .map_err(|_| format!("invalid required_headroom_us {required_headroom_us}"))?,
        max_loop_us: u32::try_from(max_loop_us)
            .map_err(|_| format!("invalid max_loop_us {max_loop_us}"))?,
        max_det_us: u32::try_from(max_det_us)
            .map_err(|_| format!("invalid max_det_us {max_det_us}"))?,
        max_spike_frame_count: u16::try_from(max_spike_frame_count)
            .map_err(|_| format!("invalid max_spike_frame_count {max_spike_frame_count}"))?,
        forbid_back_off,
    };
    validate_policy(&policy)?;
    Ok(policy)
}

/// Evaluates an MCU `/v1/vision/pacing-receipt` artifact against configurable
/// pacing, headroom, latency, and spike policies and emits deterministic JSON +
/// Markdown reports.
#[node(
    id = "gaia.report.mcu-vision-pacing-gate",
    inputs(
        store,
        product,
        vision_pacing,
        require_locked,
        required_active_monitors,
        required_headroom_us,
        max_loop_us,
        max_det_us,
        max_spike_frame_count,
        forbid_back_off,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_vision_pacing_gate(
    store: &str,
    product: &str,
    vision_pacing: Artifact,
    require_locked: bool,
    required_active_monitors: i64,
    required_headroom_us: i64,
    max_loop_us: i64,
    max_det_us: i64,
    max_spike_frame_count: i64,
    forbid_back_off: bool,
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
        resolve_artifact_file(&store, &vision_pacing, "vision_pacing").map_err(fail)?;
    let policy = parse_policy_inputs(
        require_locked,
        required_active_monitors,
        required_headroom_us,
        max_loop_us,
        max_det_us,
        max_spike_frame_count,
        forbid_back_off,
    )
    .map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("vision_pacing", tel_obj.digest)
        .config("product", product)
        .config("require_locked", policy.require_locked.to_string())
        .config(
            "required_active_monitors",
            policy.required_active_monitors.to_string(),
        )
        .config(
            "required_headroom_us",
            policy.required_headroom_us.to_string(),
        )
        .config("max_loop_us", policy.max_loop_us.to_string())
        .config("max_det_us", policy.max_det_us.to_string())
        .config(
            "max_spike_frame_count",
            policy.max_spike_frame_count.to_string(),
        )
        .config("forbid_back_off", policy.forbid_back_off.to_string())
        .config("fail_on_violation", fail_on_violation.to_string())
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new("vision-pacing-gate.json")),
            ("summary", Path::new("vision-pacing-gate.md")),
        ],
        |work| {
            let raw = std::fs::read(&tel_path)
                .map_err(|e| fail(format!("reading vision_pacing artifact: {e}")))?;
            let report = evaluate_mcu_vision_pacing_payload(product, &raw, policy).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "MCU vision pacing receipt gate failed for `{product}`: {}",
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing vision-pacing-gate.json: {e}")))?;
            let md = render_mcu_vision_pacing_markdown(&report);
            std::fs::write(work.dir().join("vision-pacing-gate.json"), json)
                .map_err(|e| fail(format!("writing vision-pacing-gate.json: {e}")))?;
            std::fs::write(work.dir().join("vision-pacing-gate.md"), md)
                .map_err(|e| fail(format!("writing vision-pacing-gate.md: {e}")))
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

/// Offline fail-closed verifier node for `gaia.mcu-vision-pacing-gate`
/// reports; emits a `gaia.mcu-vision-pacing-gate-verify` v1 receipt.
#[node(
    id = "gaia.check.mcu-vision-pacing-gate",
    inputs(
        store,
        report,
        require_locked,
        required_active_monitors,
        required_headroom_us,
        max_loop_us,
        max_det_us,
        max_spike_frame_count,
        forbid_back_off
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_vision_pacing_gate(
    store: &str,
    report: Artifact,
    require_locked: bool,
    required_active_monitors: i64,
    required_headroom_us: i64,
    max_loop_us: i64,
    max_det_us: i64,
    max_spike_frame_count: i64,
    forbid_back_off: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;
    let policy = parse_policy_inputs(
        require_locked,
        required_active_monitors,
        required_headroom_us,
        max_loop_us,
        max_det_us,
        max_spike_frame_count,
        forbid_back_off,
    )
    .map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("report", rep_obj.digest)
        .config("require_locked", policy.require_locked.to_string())
        .config(
            "required_active_monitors",
            policy.required_active_monitors.to_string(),
        )
        .config(
            "required_headroom_us",
            policy.required_headroom_us.to_string(),
        )
        .config("max_loop_us", policy.max_loop_us.to_string())
        .config("max_det_us", policy.max_det_us.to_string())
        .config(
            "max_spike_frame_count",
            policy.max_spike_frame_count.to_string(),
        )
        .config("forbid_back_off", policy.forbid_back_off.to_string())
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new("vision-pacing-gate-verify.json"))],
        |work| {
            let raw = std::fs::read(&rep_path)
                .map_err(|e| fail(format!("reading report artifact: {e}")))?;
            let receipt = verify_mcu_vision_pacing_gate_report(&raw, policy).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&receipt)
                .map_err(|e| fail(format!("serializing vision-pacing-gate-verify.json: {e}")))?;
            std::fs::write(work.dir().join("vision-pacing-gate-verify.json"), json)
                .map_err(|e| fail(format!("writing vision-pacing-gate-verify.json: {e}")))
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

    fn locked_payload() -> serde_json::Value {
        serde_json::json!({
            "endpoint": "/v1/vision/pacing-receipt",
            "overall": "locked",
            "active_mask": 3,
            "current_vts": 1120,
            "current_period_us": 33333,
            "recommended_action": "hold",
            "recommended_vts": 1120,
            "dominant_stage_tag": "detect",
            "worst_spike_stage_tag": "",
            "loop_p99_us": 22500,
            "loop_max_us": 24800,
            "det_p99_us": 6200,
            "det_max_us": 6800,
            "headroom_us": 10833,
            "spike_frame_count": 0
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_vision_pacing_reproducibly() {
        let single_raw = serde_json::to_vec(&locked_payload()).expect("ser");
        let policy = McuVisionPacingPolicy::default();
        let rep = evaluate_mcu_vision_pacing_payload("pacing-demo", &single_raw, policy)
            .expect("eval single");
        assert!(rep.passed);
        assert_eq!(rep.target_count, 1);
        assert_eq!(rep.worst_overall, "locked");
        assert_eq!(rep.worst_action, "hold");
        assert_eq!(rep.floor_active_monitors, 2);
        assert_eq!(rep.floor_headroom_us, 10833);
        assert_eq!(rep.worst_loop_max_us, 24800);
        assert_eq!(rep.worst_det_max_us, 6800);
        assert_eq!(rep.total_spike_frames, 0);

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("ser rep");
        let verified = verify_mcu_vision_pacing_gate_report(&rep_bytes, policy).expect("verify");
        assert!(verified.verified);
        assert_eq!(verified.format, MCU_VISION_PACING_GATE_VERIFY_FORMAT);

        let md = render_mcu_vision_pacing_markdown(&rep);
        assert!(md.contains("MCU Vision Pacing Receipt Gate"));
        assert!(md.contains("10833 us"));
        assert!(!md.contains("min_"));

        // Multi-target `{ "targets": [...] }` and `[...]` array payloads with hex mask + speed_up.
        let mut t_b = locked_payload();
        t_b["target"] = serde_json::json!("cam-b");
        t_b["active_mask"] = serde_json::json!("0x03");
        t_b["recommended_action"] = serde_json::json!("speed_up");
        t_b["recommended_vts"] = serde_json::json!(980);
        let mut t_a = locked_payload();
        t_a["target"] = serde_json::json!("cam-a");

        let wrapped =
            serde_json::to_vec(&serde_json::json!({ "targets": [t_b.clone(), t_a.clone()] }))
                .expect("ser wrapped");
        let rep_w = evaluate_mcu_vision_pacing_payload("pacing-demo", &wrapped, policy)
            .expect("eval wrapped");
        assert!(rep_w.passed);
        assert_eq!(rep_w.target_count, 2);
        assert_eq!(rep_w.targets[0].target, "cam-a");
        assert_eq!(rep_w.targets[1].target, "cam-b");
        assert_eq!(rep_w.worst_action, "speed_up");

        let arr_raw = serde_json::to_vec(&serde_json::json!([t_b, t_a])).expect("ser arr");
        let rep_a =
            evaluate_mcu_vision_pacing_payload("pacing-demo", &arr_raw, policy).expect("eval arr");
        assert_eq!(rep_a.targets, rep_w.targets);
    }

    #[test]
    fn fails_closed_on_invariants_policy_thresholds_tampering_and_min_keys() {
        let policy = McuVisionPacingPolicy::default();

        // 1. current_period_us == 0
        let mut bad_period = locked_payload();
        bad_period["current_period_us"] = serde_json::json!(0);
        bad_period["loop_p99_us"] = serde_json::json!(0);
        bad_period["headroom_us"] = serde_json::json!(0);
        let err = evaluate_mcu_vision_pacing_payload(
            "demo",
            &serde_json::to_vec(&bad_period).expect("s"),
            policy,
        )
        .expect_err("zero period must fail");
        assert!(err.contains("`current_period_us` must be > 0"), "{err}");

        // 2. Non-monotonic loop_p99_us > loop_max_us
        let mut bad_loop = locked_payload();
        bad_loop["loop_p99_us"] = serde_json::json!(25000);
        bad_loop["headroom_us"] = serde_json::json!(8333);
        let err = evaluate_mcu_vision_pacing_payload(
            "demo",
            &serde_json::to_vec(&bad_loop).expect("s"),
            policy,
        )
        .expect_err("non-monotonic loop must fail");
        assert!(err.contains("non-monotonic loop timings"), "{err}");

        // 3. Non-monotonic det_p99_us > det_max_us
        let mut bad_det = locked_payload();
        bad_det["det_p99_us"] = serde_json::json!(7000);
        let err = evaluate_mcu_vision_pacing_payload(
            "demo",
            &serde_json::to_vec(&bad_det).expect("s"),
            policy,
        )
        .expect_err("non-monotonic det must fail");
        assert!(err.contains("non-monotonic det timings"), "{err}");

        // 4. Headroom parity mismatch
        let mut bad_hdrm = locked_payload();
        bad_hdrm["headroom_us"] = serde_json::json!(10000);
        let err = evaluate_mcu_vision_pacing_payload(
            "demo",
            &serde_json::to_vec(&bad_hdrm).expect("s"),
            policy,
        )
        .expect_err("headroom mismatch must fail");
        assert!(
            err.contains("current_period_us(33333) - loop_p99_us(22500)"),
            "{err}"
        );

        // 5. Hold with mismatched recommended_vts
        let mut bad_hold = locked_payload();
        bad_hold["recommended_vts"] = serde_json::json!(1200);
        let err = evaluate_mcu_vision_pacing_payload(
            "demo",
            &serde_json::to_vec(&bad_hold).expect("s"),
            policy,
        )
        .expect_err("hold vts mismatch must fail");
        assert!(err.contains("`recommended_action` is `hold`"), "{err}");

        // 6. Invalid stage tag
        let mut bad_tag = locked_payload();
        bad_tag["dominant_stage_tag"] = serde_json::json!("bad tag!");
        let err = evaluate_mcu_vision_pacing_payload(
            "demo",
            &serde_json::to_vec(&bad_tag).expect("s"),
            policy,
        )
        .expect_err("bad tag must fail");
        assert!(err.contains("invalid `dominant_stage_tag`"), "{err}");

        // 7. Forbidden `min` key
        let mut bad_min = locked_payload();
        bad_min["min_headroom_us"] = serde_json::json!(5000);
        let err = evaluate_mcu_vision_pacing_payload(
            "demo",
            &serde_json::to_vec(&bad_min).expect("s"),
            policy,
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 8. Policy violations
        let mut slip = locked_payload();
        slip["overall"] = serde_json::json!("slipping");
        slip["active_mask"] = serde_json::json!(1);
        slip["recommended_action"] = serde_json::json!("back_off");
        slip["recommended_vts"] = serde_json::json!(1400);
        slip["loop_p99_us"] = serde_json::json!(32000);
        slip["loop_max_us"] = serde_json::json!(36000);
        slip["det_p99_us"] = serde_json::json!(11000);
        slip["det_max_us"] = serde_json::json!(14000);
        slip["headroom_us"] = serde_json::json!(1333);
        slip["spike_frame_count"] = serde_json::json!(3);
        let rep = evaluate_mcu_vision_pacing_payload(
            "demo",
            &serde_json::to_vec(&slip).expect("s"),
            policy,
        )
        .expect("eval slipping");
        assert!(!rep.passed);
        assert!(rep.violations.iter().any(|v| v.contains("slipping")));
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("required_active_monitors"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("required_headroom_us"))
        );
        assert!(rep.violations.iter().any(|v| v.contains("max_loop_us")));
        assert!(rep.violations.iter().any(|v| v.contains("max_det_us")));
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("max_spike_frame_count"))
        );
        assert!(rep.violations.iter().any(|v| v.contains("forbid_back_off")));

        // 9. Tamper detection in verifier
        let good = evaluate_mcu_vision_pacing_payload(
            "demo",
            &serde_json::to_vec(&locked_payload()).expect("s"),
            policy,
        )
        .expect("eval good");
        let mut tampered = serde_json::to_value(&good).expect("val");
        tampered["floor_headroom_us"] = serde_json::json!(9999);
        let err = verify_mcu_vision_pacing_gate_report(
            &serde_json::to_vec(&tampered).expect("s"),
            policy,
        )
        .expect_err("tampered report must fail");
        assert!(err.contains("tamper detected"), "{err}");
    }
}
