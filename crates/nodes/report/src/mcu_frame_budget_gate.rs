//! `gaia.report.mcu-frame-budget-gate` & `gaia.check.mcu-frame-budget-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe VSYNC frame-budget and fault-free
//! camera readiness gate (schemas `gaia.mcu-frame-budget-gate` v1 /
//! `gaia.mcu-frame-budget-gate-verify` v1).
//!
//! Aligns with Daedalus's `#![no_std]` `McuFrameBudgetGovernor` (stage timing
//! budgets, deadline overruns, deterministic discovery/encode shedding) and
//! `McuCameraFaultDetector` (`healthy | degraded | faulted | recovering |
//! latched_fault`, 7-bit hardware fault bitmask, bounded recovery attempts).
//! Strictly ingests `AVG / P50 / P90 / P99 / MAX` latency quantiles while
//! rejecting any forbidden `min` / `min_*` / `*_min` key anywhere in the JSON
//! input fail-closed.
//!
//! Fails closed when any target violates:
//! - `total_us` or `detect_us` quantile monotonicity (`p50 <= p90 <= p99 <= max`,
//!   `avg <= max`, `total_us.max > 0`, `detect_us.max <= total_us.max`)
//! - `target_period_us == 0`, `frames_total == 0`, `deadline_overruns > frames_total`,
//!   `shed_discovery_count > frames_total`, or `shed_encode_count > frames_total`
//! - `active_fault_mask` or `sticky_fault_mask` containing bits outside `0x007F`
//! - `detect_us.max > max_detect_us` (when ceiling > 0)
//! - `total_us.max > max_total_us` (when ceiling > 0)
//! - `overrun_permille > max_overrun_permille`
//! - `require_healthy_camera && camera_fault_state != healthy`
//! - `require_zero_active_faults && active_fault_mask != 0`
//! - `recovery_attempts > max_recovery_attempts`
//!
//! Emits deterministic, host-path-free, zero-timestamp `frame-budget-gate.json`
//! and `frame-budget-gate.md`, reproducible byte-for-byte across fresh stores
//! under `PATH=""`.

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

const REPORT_NAME: &str = "gaia.report.mcu-frame-budget-gate";
const CHECK_NAME: &str = "gaia.check.mcu-frame-budget-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "frame-budget-gate.json";
const SUMMARY_FILE: &str = "frame-budget-gate.md";
const VERIFY_FILE: &str = "frame-budget-gate-verify.json";

/// Schema identifier of [`McuFrameBudgetGateReport`].
pub const MCU_FRAME_BUDGET_GATE_FORMAT: &str = "gaia.mcu-frame-budget-gate";
/// Schema version of [`McuFrameBudgetGateReport`].
pub const MCU_FRAME_BUDGET_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuFrameBudgetGateVerifyReport`].
pub const MCU_FRAME_BUDGET_GATE_VERIFY_FORMAT: &str = "gaia.mcu-frame-budget-gate-verify";
/// Schema version of [`McuFrameBudgetGateVerifyReport`].
pub const MCU_FRAME_BUDGET_GATE_VERIFY_VERSION: u32 = 1;

/// Bitmask covering all 7 recognized Daedalus camera/frame fault bits (`0x007F`).
pub const CAM_FAULT_MASK_ALL: u16 = 0x007F;

const CAM_FAULT_LABELS: [(u16, &str); 7] = [
    (1 << 0, "csi_timeout"),
    (1 << 1, "blank_zero"),
    (1 << 2, "green_stall"),
    (1 << 3, "flat_constant"),
    (1 << 4, "static_bars"),
    (1 << 5, "bus_underrun"),
    (1 << 6, "fifo_overflow"),
];

/// Operational health state matching Daedalus `CameraFaultState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraFaultState {
    Healthy,
    Degraded,
    Faulted,
    Recovering,
    LatchedFault,
}

impl CameraFaultState {
    /// Parses a camera fault state label (`healthy`, `degraded`, `faulted`,
    /// `recovering`, or `latched_fault`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "healthy" => Ok(Self::Healthy),
            "degraded" => Ok(Self::Degraded),
            "faulted" => Ok(Self::Faulted),
            "recovering" => Ok(Self::Recovering),
            "latched_fault" => Ok(Self::LatchedFault),
            other => Err(format!(
                "unsupported `camera_fault_state` `{other}` (expected `healthy`, `degraded`, `faulted`, `recovering`, or `latched_fault`)"
            )),
        }
    }

    /// Canonical lowercase label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Faulted => "faulted",
            Self::Recovering => "recovering",
            Self::LatchedFault => "latched_fault",
        }
    }
}

/// Hard VSYNC frame-budget & camera-fault ceilings enforced by [`evaluate_mcu_frame_budget_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFrameBudgetCeilings {
    /// Hard ceiling on `detect_us.max_us` (`0` disables).
    pub max_detect_us: u64,
    /// Hard ceiling on `total_us.max_us` (`0` disables).
    pub max_total_us: u64,
    /// Maximum allowed deadline overrun rate in permille (`0..=1000`; `0` enforces zero overruns).
    pub max_overrun_permille: u64,
    /// When `true`, every target must report `camera_fault_state == healthy`.
    pub require_healthy_camera: bool,
    /// When `true`, every target must report `active_fault_mask == 0`.
    pub require_zero_active_faults: bool,
    /// Maximum allowed camera recovery attempts per target (`0` enforces zero recoveries).
    pub max_recovery_attempts: u64,
}

/// Microsecond distribution quantiles (`AVG / P50 / P90 / P99 / MAX` only — never `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameBudgetWindowUs {
    pub avg_us: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

/// One evaluated VSYNC frame-budget & camera-fault target row, sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFrameBudgetRow {
    pub label: String,
    pub target_period_us: u64,
    pub total_us: FrameBudgetWindowUs,
    pub detect_us: FrameBudgetWindowUs,
    pub deadline_overruns: u64,
    pub frames_total: u64,
    pub overrun_permille: u64,
    pub floor_fps_x10: u64,
    pub shed_discovery_count: u64,
    pub shed_encode_count: u64,
    pub camera_fault_state: CameraFaultState,
    pub active_fault_mask: u16,
    pub sticky_fault_mask: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_fault_names: Vec<String>,
    pub recovery_attempts: u64,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic VSYNC frame-budget & camera-fault readiness gate report (`frame-budget-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFrameBudgetGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub ceilings: McuFrameBudgetCeilings,
    pub all_camera_healthy: bool,
    pub worst_total_p99_us: u64,
    pub worst_total_max_us: u64,
    pub worst_detect_max_us: u64,
    pub worst_overrun_permille: u64,
    pub total_frames: u64,
    pub total_deadline_overruns: u64,
    pub total_shed_discovery: u64,
    pub total_shed_encode: u64,
    pub union_active_fault_mask: u16,
    pub union_sticky_fault_mask: u16,
    pub total_recovery_attempts: u64,
    pub worst_floor_fps_x10: u64,
    pub targets: Vec<McuFrameBudgetRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`frame-budget-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFrameBudgetGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub all_camera_healthy: bool,
    pub worst_total_p99_us: u64,
    pub worst_total_max_us: u64,
    pub worst_detect_max_us: u64,
    pub worst_overrun_permille: u64,
    pub total_frames: u64,
    pub total_deadline_overruns: u64,
    pub union_active_fault_mask: u16,
    pub union_sticky_fault_mask: u16,
    pub total_recovery_attempts: u64,
    pub ceilings: McuFrameBudgetCeilings,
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
pub fn reject_frame_budget_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)?;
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
                        "forbidden `min` frame-budget metric key `{loc}`: only AVG/P50/P90/P99/MAX are permitted"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_frame_budget_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let child = format!("{path}[{i}]");
                reject_frame_budget_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Decodes a 7-bit Daedalus camera fault bitmask into canonical fault names.
pub fn decode_camera_fault_mask(mask: u16) -> Vec<String> {
    CAM_FAULT_LABELS
        .iter()
        .filter(|&&(bit, _)| mask & bit != 0)
        .map(|&(_, name)| name.to_string())
        .collect()
}

/// Formats a permille value (`0..=1000`) as `"X.Y%"` (e.g. `5` -> `"0.5%"`).
pub fn fmt_overrun_permille_1dp(permille: u64) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
}

/// Formats a 16-bit camera fault mask as fixed-width lowercase hex (`0x0000`).
pub fn fmt_fault_mask_hex(mask: u16) -> String {
    format!("0x{mask:04x}")
}

/// Computes conservative ceiling permille (`0..=1000`) of deadline overruns over total frames.
pub fn compute_overrun_permille(deadline_overruns: u64, frames_total: u64) -> u64 {
    if deadline_overruns == 0 || frames_total == 0 {
        return 0;
    }
    let pm = (u128::from(deadline_overruns) * 1000).div_ceil(u128::from(frames_total));
    (pm as u64).min(1000)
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

fn require_fault_mask(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<u16, String> {
    let val = obj
        .get(key)
        .ok_or_else(|| format!("{ctx} missing required field `{key}`"))?;
    let raw: u64 = if let Some(n) = val.as_u64() {
        n
    } else if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        let hex = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .ok_or_else(|| {
                format!("{ctx}.{key} string `{trimmed}` must be a `0x`-prefixed hex mask")
            })?;
        u64::from_str_radix(hex, 16)
            .map_err(|e| format!("{ctx}.{key} invalid hex mask `{trimmed}`: {e}"))?
    } else {
        return Err(format!(
            "{ctx}.{key} must be a non-negative integer or `0x`-prefixed hex mask"
        ));
    };
    let mask = u16::try_from(raw)
        .map_err(|_| format!("{ctx}.{key} {raw} exceeds 16-bit fault mask range"))?;
    if mask & !CAM_FAULT_MASK_ALL != 0 {
        return Err(format!(
            "{ctx}.{key} 0x{mask:04x} has unknown fault bits outside 0x{CAM_FAULT_MASK_ALL:04x}"
        ));
    }
    Ok(mask)
}

fn parse_window(
    val: &Value,
    ctx: &str,
    require_nonzero_max: bool,
) -> Result<FrameBudgetWindowUs, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
    let avg_us = require_u64(obj, &["avg_us", "avg"], ctx)?;
    let p50_us = require_u64(obj, &["p50_us", "p50"], ctx)?;
    let p90_us = require_u64(obj, &["p90_us", "p90"], ctx)?;
    let p99_us = require_u64(obj, &["p99_us", "p99"], ctx)?;
    let max_us = require_u64(obj, &["max_us", "max"], ctx)?;
    if require_nonzero_max && max_us == 0 {
        return Err(format!("{ctx}.max_us must be > 0"));
    }
    if !(p50_us <= p90_us && p90_us <= p99_us && p99_us <= max_us) {
        return Err(format!(
            "{ctx} quantiles are non-monotonic: p50={p50_us}, p90={p90_us}, p99={p99_us}, max={max_us}"
        ));
    }
    if avg_us > max_us {
        return Err(format!("{ctx}.avg_us ({avg_us}) exceeds max_us ({max_us})"));
    }
    Ok(FrameBudgetWindowUs {
        avg_us,
        p50_us,
        p90_us,
        p99_us,
        max_us,
    })
}

fn validate_ceilings(ceilings: McuFrameBudgetCeilings) -> Result<(), String> {
    if ceilings.max_overrun_permille > 1000 {
        return Err(format!(
            "max_overrun_permille ({}) must be <= 1000",
            ceilings.max_overrun_permille
        ));
    }
    Ok(())
}

fn evaluate_row_violations(
    row: &McuFrameBudgetRow,
    ceilings: McuFrameBudgetCeilings,
) -> Vec<String> {
    let mut v = Vec::new();
    if ceilings.max_detect_us > 0 && row.detect_us.max_us > ceilings.max_detect_us {
        v.push(format!(
            "target `{}` detect_us.max {}us exceeds ceiling {}us",
            row.label, row.detect_us.max_us, ceilings.max_detect_us
        ));
    }
    if ceilings.max_total_us > 0 && row.total_us.max_us > ceilings.max_total_us {
        v.push(format!(
            "target `{}` total_us.max {}us exceeds ceiling {}us",
            row.label, row.total_us.max_us, ceilings.max_total_us
        ));
    }
    if row.overrun_permille > ceilings.max_overrun_permille {
        v.push(format!(
            "target `{}` overrun_permille {} ({}) exceeds ceiling {} ({})",
            row.label,
            row.overrun_permille,
            fmt_overrun_permille_1dp(row.overrun_permille),
            ceilings.max_overrun_permille,
            fmt_overrun_permille_1dp(ceilings.max_overrun_permille)
        ));
    }
    if ceilings.require_healthy_camera && row.camera_fault_state != CameraFaultState::Healthy {
        v.push(format!(
            "target `{}` camera_fault_state `{}` is not `healthy`",
            row.label,
            row.camera_fault_state.as_str()
        ));
    }
    if ceilings.require_zero_active_faults && row.active_fault_mask != 0 {
        v.push(format!(
            "target `{}` active_fault_mask {} ({}) is non-zero",
            row.label,
            fmt_fault_mask_hex(row.active_fault_mask),
            row.active_fault_names.join(",")
        ));
    }
    if row.recovery_attempts > ceilings.max_recovery_attempts {
        v.push(format!(
            "target `{}` recovery_attempts {} exceeds ceiling {}",
            row.label, row.recovery_attempts, ceilings.max_recovery_attempts
        ));
    }
    v
}

/// Evaluates raw VSYNC frame-budget & camera-fault JSON into a deterministic
/// [`McuFrameBudgetGateReport`] and Markdown summary.
pub fn evaluate_mcu_frame_budget_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuFrameBudgetCeilings,
) -> Result<(McuFrameBudgetGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }
    validate_ceilings(ceilings)?;

    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing frame-budget input JSON: {e}"))?;
    reject_frame_budget_forbidden_min_keys(&val, "")?;

    let raw_targets: Vec<&Value> = if let Some(arr) = val.get("targets").and_then(Value::as_array) {
        arr.iter().collect()
    } else if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if val.is_object() {
        vec![&val]
    } else {
        return Err(
            "frame-budget JSON must be an object with `targets`, a target object, or an array of targets"
                .into(),
        );
    };
    if raw_targets.is_empty() {
        return Err("frame-budget JSON must contain at least one target".into());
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

        let target_period_us = require_u64(obj, &["target_period_us"], &ctx)?;
        if target_period_us == 0 {
            return Err(format!("{ctx}.target_period_us must be > 0"));
        }

        let total_val = obj
            .get("total_us")
            .ok_or_else(|| format!("{ctx} missing required object field `total_us`"))?;
        let total_us = parse_window(total_val, &format!("{ctx}.total_us"), true)?;

        let detect_val = obj
            .get("detect_us")
            .ok_or_else(|| format!("{ctx} missing required object field `detect_us`"))?;
        let detect_us = parse_window(detect_val, &format!("{ctx}.detect_us"), false)?;
        if detect_us.max_us > total_us.max_us {
            return Err(format!(
                "{ctx}.detect_us.max_us ({}) exceeds total_us.max_us ({})",
                detect_us.max_us, total_us.max_us
            ));
        }

        let frames_total = require_u64(obj, &["frames_total"], &ctx)?;
        if frames_total == 0 {
            return Err(format!("{ctx}.frames_total must be > 0"));
        }
        let deadline_overruns = require_u64(obj, &["deadline_overruns"], &ctx)?;
        if deadline_overruns > frames_total {
            return Err(format!(
                "{ctx}.deadline_overruns ({deadline_overruns}) must not exceed frames_total ({frames_total})"
            ));
        }
        let shed_discovery_count = require_u64(obj, &["shed_discovery_count"], &ctx)?;
        if shed_discovery_count > frames_total {
            return Err(format!(
                "{ctx}.shed_discovery_count ({shed_discovery_count}) must not exceed frames_total ({frames_total})"
            ));
        }
        let shed_encode_count = require_u64(obj, &["shed_encode_count"], &ctx)?;
        if shed_encode_count > frames_total {
            return Err(format!(
                "{ctx}.shed_encode_count ({shed_encode_count}) must not exceed frames_total ({frames_total})"
            ));
        }

        let state_raw = obj
            .get("camera_fault_state")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx} missing required string field `camera_fault_state`"))?;
        let camera_fault_state = CameraFaultState::parse(state_raw)?;

        let active_fault_mask = require_fault_mask(obj, "active_fault_mask", &ctx)?;
        let sticky_fault_mask = require_fault_mask(obj, "sticky_fault_mask", &ctx)?;
        let recovery_attempts = require_u64(obj, &["recovery_attempts"], &ctx)?;

        let overrun_permille = compute_overrun_permille(deadline_overruns, frames_total);
        let floor_fps_x10 = 10_000_000u64 / total_us.max_us;
        let active_fault_names = decode_camera_fault_mask(active_fault_mask);

        let mut row = McuFrameBudgetRow {
            label,
            target_period_us,
            total_us,
            detect_us,
            deadline_overruns,
            frames_total,
            overrun_permille,
            floor_fps_x10,
            shed_discovery_count,
            shed_encode_count,
            camera_fault_state,
            active_fault_mask,
            sticky_fault_mask,
            active_fault_names,
            recovery_attempts,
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
    let mut all_camera_healthy = true;
    let mut worst_total_p99_us = 0u64;
    let mut worst_total_max_us = 0u64;
    let mut worst_detect_max_us = 0u64;
    let mut worst_overrun_permille = 0u64;
    let mut total_frames = 0u64;
    let mut total_deadline_overruns = 0u64;
    let mut total_shed_discovery = 0u64;
    let mut total_shed_encode = 0u64;
    let mut union_active_fault_mask = 0u16;
    let mut union_sticky_fault_mask = 0u16;
    let mut total_recovery_attempts = 0u64;
    let mut all_violations = Vec::new();

    for r in &rows {
        if r.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
        }
        all_camera_healthy &= r.camera_fault_state == CameraFaultState::Healthy;
        worst_total_p99_us = worst_total_p99_us.max(r.total_us.p99_us);
        worst_total_max_us = worst_total_max_us.max(r.total_us.max_us);
        worst_detect_max_us = worst_detect_max_us.max(r.detect_us.max_us);
        worst_overrun_permille = worst_overrun_permille.max(r.overrun_permille);
        total_frames = total_frames.saturating_add(r.frames_total);
        total_deadline_overruns = total_deadline_overruns.saturating_add(r.deadline_overruns);
        total_shed_discovery = total_shed_discovery.saturating_add(r.shed_discovery_count);
        total_shed_encode = total_shed_encode.saturating_add(r.shed_encode_count);
        union_active_fault_mask |= r.active_fault_mask;
        union_sticky_fault_mask |= r.sticky_fault_mask;
        total_recovery_attempts = total_recovery_attempts.saturating_add(r.recovery_attempts);
        all_violations.extend(r.violations.iter().cloned());
    }

    let worst_floor_fps_x10 = 10_000_000u64.checked_div(worst_total_max_us).unwrap_or(0);
    let passed = failed_targets == 0 && all_violations.is_empty();
    let report = McuFrameBudgetGateReport {
        format: MCU_FRAME_BUDGET_GATE_FORMAT.into(),
        version: MCU_FRAME_BUDGET_GATE_VERSION,
        product: product.into(),
        pass: passed,
        passed,
        verified: passed,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        ceilings,
        all_camera_healthy,
        worst_total_p99_us,
        worst_total_max_us,
        worst_detect_max_us,
        worst_overrun_permille,
        total_frames,
        total_deadline_overruns,
        total_shed_discovery,
        total_shed_encode,
        union_active_fault_mask,
        union_sticky_fault_mask,
        total_recovery_attempts,
        worst_floor_fps_x10,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_frame_budget_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic, host-path-free PR-ready Markdown summary for [`McuFrameBudgetGateReport`].
pub fn render_mcu_frame_budget_gate_markdown(r: &McuFrameBudgetGateReport) -> String {
    let mut out = String::with_capacity(1024);
    let badge = if r.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# VSYNC Frame-Budget & Fault-Free Camera Gate — `{}` ({badge})",
        r.product
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- **Targets:** {}/{} passed | **All Camera Healthy:** {}",
        r.passed_targets,
        r.target_count,
        if r.all_camera_healthy { "yes" } else { "no" }
    );
    let _ = writeln!(
        out,
        "- **Worst Total P99 / MAX:** {} / {} us (floor {}.{} FPS) | **Worst Detect MAX:** {} us",
        r.worst_total_p99_us,
        r.worst_total_max_us,
        r.worst_floor_fps_x10 / 10,
        r.worst_floor_fps_x10 % 10,
        r.worst_detect_max_us
    );
    let _ = writeln!(
        out,
        "- **Deadline Overruns:** {}/{} (worst {}) | **Shed (Disc/Enc):** {}/{}",
        r.total_deadline_overruns,
        r.total_frames,
        fmt_overrun_permille_1dp(r.worst_overrun_permille),
        r.total_shed_discovery,
        r.total_shed_encode
    );
    let _ = writeln!(
        out,
        "- **Camera Fault Masks (Active / Sticky):** `{}` / `{}` | **Recovery Attempts:** {}",
        fmt_fault_mask_hex(r.union_active_fault_mask),
        fmt_fault_mask_hex(r.union_sticky_fault_mask),
        r.total_recovery_attempts
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Period (us) | Total P50 / P99 / MAX (us) | Detect P99 / MAX (us) | Overruns | Shed (D/E) | Camera | Active / Sticky | Recov | Status |"
    );
    let _ = writeln!(
        out,
        "| --- | ---: | ---: | ---: | ---: | ---: | --- | --- | ---: | --- |"
    );
    for t in &r.targets {
        let _ = writeln!(
            out,
            "| `{}` | {} | {} / {} / {} | {} / {} | {}/{} ({}) | {}/{} | `{}` | `{}` / `{}` | {} | {} |",
            t.label,
            t.target_period_us,
            t.total_us.p50_us,
            t.total_us.p99_us,
            t.total_us.max_us,
            t.detect_us.p99_us,
            t.detect_us.max_us,
            t.deadline_overruns,
            t.frames_total,
            fmt_overrun_permille_1dp(t.overrun_permille),
            t.shed_discovery_count,
            t.shed_encode_count,
            t.camera_fault_state.as_str(),
            fmt_fault_mask_hex(t.active_fault_mask),
            fmt_fault_mask_hex(t.sticky_fault_mask),
            t.recovery_attempts,
            if t.passed { "PASS" } else { "FAIL" }
        );
    }
    if !r.violations.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Violations");
        for v in &r.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

/// Fail-closed offline verifier for `frame-budget-gate.json` bytes.
pub fn verify_mcu_frame_budget_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuFrameBudgetCeilings,
) -> Result<McuFrameBudgetGateVerifyReport, String> {
    validate_ceilings(ceilings)?;
    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing frame-budget receipt JSON: {e}"))?;
    reject_frame_budget_forbidden_min_keys(&raw_val, "")?;

    let rep: McuFrameBudgetGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("deserializing frame-budget receipt: {e}"))?;

    if rep.format != MCU_FRAME_BUDGET_GATE_FORMAT || rep.version != MCU_FRAME_BUDGET_GATE_VERSION {
        return Err(format!(
            "unexpected format/version `{}` v{} (expected `{MCU_FRAME_BUDGET_GATE_FORMAT}` v{MCU_FRAME_BUDGET_GATE_VERSION})",
            rep.format, rep.version
        ));
    }
    if rep.product.trim().is_empty() {
        return Err("receipt `product` must not be empty".into());
    }
    if rep.targets.is_empty() || rep.target_count != rep.targets.len() {
        return Err(format!(
            "receipt `target_count` ({}) does not match targets len ({})",
            rep.target_count,
            rep.targets.len()
        ));
    }
    if !(rep.pass && rep.passed && rep.verified) {
        return Err(
            "frame-budget receipt reports failure (`pass`/`passed`/`verified` not all true)".into(),
        );
    }
    if !rep.violations.is_empty() || rep.failed_targets != 0 {
        return Err(format!(
            "frame-budget receipt has {} failed target(s) / {} violation(s)",
            rep.failed_targets,
            rep.violations.len()
        ));
    }

    let mut prev_label: Option<&str> = None;
    let mut all_camera_healthy = true;
    let mut worst_total_p99_us = 0u64;
    let mut worst_total_max_us = 0u64;
    let mut worst_detect_max_us = 0u64;
    let mut worst_overrun_permille = 0u64;
    let mut total_frames = 0u64;
    let mut total_deadline_overruns = 0u64;
    let mut total_shed_discovery = 0u64;
    let mut total_shed_encode = 0u64;
    let mut union_active_fault_mask = 0u16;
    let mut union_sticky_fault_mask = 0u16;
    let mut total_recovery_attempts = 0u64;

    for row in &rep.targets {
        if row.label.trim().is_empty() {
            return Err("receipt contains empty target label".into());
        }
        if let Some(prev) = prev_label
            && row.label.as_str() <= prev
        {
            return Err(format!(
                "receipt targets are not strictly sorted/unique (`{}` after `{prev}`)",
                row.label
            ));
        }
        prev_label = Some(&row.label);

        if row.target_period_us == 0 {
            return Err(format!("target `{}` has target_period_us == 0", row.label));
        }
        if row.total_us.max_us == 0 {
            return Err(format!("target `{}` has total_us.max_us == 0", row.label));
        }
        if !(row.total_us.p50_us <= row.total_us.p90_us
            && row.total_us.p90_us <= row.total_us.p99_us
            && row.total_us.p99_us <= row.total_us.max_us
            && row.total_us.avg_us <= row.total_us.max_us)
        {
            return Err(format!(
                "target `{}` has non-monotonic total_us quantiles",
                row.label
            ));
        }
        if !(row.detect_us.p50_us <= row.detect_us.p90_us
            && row.detect_us.p90_us <= row.detect_us.p99_us
            && row.detect_us.p99_us <= row.detect_us.max_us
            && row.detect_us.avg_us <= row.detect_us.max_us)
        {
            return Err(format!(
                "target `{}` has non-monotonic detect_us quantiles",
                row.label
            ));
        }
        if row.detect_us.max_us > row.total_us.max_us {
            return Err(format!(
                "target `{}` detect_us.max_us ({}) exceeds total_us.max_us ({})",
                row.label, row.detect_us.max_us, row.total_us.max_us
            ));
        }
        if row.frames_total == 0
            || row.deadline_overruns > row.frames_total
            || row.shed_discovery_count > row.frames_total
            || row.shed_encode_count > row.frames_total
        {
            return Err(format!(
                "target `{}` has inconsistent frame/overrun/shed counters",
                row.label
            ));
        }
        if row.active_fault_mask & !CAM_FAULT_MASK_ALL != 0
            || row.sticky_fault_mask & !CAM_FAULT_MASK_ALL != 0
        {
            return Err(format!(
                "target `{}` has unknown camera fault mask bits outside 0x{CAM_FAULT_MASK_ALL:04x}",
                row.label
            ));
        }
        let expected_pm = compute_overrun_permille(row.deadline_overruns, row.frames_total);
        if row.overrun_permille != expected_pm {
            return Err(format!(
                "target `{}` overrun_permille ({}) != recomputed ({expected_pm})",
                row.label, row.overrun_permille
            ));
        }
        let expected_fps_x10 = 10_000_000u64 / row.total_us.max_us;
        if row.floor_fps_x10 != expected_fps_x10 {
            return Err(format!(
                "target `{}` floor_fps_x10 ({}) != recomputed ({expected_fps_x10})",
                row.label, row.floor_fps_x10
            ));
        }
        if row.active_fault_names != decode_camera_fault_mask(row.active_fault_mask) {
            return Err(format!(
                "target `{}` active_fault_names do not match active_fault_mask {}",
                row.label,
                fmt_fault_mask_hex(row.active_fault_mask)
            ));
        }

        let viols = evaluate_row_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "frame-budget gate ceiling check failed: {}",
                viols.join("; ")
            ));
        }

        all_camera_healthy &= row.camera_fault_state == CameraFaultState::Healthy;
        worst_total_p99_us = worst_total_p99_us.max(row.total_us.p99_us);
        worst_total_max_us = worst_total_max_us.max(row.total_us.max_us);
        worst_detect_max_us = worst_detect_max_us.max(row.detect_us.max_us);
        worst_overrun_permille = worst_overrun_permille.max(row.overrun_permille);
        total_frames = total_frames.saturating_add(row.frames_total);
        total_deadline_overruns = total_deadline_overruns.saturating_add(row.deadline_overruns);
        total_shed_discovery = total_shed_discovery.saturating_add(row.shed_discovery_count);
        total_shed_encode = total_shed_encode.saturating_add(row.shed_encode_count);
        union_active_fault_mask |= row.active_fault_mask;
        union_sticky_fault_mask |= row.sticky_fault_mask;
        total_recovery_attempts = total_recovery_attempts.saturating_add(row.recovery_attempts);
    }

    let expected_worst_floor_fps_x10 = 10_000_000u64 / worst_total_max_us;
    if rep.all_camera_healthy != all_camera_healthy
        || rep.worst_total_p99_us != worst_total_p99_us
        || rep.worst_total_max_us != worst_total_max_us
        || rep.worst_detect_max_us != worst_detect_max_us
        || rep.worst_overrun_permille != worst_overrun_permille
        || rep.total_frames != total_frames
        || rep.total_deadline_overruns != total_deadline_overruns
        || rep.total_shed_discovery != total_shed_discovery
        || rep.total_shed_encode != total_shed_encode
        || rep.union_active_fault_mask != union_active_fault_mask
        || rep.union_sticky_fault_mask != union_sticky_fault_mask
        || rep.total_recovery_attempts != total_recovery_attempts
        || rep.worst_floor_fps_x10 != expected_worst_floor_fps_x10
    {
        return Err("frame-budget receipt summary fields do not match target rows".into());
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuFrameBudgetGateVerifyReport {
        format: MCU_FRAME_BUDGET_GATE_VERIFY_FORMAT.into(),
        version: MCU_FRAME_BUDGET_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: rep.product,
        target_count: rep.target_count,
        all_camera_healthy,
        worst_total_p99_us,
        worst_total_max_us,
        worst_detect_max_us,
        worst_overrun_permille,
        total_frames,
        total_deadline_overruns,
        union_active_fault_mask,
        union_sticky_fault_mask,
        total_recovery_attempts,
        ceilings,
        receipt_sha256,
    })
}

/// Evaluates real-time VSYNC frame-budget and camera-fault telemetry JSON and
/// emits deterministic `frame-budget-gate.json` (`gaia.mcu-frame-budget-gate`
/// v1) + `frame-budget-gate.md`.
#[node(
    id = "gaia.report.mcu-frame-budget-gate",
    inputs(
        store,
        frame_budget_json,
        product,
        max_detect_us,
        max_total_us,
        max_overrun_permille,
        require_healthy_camera,
        require_zero_active_faults,
        max_recovery_attempts,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_frame_budget_gate(
    store: &str,
    frame_budget_json: Artifact,
    product: &str,
    max_detect_us: i64,
    max_total_us: i64,
    max_overrun_permille: i64,
    require_healthy_camera: bool,
    require_zero_active_faults: bool,
    max_recovery_attempts: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let in_obj = frame_budget_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`frame_budget_json` artifact is not in the store".into()))?;
    let ceilings = McuFrameBudgetCeilings {
        max_detect_us: u64::try_from(max_detect_us)
            .map_err(|_| fail("`max_detect_us` must be >= 0".into()))?,
        max_total_us: u64::try_from(max_total_us)
            .map_err(|_| fail("`max_total_us` must be >= 0".into()))?,
        max_overrun_permille: u64::try_from(max_overrun_permille)
            .map_err(|_| fail("`max_overrun_permille` must be >= 0".into()))?,
        require_healthy_camera,
        require_zero_active_faults,
        max_recovery_attempts: u64::try_from(max_recovery_attempts)
            .map_err(|_| fail("`max_recovery_attempts` must be >= 0".into()))?,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("frame_budget_json", in_obj.digest)
        .config("product", product.trim())
        .config("max_detect_us", ceilings.max_detect_us.to_string())
        .config("max_total_us", ceilings.max_total_us.to_string())
        .config(
            "max_overrun_permille",
            ceilings.max_overrun_permille.to_string(),
        )
        .config("require_healthy_camera", require_healthy_camera.to_string())
        .config(
            "require_zero_active_faults",
            require_zero_active_faults.to_string(),
        )
        .config(
            "max_recovery_attempts",
            ceilings.max_recovery_attempts.to_string(),
        )
        .config("fail_on_violation", fail_on_violation.to_string())
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let input_file = resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?;
            let raw = std::fs::read(&input_file)
                .map_err(|e| fail(format!("reading frame_budget_json: {e}")))?;
            let (report, md) =
                evaluate_mcu_frame_budget_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "VSYNC frame-budget & camera gate failed for `{}`: {}",
                    report.product,
                    report.violations.join("; ")
                )));
            }
            let json_bytes = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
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
            kind: ArtifactKind::parse("report"),
            object: made.outputs["summary"].into(),
        },
    ))
}

/// Fail-closed offline verifier for `frame-budget-gate.json`, emitting
/// `frame-budget-gate-verify.json` (`gaia.mcu-frame-budget-gate-verify` v1).
#[node(
    id = "gaia.check.mcu-frame-budget-gate",
    inputs(
        store,
        receipt,
        max_detect_us,
        max_total_us,
        max_overrun_permille,
        require_healthy_camera,
        require_zero_active_faults,
        max_recovery_attempts
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_frame_budget_gate(
    store: &str,
    receipt: Artifact,
    max_detect_us: i64,
    max_total_us: i64,
    max_overrun_permille: i64,
    require_healthy_camera: bool,
    require_zero_active_faults: bool,
    max_recovery_attempts: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let rec_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;
    let ceilings = McuFrameBudgetCeilings {
        max_detect_us: u64::try_from(max_detect_us)
            .map_err(|_| fail("`max_detect_us` must be >= 0".into()))?,
        max_total_us: u64::try_from(max_total_us)
            .map_err(|_| fail("`max_total_us` must be >= 0".into()))?,
        max_overrun_permille: u64::try_from(max_overrun_permille)
            .map_err(|_| fail("`max_overrun_permille` must be >= 0".into()))?,
        require_healthy_camera,
        require_zero_active_faults,
        max_recovery_attempts: u64::try_from(max_recovery_attempts)
            .map_err(|_| fail("`max_recovery_attempts` must be >= 0".into()))?,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", rec_obj.digest)
        .config("max_detect_us", ceilings.max_detect_us.to_string())
        .config("max_total_us", ceilings.max_total_us.to_string())
        .config(
            "max_overrun_permille",
            ceilings.max_overrun_permille.to_string(),
        )
        .config("require_healthy_camera", require_healthy_camera.to_string())
        .config(
            "require_zero_active_faults",
            require_zero_active_faults.to_string(),
        )
        .config(
            "max_recovery_attempts",
            ceilings.max_recovery_attempts.to_string(),
        )
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let rec_file = resolve_artifact_file(&store.path(&rec_obj)).map_err(fail)?;
            let raw = std::fs::read(&rec_file)
                .map_err(|e| fail(format!("reading frame-budget receipt: {e}")))?;
            let verify = verify_mcu_frame_budget_gate_bytes(&raw, ceilings).map_err(fail)?;
            let json_bytes = serde_json::to_vec_pretty(&verify)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            write_file_0644(&work.dir().join(VERIFY_FILE), &json_bytes).map_err(fail)?;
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
    use serde_json::json;

    fn sample_ceilings() -> McuFrameBudgetCeilings {
        McuFrameBudgetCeilings {
            max_detect_us: 12_000,
            max_total_us: 33_333,
            max_overrun_permille: 5,
            require_healthy_camera: true,
            require_zero_active_faults: true,
            max_recovery_attempts: 0,
        }
    }

    fn sample_json() -> Value {
        json!({
            "targets": [
                {
                    "label": "cam-rear",
                    "target_period_us": 33333,
                    "total_us": { "avg": 15200, "p50": 14800, "p90": 18200, "p99": 20100, "max": 22400 },
                    "detect_us": { "avg": 4800, "p50": 4600, "p90": 5400, "p99": 5900, "max": 6100 },
                    "deadline_overruns": 0,
                    "frames_total": 3000,
                    "shed_discovery_count": 0,
                    "shed_encode_count": 1,
                    "camera_fault_state": "healthy",
                    "active_fault_mask": 0,
                    "sticky_fault_mask": 0,
                    "recovery_attempts": 0
                },
                {
                    "label": "cam-front",
                    "target_period_us": 33333,
                    "total_us": { "avg": 16800, "p50": 16200, "p90": 20400, "p99": 22900, "max": 24800 },
                    "detect_us": { "avg": 5100, "p50": 4900, "p90": 5800, "p99": 6200, "max": 6400 },
                    "deadline_overruns": 0,
                    "frames_total": 3000,
                    "shed_discovery_count": 0,
                    "shed_encode_count": 0,
                    "camera_fault_state": "healthy",
                    "active_fault_mask": "0x0000",
                    "sticky_fault_mask": "0x0000",
                    "recovery_attempts": 0
                }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_frame_budget_gate_reproducibly() {
        let bytes = serde_json::to_vec_pretty(&sample_json()).expect("json");
        let (rep, md) = evaluate_mcu_frame_budget_gate("demo", &bytes, sample_ceilings())
            .expect("clean frame-budget gate");
        assert!(rep.pass && rep.passed && rep.verified);
        assert!(rep.all_camera_healthy);
        assert_eq!(rep.target_count, 2);
        assert_eq!(rep.targets[0].label, "cam-front");
        assert_eq!(rep.targets[1].label, "cam-rear");
        assert_eq!(rep.worst_total_p99_us, 22_900);
        assert_eq!(rep.worst_total_max_us, 24_800);
        assert_eq!(rep.worst_detect_max_us, 6_400);
        assert_eq!(rep.worst_overrun_permille, 0);
        assert_eq!(rep.total_frames, 6_000);
        assert_eq!(rep.total_deadline_overruns, 0);
        assert_eq!(rep.total_shed_encode, 1);
        assert_eq!(rep.union_active_fault_mask, 0);
        assert_eq!(rep.worst_floor_fps_x10, 403);
        assert!(md.contains("PASS"));
        assert!(!md.contains("min_us"));

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("serialize");
        let verify = verify_mcu_frame_budget_gate_bytes(&rep_bytes, sample_ceilings())
            .expect("verify clean receipt");
        assert!(verify.verified && verify.pass);
        assert_eq!(verify.worst_total_max_us, 24_800);
        assert_eq!(verify.worst_detect_max_us, 6_400);
        assert_eq!(verify.receipt_sha256.len(), 64);
    }

    #[test]
    fn fails_closed_on_min_keys_overruns_faults_recoveries_and_non_monotonic() {
        let ceilings = sample_ceilings();

        // 1. Forbidden `min` key
        let mut bad_min = sample_json();
        bad_min["targets"][0]["total_us"]["min"] = json!(10000);
        let err = evaluate_mcu_frame_budget_gate(
            "demo",
            &serde_json::to_vec(&bad_min).expect("json"),
            ceilings,
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Non-monotonic quantiles
        let mut bad_mono = sample_json();
        bad_mono["targets"][0]["detect_us"] =
            json!({ "avg": 5000, "p50": 6000, "p90": 5500, "p99": 7000, "max": 8000 });
        let err = evaluate_mcu_frame_budget_gate(
            "demo",
            &serde_json::to_vec(&bad_mono).expect("json"),
            ceilings,
        )
        .expect_err("non-monotonic detect_us must fail");
        assert!(err.contains("non-monotonic"), "{err}");

        // 3. detect_us.max > total_us.max
        let mut bad_det_gt = sample_json();
        bad_det_gt["targets"][0]["detect_us"] =
            json!({ "avg": 20000, "p50": 20000, "p90": 22000, "p99": 23000, "max": 25000 });
        let err = evaluate_mcu_frame_budget_gate(
            "demo",
            &serde_json::to_vec(&bad_det_gt).expect("json"),
            ceilings,
        )
        .expect_err("detect > total must fail");
        assert!(err.contains("exceeds total_us.max_us"), "{err}");

        // 4. Unknown fault mask bits outside 0x007F
        let mut bad_mask = sample_json();
        bad_mask["targets"][0]["active_fault_mask"] = json!(0x0080);
        let err = evaluate_mcu_frame_budget_gate(
            "demo",
            &serde_json::to_vec(&bad_mask).expect("json"),
            ceilings,
        )
        .expect_err("unknown fault mask bit must fail");
        assert!(err.contains("unknown fault bits"), "{err}");

        // 5. Violations: overrun + detect ceiling + faulted camera + active fault + recovery
        let mut bad = sample_json();
        bad["targets"][0]["total_us"]["max"] = json!(36_000);
        bad["targets"][0]["detect_us"]["max"] = json!(14_500);
        bad["targets"][0]["deadline_overruns"] = json!(30);
        bad["targets"][0]["camera_fault_state"] = json!("faulted");
        bad["targets"][0]["active_fault_mask"] = json!(0x0005); // csi_timeout | green_stall
        bad["targets"][0]["recovery_attempts"] = json!(2);
        let (rep, _) = evaluate_mcu_frame_budget_gate(
            "demo",
            &serde_json::to_vec(&bad).expect("json"),
            ceilings,
        )
        .expect("evaluates violations");
        assert!(!rep.passed);
        assert_eq!(rep.failed_targets, 1);
        assert!(!rep.all_camera_healthy);
        assert_eq!(rep.union_active_fault_mask, 0x0005);
        assert_eq!(rep.violations.len(), 6);
        let joined = rep.violations.join(" | ");
        assert!(joined.contains("detect_us.max 14500us exceeds ceiling 12000us"));
        assert!(joined.contains("total_us.max 36000us exceeds ceiling 33333us"));
        assert!(joined.contains("overrun_permille 10 (1.0%) exceeds ceiling 5 (0.5%)"));
        assert!(joined.contains("camera_fault_state `faulted` is not `healthy`"));
        assert!(joined.contains("active_fault_mask 0x0005 (csi_timeout,green_stall) is non-zero"));
        assert!(joined.contains("recovery_attempts 2 exceeds ceiling 0"));
    }
}
