//! Zero-external-tool MCU `/v1/display/health-receipt` 3-monitor display
//! subsystem gate + offline verifier (`gaia.report.mcu-display-subsystem-gate`
//! and `gaia.check.mcu-display-subsystem-gate`).
//!
//! Ingests verbatim Daedalus `/v1/display/health-receipt` JSON receipts
//! (`single object`, `{ "targets": [...] }`, or `[...]`) composed from display
//! `pipeline`, `dsi_phy`, and `spi_dma` monitors, enforces `active_monitor_mask
//! <= 0x07`, exact count & verdict parity, canonical `worst_monitor_tag` parity
//! (including active-bit membership), `display_score_permille` and
//! `spi_overlap_permille` floors, `total_underruns`, `total_tear_events`, and
//! `worst_commit_or_wait_p99_us` ceilings, strictly rejects any `min` / `min_*`
//! / `*_min` key, and emits deterministic JSON + Markdown reports plus a
//! fail-closed verifier receipt.

use std::collections::BTreeSet;
use std::path::Path;

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError};
use gaia_store::Store;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const REPORT_NAME: &str = "gaia.report.mcu-display-subsystem-gate";
const CHECK_NAME: &str = "gaia.check.mcu-display-subsystem-gate";
const RECIPE_VERSION: u32 = 1;

/// JSON schema identifier for `gaia.report.mcu-display-subsystem-gate`.
pub const MCU_DISPLAY_SUBSYSTEM_GATE_FORMAT: &str = "gaia.mcu-display-subsystem-gate";
/// JSON schema identifier for `gaia.check.mcu-display-subsystem-gate`.
pub const MCU_DISPLAY_SUBSYSTEM_GATE_VERIFY_FORMAT: &str = "gaia.mcu-display-subsystem-gate-verify";
/// Current schema version.
pub const MCU_DISPLAY_SUBSYSTEM_GATE_VERSION: u32 = 1;

/// Expected verbatim endpoint path when `"endpoint"` is present in telemetry.
const EXPECTED_ENDPOINT: &str = "/v1/display/health-receipt";
/// 3-monitor bitmask ceiling (`0b111`: bit 0 = pipeline, bit 1 = dsi_phy, bit 2 = spi_dma).
const DISPLAY_MASK_ALL: u8 = 0x07;
const DISPLAY_MASK_PIPELINE: u8 = 1 << 0;
const DISPLAY_MASK_DSI_PHY: u8 = 1 << 1;
const DISPLAY_MASK_SPI_DMA: u8 = 1 << 2;

/// Configurable policy thresholds for `gaia.report.mcu-display-subsystem-gate`
/// and `gaia.check.mcu-display-subsystem-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuDisplaySubsystemPolicy {
    /// When true, `overall` must be `clean` (neither `degraded` nor `faulted`).
    /// `faulted` always fails regardless of this flag.
    pub require_clean: bool,
    /// Required floor on active monitor count per target (`0..=3`; `0` disables).
    pub required_active_monitors: u8,
    /// Required floor on `display_score_permille` (`0..=1000`; `0` disables).
    pub required_score_permille: u16,
    /// Maximum permitted `total_underruns` per target (default `0`).
    pub max_total_underruns: u32,
    /// Maximum permitted `total_tear_events` per target (default `0`).
    pub max_total_tear_events: u32,
    /// Maximum permitted `worst_commit_or_wait_p99_us` (`0` disables; default `8000`).
    pub max_commit_or_wait_p99_us: u32,
    /// Required floor on `spi_overlap_permille` (`0..=1000`; `0` disables; default `800`).
    pub required_spi_overlap_permille: u16,
}

impl Default for McuDisplaySubsystemPolicy {
    fn default() -> Self {
        Self {
            require_clean: true,
            required_active_monitors: 3,
            required_score_permille: 850,
            max_total_underruns: 0,
            max_total_tear_events: 0,
            max_commit_or_wait_p99_us: 8000,
            required_spi_overlap_permille: 800,
        }
    }
}

/// Per-target evaluated display subsystem receipt summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuDisplaySubsystemTargetSummary {
    pub target: String,
    pub passed: bool,
    pub overall: String,
    pub active_monitor_mask: u8,
    pub active_monitors: u8,
    pub clean_count: u8,
    pub degraded_count: u8,
    pub faulted_count: u8,
    pub display_score_permille: u16,
    pub worst_monitor_tag: String,
    pub total_underruns: u32,
    pub total_tear_events: u32,
    pub worst_commit_or_wait_p99_us: u32,
    pub spi_overlap_permille: u16,
    pub violations: Vec<String>,
}

/// Deterministic `gaia.mcu-display-subsystem-gate` v1 report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuDisplaySubsystemGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub telemetry_sha256: String,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_overall: String,
    pub floor_active_monitors: u8,
    pub floor_score_permille: u16,
    pub floor_spi_overlap_permille: u16,
    pub total_underruns: u64,
    pub total_tear_events: u64,
    pub worst_commit_or_wait_p99_us: u32,
    pub worst_monitor_tag: String,
    pub policy: McuDisplaySubsystemPolicy,
    pub targets: Vec<McuDisplaySubsystemTargetSummary>,
    pub violations: Vec<String>,
}

/// Deterministic `gaia.mcu-display-subsystem-gate-verify` v1 receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuDisplaySubsystemGateVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub verified: bool,
    pub report_sha256: String,
    pub telemetry_sha256: String,
    pub target_count: usize,
    pub worst_overall: String,
    pub floor_active_monitors: u8,
    pub floor_score_permille: u16,
    pub floor_spi_overlap_permille: u16,
    pub total_underruns: u64,
    pub total_tear_events: u64,
    pub worst_commit_or_wait_p99_us: u32,
    pub worst_monitor_tag: String,
    pub policy: McuDisplaySubsystemPolicy,
    pub violations: Vec<String>,
}

/// Recursively refuses any JSON object key named `min`, starting with `min_`,
/// or ending with `_min` (case-insensitive).
pub fn reject_display_subsystem_forbidden_min_keys(
    value: &Value,
    path: &str,
) -> Result<(), String> {
    match value {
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
                        "forbidden `min` telemetry key `{loc}` (only worst-case/MAX/P99/floor metrics are permitted)"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_display_subsystem_forbidden_min_keys(v, &child)?;
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                reject_display_subsystem_forbidden_min_keys(item, &format!("{path}[{i}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn verdict_rank(v: &str) -> Option<u8> {
    match v {
        "clean" => Some(0),
        "degraded" => Some(1),
        "faulted" => Some(2),
        _ => None,
    }
}

fn monitor_tag_bit(tag: &str) -> Option<u8> {
    match tag {
        "none" => Some(0),
        "pipeline" => Some(DISPLAY_MASK_PIPELINE),
        "dsi_phy" => Some(DISPLAY_MASK_DSI_PHY),
        "spi_dma" => Some(DISPLAY_MASK_SPI_DMA),
        _ => None,
    }
}

fn monitor_tag_rank(tag: &str) -> u8 {
    match tag {
        "none" => 0,
        "spi_dma" => 1,
        "dsi_phy" => 2,
        "pipeline" => 3,
        _ => 4,
    }
}

fn validate_policy(policy: &McuDisplaySubsystemPolicy) -> Result<(), String> {
    if policy.required_active_monitors > 3 {
        return Err(format!(
            "policy required_active_monitors {} exceeds 3",
            policy.required_active_monitors
        ));
    }
    if policy.required_score_permille > 1000 {
        return Err(format!(
            "policy required_score_permille {} exceeds 1000",
            policy.required_score_permille
        ));
    }
    if policy.required_spi_overlap_permille > 1000 {
        return Err(format!(
            "policy required_spi_overlap_permille {} exceeds 1000",
            policy.required_spi_overlap_permille
        ));
    }
    Ok(())
}

fn req_str<'a>(
    obj: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a str, String> {
    obj.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}: missing or non-string `{key}`"))
}

fn req_u8(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u8, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-integer `{key}`"))?;
    u8::try_from(raw).map_err(|_| format!("{ctx}: `{key}` value {raw} out of u8 range"))
}

fn req_permille(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u16, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-integer `{key}`"))?;
    let v =
        u16::try_from(raw).map_err(|_| format!("{ctx}: `{key}` value {raw} out of u16 range"))?;
    if v > 1000 {
        return Err(format!("{ctx}: `{key}` value {v} exceeds 1000 permille"));
    }
    Ok(v)
}

fn req_u32(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u32, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing or non-integer `{key}`"))?;
    u32::try_from(raw).map_err(|_| format!("{ctx}: `{key}` value {raw} out of u32 range"))
}

fn req_mask3(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u8, String> {
    let val = obj
        .get(key)
        .ok_or_else(|| format!("{ctx}: missing `{key}`"))?;
    let raw = if let Some(n) = val.as_u64() {
        n
    } else if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if let Some(hex) = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
        {
            u64::from_str_radix(hex, 16).map_err(|_| format!("{ctx}: invalid hex `{key}` `{s}`"))?
        } else {
            trimmed
                .parse::<u64>()
                .map_err(|_| format!("{ctx}: invalid integer `{key}` `{s}`"))?
        }
    } else {
        return Err(format!("{ctx}: `{key}` must be an integer or hex string"));
    };
    if raw > u64::from(DISPLAY_MASK_ALL) {
        return Err(format!(
            "{ctx}: `{key}` 0x{raw:x} exceeds 3-monitor range 0x07"
        ));
    }
    Ok(raw as u8)
}

fn parse_target_name(
    obj: &serde_json::Map<String, Value>,
    fallback: &str,
) -> Result<String, String> {
    for key in ["target", "node_id", "name", "id"] {
        if let Some(v) = obj.get(key) {
            let s = v
                .as_str()
                .ok_or_else(|| format!("target identifier `{key}` must be a string"))?
                .trim();
            if s.is_empty() {
                return Err(format!("target identifier `{key}` must be non-empty"));
            }
            return Ok(s.to_string());
        }
    }
    Ok(fallback.to_string())
}

fn parse_worst_monitor_tag(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<String, String> {
    let raw = if let Some(v) = obj.get("worst_monitor_tag") {
        v.as_str()
            .ok_or_else(|| format!("{ctx}: `worst_monitor_tag` must be a string"))?
    } else if let Some(v) = obj.get("worst_monitor") {
        v.as_str()
            .ok_or_else(|| format!("{ctx}: `worst_monitor` must be a string"))?
    } else {
        return Err(format!(
            "{ctx}: missing `worst_monitor_tag` (or `worst_monitor`)"
        ));
    };
    if monitor_tag_bit(raw).is_none() {
        return Err(format!(
            "{ctx}: invalid `worst_monitor_tag` `{raw}` (expected none|pipeline|dsi_phy|spi_dma)"
        ));
    }
    Ok(raw.to_string())
}

fn validate_counts_and_tag_parity(
    ctx: &str,
    overall: &str,
    mask: u8,
    clean: u8,
    degraded: u8,
    faulted: u8,
    worst_tag: &str,
) -> Result<(), String> {
    let expected_active = mask.count_ones() as u8;
    let sum = clean.saturating_add(degraded).saturating_add(faulted);
    if sum != expected_active {
        return Err(format!(
            "{ctx}: clean_count({clean}) + degraded_count({degraded}) + faulted_count({faulted}) = {sum} does not equal popcount(active_monitor_mask 0x{mask:02x}) = {expected_active}"
        ));
    }
    let expected_overall = if faulted > 0 {
        "faulted"
    } else if degraded > 0 {
        "degraded"
    } else {
        "clean"
    };
    if overall != expected_overall {
        return Err(format!(
            "{ctx}: overall `{overall}` disagrees with monitor counts (clean={clean}, degraded={degraded}, faulted={faulted} require `{expected_overall}`)"
        ));
    }
    let tag_bit = monitor_tag_bit(worst_tag).ok_or_else(|| {
        format!("{ctx}: invalid `worst_monitor_tag` `{worst_tag}` (expected none|pipeline|dsi_phy|spi_dma)")
    })?;
    if overall == "clean" {
        if worst_tag != "none" {
            return Err(format!(
                "{ctx}: overall is `clean` so `worst_monitor_tag` must be `none` (got `{worst_tag}`)"
            ));
        }
    } else {
        if worst_tag == "none" {
            return Err(format!(
                "{ctx}: overall is `{overall}` so `worst_monitor_tag` must name an active offending monitor (got `none`)"
            ));
        }
        if (mask & tag_bit) == 0 {
            return Err(format!(
                "{ctx}: `worst_monitor_tag` `{worst_tag}` is not enabled in active_monitor_mask 0x{mask:02x}"
            ));
        }
    }
    Ok(())
}

fn evaluate_one_target(
    obj: &serde_json::Map<String, Value>,
    fallback_name: &str,
    policy: &McuDisplaySubsystemPolicy,
) -> Result<McuDisplaySubsystemTargetSummary, String> {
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
            "{ctx}: invalid `overall` verdict `{overall}` (expected clean|degraded|faulted)"
        ));
    }
    let active_monitor_mask = req_mask3(obj, "active_monitor_mask", &ctx)?;
    let active_monitors = active_monitor_mask.count_ones() as u8;
    let clean_count = req_u8(obj, "clean_count", &ctx)?;
    let degraded_count = req_u8(obj, "degraded_count", &ctx)?;
    let faulted_count = req_u8(obj, "faulted_count", &ctx)?;
    let display_score_permille = req_permille(obj, "display_score_permille", &ctx)?;
    let worst_monitor_tag = parse_worst_monitor_tag(obj, &ctx)?;
    let total_underruns = req_u32(obj, "total_underruns", &ctx)?;
    let total_tear_events = req_u32(obj, "total_tear_events", &ctx)?;
    let worst_commit_or_wait_p99_us = req_u32(obj, "worst_commit_or_wait_p99_us", &ctx)?;
    let spi_overlap_permille = req_permille(obj, "spi_overlap_permille", &ctx)?;

    validate_counts_and_tag_parity(
        &ctx,
        &overall,
        active_monitor_mask,
        clean_count,
        degraded_count,
        faulted_count,
        &worst_monitor_tag,
    )?;

    // Policy evaluation (fail-closed).
    let mut violations = Vec::new();
    if overall == "faulted" {
        violations.push(format!(
            "{ctx}: overall verdict is `faulted` (faulted_count={faulted_count}, worst_monitor=`{worst_monitor_tag}`)"
        ));
    } else if policy.require_clean && overall != "clean" {
        violations.push(format!(
            "{ctx}: require_clean violated (overall=`{overall}`, expected `clean`, worst_monitor=`{worst_monitor_tag}`)"
        ));
    }
    if policy.required_active_monitors > 0 && active_monitors < policy.required_active_monitors {
        violations.push(format!(
            "{ctx}: active_monitors {active_monitors} (mask 0x{active_monitor_mask:02x}) < required_active_monitors {}",
            policy.required_active_monitors
        ));
    }
    if policy.required_score_permille > 0 && display_score_permille < policy.required_score_permille
    {
        violations.push(format!(
            "{ctx}: display_score_permille {display_score_permille} < required_score_permille {}",
            policy.required_score_permille
        ));
    }
    if total_underruns > policy.max_total_underruns {
        violations.push(format!(
            "{ctx}: total_underruns {total_underruns} > max_total_underruns {}",
            policy.max_total_underruns
        ));
    }
    if total_tear_events > policy.max_total_tear_events {
        violations.push(format!(
            "{ctx}: total_tear_events {total_tear_events} > max_total_tear_events {}",
            policy.max_total_tear_events
        ));
    }
    if policy.max_commit_or_wait_p99_us > 0
        && worst_commit_or_wait_p99_us > policy.max_commit_or_wait_p99_us
    {
        violations.push(format!(
            "{ctx}: worst_commit_or_wait_p99_us {worst_commit_or_wait_p99_us} > max_commit_or_wait_p99_us {}",
            policy.max_commit_or_wait_p99_us
        ));
    }
    if policy.required_spi_overlap_permille > 0
        && spi_overlap_permille < policy.required_spi_overlap_permille
    {
        violations.push(format!(
            "{ctx}: spi_overlap_permille {spi_overlap_permille} < required_spi_overlap_permille {}",
            policy.required_spi_overlap_permille
        ));
    }

    Ok(McuDisplaySubsystemTargetSummary {
        target,
        passed: violations.is_empty(),
        overall,
        active_monitor_mask,
        active_monitors,
        clean_count,
        degraded_count,
        faulted_count,
        display_score_permille,
        worst_monitor_tag,
        total_underruns,
        total_tear_events,
        worst_commit_or_wait_p99_us,
        spi_overlap_permille,
        violations,
    })
}

/// Evaluates raw `/v1/display/health-receipt` JSON bytes (`single object`,
/// `{ "targets": [...] }`, or `[...]`) against `policy`.
pub fn evaluate_mcu_display_subsystem_payload(
    product: &str,
    raw: &[u8],
    policy: McuDisplaySubsystemPolicy,
) -> Result<McuDisplaySubsystemGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("product must be non-empty".into());
    }
    validate_policy(&policy)?;

    let root: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing display subsystem receipt JSON: {e}"))?;
    reject_display_subsystem_forbidden_min_keys(&root, "")?;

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
                return Err("display subsystem receipt JSON array must be non-empty".into());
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
                "display subsystem receipt JSON must be an object, `{ targets: [...] }`, or array"
                    .into(),
            );
        }
    }

    let mut seen_names = BTreeSet::new();
    for t in &targets {
        if !seen_names.insert(t.target.clone()) {
            return Err(format!("duplicate display subsystem target `{}`", t.target));
        }
    }
    targets.sort_by(|a, b| a.target.cmp(&b.target));

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_overall = "clean".to_string();
    let mut worst_overall_rank = 0u8;
    let mut floor_active_monitors = u8::MAX;
    let mut floor_score_permille = u16::MAX;
    let mut floor_spi_overlap_permille = u16::MAX;
    let mut total_underruns = 0u64;
    let mut total_tear_events = 0u64;
    let mut worst_commit_or_wait_p99_us = 0u32;
    let mut worst_monitor_tag = "none".to_string();
    let mut worst_tag_rank = 0u8;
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
        floor_active_monitors = floor_active_monitors.min(t.active_monitors);
        floor_score_permille = floor_score_permille.min(t.display_score_permille);
        floor_spi_overlap_permille = floor_spi_overlap_permille.min(t.spi_overlap_permille);
        total_underruns += u64::from(t.total_underruns);
        total_tear_events += u64::from(t.total_tear_events);
        worst_commit_or_wait_p99_us =
            worst_commit_or_wait_p99_us.max(t.worst_commit_or_wait_p99_us);
        let t_rank = monitor_tag_rank(&t.worst_monitor_tag);
        if t_rank > worst_tag_rank {
            worst_tag_rank = t_rank;
            worst_monitor_tag = t.worst_monitor_tag.clone();
        }
    }

    let telemetry_sha256 = Digest::of_bytes(raw).hex();
    Ok(McuDisplaySubsystemGateReport {
        format: MCU_DISPLAY_SUBSYSTEM_GATE_FORMAT.into(),
        version: MCU_DISPLAY_SUBSYSTEM_GATE_VERSION,
        product: product.to_string(),
        passed: failed_targets == 0,
        telemetry_sha256,
        target_count: targets.len(),
        passed_targets,
        failed_targets,
        worst_overall,
        floor_active_monitors,
        floor_score_permille,
        floor_spi_overlap_permille,
        total_underruns,
        total_tear_events,
        worst_commit_or_wait_p99_us,
        worst_monitor_tag,
        policy,
        targets,
        violations,
    })
}

/// Renders a deterministic Markdown summary for a display subsystem gate report
/// (strictly omitting any `min` metric).
pub fn render_mcu_display_subsystem_markdown(report: &McuDisplaySubsystemGateReport) -> String {
    let mut md = String::new();
    md.push_str(&format!(
        "# MCU 3-Monitor Display Subsystem Health Gate — `{}`\n\n",
        report.product
    ));
    md.push_str(&format!(
        "- **Status**: `{}` ({}/{} targets passed)\n",
        if report.passed { "PASS" } else { "FAIL" },
        report.passed_targets,
        report.target_count
    ));
    md.push_str(&format!(
        "- **Worst Overall**: `{}` (worst monitor: `{}`)\n",
        report.worst_overall, report.worst_monitor_tag
    ));
    md.push_str(&format!(
        "- **Display Score Floor**: `{:.1}%` (`{}` permille; required `>= {:.1}%`)\n",
        f64::from(report.floor_score_permille) / 10.0,
        report.floor_score_permille,
        f64::from(report.policy.required_score_permille) / 10.0
    ));
    md.push_str(&format!(
        "- **Active Monitors**: floor `{}/3` (required `>= {}/3`)\n",
        report.floor_active_monitors, report.policy.required_active_monitors
    ));
    md.push_str(&format!(
        "- **Underruns / Tear Events**: `{}` underruns (cap `<= {}`), `{}` tears (cap `<= {}`)\n",
        report.total_underruns,
        report.policy.max_total_underruns,
        report.total_tear_events,
        report.policy.max_total_tear_events
    ));
    md.push_str(&format!(
        "- **Worst Commit/Wait P99 & SPI Overlap**: `{} us` (cap `<= {} us`), SPI overlap floor `{:.1}%` (required `>= {:.1}%`)\n",
        report.worst_commit_or_wait_p99_us,
        report.policy.max_commit_or_wait_p99_us,
        f64::from(report.floor_spi_overlap_permille) / 10.0,
        f64::from(report.policy.required_spi_overlap_permille) / 10.0
    ));
    md.push_str(&format!(
        "- **Telemetry SHA-256**: `{}`\n\n",
        report.telemetry_sha256
    ));
    md.push_str(
        "| Target | Status | Overall | Mask | C/D/F | Score | Worst Monitor | Underruns | Tears | Commit/Wait P99 (us) | SPI Overlap |\n",
    );
    md.push_str("| --- | --- | --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: |\n");
    for t in &report.targets {
        md.push_str(&format!(
            "| `{}` | {} | `{}` | `0x{:02x}` ({}/3) | {}/{}/{} | {:.1}% | `{}` | {} | {} | {} | {:.1}% |\n",
            t.target,
            if t.passed { "PASS" } else { "FAIL" },
            t.overall,
            t.active_monitor_mask,
            t.active_monitors,
            t.clean_count,
            t.degraded_count,
            t.faulted_count,
            f64::from(t.display_score_permille) / 10.0,
            t.worst_monitor_tag,
            t.total_underruns,
            t.total_tear_events,
            t.worst_commit_or_wait_p99_us,
            f64::from(t.spi_overlap_permille) / 10.0,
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

/// Independently verifies a serialized `gaia.mcu-display-subsystem-gate` v1
/// report against `policy`, catching tampering, count/mask/verdict/tag
/// inconsistency, forbidden `min` keys, or policy violations.
pub fn verify_mcu_display_subsystem_gate_report(
    raw: &[u8],
    policy: McuDisplaySubsystemPolicy,
) -> Result<McuDisplaySubsystemGateVerifyReceipt, String> {
    validate_policy(&policy)?;
    let root: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing display subsystem gate report JSON: {e}"))?;
    reject_display_subsystem_forbidden_min_keys(&root, "")?;

    let report: McuDisplaySubsystemGateReport = serde_json::from_value(root)
        .map_err(|e| format!("decoding display subsystem gate report: {e}"))?;
    if report.format != MCU_DISPLAY_SUBSYSTEM_GATE_FORMAT {
        return Err(format!(
            "unexpected report format `{}` (expected `{MCU_DISPLAY_SUBSYSTEM_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_DISPLAY_SUBSYSTEM_GATE_VERSION {
        return Err(format!(
            "unsupported report version {} (expected {MCU_DISPLAY_SUBSYSTEM_GATE_VERSION})",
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
    let mut calc_worst_overall = "clean".to_string();
    let mut calc_worst_overall_rank = 0u8;
    let mut calc_floor_active = u8::MAX;
    let mut calc_floor_score = u16::MAX;
    let mut calc_floor_spi = u16::MAX;
    let mut calc_total_underruns = 0u64;
    let mut calc_total_tears = 0u64;
    let mut calc_worst_p99 = 0u32;
    let mut calc_worst_tag = "none".to_string();
    let mut calc_tag_rank = 0u8;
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
        if t.active_monitor_mask > DISPLAY_MASK_ALL {
            return Err(format!(
                "{ctx}: active_monitor_mask 0x{:02x} exceeds 0x07",
                t.active_monitor_mask
            ));
        }
        if t.active_monitors != t.active_monitor_mask.count_ones() as u8 {
            return Err(format!(
                "{ctx}: active_monitors {} != popcount(0x{:02x})",
                t.active_monitors, t.active_monitor_mask
            ));
        }
        if t.display_score_permille > 1000 || t.spi_overlap_permille > 1000 {
            return Err(format!("{ctx}: permille field exceeds 1000"));
        }
        validate_counts_and_tag_parity(
            &ctx,
            &t.overall,
            t.active_monitor_mask,
            t.clean_count,
            t.degraded_count,
            t.faulted_count,
            &t.worst_monitor_tag,
        )?;

        if t.passed {
            calc_passed += 1;
        } else {
            calc_failed += 1;
        }
        if ov_rank > calc_worst_overall_rank {
            calc_worst_overall_rank = ov_rank;
            calc_worst_overall = t.overall.clone();
        }
        calc_floor_active = calc_floor_active.min(t.active_monitors);
        calc_floor_score = calc_floor_score.min(t.display_score_permille);
        calc_floor_spi = calc_floor_spi.min(t.spi_overlap_permille);
        calc_total_underruns += u64::from(t.total_underruns);
        calc_total_tears += u64::from(t.total_tear_events);
        calc_worst_p99 = calc_worst_p99.max(t.worst_commit_or_wait_p99_us);
        let t_rank = monitor_tag_rank(&t.worst_monitor_tag);
        if t_rank > calc_tag_rank {
            calc_tag_rank = t_rank;
            calc_worst_tag = t.worst_monitor_tag.clone();
        }

        // Independently enforce verifier's policy.
        if t.overall == "faulted" {
            policy_violations.push(format!("{ctx}: overall verdict is `faulted`"));
        } else if policy.require_clean && t.overall != "clean" {
            policy_violations.push(format!(
                "{ctx}: require_clean violated (overall=`{}`)",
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
        if policy.required_score_permille > 0
            && t.display_score_permille < policy.required_score_permille
        {
            policy_violations.push(format!(
                "{ctx}: display_score_permille {} < required_score_permille {}",
                t.display_score_permille, policy.required_score_permille
            ));
        }
        if t.total_underruns > policy.max_total_underruns {
            policy_violations.push(format!(
                "{ctx}: total_underruns {} > max_total_underruns {}",
                t.total_underruns, policy.max_total_underruns
            ));
        }
        if t.total_tear_events > policy.max_total_tear_events {
            policy_violations.push(format!(
                "{ctx}: total_tear_events {} > max_total_tear_events {}",
                t.total_tear_events, policy.max_total_tear_events
            ));
        }
        if policy.max_commit_or_wait_p99_us > 0
            && t.worst_commit_or_wait_p99_us > policy.max_commit_or_wait_p99_us
        {
            policy_violations.push(format!(
                "{ctx}: worst_commit_or_wait_p99_us {} > max_commit_or_wait_p99_us {}",
                t.worst_commit_or_wait_p99_us, policy.max_commit_or_wait_p99_us
            ));
        }
        if policy.required_spi_overlap_permille > 0
            && t.spi_overlap_permille < policy.required_spi_overlap_permille
        {
            policy_violations.push(format!(
                "{ctx}: spi_overlap_permille {} < required_spi_overlap_permille {}",
                t.spi_overlap_permille, policy.required_spi_overlap_permille
            ));
        }
    }

    if report.passed_targets != calc_passed
        || report.failed_targets != calc_failed
        || report.passed != (calc_failed == 0)
        || report.worst_overall != calc_worst_overall
        || report.floor_active_monitors != calc_floor_active
        || report.floor_score_permille != calc_floor_score
        || report.floor_spi_overlap_permille != calc_floor_spi
        || report.total_underruns != calc_total_underruns
        || report.total_tear_events != calc_total_tears
        || report.worst_commit_or_wait_p99_us != calc_worst_p99
        || report.worst_monitor_tag != calc_worst_tag
    {
        return Err(
            "report rollups do not match recomputed target metrics (tamper detected)".into(),
        );
    }

    if !report.passed {
        return Err(format!(
            "display subsystem gate report did not pass: {}",
            report.violations.join("; ")
        ));
    }
    if !policy_violations.is_empty() {
        return Err(format!(
            "display subsystem gate report violates verifier policy: {}",
            policy_violations.join("; ")
        ));
    }

    Ok(McuDisplaySubsystemGateVerifyReceipt {
        format: MCU_DISPLAY_SUBSYSTEM_GATE_VERIFY_FORMAT.into(),
        version: MCU_DISPLAY_SUBSYSTEM_GATE_VERSION,
        product: report.product,
        verified: true,
        report_sha256: Digest::of_bytes(raw).hex(),
        telemetry_sha256: report.telemetry_sha256,
        target_count: report.target_count,
        worst_overall: calc_worst_overall,
        floor_active_monitors: calc_floor_active,
        floor_score_permille: calc_floor_score,
        floor_spi_overlap_permille: calc_floor_spi,
        total_underruns: calc_total_underruns,
        total_tear_events: calc_total_tears,
        worst_commit_or_wait_p99_us: calc_worst_p99,
        worst_monitor_tag: calc_worst_tag,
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
    require_clean: bool,
    required_active_monitors: i64,
    required_score_permille: i64,
    max_total_underruns: i64,
    max_total_tear_events: i64,
    max_commit_or_wait_p99_us: i64,
    required_spi_overlap_permille: i64,
) -> Result<McuDisplaySubsystemPolicy, String> {
    let policy = McuDisplaySubsystemPolicy {
        require_clean,
        required_active_monitors: u8::try_from(required_active_monitors)
            .map_err(|_| format!("invalid required_active_monitors {required_active_monitors}"))?,
        required_score_permille: u16::try_from(required_score_permille)
            .map_err(|_| format!("invalid required_score_permille {required_score_permille}"))?,
        max_total_underruns: u32::try_from(max_total_underruns)
            .map_err(|_| format!("invalid max_total_underruns {max_total_underruns}"))?,
        max_total_tear_events: u32::try_from(max_total_tear_events)
            .map_err(|_| format!("invalid max_total_tear_events {max_total_tear_events}"))?,
        max_commit_or_wait_p99_us: u32::try_from(max_commit_or_wait_p99_us).map_err(|_| {
            format!("invalid max_commit_or_wait_p99_us {max_commit_or_wait_p99_us}")
        })?,
        required_spi_overlap_permille: u16::try_from(required_spi_overlap_permille).map_err(
            |_| format!("invalid required_spi_overlap_permille {required_spi_overlap_permille}"),
        )?,
    };
    validate_policy(&policy)?;
    Ok(policy)
}

/// Evaluates an MCU `/v1/display/health-receipt` artifact against configurable
/// 3-monitor display health, score, underrun, tear-event, commit/wait P99, and
/// SPI overlap policies and emits deterministic JSON + Markdown reports.
#[node(
    id = "gaia.report.mcu-display-subsystem-gate",
    inputs(
        store,
        product,
        display_subsystem,
        require_clean,
        required_active_monitors,
        required_score_permille,
        max_total_underruns,
        max_total_tear_events,
        max_commit_or_wait_p99_us,
        required_spi_overlap_permille,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_display_subsystem_gate(
    store: &str,
    product: &str,
    display_subsystem: Artifact,
    require_clean: bool,
    required_active_monitors: i64,
    required_score_permille: i64,
    max_total_underruns: i64,
    max_total_tear_events: i64,
    max_commit_or_wait_p99_us: i64,
    required_spi_overlap_permille: i64,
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
        resolve_artifact_file(&store, &display_subsystem, "display_subsystem").map_err(fail)?;
    let policy = parse_policy_inputs(
        require_clean,
        required_active_monitors,
        required_score_permille,
        max_total_underruns,
        max_total_tear_events,
        max_commit_or_wait_p99_us,
        required_spi_overlap_permille,
    )
    .map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("display_subsystem", tel_obj.digest)
        .config("product", product)
        .config("require_clean", policy.require_clean.to_string())
        .config(
            "required_active_monitors",
            policy.required_active_monitors.to_string(),
        )
        .config(
            "required_score_permille",
            policy.required_score_permille.to_string(),
        )
        .config(
            "max_total_underruns",
            policy.max_total_underruns.to_string(),
        )
        .config(
            "max_total_tear_events",
            policy.max_total_tear_events.to_string(),
        )
        .config(
            "max_commit_or_wait_p99_us",
            policy.max_commit_or_wait_p99_us.to_string(),
        )
        .config(
            "required_spi_overlap_permille",
            policy.required_spi_overlap_permille.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new("display-subsystem-gate.json")),
            ("summary", Path::new("display-subsystem-gate.md")),
        ],
        |work| {
            let raw = std::fs::read(&tel_path)
                .map_err(|e| fail(format!("reading display_subsystem artifact: {e}")))?;
            let report =
                evaluate_mcu_display_subsystem_payload(product, &raw, policy).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "MCU display subsystem receipt gate failed for `{product}`: {}",
                    report.violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing display-subsystem-gate.json: {e}")))?;
            let md = render_mcu_display_subsystem_markdown(&report);
            std::fs::write(work.dir().join("display-subsystem-gate.json"), json)
                .map_err(|e| fail(format!("writing display-subsystem-gate.json: {e}")))?;
            std::fs::write(work.dir().join("display-subsystem-gate.md"), md)
                .map_err(|e| fail(format!("writing display-subsystem-gate.md: {e}")))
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

/// Offline fail-closed verifier node for `gaia.mcu-display-subsystem-gate`
/// reports; emits a `gaia.mcu-display-subsystem-gate-verify` v1 receipt.
#[node(
    id = "gaia.check.mcu-display-subsystem-gate",
    inputs(
        store,
        report,
        require_clean,
        required_active_monitors,
        required_score_permille,
        max_total_underruns,
        max_total_tear_events,
        max_commit_or_wait_p99_us,
        required_spi_overlap_permille
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_display_subsystem_gate(
    store: &str,
    report: Artifact,
    require_clean: bool,
    required_active_monitors: i64,
    required_score_permille: i64,
    max_total_underruns: i64,
    max_total_tear_events: i64,
    max_commit_or_wait_p99_us: i64,
    required_spi_overlap_permille: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;
    let policy = parse_policy_inputs(
        require_clean,
        required_active_monitors,
        required_score_permille,
        max_total_underruns,
        max_total_tear_events,
        max_commit_or_wait_p99_us,
        required_spi_overlap_permille,
    )
    .map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("report", rep_obj.digest)
        .config("require_clean", policy.require_clean.to_string())
        .config(
            "required_active_monitors",
            policy.required_active_monitors.to_string(),
        )
        .config(
            "required_score_permille",
            policy.required_score_permille.to_string(),
        )
        .config(
            "max_total_underruns",
            policy.max_total_underruns.to_string(),
        )
        .config(
            "max_total_tear_events",
            policy.max_total_tear_events.to_string(),
        )
        .config(
            "max_commit_or_wait_p99_us",
            policy.max_commit_or_wait_p99_us.to_string(),
        )
        .config(
            "required_spi_overlap_permille",
            policy.required_spi_overlap_permille.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new("display-subsystem-gate-verify.json"))],
        |work| {
            let raw = std::fs::read(&rep_path)
                .map_err(|e| fail(format!("reading display subsystem gate report: {e}")))?;
            let receipt = verify_mcu_display_subsystem_gate_report(&raw, policy).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&receipt).map_err(|e| {
                fail(format!(
                    "serializing display-subsystem-gate-verify.json: {e}"
                ))
            })?;
            std::fs::write(work.dir().join("display-subsystem-gate-verify.json"), json)
                .map_err(|e| fail(format!("writing display-subsystem-gate-verify.json: {e}")))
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

    fn sample_clean_receipt() -> Value {
        serde_json::json!({
            "endpoint": "/v1/display/health-receipt",
            "overall": "clean",
            "active_monitor_mask": 7,
            "clean_count": 3,
            "degraded_count": 0,
            "faulted_count": 0,
            "display_score_permille": 1000,
            "worst_monitor_tag": "none",
            "total_underruns": 0,
            "total_tear_events": 0,
            "worst_commit_or_wait_p99_us": 2400,
            "spi_overlap_permille": 920
        })
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_display_subsystem_reproducibly() {
        let single = sample_clean_receipt();
        let raw_single = serde_json::to_vec(&single).expect("ser");
        let rep = evaluate_mcu_display_subsystem_payload(
            "demo-product",
            &raw_single,
            McuDisplaySubsystemPolicy::default(),
        )
        .expect("single pass");
        assert!(rep.passed);
        assert_eq!(rep.target_count, 1);
        assert_eq!(rep.worst_overall, "clean");
        assert_eq!(rep.floor_active_monitors, 3);
        assert_eq!(rep.floor_score_permille, 1000);
        assert_eq!(rep.floor_spi_overlap_permille, 920);
        assert_eq!(rep.total_underruns, 0);
        assert_eq!(rep.total_tear_events, 0);
        assert_eq!(rep.worst_commit_or_wait_p99_us, 2400);
        assert_eq!(rep.worst_monitor_tag, "none");

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("rep json");
        let receipt = verify_mcu_display_subsystem_gate_report(
            &rep_bytes,
            McuDisplaySubsystemPolicy::default(),
        )
        .expect("verify pass");
        assert!(receipt.verified);
        assert_eq!(receipt.floor_score_permille, 1000);
        assert_eq!(receipt.floor_spi_overlap_permille, 920);

        let md = render_mcu_display_subsystem_markdown(&rep);
        assert!(md.contains("MCU 3-Monitor Display Subsystem Health Gate"));
        assert!(md.contains("2400 us"));
        assert!(!md.to_ascii_lowercase().contains("min_"));

        // Multi-target `{ "targets": [...] }` and `[...]` array sort canonically.
        let mut t_b = single.clone();
        t_b["target"] = serde_json::json!("disp-b");
        t_b["active_monitor_mask"] = serde_json::json!("0x07");
        t_b["worst_commit_or_wait_p99_us"] = serde_json::json!(3100);
        let mut t_a = single;
        t_a["target"] = serde_json::json!("disp-a");
        t_a["spi_overlap_permille"] = serde_json::json!(880);

        let wrapped = serde_json::json!({ "targets": [t_b.clone(), t_a.clone()] });
        let arr = serde_json::json!([t_b, t_a]);
        let r1 = evaluate_mcu_display_subsystem_payload(
            "demo-product",
            &serde_json::to_vec(&wrapped).expect("w"),
            McuDisplaySubsystemPolicy::default(),
        )
        .expect("wrapped");
        let r2 = evaluate_mcu_display_subsystem_payload(
            "demo-product",
            &serde_json::to_vec(&arr).expect("a"),
            McuDisplaySubsystemPolicy::default(),
        )
        .expect("arr");
        assert_eq!(r1.targets.len(), 2);
        assert_eq!(r1.targets[0].target, "disp-a");
        assert_eq!(r1.targets[1].target, "disp-b");
        assert_eq!(r1.floor_spi_overlap_permille, 880);
        assert_eq!(r1.worst_commit_or_wait_p99_us, 3100);
        assert_eq!(r1.targets, r2.targets);

        // Node-level cross-store byte reproducibility.
        let tmp = tempfile::tempdir().expect("tmp");
        let in_file = tmp.path().join("display-subsystem.json");
        std::fs::write(&in_file, &raw_single).expect("write input");
        let sa = tmp.path().join("store-a");
        let sb = tmp.path().join("store-b");
        let run_in = |store_dir: &Path| {
            let store = Store::open(store_dir).expect("open");
            let obj = store.put_file(&in_file).expect("put");
            let art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: obj.into(),
            };
            let s_str = store_dir.to_string_lossy().to_string();
            let (rep_art, md_art) = report_mcu_display_subsystem_gate(
                &s_str,
                "demo-product",
                art,
                true,
                3,
                850,
                0,
                0,
                8000,
                800,
                true,
                &Ctx::new(),
            )
            .expect("report node");
            let ver_art = check_mcu_display_subsystem_gate(
                &s_str,
                rep_art.clone(),
                true,
                3,
                850,
                0,
                0,
                8000,
                800,
                &Ctx::new(),
            )
            .expect("check node");
            (
                std::fs::read(rep_art.object.path_in(&store).expect("rp")).expect("rr"),
                std::fs::read(md_art.object.path_in(&store).expect("mp")).expect("rm"),
                std::fs::read(ver_art.object.path_in(&store).expect("vp")).expect("rv"),
            )
        };
        assert_eq!(run_in(&sa), run_in(&sb));
    }

    #[test]
    fn fails_closed_on_mask_counts_tag_parity_policy_tampering_and_min_keys() {
        let base = sample_clean_receipt();

        // 1. active_monitor_mask > 0x07 fails closed.
        let mut bad_mask = base.clone();
        bad_mask["active_monitor_mask"] = serde_json::json!(8);
        let err = evaluate_mcu_display_subsystem_payload(
            "demo",
            &serde_json::to_vec(&bad_mask).expect("s"),
            McuDisplaySubsystemPolicy::default(),
        )
        .expect_err("mask > 0x07");
        assert!(err.contains("exceeds 3-monitor range 0x07"), "{err}");

        // 2. Count sum mismatch fails closed.
        let mut bad_counts = base.clone();
        bad_counts["clean_count"] = serde_json::json!(2);
        let err = evaluate_mcu_display_subsystem_payload(
            "demo",
            &serde_json::to_vec(&bad_counts).expect("s"),
            McuDisplaySubsystemPolicy::default(),
        )
        .expect_err("count mismatch");
        assert!(err.contains("does not equal popcount"), "{err}");

        // 3. Clean verdict with non-none worst_monitor_tag fails closed.
        let mut bad_tag_clean = base.clone();
        bad_tag_clean["worst_monitor_tag"] = serde_json::json!("dsi_phy");
        let err = evaluate_mcu_display_subsystem_payload(
            "demo",
            &serde_json::to_vec(&bad_tag_clean).expect("s"),
            McuDisplaySubsystemPolicy::default(),
        )
        .expect_err("clean with tag");
        assert!(err.contains("must be `none`"), "{err}");

        // 4. Degraded verdict with worst_monitor_tag pointing to inactive monitor bit fails closed.
        let mut bad_tag_bit = base.clone();
        bad_tag_bit["active_monitor_mask"] = serde_json::json!(3); // pipeline + dsi_phy only
        bad_tag_bit["overall"] = serde_json::json!("degraded");
        bad_tag_bit["clean_count"] = serde_json::json!(1);
        bad_tag_bit["degraded_count"] = serde_json::json!(1);
        bad_tag_bit["worst_monitor_tag"] = serde_json::json!("spi_dma");
        let err = evaluate_mcu_display_subsystem_payload(
            "demo",
            &serde_json::to_vec(&bad_tag_bit).expect("s"),
            McuDisplaySubsystemPolicy::default(),
        )
        .expect_err("inactive tag bit");
        assert!(
            err.contains("is not enabled in active_monitor_mask"),
            "{err}"
        );

        // 5. Forbidden `min` key fails closed.
        let mut bad_min = base.clone();
        bad_min["min_overlap_permille"] = serde_json::json!(800);
        let err = evaluate_mcu_display_subsystem_payload(
            "demo",
            &serde_json::to_vec(&bad_min).expect("s"),
            McuDisplaySubsystemPolicy::default(),
        )
        .expect_err("min key");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 6. Tampered rollup caught by verifier.
        let mut good_rep = evaluate_mcu_display_subsystem_payload(
            "demo",
            &serde_json::to_vec(&base).expect("s"),
            McuDisplaySubsystemPolicy::default(),
        )
        .expect("good");
        good_rep.floor_spi_overlap_permille = 999;
        let err = verify_mcu_display_subsystem_gate_report(
            &serde_json::to_vec(&good_rep).expect("s"),
            McuDisplaySubsystemPolicy::default(),
        )
        .expect_err("tamper");
        assert!(err.contains("tamper detected"), "{err}");
    }
}
