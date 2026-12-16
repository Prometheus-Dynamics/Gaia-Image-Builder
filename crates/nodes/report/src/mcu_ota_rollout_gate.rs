//! `gaia.report.mcu-ota-rollout-gate` & `gaia.check.mcu-ota-rollout-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe canary-to-fleet A/B OTA trial-boot
//! rollout readiness gate (schemas `gaia.mcu-ota-rollout-gate` v1 /
//! `gaia.mcu-ota-rollout-gate-verify` v1).
//!
//! Aligns with Daedalus's `#![no_std]` `McuOtaRolloutGuard` (`confirmed |
//! trial_pending | trial_healthy | rollback_required | rolled_back`, rollback
//! reasons, soak uptime & healthy-tick confirmation gates) and staged
//! canary-to-fleet rollout phases (`canary | fleet | commit | abort_rollback`).
//!
//! Fails closed when any target violates:
//! - invalid/zero `staged_image_crc32c`, `boot_attempt == 0`, `max_trial_boots == 0`,
//!   `required_uptime_ms == 0`, or `required_healthy_ticks == 0`
//! - `require_confirmed && slot_state != confirmed`
//! - `require_zero_rollbacks` violated by `phase == abort_rollback`,
//!   `slot_state` in `{rollback_required, rolled_back}`, or `rollback_reason != none`
//! - `boot_attempt > max_trial_boots` or (`max_boot_attempts > 0 && boot_attempt > max_boot_attempts`)
//! - `uptime_ms < required_uptime_ms`
//! - `healthy_ticks < required_healthy_ticks`
//! - any forbidden `min` / `min_*` / `*_min` key anywhere in the JSON input
//!
//! Emits deterministic, host-path-free, zero-timestamp `ota-rollout-gate.json`
//! and `ota-rollout-gate.md`, reproducible byte-for-byte across fresh stores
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

const REPORT_NAME: &str = "gaia.report.mcu-ota-rollout-gate";
const CHECK_NAME: &str = "gaia.check.mcu-ota-rollout-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "ota-rollout-gate.json";
const SUMMARY_FILE: &str = "ota-rollout-gate.md";
const VERIFY_FILE: &str = "ota-rollout-gate-verify.json";

/// Schema identifier of [`McuOtaRolloutGateReport`].
pub const MCU_OTA_ROLLOUT_GATE_FORMAT: &str = "gaia.mcu-ota-rollout-gate";
/// Schema version of [`McuOtaRolloutGateReport`].
pub const MCU_OTA_ROLLOUT_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuOtaRolloutGateVerifyReport`].
pub const MCU_OTA_ROLLOUT_GATE_VERIFY_FORMAT: &str = "gaia.mcu-ota-rollout-gate-verify";
/// Schema version of [`McuOtaRolloutGateVerifyReport`].
pub const MCU_OTA_ROLLOUT_GATE_VERIFY_VERSION: u32 = 1;

/// Staged fleet OTA rollout phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OtaRolloutPhase {
    Canary,
    Fleet,
    Commit,
    AbortRollback,
}

impl OtaRolloutPhase {
    /// Parses a rollout phase (`canary`, `fleet`, `commit`, or `abort_rollback`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "canary" => Ok(Self::Canary),
            "fleet" => Ok(Self::Fleet),
            "commit" => Ok(Self::Commit),
            "abort_rollback" => Ok(Self::AbortRollback),
            other => Err(format!(
                "unsupported OTA rollout `phase` `{other}` (expected `canary`, `fleet`, `commit`, or `abort_rollback`)"
            )),
        }
    }

    /// Canonical lowercase label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Canary => "canary",
            Self::Fleet => "fleet",
            Self::Commit => "commit",
            Self::AbortRollback => "abort_rollback",
        }
    }
}

/// Lifecycle state matching Daedalus `OtaRolloutState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OtaSlotState {
    Confirmed,
    TrialPending,
    TrialHealthy,
    RollbackRequired,
    RolledBack,
}

impl OtaSlotState {
    /// Parses a slot state (`confirmed`, `trial_pending`, `trial_healthy`,
    /// `rollback_required`, or `rolled_back`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "confirmed" => Ok(Self::Confirmed),
            "trial_pending" => Ok(Self::TrialPending),
            "trial_healthy" => Ok(Self::TrialHealthy),
            "rollback_required" => Ok(Self::RollbackRequired),
            "rolled_back" => Ok(Self::RolledBack),
            other => Err(format!(
                "unsupported OTA `slot_state` `{other}` (expected `confirmed`, `trial_pending`, `trial_healthy`, `rollback_required`, or `rolled_back`)"
            )),
        }
    }

    /// Canonical lowercase label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::TrialPending => "trial_pending",
            Self::TrialHealthy => "trial_healthy",
            Self::RollbackRequired => "rollback_required",
            Self::RolledBack => "rolled_back",
        }
    }
}

/// Rollback cause matching Daedalus `RollbackReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OtaRollbackReason {
    None,
    BootLoopExhausted,
    CameraLatchedFault,
    SustainedLinkLoss,
    SustainedUnhealthy,
    TrialDeadlineExpired,
}

impl OtaRollbackReason {
    /// Parses a rollback reason (`none`, `boot_loop_exhausted`, `camera_latched_fault`,
    /// `sustained_link_loss`, `sustained_unhealthy`, or `trial_deadline_expired`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "boot_loop_exhausted" => Ok(Self::BootLoopExhausted),
            "camera_latched_fault" => Ok(Self::CameraLatchedFault),
            "sustained_link_loss" => Ok(Self::SustainedLinkLoss),
            "sustained_unhealthy" => Ok(Self::SustainedUnhealthy),
            "trial_deadline_expired" => Ok(Self::TrialDeadlineExpired),
            other => Err(format!(
                "unsupported OTA `rollback_reason` `{other}` (expected `none`, `boot_loop_exhausted`, `camera_latched_fault`, `sustained_link_loss`, `sustained_unhealthy`, or `trial_deadline_expired`)"
            )),
        }
    }

    /// Canonical lowercase label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::BootLoopExhausted => "boot_loop_exhausted",
            Self::CameraLatchedFault => "camera_latched_fault",
            Self::SustainedLinkLoss => "sustained_link_loss",
            Self::SustainedUnhealthy => "sustained_unhealthy",
            Self::TrialDeadlineExpired => "trial_deadline_expired",
        }
    }
}

/// Policy ceilings enforced by [`evaluate_mcu_ota_rollout_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOtaRolloutCeilings {
    /// When `true`, every target must report `slot_state == confirmed`.
    pub require_confirmed: bool,
    /// When `true`, no target may be in rollback / abort_rollback or carry a non-`none` rollback reason.
    pub require_zero_rollbacks: bool,
    /// Hard ceiling on `boot_attempt` across the fleet (`0` disables; per-target `max_trial_boots` still enforced).
    pub max_boot_attempts: u64,
}

/// One evaluated A/B OTA rollout target row, canonically sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOtaRolloutRow {
    pub label: String,
    pub phase: OtaRolloutPhase,
    pub slot_state: OtaSlotState,
    pub boot_attempt: u64,
    pub max_trial_boots: u64,
    pub uptime_ms: u64,
    pub required_uptime_ms: u64,
    pub healthy_ticks: u64,
    pub required_healthy_ticks: u64,
    pub rollback_reason: OtaRollbackReason,
    pub staged_image_crc32c: String,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic Canary-to-Fleet A/B OTA rollout readiness gate report (`ota-rollout-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOtaRolloutGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub ceilings: McuOtaRolloutCeilings,
    pub primary_phase: String,
    pub confirmed_count: usize,
    pub rollback_count: usize,
    pub all_confirmed: bool,
    pub worst_boot_attempt: u64,
    pub floor_uptime_ms: u64,
    pub floor_healthy_ticks: u64,
    pub distinct_staged_crc32c: Vec<String>,
    pub targets: Vec<McuOtaRolloutRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`ota-rollout-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOtaRolloutGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub primary_phase: String,
    pub confirmed_count: usize,
    pub rollback_count: usize,
    pub all_confirmed: bool,
    pub worst_boot_attempt: u64,
    pub floor_uptime_ms: u64,
    pub floor_healthy_ticks: u64,
    pub distinct_staged_crc32c: Vec<String>,
    pub ceilings: McuOtaRolloutCeilings,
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
pub fn reject_ota_rollout_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` OTA rollout metric key `{loc}`: `min` keys are disallowed"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_ota_rollout_forbidden_min_keys(v, &child)?;
            }
            Ok(())
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let child = format!("{path}[{i}]");
                reject_ota_rollout_forbidden_min_keys(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Parses and normalizes a non-zero CRC-32C digest (`"deadbeef"`, `"0xdeadbeef"`,
/// or non-zero `u32` integer) into 8 lowercase hex characters.
pub fn normalize_staged_crc32c(val: &Value, ctx: &str) -> Result<String, String> {
    let raw_u32: u32 = if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        let hex = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .unwrap_or(trimmed);
        if hex.len() != 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "{ctx}.staged_image_crc32c `{trimmed}` must be an 8-character hex CRC-32C"
            ));
        }
        u32::from_str_radix(hex, 16)
            .map_err(|e| format!("{ctx}.staged_image_crc32c invalid hex `{trimmed}`: {e}"))?
    } else if let Some(n) = val.as_u64() {
        u32::try_from(n).map_err(|_| {
            format!("{ctx}.staged_image_crc32c {n} exceeds 32-bit unsigned CRC-32C range")
        })?
    } else {
        return Err(format!(
            "{ctx}.staged_image_crc32c must be an 8-character hex string or non-zero u32"
        ));
    };
    if raw_u32 == 0 {
        return Err(format!("{ctx}.staged_image_crc32c must be non-zero"));
    }
    Ok(format!("{raw_u32:08x}"))
}

fn require_u64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    obj.get(key)
        .ok_or_else(|| format!("{ctx} missing required integer field `{key}`"))?
        .as_u64()
        .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer"))
}

fn row_is_rollback(row: &McuOtaRolloutRow) -> bool {
    row.phase == OtaRolloutPhase::AbortRollback
        || matches!(
            row.slot_state,
            OtaSlotState::RollbackRequired | OtaSlotState::RolledBack
        )
        || row.rollback_reason != OtaRollbackReason::None
}

fn compute_primary_phase(rows: &[McuOtaRolloutRow]) -> String {
    if rows
        .iter()
        .any(|r| r.phase == OtaRolloutPhase::AbortRollback)
    {
        return OtaRolloutPhase::AbortRollback.as_str().to_string();
    }
    let Some(first) = rows.first() else {
        return "none".into();
    };
    if rows.iter().all(|r| r.phase == first.phase) {
        first.phase.as_str().to_string()
    } else {
        "mixed".into()
    }
}

fn evaluate_row_violations(row: &McuOtaRolloutRow, ceilings: McuOtaRolloutCeilings) -> Vec<String> {
    let mut v = Vec::new();
    if ceilings.require_confirmed && row.slot_state != OtaSlotState::Confirmed {
        v.push(format!(
            "target `{}` slot_state `{}` is not `confirmed`",
            row.label,
            row.slot_state.as_str()
        ));
    }
    if ceilings.require_zero_rollbacks && row_is_rollback(row) {
        v.push(format!(
            "target `{}` triggered rollback (phase=`{}`, slot_state=`{}`, reason=`{}`)",
            row.label,
            row.phase.as_str(),
            row.slot_state.as_str(),
            row.rollback_reason.as_str()
        ));
    }
    if row.boot_attempt > row.max_trial_boots {
        v.push(format!(
            "target `{}` boot_attempt {} exceeds max_trial_boots {}",
            row.label, row.boot_attempt, row.max_trial_boots
        ));
    }
    if ceilings.max_boot_attempts > 0 && row.boot_attempt > ceilings.max_boot_attempts {
        v.push(format!(
            "target `{}` boot_attempt {} exceeds ceiling {}",
            row.label, row.boot_attempt, ceilings.max_boot_attempts
        ));
    }
    if row.uptime_ms < row.required_uptime_ms {
        v.push(format!(
            "target `{}` uptime_ms {}ms below required_uptime_ms {}ms",
            row.label, row.uptime_ms, row.required_uptime_ms
        ));
    }
    if row.healthy_ticks < row.required_healthy_ticks {
        v.push(format!(
            "target `{}` healthy_ticks {} below required_healthy_ticks {}",
            row.label, row.healthy_ticks, row.required_healthy_ticks
        ));
    }
    v
}

/// Evaluates raw Canary-to-Fleet A/B OTA rollout telemetry JSON into a deterministic
/// [`McuOtaRolloutGateReport`] and Markdown summary.
pub fn evaluate_mcu_ota_rollout_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuOtaRolloutCeilings,
) -> Result<(McuOtaRolloutGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }

    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing OTA rollout input JSON: {e}"))?;
    reject_ota_rollout_forbidden_min_keys(&val, "")?;

    let raw_targets: Vec<&Value> = if let Some(arr) = val.get("targets").and_then(Value::as_array) {
        arr.iter().collect()
    } else if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if val.is_object() {
        vec![&val]
    } else {
        return Err(
            "OTA rollout JSON must be an object with `targets`, a target object, or an array of targets"
                .into(),
        );
    };
    if raw_targets.is_empty() {
        return Err("OTA rollout JSON must contain at least one target".into());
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

        let phase_raw = obj
            .get("phase")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx} missing required string field `phase`"))?;
        let phase = OtaRolloutPhase::parse(phase_raw)?;

        let slot_raw = obj
            .get("slot_state")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx} missing required string field `slot_state`"))?;
        let slot_state = OtaSlotState::parse(slot_raw)?;

        let boot_attempt = require_u64(obj, "boot_attempt", &ctx)?;
        if boot_attempt == 0 {
            return Err(format!("{ctx}.boot_attempt must be >= 1"));
        }
        let max_trial_boots = require_u64(obj, "max_trial_boots", &ctx)?;
        if max_trial_boots == 0 {
            return Err(format!("{ctx}.max_trial_boots must be >= 1"));
        }
        let uptime_ms = require_u64(obj, "uptime_ms", &ctx)?;
        let required_uptime_ms = require_u64(obj, "required_uptime_ms", &ctx)?;
        if required_uptime_ms == 0 {
            return Err(format!("{ctx}.required_uptime_ms must be >= 1"));
        }
        let healthy_ticks = require_u64(obj, "healthy_ticks", &ctx)?;
        let required_healthy_ticks = require_u64(obj, "required_healthy_ticks", &ctx)?;
        if required_healthy_ticks == 0 {
            return Err(format!("{ctx}.required_healthy_ticks must be >= 1"));
        }

        let reason_raw = obj
            .get("rollback_reason")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx} missing required string field `rollback_reason`"))?;
        let rollback_reason = OtaRollbackReason::parse(reason_raw)?;

        let crc_val = obj
            .get("staged_image_crc32c")
            .ok_or_else(|| format!("{ctx} missing required field `staged_image_crc32c`"))?;
        let staged_image_crc32c = normalize_staged_crc32c(crc_val, &ctx)?;

        let mut row = McuOtaRolloutRow {
            label,
            phase,
            slot_state,
            boot_attempt,
            max_trial_boots,
            uptime_ms,
            required_uptime_ms,
            healthy_ticks,
            required_healthy_ticks,
            rollback_reason,
            staged_image_crc32c,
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
    let mut confirmed_count = 0usize;
    let mut rollback_count = 0usize;
    let mut worst_boot_attempt = 0u64;
    let mut floor_uptime_ms = u64::MAX;
    let mut floor_healthy_ticks = u64::MAX;
    let mut crc_set = BTreeSet::new();
    let mut all_violations = Vec::new();

    for r in &rows {
        if r.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
        }
        if r.slot_state == OtaSlotState::Confirmed {
            confirmed_count += 1;
        }
        if row_is_rollback(r) {
            rollback_count += 1;
        }
        worst_boot_attempt = worst_boot_attempt.max(r.boot_attempt);
        floor_uptime_ms = floor_uptime_ms.min(r.uptime_ms);
        floor_healthy_ticks = floor_healthy_ticks.min(r.healthy_ticks);
        crc_set.insert(r.staged_image_crc32c.clone());
        all_violations.extend(r.violations.iter().cloned());
    }

    let all_confirmed = confirmed_count == rows.len();
    let primary_phase = compute_primary_phase(&rows);
    let distinct_staged_crc32c: Vec<String> = crc_set.into_iter().collect();
    let passed = failed_targets == 0 && all_violations.is_empty();

    let report = McuOtaRolloutGateReport {
        format: MCU_OTA_ROLLOUT_GATE_FORMAT.into(),
        version: MCU_OTA_ROLLOUT_GATE_VERSION,
        product: product.into(),
        pass: passed,
        passed,
        verified: passed,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        ceilings,
        primary_phase,
        confirmed_count,
        rollback_count,
        all_confirmed,
        worst_boot_attempt,
        floor_uptime_ms,
        floor_healthy_ticks,
        distinct_staged_crc32c,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_ota_rollout_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic, host-path-free PR-ready Markdown summary for [`McuOtaRolloutGateReport`].
pub fn render_mcu_ota_rollout_gate_markdown(r: &McuOtaRolloutGateReport) -> String {
    let mut out = String::with_capacity(1024);
    let badge = if r.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# Canary-to-Fleet A/B OTA Rollout Readiness Gate — `{}` ({badge})",
        r.product
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- **Targets:** {}/{} passed | **Confirmed:** {}/{} | **Rollbacks:** {} | **Phase:** `{}`",
        r.passed_targets,
        r.target_count,
        r.confirmed_count,
        r.target_count,
        r.rollback_count,
        r.primary_phase
    );
    let _ = writeln!(
        out,
        "- **Worst Boot Attempt:** {} | **Floor Uptime:** {} ms | **Floor Healthy Ticks:** {} | **Staged CRC-32C:** {}",
        r.worst_boot_attempt,
        r.floor_uptime_ms,
        r.floor_healthy_ticks,
        r.distinct_staged_crc32c
            .iter()
            .map(|c| format!("`{c}`"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Phase | Slot State | Boot | Uptime (ms) | Healthy Ticks | Rollback Reason | Staged CRC-32C | Status |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | --- | ---: | ---: | ---: | --- | --- | --- |"
    );
    for t in &r.targets {
        let _ = writeln!(
            out,
            "| `{}` | `{}` | `{}` | {}/{} | {}/{} | {}/{} | `{}` | `{}` | {} |",
            t.label,
            t.phase.as_str(),
            t.slot_state.as_str(),
            t.boot_attempt,
            t.max_trial_boots,
            t.uptime_ms,
            t.required_uptime_ms,
            t.healthy_ticks,
            t.required_healthy_ticks,
            t.rollback_reason.as_str(),
            t.staged_image_crc32c,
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

/// Fail-closed offline verifier for `ota-rollout-gate.json` bytes.
pub fn verify_mcu_ota_rollout_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuOtaRolloutCeilings,
) -> Result<McuOtaRolloutGateVerifyReport, String> {
    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing OTA rollout receipt JSON: {e}"))?;
    reject_ota_rollout_forbidden_min_keys(&raw_val, "")?;

    let rep: McuOtaRolloutGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("deserializing OTA rollout receipt: {e}"))?;

    if rep.format != MCU_OTA_ROLLOUT_GATE_FORMAT || rep.version != MCU_OTA_ROLLOUT_GATE_VERSION {
        return Err(format!(
            "unexpected format/version `{}` v{} (expected `{MCU_OTA_ROLLOUT_GATE_FORMAT}` v{MCU_OTA_ROLLOUT_GATE_VERSION})",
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
            "OTA rollout receipt reports failure (`pass`/`passed`/`verified` not all true)".into(),
        );
    }
    if !rep.violations.is_empty() || rep.failed_targets != 0 {
        return Err(format!(
            "OTA rollout receipt has {} failed target(s) / {} violation(s)",
            rep.failed_targets,
            rep.violations.len()
        ));
    }

    let mut prev_label: Option<&str> = None;
    let mut confirmed_count = 0usize;
    let mut rollback_count = 0usize;
    let mut worst_boot_attempt = 0u64;
    let mut floor_uptime_ms = u64::MAX;
    let mut floor_healthy_ticks = u64::MAX;
    let mut crc_set = BTreeSet::new();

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

        if row.boot_attempt == 0
            || row.max_trial_boots == 0
            || row.required_uptime_ms == 0
            || row.required_healthy_ticks == 0
        {
            return Err(format!(
                "target `{}` has zero boot/trial/uptime/tick requirement",
                row.label
            ));
        }
        let norm_crc = normalize_staged_crc32c(
            &Value::String(row.staged_image_crc32c.clone()),
            &format!("target `{}`", row.label),
        )?;
        if norm_crc != row.staged_image_crc32c {
            return Err(format!(
                "target `{}` staged_image_crc32c `{}` is not canonical 8-char lowercase hex `{norm_crc}`",
                row.label, row.staged_image_crc32c
            ));
        }

        let viols = evaluate_row_violations(row, ceilings);
        if !viols.is_empty() {
            return Err(format!(
                "OTA rollout gate ceiling check failed: {}",
                viols.join("; ")
            ));
        }

        if row.slot_state == OtaSlotState::Confirmed {
            confirmed_count += 1;
        }
        if row_is_rollback(row) {
            rollback_count += 1;
        }
        worst_boot_attempt = worst_boot_attempt.max(row.boot_attempt);
        floor_uptime_ms = floor_uptime_ms.min(row.uptime_ms);
        floor_healthy_ticks = floor_healthy_ticks.min(row.healthy_ticks);
        crc_set.insert(row.staged_image_crc32c.clone());
    }

    let all_confirmed = confirmed_count == rep.targets.len();
    let primary_phase = compute_primary_phase(&rep.targets);
    let distinct_staged_crc32c: Vec<String> = crc_set.into_iter().collect();

    if rep.confirmed_count != confirmed_count
        || rep.rollback_count != rollback_count
        || rep.all_confirmed != all_confirmed
        || rep.worst_boot_attempt != worst_boot_attempt
        || rep.floor_uptime_ms != floor_uptime_ms
        || rep.floor_healthy_ticks != floor_healthy_ticks
        || rep.primary_phase != primary_phase
        || rep.distinct_staged_crc32c != distinct_staged_crc32c
    {
        return Err("OTA rollout receipt summary fields do not match target rows".into());
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuOtaRolloutGateVerifyReport {
        format: MCU_OTA_ROLLOUT_GATE_VERIFY_FORMAT.into(),
        version: MCU_OTA_ROLLOUT_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: rep.product,
        target_count: rep.target_count,
        primary_phase,
        confirmed_count,
        rollback_count,
        all_confirmed,
        worst_boot_attempt,
        floor_uptime_ms,
        floor_healthy_ticks,
        distinct_staged_crc32c,
        ceilings,
        receipt_sha256,
    })
}

/// Evaluates Canary-to-Fleet A/B OTA trial-boot telemetry JSON and emits
/// deterministic `ota-rollout-gate.json` (`gaia.mcu-ota-rollout-gate` v1)
/// + `ota-rollout-gate.md`.
#[node(
    id = "gaia.report.mcu-ota-rollout-gate",
    inputs(
        store,
        ota_rollout_json,
        product,
        require_confirmed,
        require_zero_rollbacks,
        max_boot_attempts,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_ota_rollout_gate(
    store: &str,
    ota_rollout_json: Artifact,
    product: &str,
    require_confirmed: bool,
    require_zero_rollbacks: bool,
    max_boot_attempts: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let in_obj = ota_rollout_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`ota_rollout_json` artifact is not in the store".into()))?;
    let ceilings = McuOtaRolloutCeilings {
        require_confirmed,
        require_zero_rollbacks,
        max_boot_attempts: u64::try_from(max_boot_attempts)
            .map_err(|_| fail("`max_boot_attempts` must be >= 0".into()))?,
    };

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .input("ota_rollout_json", in_obj.digest)
        .config("product", product.trim())
        .config("require_confirmed", require_confirmed.to_string())
        .config("require_zero_rollbacks", require_zero_rollbacks.to_string())
        .config("max_boot_attempts", ceilings.max_boot_attempts.to_string())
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
                .map_err(|e| fail(format!("reading ota_rollout_json: {e}")))?;
            let (report, md) =
                evaluate_mcu_ota_rollout_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "A/B OTA rollout gate failed for `{}`: {}",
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

/// Fail-closed offline verifier for `ota-rollout-gate.json`, emitting
/// `ota-rollout-gate-verify.json` (`gaia.mcu-ota-rollout-gate-verify` v1).
#[node(
    id = "gaia.check.mcu-ota-rollout-gate",
    inputs(
        store,
        receipt,
        require_confirmed,
        require_zero_rollbacks,
        max_boot_attempts
    ),
    outputs(report)
)]
pub fn check_mcu_ota_rollout_gate(
    store: &str,
    receipt: Artifact,
    require_confirmed: bool,
    require_zero_rollbacks: bool,
    max_boot_attempts: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let rec_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;
    let ceilings = McuOtaRolloutCeilings {
        require_confirmed,
        require_zero_rollbacks,
        max_boot_attempts: u64::try_from(max_boot_attempts)
            .map_err(|_| fail("`max_boot_attempts` must be >= 0".into()))?,
    };

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", rec_obj.digest)
        .config("require_confirmed", require_confirmed.to_string())
        .config("require_zero_rollbacks", require_zero_rollbacks.to_string())
        .config("max_boot_attempts", ceilings.max_boot_attempts.to_string())
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let rec_file = resolve_artifact_file(&store.path(&rec_obj)).map_err(fail)?;
            let raw = std::fs::read(&rec_file)
                .map_err(|e| fail(format!("reading OTA rollout receipt: {e}")))?;
            let verify = verify_mcu_ota_rollout_gate_bytes(&raw, ceilings).map_err(fail)?;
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

    fn sample_ceilings() -> McuOtaRolloutCeilings {
        McuOtaRolloutCeilings {
            require_confirmed: true,
            require_zero_rollbacks: true,
            max_boot_attempts: 3,
        }
    }

    fn sample_json() -> Value {
        json!({
            "targets": [
                {
                    "label": "node-b",
                    "phase": "commit",
                    "slot_state": "confirmed",
                    "boot_attempt": 1,
                    "max_trial_boots": 3,
                    "uptime_ms": 48000,
                    "required_uptime_ms": 30000,
                    "healthy_ticks": 32,
                    "required_healthy_ticks": 20,
                    "rollback_reason": "none",
                    "staged_image_crc32c": "0x89ABCDEF"
                },
                {
                    "label": "node-a",
                    "phase": "commit",
                    "slot_state": "confirmed",
                    "boot_attempt": 1,
                    "max_trial_boots": 3,
                    "uptime_ms": 45000,
                    "required_uptime_ms": 30000,
                    "healthy_ticks": 30,
                    "required_healthy_ticks": 20,
                    "rollback_reason": "none",
                    "staged_image_crc32c": "89abcdef"
                }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_ota_rollout_gate_reproducibly() {
        let bytes = serde_json::to_vec_pretty(&sample_json()).expect("json");
        let (rep, md) = evaluate_mcu_ota_rollout_gate("demo", &bytes, sample_ceilings())
            .expect("clean OTA rollout gate");
        assert!(rep.pass && rep.passed && rep.verified);
        assert!(rep.all_confirmed);
        assert_eq!(rep.target_count, 2);
        assert_eq!(rep.confirmed_count, 2);
        assert_eq!(rep.rollback_count, 0);
        assert_eq!(rep.primary_phase, "commit");
        assert_eq!(rep.worst_boot_attempt, 1);
        assert_eq!(rep.floor_uptime_ms, 45_000);
        assert_eq!(rep.floor_healthy_ticks, 30);
        assert_eq!(rep.distinct_staged_crc32c, vec!["89abcdef".to_string()]);
        assert_eq!(rep.targets[0].label, "node-a");
        assert_eq!(rep.targets[1].label, "node-b");
        assert!(md.contains("PASS"));

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("serialize");
        let verify = verify_mcu_ota_rollout_gate_bytes(&rep_bytes, sample_ceilings())
            .expect("verify clean receipt");
        assert!(verify.verified && verify.pass);
        assert_eq!(verify.confirmed_count, 2);
        assert_eq!(verify.rollback_count, 0);
        assert_eq!(verify.receipt_sha256.len(), 64);
    }

    #[test]
    fn fails_closed_on_min_keys_zero_crc_rollback_unconfirmed_and_short_soak() {
        let ceilings = sample_ceilings();

        // 1. Forbidden `min` key
        let mut bad_min = sample_json();
        bad_min["targets"][0]["min_uptime_ms"] = json!(10000);
        let err = evaluate_mcu_ota_rollout_gate(
            "demo",
            &serde_json::to_vec(&bad_min).expect("json"),
            ceilings,
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Zero CRC-32C rejected fail-closed
        let mut bad_crc = sample_json();
        bad_crc["targets"][0]["staged_image_crc32c"] = json!("00000000");
        let err = evaluate_mcu_ota_rollout_gate(
            "demo",
            &serde_json::to_vec(&bad_crc).expect("json"),
            ceilings,
        )
        .expect_err("zero crc must fail");
        assert!(
            err.contains("staged_image_crc32c must be non-zero"),
            "{err}"
        );

        // 3. Rollback + unconfirmed + exceeded boot attempts + short uptime & ticks
        let mut bad = sample_json();
        bad["targets"][0]["phase"] = json!("abort_rollback");
        bad["targets"][0]["slot_state"] = json!("rolled_back");
        bad["targets"][0]["boot_attempt"] = json!(4);
        bad["targets"][0]["uptime_ms"] = json!(12000);
        bad["targets"][0]["healthy_ticks"] = json!(5);
        bad["targets"][0]["rollback_reason"] = json!("camera_latched_fault");
        let (rep, _) = evaluate_mcu_ota_rollout_gate(
            "demo",
            &serde_json::to_vec(&bad).expect("json"),
            ceilings,
        )
        .expect("evaluates violations");
        assert!(!rep.passed);
        assert!(!rep.all_confirmed);
        assert_eq!(rep.rollback_count, 1);
        assert_eq!(rep.primary_phase, "abort_rollback");
        let joined = rep.violations.join(" | ");
        assert!(joined.contains("slot_state `rolled_back` is not `confirmed`"));
        assert!(joined.contains("triggered rollback"));
        assert!(joined.contains("camera_latched_fault"));
        assert!(joined.contains("boot_attempt 4 exceeds max_trial_boots 3"));
        assert!(joined.contains("uptime_ms 12000ms below required_uptime_ms 30000ms"));
        assert!(joined.contains("healthy_ticks 5 below required_healthy_ticks 20"));
    }
}
