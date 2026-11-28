//! `gaia.report.mcu-optics-gate` & `gaia.check.mcu-optics-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe factory optics, focus-peaking,
//! anti-flicker AE, and Q8.8 AWB readiness gate (schemas `gaia.mcu-optics-gate` v1 /
//! `gaia.mcu-optics-gate-verify` v1).
//!
//! Aligns with Daedalus's `#![no_std]` `McuFocusAssistMeter`, `McuExposurePacer`,
//! and `McuAwbGainController`. Strictly ingests `AVG / P50 / P90 / P99 / MAX`
//! focus sharpness quantiles while rejecting any forbidden `min` / `min_*` / `*_min`
//! keys anywhere in the JSON input fail-closed.
//!
//! Fails closed when any target violates:
//! - focus sharpness quantile monotonicity (`p50 <= p90 <= p99 <= max`, `avg <= max`, `max > 0`)
//! - `focus.sharpness.p50_x100 < sharpness_floor_x100` (when `sharpness_floor_x100 > 0`)
//! - `require_peaked && !focus.peaked`
//! - `ae.exposure_us == 0`, `ae.gain_q8 == 0 || ae.gain_q8 > 4095`, invalid `anti_flicker_hz` (must be `0`, `50`, or `60`)
//! - `ae.clipped_highlight_permille > max_highlight_clip_permille` (or `> 1000`)
//! - `awb.gains_q8[c]` outside `awb_gain_floor_q8..=awb_gain_ceiling_q8` (or `1..=4095`)
//! - `awb.cct_kelvin_est` outside `2700..=7500` K
//! - `require_awb_settled && !awb.settled`
//!
//! Emits deterministic, host-path-free, zero-timestamp `optics-gate.json` and
//! `optics-gate.md`, reproducible byte-for-byte across fresh stores under `PATH=""`.

use crate::mcu_latency_gate::reject_forbidden_min_keys;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const REPORT_NAME: &str = "gaia.report.mcu-optics-gate";
const CHECK_NAME: &str = "gaia.check.mcu-optics-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "optics-gate.json";
const SUMMARY_FILE: &str = "optics-gate.md";
const VERIFY_FILE: &str = "optics-gate-verify.json";

/// Schema identifier of [`McuOpticsGateReport`].
pub const MCU_OPTICS_GATE_FORMAT: &str = "gaia.mcu-optics-gate";
/// Schema version of [`McuOpticsGateReport`].
pub const MCU_OPTICS_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuOpticsGateVerifyReport`].
pub const MCU_OPTICS_GATE_VERIFY_FORMAT: &str = "gaia.mcu-optics-gate-verify";
/// Schema version of [`McuOpticsGateVerifyReport`].
pub const MCU_OPTICS_GATE_VERIFY_VERSION: u32 = 1;

/// Maximum 12-bit Q8.8 HW-ISP gain register value (`0x0FFF = 4095`).
pub const OPTICS_GAIN_Q8_HW_CEILING: u16 = 0x0FFF;
/// Lower bound of integer correlated color temperature estimate in Kelvin (`2700 K`).
pub const OPTICS_CCT_FLOOR_KELVIN: u16 = 2_700;
/// Upper bound of integer correlated color temperature estimate in Kelvin (`7500 K`).
pub const OPTICS_CCT_CEILING_KELVIN: u16 = 7_500;

/// Factory optics, AE, and AWB thresholds enforced by [`evaluate_mcu_optics_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOpticsCeilings {
    /// Required median (`p50`) focus sharpness in `x100` integer units (`0` disables).
    pub sharpness_floor_x100: u64,
    /// Maximum allowed highlight-clipped pixel fraction in permille (`0..=1000`).
    pub max_highlight_clip_permille: u64,
    /// Lower bound on each Q8.8 AWB channel gain (`1..=4095`).
    pub awb_gain_floor_q8: u16,
    /// Upper bound on each Q8.8 AWB channel gain (`awb_gain_floor_q8..=4095`).
    pub awb_gain_ceiling_q8: u16,
    /// When `true`, `focus.peaked` must be `true`.
    pub require_peaked: bool,
    /// When `true`, `awb.settled` must be `true`.
    pub require_awb_settled: bool,
}

impl McuOpticsCeilings {
    /// Validates threshold ranges fail-closed.
    pub fn validate(&self) -> Result<(), String> {
        if self.max_highlight_clip_permille > 1000 {
            return Err(format!(
                "`max_highlight_clip_permille` ({}) must be in 0..=1000",
                self.max_highlight_clip_permille
            ));
        }
        if self.awb_gain_floor_q8 == 0 || self.awb_gain_floor_q8 > OPTICS_GAIN_Q8_HW_CEILING {
            return Err(format!(
                "`awb_gain_floor_q8` ({}) must be in 1..={OPTICS_GAIN_Q8_HW_CEILING}",
                self.awb_gain_floor_q8
            ));
        }
        if self.awb_gain_ceiling_q8 < self.awb_gain_floor_q8
            || self.awb_gain_ceiling_q8 > OPTICS_GAIN_Q8_HW_CEILING
        {
            return Err(format!(
                "`awb_gain_ceiling_q8` ({}) must be in {}..={OPTICS_GAIN_Q8_HW_CEILING}",
                self.awb_gain_ceiling_q8, self.awb_gain_floor_q8
            ));
        }
        Ok(())
    }
}

/// Focus sharpness quantiles in `x100` integer units (`AVG / P50 / P90 / P99 / MAX` only — never `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusSharpnessStatsX100 {
    pub avg_x100: u64,
    pub p50_x100: u64,
    pub p90_x100: u64,
    pub p99_x100: u64,
    pub max_x100: u64,
}

/// Evaluated focus telemetry for one optical target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpticsFocusTelemetry {
    pub sharpness: FocusSharpnessStatsX100,
    pub peaked: bool,
}

/// Evaluated auto-exposure telemetry for one optical target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpticsAeTelemetry {
    pub exposure_us: u64,
    pub gain_q8: u16,
    pub anti_flicker_hz: u16,
    pub motion_blur_capped: bool,
    pub clipped_highlight_permille: u64,
}

/// Evaluated auto white-balance telemetry for one optical target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpticsAwbTelemetry {
    pub gains_q8: [u16; 3],
    pub cct_kelvin_est: u16,
    pub settled: bool,
}

/// One evaluated factory optics & AE/AWB target row, canonically sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOpticsRow {
    pub label: String,
    pub focus: OpticsFocusTelemetry,
    pub ae: OpticsAeTelemetry,
    pub awb: OpticsAwbTelemetry,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic factory optics & AE/AWB gate report (`optics-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOpticsGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub ceilings: McuOpticsCeilings,
    pub floor_sharpness_p50_x100: u64,
    pub peak_sharpness_max_x100: u64,
    pub all_focus_peaked: bool,
    pub worst_exposure_us: u64,
    pub worst_ae_gain_q8: u16,
    pub worst_highlight_clip_permille: u64,
    pub all_motion_blur_capped: bool,
    pub all_awb_settled: bool,
    pub representative_cct_kelvin: u16,
    pub targets: Vec<McuOpticsRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`optics-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOpticsGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub floor_sharpness_p50_x100: u64,
    pub peak_sharpness_max_x100: u64,
    pub all_focus_peaked: bool,
    pub worst_exposure_us: u64,
    pub worst_ae_gain_q8: u16,
    pub worst_highlight_clip_permille: u64,
    pub all_motion_blur_capped: bool,
    pub all_awb_settled: bool,
    pub representative_cct_kelvin: u16,
    pub ceilings: McuOpticsCeilings,
    pub receipt_sha256: String,
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn resolve_artifact_file(path: &Path) -> Result<PathBuf, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("stat artifact `{}`: {e}", path.display()))?;
    if meta.is_file() {
        return Ok(path.to_path_buf());
    }
    if !meta.is_dir() {
        return Err(format!(
            "artifact `{}` is not a file or directory",
            path.display()
        ));
    }
    let mut files = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries = std::fs::read_dir(&dir)
            .map_err(|e| format!("reading dir `{}`: {e}", dir.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("reading dir entry `{}`: {e}", dir.display()))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let ft = entry
                .file_type()
                .map_err(|e| format!("file_type `{}`: {e}", p.display()))?;
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() {
                files.push(p);
            }
        }
    }
    if files.len() == 1 {
        Ok(files.remove(0))
    } else {
        Err(format!(
            "expected exactly 1 file inside artifact tree `{}`, found {}",
            path.display(),
            files.len()
        ))
    }
}

/// Recursively rejects any forbidden `min` / `min_*` / `*_min` key anywhere in JSON.
pub fn reject_optics_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)?;
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let low = k.to_ascii_lowercase();
                if low == "min" || low.starts_with("min_") || low.ends_with("_min") {
                    let loc = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    return Err(format!(
                        "forbidden `min` metric key `{loc}` (only AVG/P50/P90/P99/MAX are permitted)"
                    ));
                }
                let next = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_optics_forbidden_min_keys(v, &next)?;
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let next = format!("{path}[{idx}]");
                reject_optics_forbidden_min_keys(item, &next)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Formats `x100` integer sharpness deterministically as `14.20`.
pub fn fmt_x100_2dp(v: u64) -> String {
    format!("{}.{:02}", v / 100, v % 100)
}

/// Formats permille (`0..=1000`) deterministically as percentage with 1 decimal place (`1.2%`).
pub fn fmt_permille_1dp(pm: u64) -> String {
    format!("{}.{}%", pm / 10, pm % 10)
}

/// Formats Q8.8 gain (`256 = 1.00x`) deterministically to 2 decimal places (`1.25x`).
pub fn fmt_gain_q8_2dp(q8: u16) -> String {
    let x100 = (u64::from(q8) * 100 + 128) / 256;
    format!("{}.{:02}x", x100 / 100, x100 % 100)
}

fn require_u64(
    obj: &serde_json::Map<String, Value>,
    keys: &[&str],
    ctx: &str,
) -> Result<u64, String> {
    for &k in keys {
        if let Some(v) = obj.get(k) {
            return v
                .as_u64()
                .ok_or_else(|| format!("{ctx}.{k} must be a non-negative integer"));
        }
    }
    Err(format!(
        "{ctx} missing required integer field `{}`",
        keys[0]
    ))
}

fn require_u16(
    obj: &serde_json::Map<String, Value>,
    keys: &[&str],
    ctx: &str,
) -> Result<u16, String> {
    let raw = require_u64(obj, keys, ctx)?;
    u16::try_from(raw).map_err(|_| format!("{ctx}.{} ({raw}) exceeds u16 range", keys[0]))
}

fn require_bool(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<bool, String> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{ctx} missing required boolean field `{key}`"))
}

fn validate_sharpness(s: &FocusSharpnessStatsX100, ctx: &str) -> Result<(), String> {
    if s.max_x100 == 0 {
        return Err(format!("{ctx}.sharpness.max must be > 0"));
    }
    if !(s.p50_x100 <= s.p90_x100 && s.p90_x100 <= s.p99_x100 && s.p99_x100 <= s.max_x100) {
        return Err(format!(
            "{ctx}.sharpness quantiles must be non-decreasing (p50={} <= p90={} <= p99={} <= max={})",
            s.p50_x100, s.p90_x100, s.p99_x100, s.max_x100
        ));
    }
    if s.avg_x100 > s.max_x100 {
        return Err(format!(
            "{ctx}.sharpness avg ({}) must not exceed max ({})",
            s.avg_x100, s.max_x100
        ));
    }
    Ok(())
}

fn validate_ae_hardware(ae: &OpticsAeTelemetry, ctx: &str) -> Result<(), String> {
    if ae.exposure_us == 0 {
        return Err(format!("{ctx}.ae.exposure_us must be >= 1"));
    }
    if ae.gain_q8 == 0 || ae.gain_q8 > OPTICS_GAIN_Q8_HW_CEILING {
        return Err(format!(
            "{ctx}.ae.gain_q8 ({}) must be in 1..={OPTICS_GAIN_Q8_HW_CEILING}",
            ae.gain_q8
        ));
    }
    if !matches!(ae.anti_flicker_hz, 0 | 50 | 60) {
        return Err(format!(
            "{ctx}.ae.anti_flicker_hz ({}) must be 0, 50, or 60",
            ae.anti_flicker_hz
        ));
    }
    if ae.clipped_highlight_permille > 1000 {
        return Err(format!(
            "{ctx}.ae.clipped_highlight_permille ({}) must be in 0..=1000",
            ae.clipped_highlight_permille
        ));
    }
    Ok(())
}

fn validate_awb_hardware(awb: &OpticsAwbTelemetry, ctx: &str) -> Result<(), String> {
    for (ch, g) in ["R", "G", "B"].iter().zip(awb.gains_q8) {
        if g == 0 || g > OPTICS_GAIN_Q8_HW_CEILING {
            return Err(format!(
                "{ctx}.awb.gains_q8[{ch}] ({g}) must be in 1..={OPTICS_GAIN_Q8_HW_CEILING}"
            ));
        }
    }
    if awb.cct_kelvin_est < OPTICS_CCT_FLOOR_KELVIN
        || awb.cct_kelvin_est > OPTICS_CCT_CEILING_KELVIN
    {
        return Err(format!(
            "{ctx}.awb.cct_kelvin_est ({}) must be in {OPTICS_CCT_FLOOR_KELVIN}..={OPTICS_CCT_CEILING_KELVIN}",
            awb.cct_kelvin_est
        ));
    }
    Ok(())
}

fn parse_focus(val: &Value, ctx: &str) -> Result<OpticsFocusTelemetry, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx}.focus must be a JSON object"))?;
    let sharp_obj = obj
        .get("sharpness")
        .or_else(|| obj.get("sharpness_x100"))
        .and_then(Value::as_object)
        .unwrap_or(obj);
    let sharpness = FocusSharpnessStatsX100 {
        avg_x100: require_u64(sharp_obj, &["avg", "avg_x100"], &format!("{ctx}.focus"))?,
        p50_x100: require_u64(sharp_obj, &["p50", "p50_x100"], &format!("{ctx}.focus"))?,
        p90_x100: require_u64(sharp_obj, &["p90", "p90_x100"], &format!("{ctx}.focus"))?,
        p99_x100: require_u64(sharp_obj, &["p99", "p99_x100"], &format!("{ctx}.focus"))?,
        max_x100: require_u64(sharp_obj, &["max", "max_x100"], &format!("{ctx}.focus"))?,
    };
    validate_sharpness(&sharpness, ctx)?;
    let peaked = require_bool(obj, "peaked", &format!("{ctx}.focus"))?;
    Ok(OpticsFocusTelemetry { sharpness, peaked })
}

fn parse_ae(val: &Value, ctx: &str) -> Result<OpticsAeTelemetry, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx}.ae must be a JSON object"))?;
    let ae = OpticsAeTelemetry {
        exposure_us: require_u64(obj, &["exposure_us"], &format!("{ctx}.ae"))?,
        gain_q8: require_u16(obj, &["gain_q8"], &format!("{ctx}.ae"))?,
        anti_flicker_hz: require_u16(obj, &["anti_flicker_hz"], &format!("{ctx}.ae"))?,
        motion_blur_capped: require_bool(obj, "motion_blur_capped", &format!("{ctx}.ae"))?,
        clipped_highlight_permille: require_u64(
            obj,
            &["clipped_highlight_permille"],
            &format!("{ctx}.ae"),
        )?,
    };
    validate_ae_hardware(&ae, ctx)?;
    Ok(ae)
}

fn parse_awb(val: &Value, ctx: &str) -> Result<OpticsAwbTelemetry, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx}.awb must be a JSON object"))?;
    let arr = obj
        .get("gains_q8")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{ctx}.awb missing required 3-element array `gains_q8`"))?;
    if arr.len() != 3 {
        return Err(format!(
            "{ctx}.awb.gains_q8 must have exactly 3 elements [R, G, B], got {}",
            arr.len()
        ));
    }
    let mut gains_q8 = [0u16; 3];
    for (idx, item) in arr.iter().enumerate() {
        let raw = item
            .as_u64()
            .ok_or_else(|| format!("{ctx}.awb.gains_q8[{idx}] must be a non-negative integer"))?;
        gains_q8[idx] = u16::try_from(raw)
            .map_err(|_| format!("{ctx}.awb.gains_q8[{idx}] ({raw}) exceeds u16 range"))?;
    }
    let cct_kelvin_est = require_u16(obj, &["cct_kelvin_est"], &format!("{ctx}.awb"))?;
    let settled = require_bool(obj, "settled", &format!("{ctx}.awb"))?;
    let awb = OpticsAwbTelemetry {
        gains_q8,
        cct_kelvin_est,
        settled,
    };
    validate_awb_hardware(&awb, ctx)?;
    Ok(awb)
}

fn evaluate_row_violations(row: &McuOpticsRow, ceilings: McuOpticsCeilings) -> Vec<String> {
    let mut v = Vec::new();
    if ceilings.sharpness_floor_x100 > 0
        && row.focus.sharpness.p50_x100 < ceilings.sharpness_floor_x100
    {
        v.push(format!(
            "target `{}` focus sharpness p50 {} below floor {}",
            row.label,
            fmt_x100_2dp(row.focus.sharpness.p50_x100),
            fmt_x100_2dp(ceilings.sharpness_floor_x100)
        ));
    }
    if ceilings.require_peaked && !row.focus.peaked {
        v.push(format!("target `{}` focus.peaked is false", row.label));
    }
    if row.ae.clipped_highlight_permille > ceilings.max_highlight_clip_permille {
        v.push(format!(
            "target `{}` clipped_highlight_permille {} exceeds ceiling {}",
            row.label, row.ae.clipped_highlight_permille, ceilings.max_highlight_clip_permille
        ));
    }
    for (ch, g) in ["R", "G", "B"].iter().zip(row.awb.gains_q8) {
        if g < ceilings.awb_gain_floor_q8 || g > ceilings.awb_gain_ceiling_q8 {
            v.push(format!(
                "target `{}` awb.gains_q8[{ch}] {g} outside {}..={}",
                row.label, ceilings.awb_gain_floor_q8, ceilings.awb_gain_ceiling_q8
            ));
        }
    }
    if ceilings.require_awb_settled && !row.awb.settled {
        v.push(format!("target `{}` awb.settled is false", row.label));
    }
    v
}

/// Evaluates raw optical bench telemetry JSON into a deterministic [`McuOpticsGateReport`]
/// and Markdown summary.
pub fn evaluate_mcu_optics_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuOpticsCeilings,
) -> Result<(McuOpticsGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }
    ceilings.validate()?;

    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing optics input JSON: {e}"))?;
    reject_optics_forbidden_min_keys(&val, "")?;

    let raw_targets: Vec<&Value> = if let Some(arr) = val.get("targets").and_then(Value::as_array) {
        arr.iter().collect()
    } else if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if val.is_object() {
        vec![&val]
    } else {
        return Err(
            "optics JSON must be an object with `targets`, a target object, or an array of targets"
                .into(),
        );
    };
    if raw_targets.is_empty() {
        return Err("optics JSON must contain at least one target".into());
    }

    let mut seen_labels = BTreeSet::new();
    let mut rows = Vec::with_capacity(raw_targets.len());

    for (idx, item) in raw_targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        let obj = item
            .as_object()
            .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
        let label = obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{ctx} missing required non-empty string `label`"))?
            .to_string();
        if !seen_labels.insert(label.clone()) {
            return Err(format!("duplicate target label `{label}`"));
        }

        let focus_val = obj
            .get("focus")
            .ok_or_else(|| format!("{ctx} missing required object field `focus`"))?;
        let ae_val = obj
            .get("ae")
            .ok_or_else(|| format!("{ctx} missing required object field `ae`"))?;
        let awb_val = obj
            .get("awb")
            .ok_or_else(|| format!("{ctx} missing required object field `awb`"))?;

        let focus = parse_focus(focus_val, &ctx)?;
        let ae = parse_ae(ae_val, &ctx)?;
        let awb = parse_awb(awb_val, &ctx)?;

        let mut row = McuOpticsRow {
            label,
            focus,
            ae,
            awb,
            passed: true,
            violations: Vec::new(),
        };
        row.violations = evaluate_row_violations(&row, ceilings);
        row.passed = row.violations.is_empty();
        rows.push(row);
    }

    rows.sort_by(|a, b| a.label.cmp(&b.label));

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut floor_sharpness_p50_x100 = u64::MAX;
    let mut peak_sharpness_max_x100 = 0u64;
    let mut all_focus_peaked = true;
    let mut worst_exposure_us = 0u64;
    let mut worst_ae_gain_q8 = 0u16;
    let mut worst_highlight_clip_permille = 0u64;
    let mut all_motion_blur_capped = true;
    let mut all_awb_settled = true;
    let mut all_violations = Vec::new();

    for r in &rows {
        if r.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
        }
        floor_sharpness_p50_x100 = floor_sharpness_p50_x100.min(r.focus.sharpness.p50_x100);
        peak_sharpness_max_x100 = peak_sharpness_max_x100.max(r.focus.sharpness.max_x100);
        all_focus_peaked &= r.focus.peaked;
        worst_exposure_us = worst_exposure_us.max(r.ae.exposure_us);
        worst_ae_gain_q8 = worst_ae_gain_q8.max(r.ae.gain_q8);
        worst_highlight_clip_permille =
            worst_highlight_clip_permille.max(r.ae.clipped_highlight_permille);
        all_motion_blur_capped &= r.ae.motion_blur_capped;
        all_awb_settled &= r.awb.settled;
        all_violations.extend(r.violations.iter().cloned());
    }

    let representative_cct_kelvin = rows[0].awb.cct_kelvin_est;
    let ok = failed_targets == 0 && all_violations.is_empty();

    let report = McuOpticsGateReport {
        format: MCU_OPTICS_GATE_FORMAT.into(),
        version: MCU_OPTICS_GATE_VERSION,
        product: product.to_string(),
        pass: ok,
        passed: ok,
        verified: ok,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        ceilings,
        floor_sharpness_p50_x100,
        peak_sharpness_max_x100,
        all_focus_peaked,
        worst_exposure_us,
        worst_ae_gain_q8,
        worst_highlight_clip_permille,
        all_motion_blur_capped,
        all_awb_settled,
        representative_cct_kelvin,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_optics_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic, host-path-free Markdown summary for [`McuOpticsGateReport`].
pub fn render_mcu_optics_gate_markdown(r: &McuOpticsGateReport) -> String {
    let mut out = String::new();
    let badge = if r.pass && r.verified { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# Factory Optics & AE/AWB Readiness Gate (`{}`) — {badge}\n",
        r.product
    );
    let _ = writeln!(
        out,
        "- **Targets:** {}/{} passed | **Focus Peaked:** {} | **Sharpness P50 Floor:** {} (Peak MAX {})",
        r.passed_targets,
        r.target_count,
        r.all_focus_peaked,
        fmt_x100_2dp(r.floor_sharpness_p50_x100),
        fmt_x100_2dp(r.peak_sharpness_max_x100)
    );
    let _ = writeln!(
        out,
        "- **AE:** Worst Exposure {} us | Worst Gain {} | Highlight Clip {} | Blur Capped: {}",
        r.worst_exposure_us,
        fmt_gain_q8_2dp(r.worst_ae_gain_q8),
        fmt_permille_1dp(r.worst_highlight_clip_permille),
        r.all_motion_blur_capped
    );
    let _ = writeln!(
        out,
        "- **AWB:** Settled: {} | Representative CCT: {} K\n",
        r.all_awb_settled, r.representative_cct_kelvin
    );
    out.push_str("| Target | Sharpness AVG / P50 / P90 / P99 / MAX | Peaked | Exposure (us) | Gain | Flicker | Blur Cap | Clip | AWB Gains (Q8) | CCT (K) | Settled | Status |\n");
    out.push_str("|---|---|---|---:|---:|---:|---|---:|---|---:|---|---|\n");
    for t in &r.targets {
        let status = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | {} / {} / {} / {} / {} | {} | {} | {} | {} Hz | {} | {} | [{}, {}, {}] | {} | {} | {} |",
            t.label,
            fmt_x100_2dp(t.focus.sharpness.avg_x100),
            fmt_x100_2dp(t.focus.sharpness.p50_x100),
            fmt_x100_2dp(t.focus.sharpness.p90_x100),
            fmt_x100_2dp(t.focus.sharpness.p99_x100),
            fmt_x100_2dp(t.focus.sharpness.max_x100),
            if t.focus.peaked { "yes" } else { "no" },
            t.ae.exposure_us,
            fmt_gain_q8_2dp(t.ae.gain_q8),
            t.ae.anti_flicker_hz,
            if t.ae.motion_blur_capped { "yes" } else { "no" },
            fmt_permille_1dp(t.ae.clipped_highlight_permille),
            t.awb.gains_q8[0],
            t.awb.gains_q8[1],
            t.awb.gains_q8[2],
            t.awb.cct_kelvin_est,
            if t.awb.settled { "yes" } else { "no" },
            status
        );
    }
    if !r.violations.is_empty() {
        out.push_str("\n## Violations\n\n");
        for v in &r.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

/// Pure-Rust fail-closed offline verifier for `optics-gate.json`.
pub fn verify_mcu_optics_gate_bytes(
    receipt_bytes: &[u8],
    expected_ceilings: McuOpticsCeilings,
) -> Result<McuOpticsGateVerifyReport, String> {
    expected_ceilings.validate()?;

    let val: Value =
        serde_json::from_slice(receipt_bytes).map_err(|e| format!("parsing {REPORT_FILE}: {e}"))?;
    reject_optics_forbidden_min_keys(&val, "optics-gate")?;

    let r: McuOpticsGateReport =
        serde_json::from_value(val).map_err(|e| format!("deserializing {REPORT_FILE}: {e}"))?;
    if r.format != MCU_OPTICS_GATE_FORMAT || r.version != MCU_OPTICS_GATE_VERSION {
        return Err(format!(
            "{REPORT_FILE} has format `{}` v{}, expected `{MCU_OPTICS_GATE_FORMAT}` v{MCU_OPTICS_GATE_VERSION}",
            r.format, r.version
        ));
    }
    if r.product.trim().is_empty() {
        return Err(format!("{REPORT_FILE} has empty `product`"));
    }
    if !r.pass || !r.passed || !r.verified {
        return Err(format!(
            "{REPORT_FILE} is not passing (pass={}, passed={}, verified={})",
            r.pass, r.passed, r.verified
        ));
    }
    if r.targets.is_empty() || r.target_count != r.targets.len() {
        return Err(format!(
            "{REPORT_FILE} target_count ({}) does not match targets len ({})",
            r.target_count,
            r.targets.len()
        ));
    }

    let mut seen = BTreeSet::new();
    let mut prev_label: Option<&str> = None;
    let mut floor_p50 = u64::MAX;
    let mut peak_max = 0u64;
    let mut all_peaked = true;
    let mut worst_exp = 0u64;
    let mut worst_gain = 0u16;
    let mut worst_clip = 0u64;
    let mut all_blur = true;
    let mut all_settled = true;

    for row in &r.targets {
        if row.label.trim().is_empty() || !seen.insert(row.label.as_str()) {
            return Err(format!(
                "{REPORT_FILE} has invalid or duplicate target label `{}`",
                row.label
            ));
        }
        if let Some(prev) = prev_label
            && prev > row.label.as_str()
        {
            return Err(format!("{REPORT_FILE} targets are not canonically sorted"));
        }
        prev_label = Some(row.label.as_str());

        validate_sharpness(&row.focus.sharpness, &row.label)?;
        validate_ae_hardware(&row.ae, &row.label)?;
        validate_awb_hardware(&row.awb, &row.label)?;
        if !row.passed || !row.violations.is_empty() {
            return Err(format!("{REPORT_FILE} target `{}` did not pass", row.label));
        }

        let recheck = evaluate_row_violations(row, expected_ceilings);
        if !recheck.is_empty() {
            return Err(format!(
                "{REPORT_FILE} violates verifier ceilings: {}",
                recheck.join("; ")
            ));
        }

        floor_p50 = floor_p50.min(row.focus.sharpness.p50_x100);
        peak_max = peak_max.max(row.focus.sharpness.max_x100);
        all_peaked &= row.focus.peaked;
        worst_exp = worst_exp.max(row.ae.exposure_us);
        worst_gain = worst_gain.max(row.ae.gain_q8);
        worst_clip = worst_clip.max(row.ae.clipped_highlight_permille);
        all_blur &= row.ae.motion_blur_capped;
        all_settled &= row.awb.settled;
    }

    let rep_cct = r.targets[0].awb.cct_kelvin_est;
    if r.passed_targets != r.targets.len()
        || r.failed_targets != 0
        || r.floor_sharpness_p50_x100 != floor_p50
        || r.peak_sharpness_max_x100 != peak_max
        || r.all_focus_peaked != all_peaked
        || r.worst_exposure_us != worst_exp
        || r.worst_ae_gain_q8 != worst_gain
        || r.worst_highlight_clip_permille != worst_clip
        || r.all_motion_blur_capped != all_blur
        || r.all_awb_settled != all_settled
        || r.representative_cct_kelvin != rep_cct
        || !r.violations.is_empty()
    {
        return Err(format!(
            "{REPORT_FILE} aggregate metrics do not match target rows"
        ));
    }

    Ok(McuOpticsGateVerifyReport {
        format: MCU_OPTICS_GATE_VERIFY_FORMAT.into(),
        version: MCU_OPTICS_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: r.product,
        target_count: r.target_count,
        floor_sharpness_p50_x100: floor_p50,
        peak_sharpness_max_x100: peak_max,
        all_focus_peaked: all_peaked,
        worst_exposure_us: worst_exp,
        worst_ae_gain_q8: worst_gain,
        worst_highlight_clip_permille: worst_clip,
        all_motion_blur_capped: all_blur,
        all_awb_settled: all_settled,
        representative_cct_kelvin: rep_cct,
        ceilings: expected_ceilings,
        receipt_sha256: Digest::of_bytes(receipt_bytes).hex(),
    })
}

/// Pure-Rust zero-external-tool factory optics & AE/AWB readiness gate.
#[node(
    id = "gaia.report.mcu-optics-gate",
    inputs(
        store,
        optics_json,
        product,
        sharpness_floor_x100,
        max_highlight_clip_permille,
        awb_gain_floor_q8,
        awb_gain_ceiling_q8,
        require_peaked,
        require_awb_settled,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_optics_gate(
    store: &str,
    optics_json: Artifact,
    product: &str,
    sharpness_floor_x100: u64,
    max_highlight_clip_permille: u64,
    awb_gain_floor_q8: u64,
    awb_gain_ceiling_q8: u64,
    require_peaked: bool,
    require_awb_settled: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let floor_q8 = u16::try_from(awb_gain_floor_q8).map_err(|_| {
        fail(format!(
            "`awb_gain_floor_q8` ({awb_gain_floor_q8}) exceeds u16"
        ))
    })?;
    let ceil_q8 = u16::try_from(awb_gain_ceiling_q8).map_err(|_| {
        fail(format!(
            "`awb_gain_ceiling_q8` ({awb_gain_ceiling_q8}) exceeds u16"
        ))
    })?;
    let ceilings = McuOpticsCeilings {
        sharpness_floor_x100,
        max_highlight_clip_permille,
        awb_gain_floor_q8: floor_q8,
        awb_gain_ceiling_q8: ceil_q8,
        require_peaked,
        require_awb_settled,
    };
    ceilings.validate().map_err(fail)?;

    let in_obj = optics_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`optics_json` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product.trim())
        .config("sharpness_floor_x100", sharpness_floor_x100.to_string())
        .config(
            "max_highlight_clip_permille",
            max_highlight_clip_permille.to_string(),
        )
        .config("awb_gain_floor_q8", floor_q8.to_string())
        .config("awb_gain_ceiling_q8", ceil_q8.to_string())
        .config("require_peaked", require_peaked.to_string())
        .config("require_awb_settled", require_awb_settled.to_string())
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("optics_json", in_obj.digest)
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let raw = std::fs::read(resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?)
                .map_err(|e| fail(format!("reading optics_json: {e}")))?;
            let (report, md) = evaluate_mcu_optics_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "factory optics gate failed for `{}`: {}",
                    report.product,
                    report.violations.join("; ")
                )));
            }
            let mut json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            json.push(b'\n');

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

/// Fail-closed verifier independently validating `optics-gate.json` against
/// sharpness floor, highlight clipping ceiling, AWB gain bounds, focus-peaked
/// and AWB-settled flags, quantile monotonicity, and zero `min` keys.
#[node(
    id = "gaia.check.mcu-optics-gate",
    inputs(
        store,
        receipt,
        sharpness_floor_x100,
        max_highlight_clip_permille,
        awb_gain_floor_q8,
        awb_gain_ceiling_q8,
        require_peaked,
        require_awb_settled
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_optics_gate(
    store: &str,
    receipt: Artifact,
    sharpness_floor_x100: u64,
    max_highlight_clip_permille: u64,
    awb_gain_floor_q8: u64,
    awb_gain_ceiling_q8: u64,
    require_peaked: bool,
    require_awb_settled: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let floor_q8 = u16::try_from(awb_gain_floor_q8).map_err(|_| {
        fail(format!(
            "`awb_gain_floor_q8` ({awb_gain_floor_q8}) exceeds u16"
        ))
    })?;
    let ceil_q8 = u16::try_from(awb_gain_ceiling_q8).map_err(|_| {
        fail(format!(
            "`awb_gain_ceiling_q8` ({awb_gain_ceiling_q8}) exceeds u16"
        ))
    })?;
    let ceilings = McuOpticsCeilings {
        sharpness_floor_x100,
        max_highlight_clip_permille,
        awb_gain_floor_q8: floor_q8,
        awb_gain_ceiling_q8: ceil_q8,
        require_peaked,
        require_awb_settled,
    };
    ceilings.validate().map_err(fail)?;

    let rec_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config("sharpness_floor_x100", sharpness_floor_x100.to_string())
        .config(
            "max_highlight_clip_permille",
            max_highlight_clip_permille.to_string(),
        )
        .config("awb_gain_floor_q8", floor_q8.to_string())
        .config("awb_gain_ceiling_q8", ceil_q8.to_string())
        .config("require_peaked", require_peaked.to_string())
        .config("require_awb_settled", require_awb_settled.to_string())
        .input("receipt", rec_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw = std::fs::read(resolve_artifact_file(&store.path(&rec_obj)).map_err(fail)?)
                .map_err(|e| fail(format!("reading receipt: {e}")))?;
            let verified = verify_mcu_optics_gate_bytes(&raw, ceilings).map_err(fail)?;
            let mut json = serde_json::to_vec_pretty(&verified)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            json.push(b'\n');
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

    fn sample_ceilings() -> McuOpticsCeilings {
        McuOpticsCeilings {
            sharpness_floor_x100: 600,
            max_highlight_clip_permille: 30,
            awb_gain_floor_q8: 160,
            awb_gain_ceiling_q8: 768,
            require_peaked: true,
            require_awb_settled: true,
        }
    }

    fn sample_input() -> Value {
        json!({
            "targets": [
                {
                    "label": "cam-rear",
                    "focus": {
                        "sharpness": { "avg": 1510, "p50": 1500, "p90": 1620, "p99": 1700, "max": 1750 },
                        "peaked": true
                    },
                    "ae": {
                        "exposure_us": 4000,
                        "gain_q8": 320,
                        "anti_flicker_hz": 60,
                        "motion_blur_capped": true,
                        "clipped_highlight_permille": 8
                    },
                    "awb": {
                        "gains_q8": [328, 256, 312],
                        "cct_kelvin_est": 5300,
                        "settled": true
                    }
                },
                {
                    "label": "cam-front",
                    "focus": {
                        "sharpness": { "avg": 1430, "p50": 1420, "p90": 1540, "p99": 1610, "max": 1680 },
                        "peaked": true
                    },
                    "ae": {
                        "exposure_us": 3800,
                        "gain_q8": 288,
                        "anti_flicker_hz": 60,
                        "motion_blur_capped": true,
                        "clipped_highlight_permille": 12
                    },
                    "awb": {
                        "gains_q8": [332, 256, 308],
                        "cct_kelvin_est": 5400,
                        "settled": true
                    }
                }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_factory_optics_gate_reproducibly() {
        let bytes = serde_json::to_vec_pretty(&sample_input()).expect("json");
        let (rep, md) =
            evaluate_mcu_optics_gate("demo-optics", &bytes, sample_ceilings()).expect("clean");
        assert!(rep.pass && rep.passed && rep.verified);
        assert_eq!(rep.target_count, 2);
        assert_eq!(rep.passed_targets, 2);
        assert_eq!(rep.failed_targets, 0);
        // Canonically sorted (`cam-front` before `cam-rear`).
        assert_eq!(rep.targets[0].label, "cam-front");
        assert_eq!(rep.targets[1].label, "cam-rear");
        assert_eq!(rep.floor_sharpness_p50_x100, 1420);
        assert_eq!(rep.peak_sharpness_max_x100, 1750);
        assert!(rep.all_focus_peaked);
        assert_eq!(rep.worst_exposure_us, 4000);
        assert_eq!(rep.worst_ae_gain_q8, 320);
        assert_eq!(rep.worst_highlight_clip_permille, 12);
        assert!(rep.all_motion_blur_capped);
        assert!(rep.all_awb_settled);
        assert_eq!(rep.representative_cct_kelvin, 5400);
        assert!(md.contains("PASS"));
        assert!(!md.to_ascii_lowercase().contains("min_"));

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("serialize");
        let ver = verify_mcu_optics_gate_bytes(&rep_bytes, sample_ceilings()).expect("verify");
        assert!(ver.pass && ver.verified);
        assert_eq!(ver.floor_sharpness_p50_x100, 1420);
        assert_eq!(ver.representative_cct_kelvin, 5400);

        // Stricter verifier floor fails closed even on a previously passing receipt.
        let strict = McuOpticsCeilings {
            sharpness_floor_x100: 1500,
            ..sample_ceilings()
        };
        let err = verify_mcu_optics_gate_bytes(&rep_bytes, strict)
            .expect_err("tighter sharpness floor must fail");
        assert!(err.contains("below floor"), "{err}");
    }

    #[test]
    fn fails_closed_on_min_keys_non_monotonic_sharpness_clipping_and_awb_bounds() {
        // Forbidden min key
        let mut bad_min = sample_input();
        bad_min["targets"][0]["focus"]["sharpness"]["min"] = json!(900);
        let err = evaluate_mcu_optics_gate(
            "demo",
            &serde_json::to_vec(&bad_min).expect("s"),
            sample_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // Non-monotonic sharpness quantiles
        let mut bad_mono = sample_input();
        bad_mono["targets"][0]["focus"]["sharpness"]["p90"] = json!(1800);
        let err = evaluate_mcu_optics_gate(
            "demo",
            &serde_json::to_vec(&bad_mono).expect("s"),
            sample_ceilings(),
        )
        .expect_err("non-monotonic sharpness must fail");
        assert!(err.contains("non-decreasing"), "{err}");

        // Invalid anti-flicker frequency
        let mut bad_hz = sample_input();
        bad_hz["targets"][0]["ae"]["anti_flicker_hz"] = json!(75);
        let err = evaluate_mcu_optics_gate(
            "demo",
            &serde_json::to_vec(&bad_hz).expect("s"),
            sample_ceilings(),
        )
        .expect_err("invalid anti_flicker_hz must fail");
        assert!(err.contains("must be 0, 50, or 60"), "{err}");

        // Low sharpness + unpeaked + high highlight clip + out-of-bounds AWB + unsettled AWB
        let mut bad = sample_input();
        bad["targets"][1]["focus"]["sharpness"] =
            json!({ "avg": 300, "p50": 280, "p90": 350, "p99": 400, "max": 450 });
        bad["targets"][1]["focus"]["peaked"] = json!(false);
        bad["targets"][1]["ae"]["clipped_highlight_permille"] = json!(95);
        bad["targets"][1]["awb"]["gains_q8"] = json!([920, 256, 120]);
        bad["targets"][1]["awb"]["settled"] = json!(false);
        let (rep, _) = evaluate_mcu_optics_gate(
            "demo",
            &serde_json::to_vec(&bad).expect("s"),
            sample_ceilings(),
        )
        .expect("evaluates violations");
        assert!(!rep.pass);
        assert_eq!(rep.failed_targets, 1);
        assert_eq!(rep.violations.len(), 6, "{:?}", rep.violations);
    }
}
