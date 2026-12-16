//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU 4-Stage Media Pipeline Receipt Gate
//! (`gaia.report.mcu-media-receipt-gate`) and fail-closed offline verifier
//! (`gaia.check.mcu-media-receipt-gate`).
//!
//! Consumes Daedalus's `#![no_std]` `McuMediaPipelineReceipt` `/v1/media/receipt` snapshot JSON
//! (`write_media_pipeline_receipt_json`, Daedalus commit `438dd805`) verbatim — either as a
//! single media receipt object, a `{ "targets": [...] }` fleet object, or a JSON array of
//! media receipt snapshots — and enforces:
//!
//! - Configurable policy thresholds (strictly zero `min_` knob names):
//!   - `required_media_score_permille`: floor on `media_score_permille` (`0..=1000`, `0` disables),
//!   - `required_active_stages`: floor on `active_stage_mask.count_ones()` (`0..=4`, `0` disables),
//!   - `max_degraded_count`: ceiling on per-target `degraded_count` (`0..=4`),
//!   - `require_zero_critical_count`: when `true`, any `critical_count > 0` or `overall == "critical"` fails,
//!   - `max_worst_total_max_us`: ceiling on `worst_total_max_us` (`0` disables),
//!   - `max_total_crc_errors`: ceiling on per-target `total_crc_errors`,
//!   - `max_total_underruns`: ceiling on per-target `total_underruns`.
//! - Structural & parity invariants:
//!   - `active_stage_mask <= 0x0F`,
//!   - `nominal_count + degraded_count + critical_count == active_stage_mask.count_ones()`,
//!   - Per-stage `present` bits match `active_stage_mask` (`vision=0x01`, `camera=0x02`,
//!     `relay=0x04`, `display=0x08`); absent stages must have `verdict == "nominal"` and `detail == 0`,
//!   - Stage verdict tallies match `nominal_count`, `degraded_count`, `critical_count`,
//!   - `overall` and `worst_stage` match the deterministic worst present stage (or `"none"` when nominal),
//!   - `media_score_permille <= 1000` (and `== 1000` when all active stages are nominal),
//!   - `worst_total_max_us` dominates present `vision.detail` and `display.detail` maxima.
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

const REPORT_NAME: &str = "gaia.report.mcu-media-receipt-gate";
const CHECK_NAME: &str = "gaia.check.mcu-media-receipt-gate";
const RECIPE_VERSION: u32 = 1;

pub const MCU_MEDIA_RECEIPT_GATE_FORMAT: &str = "gaia.mcu-media-receipt-gate";
pub const MCU_MEDIA_RECEIPT_GATE_VERIFY_FORMAT: &str = "gaia.mcu-media-receipt-gate-verify";
pub const MCU_MEDIA_RECEIPT_GATE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-media-receipt-gate.json";
const SUMMARY_FILE: &str = "mcu-media-receipt-gate.md";
const VERIFY_FILE: &str = "mcu-media-receipt-gate-verify.json";

const STAGE_DEFS: [(&str, u8); 4] = [
    ("vision", 0x01),
    ("camera", 0x02),
    ("relay", 0x04),
    ("display", 0x08),
];

/// Policy thresholds enforced by `gaia.report.mcu-media-receipt-gate` and
/// re-verified by `gaia.check.mcu-media-receipt-gate`. Strictly omits any `min_*` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuMediaReceiptPolicy {
    pub required_media_score_permille: u16,
    pub required_active_stages: u8,
    pub max_degraded_count: u8,
    pub require_zero_critical_count: bool,
    pub max_worst_total_max_us: u64,
    pub max_total_crc_errors: u64,
    pub max_total_underruns: u64,
}

impl Default for McuMediaReceiptPolicy {
    fn default() -> Self {
        Self {
            required_media_score_permille: 900,
            required_active_stages: 4,
            max_degraded_count: 0,
            require_zero_critical_count: true,
            max_worst_total_max_us: 20_000,
            max_total_crc_errors: 0,
            max_total_underruns: 0,
        }
    }
}

/// Per-stage entry from `/v1/media/receipt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaStageEntryReport {
    pub present: bool,
    pub verdict: String,
    pub detail: u32,
}

/// Canonical 4-stage map from `/v1/media/receipt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaStagesReport {
    pub vision: MediaStageEntryReport,
    pub camera: MediaStageEntryReport,
    pub relay: MediaStageEntryReport,
    pub display: MediaStageEntryReport,
}

/// Per-target evaluated 4-stage media pipeline receipt record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuMediaReceiptTargetReport {
    pub label: String,
    pub overall: String,
    pub worst_stage: String,
    pub active_stage_mask: u8,
    pub active_stages: u8,
    pub nominal_count: u8,
    pub degraded_count: u8,
    pub critical_count: u8,
    pub media_score_permille: u16,
    pub worst_total_max_us: u32,
    pub total_crc_errors: u32,
    pub total_underruns: u32,
    pub stages: MediaStagesReport,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Emitted `gaia.mcu-media-receipt-gate` v1 JSON report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuMediaReceiptGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub telemetry_sha256: String,
    pub policy: McuMediaReceiptPolicy,
    pub passed: bool,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_overall: String,
    pub worst_stage: String,
    pub floor_media_score_permille: u16,
    pub floor_active_stages: u8,
    pub common_active_stage_mask: u8,
    pub total_nominal_count: u64,
    pub total_degraded_count: u64,
    pub total_critical_count: u64,
    pub worst_degraded_count: u8,
    pub worst_critical_count: u8,
    pub worst_total_max_us: u32,
    pub total_crc_errors: u64,
    pub worst_crc_errors: u32,
    pub total_underruns: u64,
    pub worst_underruns: u32,
    pub targets: Vec<McuMediaReceiptTargetReport>,
    pub violations: Vec<String>,
}

/// Emitted `gaia.mcu-media-receipt-gate-verify` v1 receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuMediaReceiptGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub product: String,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub policy: McuMediaReceiptPolicy,
    pub target_count: usize,
    pub passing_targets: usize,
    pub failing_targets: usize,
    pub worst_overall: String,
    pub worst_stage: String,
    pub floor_media_score_permille: u16,
    pub floor_active_stages: u8,
    pub common_active_stage_mask: u8,
    pub total_nominal_count: u64,
    pub total_degraded_count: u64,
    pub total_critical_count: u64,
    pub worst_degraded_count: u8,
    pub worst_critical_count: u8,
    pub worst_total_max_us: u32,
    pub total_crc_errors: u64,
    pub worst_crc_errors: u32,
    pub total_underruns: u64,
    pub worst_underruns: u32,
    pub violations: Vec<String>,
}

/// Recursively rejects any JSON object key equal to `min`, prefixed with `min_`, or suffixed with
/// `_min` (case-insensitive).
pub fn reject_media_receipt_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                    return Err(format!(
                        "forbidden `min` metric key `{loc}` (use AVG/P50/P90/P99/MAX or floor_* keys only)"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_media_receipt_forbidden_min_keys(v, &child)?;
            }
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let child = format!("{path}[{i}]");
                reject_media_receipt_forbidden_min_keys(item, &child)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn verdict_rank(v: &str) -> Option<u8> {
    match v {
        "nominal" => Some(0),
        "degraded" => Some(1),
        "critical" => Some(2),
        _ => None,
    }
}

fn worse_verdict<'a>(a: &'a str, b: &'a str) -> &'a str {
    let ra = verdict_rank(a).unwrap_or(2);
    let rb = verdict_rank(b).unwrap_or(2);
    if rb > ra { b } else { a }
}

fn is_valid_worst_stage(s: &str) -> bool {
    matches!(s, "none" | "vision" | "camera" | "relay" | "display")
}

fn parse_policy(
    required_media_score_permille: u64,
    required_active_stages: u64,
    max_degraded_count: u64,
    require_zero_critical_count: bool,
    max_worst_total_max_us: u64,
    max_total_crc_errors: u64,
    max_total_underruns: u64,
) -> Result<McuMediaReceiptPolicy, String> {
    if required_media_score_permille > 1_000 {
        return Err(format!(
            "`required_media_score_permille` {required_media_score_permille} exceeds 1000"
        ));
    }
    if required_active_stages > 4 {
        return Err(format!(
            "`required_active_stages` {required_active_stages} exceeds 4"
        ));
    }
    if max_degraded_count > 4 {
        return Err(format!(
            "`max_degraded_count` {max_degraded_count} exceeds 4"
        ));
    }
    Ok(McuMediaReceiptPolicy {
        required_media_score_permille: required_media_score_permille as u16,
        required_active_stages: required_active_stages as u8,
        max_degraded_count: max_degraded_count as u8,
        require_zero_critical_count,
        max_worst_total_max_us,
        max_total_crc_errors,
        max_total_underruns,
    })
}

fn validate_policy(policy: &McuMediaReceiptPolicy) -> Result<(), String> {
    if policy.required_media_score_permille > 1_000 {
        return Err(format!(
            "policy `required_media_score_permille` {} exceeds 1000",
            policy.required_media_score_permille
        ));
    }
    if policy.required_active_stages > 4 {
        return Err(format!(
            "policy `required_active_stages` {} exceeds 4",
            policy.required_active_stages
        ));
    }
    if policy.max_degraded_count > 4 {
        return Err(format!(
            "policy `max_degraded_count` {} exceeds 4",
            policy.max_degraded_count
        ));
    }
    Ok(())
}

fn req_u64(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    map.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-u64 `{key}`"))
}

fn req_u32(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u32, String> {
    let v = req_u64(map, key, ctx)?;
    u32::try_from(v).map_err(|_| format!("{ctx}: `{key}` value {v} exceeds u32::MAX"))
}

fn req_u16(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u16, String> {
    let v = req_u64(map, key, ctx)?;
    u16::try_from(v).map_err(|_| format!("{ctx}: `{key}` value {v} exceeds u16::MAX"))
}

fn req_u8(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u8, String> {
    let v = req_u64(map, key, ctx)?;
    u8::try_from(v).map_err(|_| format!("{ctx}: `{key}` value {v} exceeds u8::MAX"))
}

fn req_bool(map: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<bool, String> {
    map.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{ctx}: missing or non-bool `{key}`"))
}

fn req_str<'a>(
    map: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a str, String> {
    map.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}: missing or non-string `{key}`"))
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

fn parse_stage_entry(
    stages_map: &serde_json::Map<String, Value>,
    stage_name: &str,
    label: &str,
) -> Result<MediaStageEntryReport, String> {
    let ctx = format!("target `{label}`.stages.{stage_name}");
    let obj = req_obj(stages_map, stage_name, &format!("target `{label}`.stages"))?;
    let present = req_bool(obj, "present", &ctx)?;
    let verdict = req_str(obj, "verdict", &ctx)?;
    if verdict_rank(verdict).is_none() {
        return Err(format!(
            "{ctx}: invalid `verdict` `{verdict}` (expected nominal|degraded|critical)"
        ));
    }
    let detail = req_u32(obj, "detail", &ctx)?;
    Ok(MediaStageEntryReport {
        present,
        verdict: verdict.to_string(),
        detail,
    })
}

fn validate_target_invariants(t: &McuMediaReceiptTargetReport) -> Result<(), String> {
    let ctx = format!("target `{}`", t.label);
    if t.label.trim().is_empty() {
        return Err("target label must be non-empty".into());
    }
    if verdict_rank(&t.overall).is_none() {
        return Err(format!(
            "{ctx}: invalid `overall` `{}` (expected nominal|degraded|critical)",
            t.overall
        ));
    }
    if !is_valid_worst_stage(&t.worst_stage) {
        return Err(format!(
            "{ctx}: invalid `worst_stage` `{}` (expected none|vision|camera|relay|display)",
            t.worst_stage
        ));
    }
    if t.active_stage_mask > 0x0F {
        return Err(format!(
            "{ctx}: `active_stage_mask` 0x{:02x} exceeds 0x0F",
            t.active_stage_mask
        ));
    }
    let expected_active = t.active_stage_mask.count_ones() as u8;
    if t.active_stages != expected_active {
        return Err(format!(
            "{ctx}: `active_stages` ({}) != active_stage_mask.count_ones() ({expected_active})",
            t.active_stages
        ));
    }
    if t.media_score_permille > 1_000 {
        return Err(format!(
            "{ctx}: `media_score_permille` ({}) exceeds 1000",
            t.media_score_permille
        ));
    }

    let entries: [(&str, u8, &MediaStageEntryReport); 4] = [
        (STAGE_DEFS[0].0, STAGE_DEFS[0].1, &t.stages.vision),
        (STAGE_DEFS[1].0, STAGE_DEFS[1].1, &t.stages.camera),
        (STAGE_DEFS[2].0, STAGE_DEFS[2].1, &t.stages.relay),
        (STAGE_DEFS[3].0, STAGE_DEFS[3].1, &t.stages.display),
    ];

    let mut nom = 0u8;
    let mut deg = 0u8;
    let mut crit = 0u8;

    for (name, bit, entry) in entries {
        if verdict_rank(&entry.verdict).is_none() {
            return Err(format!(
                "{ctx}: stage `{name}` has invalid verdict `{}`",
                entry.verdict
            ));
        }
        let bit_set = (t.active_stage_mask & bit) != 0;
        if bit_set != entry.present {
            return Err(format!(
                "{ctx}: stage `{name}` present={} disagrees with active_stage_mask 0x{:02x}",
                entry.present, t.active_stage_mask
            ));
        }
        if !entry.present {
            if entry.verdict != "nominal" || entry.detail != 0 {
                return Err(format!(
                    "{ctx}: absent stage `{name}` must have verdict=`nominal` and detail=0 (got `{}` / {})",
                    entry.verdict, entry.detail
                ));
            }
            continue;
        }
        match entry.verdict.as_str() {
            "nominal" => nom += 1,
            "degraded" => deg += 1,
            "critical" => crit += 1,
            _ => {}
        }
    }

    let count_sum =
        u16::from(t.nominal_count) + u16::from(t.degraded_count) + u16::from(t.critical_count);
    if count_sum != u16::from(expected_active) {
        return Err(format!(
            "{ctx}: nominal_count ({}) + degraded_count ({}) + critical_count ({}) != active_stage_mask.count_ones() ({expected_active})",
            t.nominal_count, t.degraded_count, t.critical_count
        ));
    }
    if t.nominal_count != nom || t.degraded_count != deg || t.critical_count != crit {
        return Err(format!(
            "{ctx}: stage verdict tallies (N={nom}, D={deg}, C={crit}) disagree with top-level counts (N={}, D={}, C={})",
            t.nominal_count, t.degraded_count, t.critical_count
        ));
    }

    let expected_overall = if crit > 0 {
        "critical"
    } else if deg > 0 {
        "degraded"
    } else {
        "nominal"
    };
    if t.overall != expected_overall {
        return Err(format!(
            "{ctx}: `overall` `{}` disagrees with derived verdict `{expected_overall}`",
            t.overall
        ));
    }

    let expected_worst_stage = if expected_overall == "nominal" {
        "none"
    } else {
        entries
            .iter()
            .find(|(_, _, e)| e.present && e.verdict == expected_overall)
            .map(|(name, _, _)| *name)
            .unwrap_or("none")
    };
    if t.worst_stage != expected_worst_stage {
        return Err(format!(
            "{ctx}: `worst_stage` `{}` disagrees with derived `{expected_worst_stage}`",
            t.worst_stage
        ));
    }

    if deg == 0 && crit == 0 && t.media_score_permille != 1_000 {
        return Err(format!(
            "{ctx}: all active stages are nominal yet `media_score_permille` is {} (expected 1000)",
            t.media_score_permille
        ));
    }
    if t.active_stage_mask == 0
        && (t.worst_total_max_us != 0 || t.total_crc_errors != 0 || t.total_underruns != 0)
    {
        return Err(format!(
            "{ctx}: active_stage_mask is 0x00 yet aggregate metrics are non-zero (worst_total_max_us={}, total_crc_errors={}, total_underruns={})",
            t.worst_total_max_us, t.total_crc_errors, t.total_underruns
        ));
    }
    if t.stages.vision.present && t.worst_total_max_us < t.stages.vision.detail {
        return Err(format!(
            "{ctx}: `worst_total_max_us` ({}) < present `stages.vision.detail` ({})",
            t.worst_total_max_us, t.stages.vision.detail
        ));
    }
    if t.stages.display.present && t.worst_total_max_us < t.stages.display.detail {
        return Err(format!(
            "{ctx}: `worst_total_max_us` ({}) < present `stages.display.detail` ({})",
            t.worst_total_max_us, t.stages.display.detail
        ));
    }

    Ok(())
}

fn evaluate_target_policy(
    t: &McuMediaReceiptTargetReport,
    policy: &McuMediaReceiptPolicy,
) -> Vec<String> {
    let mut violations = Vec::new();
    if policy.required_media_score_permille > 0
        && t.media_score_permille < policy.required_media_score_permille
    {
        violations.push(format!(
            "{}: media_score_permille {} < required_media_score_permille {}",
            t.label, t.media_score_permille, policy.required_media_score_permille
        ));
    }
    if policy.required_active_stages > 0 && t.active_stages < policy.required_active_stages {
        violations.push(format!(
            "{}: active_stages {} (mask 0x{:02x}) < required_active_stages {}",
            t.label, t.active_stages, t.active_stage_mask, policy.required_active_stages
        ));
    }
    if t.degraded_count > policy.max_degraded_count {
        violations.push(format!(
            "{}: degraded_count {} > max_degraded_count {}",
            t.label, t.degraded_count, policy.max_degraded_count
        ));
    }
    if policy.require_zero_critical_count && (t.critical_count > 0 || t.overall == "critical") {
        violations.push(format!(
            "{}: critical_count {} / overall `{}` violates require_zero_critical_count",
            t.label, t.critical_count, t.overall
        ));
    }
    if policy.max_worst_total_max_us > 0
        && u64::from(t.worst_total_max_us) > policy.max_worst_total_max_us
    {
        violations.push(format!(
            "{}: worst_total_max_us {} > max_worst_total_max_us {}",
            t.label, t.worst_total_max_us, policy.max_worst_total_max_us
        ));
    }
    if u64::from(t.total_crc_errors) > policy.max_total_crc_errors {
        violations.push(format!(
            "{}: total_crc_errors {} > max_total_crc_errors {}",
            t.label, t.total_crc_errors, policy.max_total_crc_errors
        ));
    }
    if u64::from(t.total_underruns) > policy.max_total_underruns {
        violations.push(format!(
            "{}: total_underruns {} > max_total_underruns {}",
            t.label, t.total_underruns, policy.max_total_underruns
        ));
    }
    violations
}

fn parse_target_snapshot(
    label: String,
    obj: &serde_json::Map<String, Value>,
    policy: &McuMediaReceiptPolicy,
) -> Result<McuMediaReceiptTargetReport, String> {
    let ctx = format!("target `{label}`");
    let overall = req_str(obj, "overall", &ctx)?.to_string();
    let worst_stage = req_str(obj, "worst_stage", &ctx)?.to_string();
    let active_stage_mask = req_u8(obj, "active_stage_mask", &ctx)?;
    let nominal_count = req_u8(obj, "nominal_count", &ctx)?;
    let degraded_count = req_u8(obj, "degraded_count", &ctx)?;
    let critical_count = req_u8(obj, "critical_count", &ctx)?;
    let media_score_permille = req_u16(obj, "media_score_permille", &ctx)?;
    let worst_total_max_us = req_u32(obj, "worst_total_max_us", &ctx)?;
    let total_crc_errors = req_u32(obj, "total_crc_errors", &ctx)?;
    let total_underruns = req_u32(obj, "total_underruns", &ctx)?;
    let stages_obj = req_obj(obj, "stages", &ctx)?;
    let stages = MediaStagesReport {
        vision: parse_stage_entry(stages_obj, "vision", &label)?,
        camera: parse_stage_entry(stages_obj, "camera", &label)?,
        relay: parse_stage_entry(stages_obj, "relay", &label)?,
        display: parse_stage_entry(stages_obj, "display", &label)?,
    };

    let mut target = McuMediaReceiptTargetReport {
        label,
        overall,
        worst_stage,
        active_stage_mask,
        active_stages: active_stage_mask.count_ones() as u8,
        nominal_count,
        degraded_count,
        critical_count,
        media_score_permille,
        worst_total_max_us,
        total_crc_errors,
        total_underruns,
        stages,
        passed: false,
        violations: Vec::new(),
    };

    validate_target_invariants(&target)?;
    let violations = evaluate_target_policy(&target, policy);
    target.passed = violations.is_empty();
    target.violations = violations;
    Ok(target)
}

type TargetObjectEntry<'a> = (String, &'a serde_json::Map<String, Value>);

fn extract_target_objects<'a>(
    root: &'a Value,
    default_label: &str,
) -> Result<Vec<TargetObjectEntry<'a>>, String> {
    match root {
        Value::Object(map) => {
            if let Some(targets_val) = map.get("targets") {
                let arr = targets_val
                    .as_array()
                    .ok_or_else(|| "`targets` must be a JSON array".to_string())?;
                if arr.is_empty() {
                    return Err("`targets` array must contain at least one target".to_string());
                }
                let mut out = Vec::with_capacity(arr.len());
                for (i, item) in arr.iter().enumerate() {
                    let obj = item
                        .as_object()
                        .ok_or_else(|| format!("targets[{i}] must be a JSON object"))?;
                    let label = obj
                        .get("label")
                        .or_else(|| obj.get("target"))
                        .or_else(|| obj.get("name"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("target-{i}"));
                    out.push((label, obj));
                }
                Ok(out)
            } else {
                let label = map
                    .get("label")
                    .or_else(|| map.get("target"))
                    .or_else(|| map.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(default_label)
                    .to_string();
                Ok(vec![(label, map)])
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                return Err("media receipt array must contain at least one target".to_string());
            }
            let mut out = Vec::with_capacity(arr.len());
            for (i, item) in arr.iter().enumerate() {
                let obj = item
                    .as_object()
                    .ok_or_else(|| format!("entry[{i}] must be a JSON object"))?;
                let label = obj
                    .get("label")
                    .or_else(|| obj.get("target"))
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("target-{i}"));
                out.push((label, obj));
            }
            Ok(out)
        }
        _ => Err("media receipt telemetry must be a JSON object or array".to_string()),
    }
}

/// Evaluates raw `/v1/media/receipt` telemetry JSON bytes into a canonical
/// [`McuMediaReceiptGateReport`].
pub fn evaluate_mcu_media_receipt_payload(
    raw: &[u8],
    product: &str,
    policy: &McuMediaReceiptPolicy,
) -> Result<McuMediaReceiptGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".to_string());
    }
    validate_policy(policy)?;

    let telemetry_sha256 = Digest::of_bytes(raw).hex();
    let root: Value =
        serde_json::from_slice(raw).map_err(|e| format!("parsing media receipt JSON: {e}"))?;
    reject_media_receipt_forbidden_min_keys(&root, "")?;

    let raw_targets = extract_target_objects(&root, product)?;
    let mut by_label: BTreeMap<String, McuMediaReceiptTargetReport> = BTreeMap::new();
    for (label, obj) in raw_targets {
        if by_label.contains_key(&label) {
            return Err(format!("duplicate media receipt target label `{label}`"));
        }
        let target = parse_target_snapshot(label.clone(), obj, policy)?;
        by_label.insert(label, target);
    }

    let targets: Vec<McuMediaReceiptTargetReport> = by_label.into_values().collect();
    let target_count = targets.len();
    let mut passing_targets = 0usize;
    let mut failing_targets = 0usize;
    let mut worst_overall = "nominal";
    let mut floor_media_score_permille = u16::MAX;
    let mut floor_active_stages = u8::MAX;
    let mut common_active_stage_mask = 0x0Fu8;
    let mut total_nominal_count = 0u64;
    let mut total_degraded_count = 0u64;
    let mut total_critical_count = 0u64;
    let mut worst_degraded_count = 0u8;
    let mut worst_critical_count = 0u8;
    let mut worst_total_max_us = 0u32;
    let mut total_crc_errors = 0u64;
    let mut worst_crc_errors = 0u32;
    let mut total_underruns = 0u64;
    let mut worst_underruns = 0u32;
    let mut violations = Vec::new();

    for t in &targets {
        if t.passed {
            passing_targets += 1;
        } else {
            failing_targets += 1;
            violations.extend(t.violations.iter().cloned());
        }
        worst_overall = worse_verdict(worst_overall, &t.overall);
        floor_media_score_permille = floor_media_score_permille.min(t.media_score_permille);
        floor_active_stages = floor_active_stages.min(t.active_stages);
        common_active_stage_mask &= t.active_stage_mask;
        total_nominal_count = total_nominal_count.saturating_add(u64::from(t.nominal_count));
        total_degraded_count = total_degraded_count.saturating_add(u64::from(t.degraded_count));
        total_critical_count = total_critical_count.saturating_add(u64::from(t.critical_count));
        worst_degraded_count = worst_degraded_count.max(t.degraded_count);
        worst_critical_count = worst_critical_count.max(t.critical_count);
        worst_total_max_us = worst_total_max_us.max(t.worst_total_max_us);
        total_crc_errors = total_crc_errors.saturating_add(u64::from(t.total_crc_errors));
        worst_crc_errors = worst_crc_errors.max(t.total_crc_errors);
        total_underruns = total_underruns.saturating_add(u64::from(t.total_underruns));
        worst_underruns = worst_underruns.max(t.total_underruns);
    }
    if target_count == 0 {
        floor_media_score_permille = 0;
        floor_active_stages = 0;
        common_active_stage_mask = 0;
    }

    let worst_stage = if worst_overall == "nominal" {
        "none".to_string()
    } else {
        targets
            .iter()
            .find(|t| t.overall == worst_overall)
            .map(|t| t.worst_stage.clone())
            .unwrap_or_else(|| "none".to_string())
    };

    let report = McuMediaReceiptGateReport {
        format: MCU_MEDIA_RECEIPT_GATE_FORMAT.to_string(),
        version: MCU_MEDIA_RECEIPT_GATE_VERSION,
        product: product.to_string(),
        telemetry_sha256,
        policy: *policy,
        passed: failing_targets == 0,
        target_count,
        passing_targets,
        failing_targets,
        worst_overall: worst_overall.to_string(),
        worst_stage,
        floor_media_score_permille,
        floor_active_stages,
        common_active_stage_mask,
        total_nominal_count,
        total_degraded_count,
        total_critical_count,
        worst_degraded_count,
        worst_critical_count,
        worst_total_max_us,
        total_crc_errors,
        worst_crc_errors,
        total_underruns,
        worst_underruns,
        targets,
        violations,
    };

    let val = serde_json::to_value(&report)
        .map_err(|e| format!("serializing media receipt gate report: {e}"))?;
    reject_media_receipt_forbidden_min_keys(&val, "")?;

    Ok(report)
}

/// Fail-closed verifier for a `gaia.mcu-media-receipt-gate` JSON report.
pub fn verify_mcu_media_receipt_gate_report(
    raw: &[u8],
    policy: &McuMediaReceiptPolicy,
) -> Result<McuMediaReceiptGateVerifyReceipt, String> {
    validate_policy(policy)?;
    let report_sha256 = Digest::of_bytes(raw).hex();
    let val: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing media receipt gate report JSON: {e}"))?;
    reject_media_receipt_forbidden_min_keys(&val, "")?;

    let report: McuMediaReceiptGateReport = serde_json::from_value(val)
        .map_err(|e| format!("deserializing media receipt gate report: {e}"))?;

    if report.format != MCU_MEDIA_RECEIPT_GATE_FORMAT {
        return Err(format!(
            "unexpected format `{}` (expected `{MCU_MEDIA_RECEIPT_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_MEDIA_RECEIPT_GATE_VERSION {
        return Err(format!(
            "unexpected version {} (expected {MCU_MEDIA_RECEIPT_GATE_VERSION})",
            report.version
        ));
    }
    if report.product.trim().is_empty() {
        return Err("media receipt gate report has empty `product`".to_string());
    }
    if report.telemetry_sha256.len() != 64
        || !report
            .telemetry_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("media receipt gate report has invalid `telemetry_sha256`".to_string());
    }
    validate_policy(&report.policy)?;
    if report.targets.is_empty() {
        return Err("media receipt gate report has no targets".to_string());
    }
    if report.target_count != report.targets.len() {
        return Err(format!(
            "target_count ({}) != targets.len() ({})",
            report.target_count,
            report.targets.len()
        ));
    }

    let mut prev_label: Option<&str> = None;
    let mut embedded_passing = 0usize;
    let mut embedded_failing = 0usize;
    let mut embedded_violations = Vec::new();
    let mut verify_passing = 0usize;
    let mut verify_failing = 0usize;
    let mut verify_violations = Vec::new();
    let mut worst_overall = "nominal";
    let mut floor_media_score_permille = u16::MAX;
    let mut floor_active_stages = u8::MAX;
    let mut common_active_stage_mask = 0x0Fu8;
    let mut total_nominal_count = 0u64;
    let mut total_degraded_count = 0u64;
    let mut total_critical_count = 0u64;
    let mut worst_degraded_count = 0u8;
    let mut worst_critical_count = 0u8;
    let mut worst_total_max_us = 0u32;
    let mut total_crc_errors = 0u64;
    let mut worst_crc_errors = 0u32;
    let mut total_underruns = 0u64;
    let mut worst_underruns = 0u32;

    for t in &report.targets {
        if let Some(prev) = prev_label
            && prev >= t.label.as_str()
        {
            return Err(format!(
                "targets are not strictly sorted by label (`{prev}` >= `{}`)",
                t.label
            ));
        }
        prev_label = Some(t.label.as_str());

        validate_target_invariants(t)?;

        let recomputed_embedded = evaluate_target_policy(t, &report.policy);
        let embedded_ok = recomputed_embedded.is_empty();
        if t.passed != embedded_ok || t.violations != recomputed_embedded {
            return Err(format!(
                "target `{}` pass/violations tampered relative to embedded policy",
                t.label
            ));
        }
        if embedded_ok {
            embedded_passing += 1;
        } else {
            embedded_failing += 1;
            embedded_violations.extend(recomputed_embedded);
        }

        let recomputed_verify = evaluate_target_policy(t, policy);
        if recomputed_verify.is_empty() {
            verify_passing += 1;
        } else {
            verify_failing += 1;
            verify_violations.extend(recomputed_verify);
        }

        worst_overall = worse_verdict(worst_overall, &t.overall);
        floor_media_score_permille = floor_media_score_permille.min(t.media_score_permille);
        floor_active_stages = floor_active_stages.min(t.active_stages);
        common_active_stage_mask &= t.active_stage_mask;
        total_nominal_count = total_nominal_count.saturating_add(u64::from(t.nominal_count));
        total_degraded_count = total_degraded_count.saturating_add(u64::from(t.degraded_count));
        total_critical_count = total_critical_count.saturating_add(u64::from(t.critical_count));
        worst_degraded_count = worst_degraded_count.max(t.degraded_count);
        worst_critical_count = worst_critical_count.max(t.critical_count);
        worst_total_max_us = worst_total_max_us.max(t.worst_total_max_us);
        total_crc_errors = total_crc_errors.saturating_add(u64::from(t.total_crc_errors));
        worst_crc_errors = worst_crc_errors.max(t.total_crc_errors);
        total_underruns = total_underruns.saturating_add(u64::from(t.total_underruns));
        worst_underruns = worst_underruns.max(t.total_underruns);
    }

    let expected_worst_stage = if worst_overall == "nominal" {
        "none"
    } else {
        report
            .targets
            .iter()
            .find(|t| t.overall == worst_overall)
            .map(|t| t.worst_stage.as_str())
            .unwrap_or("none")
    };

    if report.passing_targets != embedded_passing
        || report.failing_targets != embedded_failing
        || report.passed != (embedded_failing == 0 && embedded_violations.is_empty())
        || report.violations != embedded_violations
    {
        return Err("report pass/fail counts or violations tampered".to_string());
    }
    if report.worst_overall != worst_overall
        || report.worst_stage != expected_worst_stage
        || report.floor_media_score_permille != floor_media_score_permille
        || report.floor_active_stages != floor_active_stages
        || report.common_active_stage_mask != common_active_stage_mask
        || report.total_nominal_count != total_nominal_count
        || report.total_degraded_count != total_degraded_count
        || report.total_critical_count != total_critical_count
        || report.worst_degraded_count != worst_degraded_count
        || report.worst_critical_count != worst_critical_count
        || report.worst_total_max_us != worst_total_max_us
        || report.total_crc_errors != total_crc_errors
        || report.worst_crc_errors != worst_crc_errors
        || report.total_underruns != total_underruns
        || report.worst_underruns != worst_underruns
    {
        return Err("report rollup aggregates do not match target rows".to_string());
    }

    if !report.passed {
        return Err(format!(
            "media receipt gate report failed under embedded policy: {}",
            report.violations.join("; ")
        ));
    }
    if verify_failing > 0 || !verify_violations.is_empty() {
        return Err(format!(
            "media receipt gate verification failed under verifier policy: {}",
            verify_violations.join("; ")
        ));
    }

    let receipt = McuMediaReceiptGateVerifyReceipt {
        format: MCU_MEDIA_RECEIPT_GATE_VERIFY_FORMAT.to_string(),
        version: MCU_MEDIA_RECEIPT_GATE_VERSION,
        verified: true,
        product: report.product,
        report_sha256,
        telemetry_sha256: report.telemetry_sha256,
        policy: *policy,
        target_count: report.target_count,
        passing_targets: verify_passing,
        failing_targets: verify_failing,
        worst_overall: worst_overall.to_string(),
        worst_stage: expected_worst_stage.to_string(),
        floor_media_score_permille,
        floor_active_stages,
        common_active_stage_mask,
        total_nominal_count,
        total_degraded_count,
        total_critical_count,
        worst_degraded_count,
        worst_critical_count,
        worst_total_max_us,
        total_crc_errors,
        worst_crc_errors,
        total_underruns,
        worst_underruns,
        violations: verify_violations,
    };

    let receipt_val = serde_json::to_value(&receipt)
        .map_err(|e| format!("serializing media receipt verify receipt: {e}"))?;
    reject_media_receipt_forbidden_min_keys(&receipt_val, "")?;

    Ok(receipt)
}

fn fmt_permille(pm: u16) -> String {
    format!("{}.{}%", pm / 10, pm % 10)
}

fn stage_code(entry: &MediaStageEntryReport) -> &'static str {
    if !entry.present {
        "-"
    } else {
        match entry.verdict.as_str() {
            "nominal" => "N",
            "degraded" => "D",
            "critical" => "C",
            _ => "?",
        }
    }
}

/// Renders deterministic Markdown summary for `mcu-media-receipt-gate.md`.
pub fn render_mcu_media_receipt_markdown(report: &McuMediaReceiptGateReport) -> String {
    let mut md = String::new();
    let status = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        md,
        "# MCU 4-Stage Media Pipeline Receipt Gate — `{}` ({status})\n",
        report.product
    );
    let _ = writeln!(
        md,
        "- **Targets**: {} ({} pass, {} fail)",
        report.target_count, report.passing_targets, report.failing_targets
    );
    let _ = writeln!(
        md,
        "- **Worst Overall**: `{}` (worst stage: `{}`)",
        report.worst_overall, report.worst_stage
    );
    let _ = writeln!(
        md,
        "- **Floor Media Score**: {} (required {})",
        fmt_permille(report.floor_media_score_permille),
        fmt_permille(report.policy.required_media_score_permille)
    );
    let _ = writeln!(
        md,
        "- **Active Stages**: floor {}/4, common mask `0x{:02x}` (required {})",
        report.floor_active_stages,
        report.common_active_stage_mask,
        report.policy.required_active_stages
    );
    let _ = writeln!(
        md,
        "- **Stage Counts**: {} nominal / {} degraded (max {}) / {} critical (`require_zero_critical_count={}`)",
        report.total_nominal_count,
        report.total_degraded_count,
        report.policy.max_degraded_count,
        report.total_critical_count,
        report.policy.require_zero_critical_count
    );
    let _ = writeln!(
        md,
        "- **Worst MAX / Faults**: worst_total_max {} us (max {} us), CRC errs {} (max {}), underruns {} (max {})\n",
        report.worst_total_max_us,
        report.policy.max_worst_total_max_us,
        report.total_crc_errors,
        report.policy.max_total_crc_errors,
        report.total_underruns,
        report.policy.max_total_underruns
    );

    let _ = writeln!(
        md,
        "| Target | Overall | Worst Stage | Mask (Active) | Score | N/D/C | Worst MAX (us) | CRC | Underruns | Stages (V/C/R/D) | Status |"
    );
    let _ = writeln!(
        md,
        "|--------|---------|-------------|---------------|------:|------:|---------------:|----:|----------:|------------------|--------|"
    );
    for t in &report.targets {
        let row_status = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            md,
            "| `{}` | `{}` | `{}` | `0x{:02x}` ({}/4) | {} | {}/{}/{} | {} | {} | {} | {}/{}/{}/{} | {} |",
            t.label,
            t.overall,
            t.worst_stage,
            t.active_stage_mask,
            t.active_stages,
            fmt_permille(t.media_score_permille),
            t.nominal_count,
            t.degraded_count,
            t.critical_count,
            t.worst_total_max_us,
            t.total_crc_errors,
            t.total_underruns,
            stage_code(&t.stages.vision),
            stage_code(&t.stages.camera),
            stage_code(&t.stages.relay),
            stage_code(&t.stages.display),
            row_status,
        );
    }

    if !report.violations.is_empty() {
        let _ = writeln!(md, "\n## Violations\n");
        for v in &report.violations {
            let _ = writeln!(md, "- {v}");
        }
    }

    md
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

/// Evaluates Daedalus `/v1/media/receipt` telemetry against policy thresholds and emits
/// `mcu-media-receipt-gate.json` + `mcu-media-receipt-gate.md`.
#[node(
    id = "gaia.report.mcu-media-receipt-gate",
    inputs(
        store,
        telemetry,
        product,
        required_media_score_permille,
        required_active_stages,
        max_degraded_count,
        require_zero_critical_count,
        max_worst_total_max_us,
        max_total_crc_errors,
        max_total_underruns,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_media_receipt_gate(
    store: &str,
    telemetry: Artifact,
    product: &str,
    required_media_score_permille: u64,
    required_active_stages: u64,
    max_degraded_count: u64,
    require_zero_critical_count: bool,
    max_worst_total_max_us: u64,
    max_total_crc_errors: u64,
    max_total_underruns: u64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);
    let product = product.trim();
    if product.is_empty() {
        return Err(fail("`product` must be non-empty".into()));
    }
    let policy = parse_policy(
        required_media_score_permille,
        required_active_stages,
        max_degraded_count,
        require_zero_critical_count,
        max_worst_total_max_us,
        max_total_crc_errors,
        max_total_underruns,
    )
    .map_err(fail)?;
    let (tel_obj, tel_path) =
        resolve_artifact_file(&store, &telemetry, "telemetry").map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product)
        .config(
            "required_media_score_permille",
            policy.required_media_score_permille.to_string(),
        )
        .config(
            "required_active_stages",
            policy.required_active_stages.to_string(),
        )
        .config("max_degraded_count", policy.max_degraded_count.to_string())
        .config(
            "require_zero_critical_count",
            policy.require_zero_critical_count.to_string(),
        )
        .config(
            "max_worst_total_max_us",
            policy.max_worst_total_max_us.to_string(),
        )
        .config(
            "max_total_crc_errors",
            policy.max_total_crc_errors.to_string(),
        )
        .config(
            "max_total_underruns",
            policy.max_total_underruns.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("telemetry", tel_obj.digest)
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let raw = std::fs::read(&tel_path)
                .map_err(|e| fail(format!("reading media receipt telemetry: {e}")))?;
            let report =
                evaluate_mcu_media_receipt_payload(&raw, product, &policy).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "media receipt policy violation for `{product}` ({}/{} targets failed): {}",
                    report.failing_targets,
                    report.target_count,
                    report.violations.join("; ")
                )));
            }
            let mut json_bytes = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            json_bytes.push(b'\n');
            let md = render_mcu_media_receipt_markdown(&report);
            std::fs::write(work.dir().join(REPORT_FILE), &json_bytes)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
            std::fs::write(work.dir().join(SUMMARY_FILE), md.as_bytes())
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

/// Fail-closed verifier for `gaia.report.mcu-media-receipt-gate` reports.
#[node(
    id = "gaia.check.mcu-media-receipt-gate",
    inputs(
        store,
        report,
        required_media_score_permille,
        required_active_stages,
        max_degraded_count,
        require_zero_critical_count,
        max_worst_total_max_us,
        max_total_crc_errors,
        max_total_underruns
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_media_receipt_gate(
    store: &str,
    report: Artifact,
    required_media_score_permille: u64,
    required_active_stages: u64,
    max_degraded_count: u64,
    require_zero_critical_count: bool,
    max_worst_total_max_us: u64,
    max_total_crc_errors: u64,
    max_total_underruns: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let policy = parse_policy(
        required_media_score_permille,
        required_active_stages,
        max_degraded_count,
        require_zero_critical_count,
        max_worst_total_max_us,
        max_total_crc_errors,
        max_total_underruns,
    )
    .map_err(fail)?;
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config(
            "required_media_score_permille",
            policy.required_media_score_permille.to_string(),
        )
        .config(
            "required_active_stages",
            policy.required_active_stages.to_string(),
        )
        .config("max_degraded_count", policy.max_degraded_count.to_string())
        .config(
            "require_zero_critical_count",
            policy.require_zero_critical_count.to_string(),
        )
        .config(
            "max_worst_total_max_us",
            policy.max_worst_total_max_us.to_string(),
        )
        .config(
            "max_total_crc_errors",
            policy.max_total_crc_errors.to_string(),
        )
        .config(
            "max_total_underruns",
            policy.max_total_underruns.to_string(),
        )
        .input("report", rep_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw = std::fs::read(&rep_path)
                .map_err(|e| fail(format!("reading media receipt gate report: {e}")))?;
            let receipt = verify_mcu_media_receipt_gate_report(&raw, &policy).map_err(fail)?;
            let mut json_bytes = serde_json::to_vec_pretty(&receipt)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            json_bytes.push(b'\n');
            std::fs::write(work.dir().join(VERIFY_FILE), &json_bytes)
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

    fn sample_nominal_receipt() -> Value {
        json!({
            "overall": "nominal",
            "worst_stage": "none",
            "active_stage_mask": 15,
            "nominal_count": 4,
            "degraded_count": 0,
            "critical_count": 0,
            "media_score_permille": 1000,
            "worst_total_max_us": 12800,
            "total_crc_errors": 0,
            "total_underruns": 0,
            "stages": {
                "vision": { "present": true, "verdict": "nominal", "detail": 12800 },
                "camera": { "present": true, "verdict": "nominal", "detail": 0 },
                "relay": { "present": true, "verdict": "nominal", "detail": 0 },
                "display": { "present": true, "verdict": "nominal", "detail": 7500 }
            }
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_media_receipt_reproducibly() {
        let policy = McuMediaReceiptPolicy::default();

        // 1. Verbatim single-object /v1/media/receipt snapshot.
        let single_raw = serde_json::to_vec(&sample_nominal_receipt()).expect("ser single");
        let rep = evaluate_mcu_media_receipt_payload(&single_raw, "demo", &policy)
            .expect("single media receipt must pass");
        assert!(rep.passed);
        assert_eq!(rep.target_count, 1);
        assert_eq!(rep.worst_overall, "nominal");
        assert_eq!(rep.worst_stage, "none");
        assert_eq!(rep.floor_media_score_permille, 1000);
        assert_eq!(rep.floor_active_stages, 4);
        assert_eq!(rep.common_active_stage_mask, 0x0F);
        assert_eq!(rep.worst_total_max_us, 12_800);

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("ser rep");
        let ver = verify_mcu_media_receipt_gate_report(&rep_bytes, &policy)
            .expect("verify single receipt");
        assert!(ver.verified);
        assert_eq!(ver.floor_media_score_permille, 1000);
        assert_eq!(ver.common_active_stage_mask, 0x0F);

        let md = render_mcu_media_receipt_markdown(&rep);
        assert!(md.contains("MCU 4-Stage Media Pipeline Receipt Gate"));
        assert!(md.contains("`0x0f` (4/4)"));
        assert!(md.contains("N/N/N/N"));

        // 2. Multi-target { "targets": [...] } and [...] array shapes sort deterministically.
        let mut t_a = sample_nominal_receipt();
        t_a["label"] = json!("node_a");
        let mut t_b = sample_nominal_receipt();
        t_b["label"] = json!("node_b");
        t_b["worst_total_max_us"] = json!(14_500);
        t_b["stages"]["display"]["detail"] = json!(9_100);

        let wrapped = serde_json::to_vec(&json!({ "targets": [t_b.clone(), t_a.clone()] }))
            .expect("ser wrapped");
        let arr = serde_json::to_vec(&json!([t_a, t_b])).expect("ser arr");
        let rep_w = evaluate_mcu_media_receipt_payload(&wrapped, "fleet", &policy)
            .expect("wrapped fleet passes");
        let rep_a =
            evaluate_mcu_media_receipt_payload(&arr, "fleet", &policy).expect("array fleet passes");
        assert_eq!(rep_w.targets, rep_a.targets);
        assert_eq!(rep_w.targets[0].label, "node_a");
        assert_eq!(rep_w.targets[1].label, "node_b");
        assert_eq!(rep_w.worst_total_max_us, 14_500);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_all_seven_policy_thresholds() {
        let policy = McuMediaReceiptPolicy::default();

        // 1. Forbidden `min` key fails closed.
        let mut bad_min = sample_nominal_receipt();
        bad_min["stages"]["vision"]["min_us"] = json!(100);
        let err = evaluate_mcu_media_receipt_payload(
            &serde_json::to_vec(&bad_min).expect("ser"),
            "demo",
            &policy,
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. active_stage_mask > 0x0F fails closed.
        let mut bad_mask = sample_nominal_receipt();
        bad_mask["active_stage_mask"] = json!(0x1F);
        let err = evaluate_mcu_media_receipt_payload(
            &serde_json::to_vec(&bad_mask).expect("ser"),
            "demo",
            &policy,
        )
        .expect_err("mask > 0x0F must fail");
        assert!(err.contains("exceeds 0x0F"), "{err}");

        // 3. Count sum != active_stage_mask.count_ones() fails closed.
        let mut bad_sum = sample_nominal_receipt();
        bad_sum["nominal_count"] = json!(3);
        let err = evaluate_mcu_media_receipt_payload(
            &serde_json::to_vec(&bad_sum).expect("ser"),
            "demo",
            &policy,
        )
        .expect_err("count mismatch must fail");
        assert!(err.contains("active_stage_mask.count_ones()"), "{err}");

        // 4. Stage presence disagrees with active_stage_mask.
        let mut bad_present = sample_nominal_receipt();
        bad_present["stages"]["relay"]["present"] = json!(false);
        let err = evaluate_mcu_media_receipt_payload(
            &serde_json::to_vec(&bad_present).expect("ser"),
            "demo",
            &policy,
        )
        .expect_err("stage bit mismatch must fail");
        assert!(err.contains("disagrees with active_stage_mask"), "{err}");

        // 5. Verdict / worst_stage mismatch fails closed.
        let mut bad_worst = sample_nominal_receipt();
        bad_worst["overall"] = json!("degraded");
        bad_worst["worst_stage"] = json!("display");
        bad_worst["nominal_count"] = json!(3);
        bad_worst["degraded_count"] = json!(1);
        bad_worst["media_score_permille"] = json!(850);
        bad_worst["stages"]["camera"]["verdict"] = json!("degraded");
        let err = evaluate_mcu_media_receipt_payload(
            &serde_json::to_vec(&bad_worst).expect("ser"),
            "demo",
            &policy,
        )
        .expect_err("wrong worst_stage must fail");
        assert!(err.contains("worst_stage"), "{err}");

        // 6. All 7 policy thresholds breached simultaneously.
        let mut bad_pol = sample_nominal_receipt();
        bad_pol["overall"] = json!("critical");
        bad_pol["worst_stage"] = json!("relay");
        bad_pol["active_stage_mask"] = json!(0x07); // display absent -> 3/4 active
        bad_pol["nominal_count"] = json!(1);
        bad_pol["degraded_count"] = json!(1);
        bad_pol["critical_count"] = json!(1);
        bad_pol["media_score_permille"] = json!(450);
        bad_pol["worst_total_max_us"] = json!(24_500);
        bad_pol["total_crc_errors"] = json!(3);
        bad_pol["total_underruns"] = json!(2);
        bad_pol["stages"]["camera"]["verdict"] = json!("degraded");
        bad_pol["stages"]["relay"]["verdict"] = json!("critical");
        bad_pol["stages"]["display"]["present"] = json!(false);
        bad_pol["stages"]["display"]["verdict"] = json!("nominal");
        bad_pol["stages"]["display"]["detail"] = json!(0);

        let rep = evaluate_mcu_media_receipt_payload(
            &serde_json::to_vec(&bad_pol).expect("ser"),
            "demo",
            &policy,
        )
        .expect("structural invariants valid; policy violations recorded");
        assert!(!rep.passed);
        let joined = rep.violations.join(" | ");
        for expected in [
            "required_media_score_permille",
            "required_active_stages",
            "max_degraded_count",
            "require_zero_critical_count",
            "max_worst_total_max_us",
            "max_total_crc_errors",
            "max_total_underruns",
        ] {
            assert!(
                joined.contains(expected),
                "missing `{expected}` in `{joined}`"
            );
        }

        // 7. Verifier detects tampered pass flag on failing report.
        let mut tampered = rep;
        tampered.passed = true;
        let err = verify_mcu_media_receipt_gate_report(
            &serde_json::to_vec(&tampered).expect("ser"),
            &policy,
        )
        .expect_err("tampered report must fail");
        assert!(err.contains("tampered"), "{err}");
    }
}
