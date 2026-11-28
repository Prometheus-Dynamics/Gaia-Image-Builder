//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU Vision Compliance Gate
//! (`gaia.report.mcu-vision-compliance-gate` + fail-closed
//! `gaia.check.mcu-vision-compliance-gate`).
//!
//! Aligned directly with Daedalus `McuVisionComplianceReceipt` /
//! `write_vision_compliance_json` (`/v1/vision/compliance`, 6-monitor `0x3F` bitmask):
//! ingests verbatim Daedalus single-object JSON as well as multi-target
//! `{ "targets": [...] }` and `[...]` arrays carrying:
//! - `overall`: `"pass" | "warn" | "fail"`
//! - `vision_score_permille`: `0..=1000`
//! - `active_check_mask`: `u8` integer (`0..=63`) or `"0x..."` hex string
//! - `active_count` (verified against `checks.len()` and `active_check_mask.count_ones()`)
//! - `pass_count`, `warn_count`, `fail_count`
//! - `worst_check` / `worst_check_tag`
//! - `checks`: `[{ id, name, verdict, detail }]` covering the 6 canonical vision monitors
//!   (`pose`, `coplanar`, `latency`, `pacer`, `ae`, `sync`).
//!
//! Enforces `required_vision_score_permille`, `required_active_checks`, `max_warn_count`,
//! `require_zero_fail_count`, exact `pass_count + warn_count + fail_count ==
//! active_check_mask.count_ones()` & verdict consistency invariants, and fail-closed
//! rejection of any `min` / `min_*` / `*_min` key.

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

const REPORT_NODE_NAME: &str = "gaia.report.mcu-vision-compliance-gate";
const VERIFY_NODE_NAME: &str = "gaia.check.mcu-vision-compliance-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-vision-compliance-gate.json";
const SUMMARY_FILE: &str = "mcu-vision-compliance-gate.md";
const VERIFY_FILE: &str = "mcu-vision-compliance-gate-verify.json";

/// Schema identifier of [`McuVisionComplianceGateReport`].
pub const MCU_VISION_COMPLIANCE_GATE_FORMAT: &str = "gaia.mcu-vision-compliance-gate";
/// Schema version of [`McuVisionComplianceGateReport`].
pub const MCU_VISION_COMPLIANCE_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuVisionComplianceGateVerifyReport`].
pub const MCU_VISION_COMPLIANCE_GATE_VERIFY_FORMAT: &str = "gaia.mcu-vision-compliance-gate-verify";
/// Schema version of [`McuVisionComplianceGateVerifyReport`].
pub const MCU_VISION_COMPLIANCE_GATE_VERIFY_VERSION: u32 = 1;

/// Total canonical vision compliance monitors in the 6-bit `0x3F` bitmask.
pub const VISION_COMPLIANCE_CHECK_COUNT: usize = 6;

/// Full 6-check active bitmask (`0x3F`).
pub const VISION_COMPLIANCE_FULL_MASK: u8 = 0x3F;

/// Canonical 6 vision compliance monitor names ordered by bit position (`0..6`), matching
/// Daedalus `ComplianceCheck`.
pub const CANONICAL_VISION_CHECK_NAMES: [&str; VISION_COMPLIANCE_CHECK_COUNT] = [
    "pose",     // bit 0
    "coplanar", // bit 1
    "latency",  // bit 2
    "pacer",    // bit 3
    "ae",       // bit 4
    "sync",     // bit 5
];

/// Unified three-level compliance verdict matching Daedalus `ComplianceVerdict`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisionComplianceVerdict {
    Pass,
    Warn,
    Fail,
}

impl VisionComplianceVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }

    fn parse(raw: &str, ctx: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pass" => Ok(Self::Pass),
            "warn" => Ok(Self::Warn),
            "fail" => Ok(Self::Fail),
            other => Err(format!(
                "{ctx} verdict `{other}` is unsupported (expected pass|warn|fail)"
            )),
        }
    }
}

/// One validated vision compliance check row inside [`McuVisionComplianceRow`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisionComplianceCheckRow {
    pub id: u8,
    pub name: String,
    pub verdict: VisionComplianceVerdict,
    pub detail: u64,
}

/// Active policy thresholds enforced by `gaia.report.mcu-vision-compliance-gate` and
/// `gaia.check.mcu-vision-compliance-gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuVisionComplianceCeilings {
    /// Required floor on `vision_score_permille` (`0..=1000`, `0` disables).
    pub required_vision_score_permille: u64,
    /// Minimum required active monitors in the 6-bit `0x3F` bitmask (`0..=6`, `0` disables).
    pub required_active_checks: u64,
    /// Maximum permitted `warn_count` per target (`0..=6`).
    pub max_warn_count: u64,
    /// When `true`, rejects any target with `fail_count > 0` or `overall == fail`.
    pub require_zero_fail_count: bool,
}

/// One validated vision compliance target row inside [`McuVisionComplianceGateReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuVisionComplianceRow {
    pub label: String,
    pub overall: VisionComplianceVerdict,
    pub vision_score_permille: u64,
    pub active_count: u64,
    pub pass_count: u64,
    pub warn_count: u64,
    pub fail_count: u64,
    pub active_check_mask: u8,
    pub active_check_mask_hex: String,
    pub worst_check: String,
    pub checks: Vec<VisionComplianceCheckRow>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.report.mcu-vision-compliance-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuVisionComplianceGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub ceilings: McuVisionComplianceCeilings,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_overall: VisionComplianceVerdict,
    pub floor_vision_score_permille: u64,
    pub floor_active_count: u64,
    pub common_active_mask: u8,
    pub common_active_mask_hex: String,
    pub total_pass_count: u64,
    pub total_warn_count: u64,
    pub total_fail_count: u64,
    pub worst_check: String,
    pub targets: Vec<McuVisionComplianceRow>,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.check.mcu-vision-compliance-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuVisionComplianceGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub verified: bool,
    pub pass: bool,
    pub passed: bool,
    pub report_sha256: String,
    pub ceilings: McuVisionComplianceCeilings,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_overall: VisionComplianceVerdict,
    pub floor_vision_score_permille: u64,
    pub floor_active_count: u64,
    pub common_active_mask: u8,
    pub common_active_mask_hex: String,
    pub total_pass_count: u64,
    pub total_warn_count: u64,
    pub total_fail_count: u64,
    pub worst_check: String,
}

/// Formats a `0..=1000` permille score as `"98.5%"` without floating-point rounding drift.
pub fn fmt_vision_permille_pct(permille: u64) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
}

/// Formats a 6-bit `active_check_mask` as canonical lowercase `"0x3f"`.
pub fn fmt_vision_mask_hex(mask: u8) -> String {
    format!("0x{mask:02x}")
}

/// Fail-closed recursive scanner rejecting any `min` / `min_*` / `*_min` key anywhere in a
/// vision-compliance JSON value.
pub fn reject_vision_compliance_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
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
                        "forbidden `min` metric key `{loc}` (use worst-case or floor semantics instead)"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_vision_compliance_forbidden_min_keys(v, &child)?;
            }
        }
        Value::Array(arr) => {
            for (i, v) in arr.iter().enumerate() {
                let child = format!("{path}[{i}]");
                reject_vision_compliance_forbidden_min_keys(v, &child)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn canonical_check_id(name: &str) -> Option<u8> {
    let norm = name.trim().to_ascii_lowercase();
    CANONICAL_VISION_CHECK_NAMES
        .iter()
        .position(|&c| c == norm)
        .map(|i| i as u8)
}

fn canonical_check_name(id: u8) -> Option<&'static str> {
    CANONICAL_VISION_CHECK_NAMES.get(usize::from(id)).copied()
}

fn validate_ceilings(c: McuVisionComplianceCeilings) -> Result<(), String> {
    if c.required_vision_score_permille > 1_000 {
        return Err(format!(
            "required_vision_score_permille ({}) must be in 0..=1000",
            c.required_vision_score_permille
        ));
    }
    if c.required_active_checks > VISION_COMPLIANCE_CHECK_COUNT as u64 {
        return Err(format!(
            "required_active_checks ({}) must be in 0..={VISION_COMPLIANCE_CHECK_COUNT}",
            c.required_active_checks
        ));
    }
    if c.max_warn_count > VISION_COMPLIANCE_CHECK_COUNT as u64 {
        return Err(format!(
            "max_warn_count ({}) must be in 0..={VISION_COMPLIANCE_CHECK_COUNT}",
            c.max_warn_count
        ));
    }
    Ok(())
}

fn req_u64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    match obj.get(key) {
        Some(v) => v
            .as_u64()
            .ok_or_else(|| format!("{ctx}.{key} must be a non-negative integer")),
        None => Err(format!("{ctx}.{key} is missing")),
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

fn parse_mask_u8(obj: &serde_json::Map<String, Value>, ctx: &str) -> Result<u8, String> {
    let val = obj
        .get("active_check_mask")
        .ok_or_else(|| format!("{ctx}.active_check_mask is missing"))?;
    let raw_u64 = match val {
        Value::Number(n) => n
            .as_u64()
            .ok_or_else(|| format!("{ctx}.active_check_mask must be a non-negative integer"))?,
        Value::String(s) => {
            let trimmed = s.trim();
            if let Some(hex) = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
            {
                u64::from_str_radix(hex, 16)
                    .map_err(|_| format!("{ctx}.active_check_mask `{trimmed}` is not valid hex"))?
            } else {
                trimmed.parse::<u64>().map_err(|_| {
                    format!("{ctx}.active_check_mask `{trimmed}` is not a valid integer")
                })?
            }
        }
        _ => {
            return Err(format!(
                "{ctx}.active_check_mask must be an integer or 0x.. hex string"
            ));
        }
    };
    if raw_u64 > u64::from(VISION_COMPLIANCE_FULL_MASK) {
        return Err(format!(
            "{ctx}.active_check_mask ({raw_u64}) exceeds 6-bit mask 0x{VISION_COMPLIANCE_FULL_MASK:02x}"
        ));
    }
    Ok(raw_u64 as u8)
}

fn parse_checks(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<Vec<VisionComplianceCheckRow>, String> {
    let arr = obj
        .get("checks")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{ctx}.checks must be a JSON array"))?;
    let mut seen_ids = BTreeSet::new();
    let mut rows = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let cctx = format!("{ctx}.checks[{idx}]");
        let cobj = item
            .as_object()
            .ok_or_else(|| format!("{cctx} must be a JSON object"))?;

        let raw_id = opt_u64(cobj, "id", &cctx)?;
        let raw_name = cobj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (id, name) = match (raw_id, raw_name) {
            (Some(id_u64), Some(nm)) => {
                let id_u8 = u8::try_from(id_u64)
                    .map_err(|_| format!("{cctx}.id ({id_u64}) out of range 0..6"))?;
                let expected = canonical_check_name(id_u8)
                    .ok_or_else(|| format!("{cctx}.id ({id_u8}) out of range 0..6"))?;
                let norm = nm.to_ascii_lowercase();
                if norm != expected {
                    return Err(format!(
                        "{cctx}.name `{nm}` contradicts canonical check name `{expected}` for id {id_u8}"
                    ));
                }
                (id_u8, expected.to_string())
            }
            (Some(id_u64), None) => {
                let id_u8 = u8::try_from(id_u64)
                    .map_err(|_| format!("{cctx}.id ({id_u64}) out of range 0..6"))?;
                let expected = canonical_check_name(id_u8)
                    .ok_or_else(|| format!("{cctx}.id ({id_u8}) out of range 0..6"))?;
                (id_u8, expected.to_string())
            }
            (None, Some(nm)) => {
                let id_u8 = canonical_check_id(nm).ok_or_else(|| {
                    format!("{cctx}.name `{nm}` is not a canonical vision compliance check")
                })?;
                let expected = canonical_check_name(id_u8)
                    .ok_or_else(|| format!("{cctx}.id ({id_u8}) out of range 0..6"))?;
                (id_u8, expected.to_string())
            }
            (None, None) => {
                return Err(format!("{cctx} must provide `id` and/or `name`"));
            }
        };

        if !seen_ids.insert(id) {
            return Err(format!("{cctx} duplicates check id {id} (`{name}`)"));
        }

        let verdict_str = cobj
            .get("verdict")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{cctx}.verdict must be a string"))?;
        let verdict = VisionComplianceVerdict::parse(verdict_str, &cctx)?;
        let detail = opt_u64(cobj, "detail", &cctx)?.unwrap_or(0);

        rows.push(VisionComplianceCheckRow {
            id,
            name,
            verdict,
            detail,
        });
    }
    rows.sort_by_key(|r| r.id);
    Ok(rows)
}

fn validate_row_invariants(row: &McuVisionComplianceRow, ctx: &str) -> Result<(), String> {
    if row.vision_score_permille > 1_000 {
        return Err(format!(
            "{ctx}.vision_score_permille ({}) exceeds 1000",
            row.vision_score_permille
        ));
    }
    if row.active_check_mask > VISION_COMPLIANCE_FULL_MASK {
        return Err(format!(
            "{ctx}.active_check_mask (0x{:02x}) exceeds 6-bit mask 0x{VISION_COMPLIANCE_FULL_MASK:02x}",
            row.active_check_mask
        ));
    }
    let mask_ones = u64::from(row.active_check_mask.count_ones());
    if row.active_count != mask_ones {
        return Err(format!(
            "{ctx}.active_count ({}) != active_check_mask.count_ones() ({mask_ones}, mask={})",
            row.active_count, row.active_check_mask_hex
        ));
    }
    let count_sum = row
        .pass_count
        .saturating_add(row.warn_count)
        .saturating_add(row.fail_count);
    if count_sum != mask_ones {
        return Err(format!(
            "{ctx}: pass_count ({}) + warn_count ({}) + fail_count ({}) = {count_sum} != active_check_mask.count_ones() ({mask_ones})",
            row.pass_count, row.warn_count, row.fail_count
        ));
    }
    let expected_overall = if row.fail_count > 0 {
        VisionComplianceVerdict::Fail
    } else if row.warn_count > 0 {
        VisionComplianceVerdict::Warn
    } else {
        VisionComplianceVerdict::Pass
    };
    if row.overall != expected_overall {
        return Err(format!(
            "{ctx}.overall `{}` contradicts verdict counts (pass={}, warn={}, fail={}; expected `{}`)",
            row.overall.as_str(),
            row.pass_count,
            row.warn_count,
            row.fail_count,
            expected_overall.as_str()
        ));
    }

    let mut seen_ids = BTreeSet::new();
    let mut calc_mask = 0u8;
    let mut calc_pass = 0u64;
    let mut calc_warn = 0u64;
    let mut calc_fail = 0u64;
    for (idx, c) in row.checks.iter().enumerate() {
        let expected_name = canonical_check_name(c.id)
            .ok_or_else(|| format!("{ctx}.checks[{idx}].id ({}) out of range 0..6", c.id))?;
        if c.name != expected_name {
            return Err(format!(
                "{ctx}.checks[{idx}].name `{}` contradicts id {} (`{expected_name}`)",
                c.name, c.id
            ));
        }
        if !seen_ids.insert(c.id) {
            return Err(format!("{ctx}.checks duplicates id {}", c.id));
        }
        calc_mask |= 1u8 << c.id;
        match c.verdict {
            VisionComplianceVerdict::Pass => calc_pass += 1,
            VisionComplianceVerdict::Warn => calc_warn += 1,
            VisionComplianceVerdict::Fail => calc_fail += 1,
        }
    }
    if row.checks.len() as u64 != row.active_count {
        return Err(format!(
            "{ctx}.checks.len() ({}) != active_count ({})",
            row.checks.len(),
            row.active_count
        ));
    }
    if calc_mask != row.active_check_mask {
        return Err(format!(
            "{ctx}.active_check_mask ({}) contradicts checks[] bitmask (0x{calc_mask:02x})",
            row.active_check_mask_hex
        ));
    }
    if calc_pass != row.pass_count || calc_warn != row.warn_count || calc_fail != row.fail_count {
        return Err(format!(
            "{ctx} reported counts (pass={}, warn={}, fail={}) contradict checks[] (pass={calc_pass}, warn={calc_warn}, fail={calc_fail})",
            row.pass_count, row.warn_count, row.fail_count
        ));
    }

    if row.overall == VisionComplianceVerdict::Pass {
        if !row.worst_check.is_empty() {
            return Err(format!(
                "{ctx}.worst_check `{}` must be empty when overall is `pass`",
                row.worst_check
            ));
        }
    } else {
        if row.worst_check.is_empty() {
            return Err(format!(
                "{ctx}.worst_check must be non-empty when overall is `{}`",
                row.overall.as_str()
            ));
        }
        if canonical_check_id(&row.worst_check).is_none() {
            return Err(format!(
                "{ctx}.worst_check `{}` is not a canonical vision compliance check",
                row.worst_check
            ));
        }
        let matches = row
            .checks
            .iter()
            .any(|c| c.name == row.worst_check && c.verdict == row.overall);
        if !matches {
            return Err(format!(
                "{ctx}.worst_check `{}` does not match any active check with verdict `{}`",
                row.worst_check,
                row.overall.as_str()
            ));
        }
    }

    Ok(())
}

fn evaluate_row_violations(
    row: &McuVisionComplianceRow,
    ceilings: McuVisionComplianceCeilings,
) -> Vec<String> {
    let mut violations = Vec::new();
    if ceilings.required_vision_score_permille > 0
        && row.vision_score_permille < ceilings.required_vision_score_permille
    {
        violations.push(format!(
            "{}: vision_score_permille {} ({}) < required_vision_score_permille {} ({})",
            row.label,
            row.vision_score_permille,
            fmt_vision_permille_pct(row.vision_score_permille),
            ceilings.required_vision_score_permille,
            fmt_vision_permille_pct(ceilings.required_vision_score_permille),
        ));
    }
    if ceilings.required_active_checks > 0 && row.active_count < ceilings.required_active_checks {
        violations.push(format!(
            "{}: active_count {} (mask {}) < required_active_checks {}",
            row.label, row.active_count, row.active_check_mask_hex, ceilings.required_active_checks
        ));
    }
    if row.warn_count > ceilings.max_warn_count {
        violations.push(format!(
            "{}: warn_count {} > max_warn_count {}",
            row.label, row.warn_count, ceilings.max_warn_count
        ));
    }
    if ceilings.require_zero_fail_count
        && (row.fail_count > 0 || row.overall == VisionComplianceVerdict::Fail)
    {
        violations.push(format!(
            "{}: fail_count {} (overall={}, worst_check={}) violates require_zero_fail_count=true",
            row.label,
            row.fail_count,
            row.overall.as_str(),
            if row.worst_check.is_empty() {
                "-"
            } else {
                &row.worst_check
            }
        ));
    }
    violations
}

fn parse_target_row(
    val: &Value,
    idx: usize,
    ceilings: McuVisionComplianceCeilings,
) -> Result<McuVisionComplianceRow, String> {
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

    let overall_str = obj
        .get("overall")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}.overall must be a string"))?;
    let overall = VisionComplianceVerdict::parse(overall_str, &ctx)?;

    let vision_score_permille = req_u64(obj, "vision_score_permille", &ctx)?;
    let pass_count = req_u64(obj, "pass_count", &ctx)?;
    let warn_count = req_u64(obj, "warn_count", &ctx)?;
    let fail_count = req_u64(obj, "fail_count", &ctx)?;
    let active_check_mask = parse_mask_u8(obj, &ctx)?;
    let active_count = opt_u64(obj, "active_count", &ctx)?
        .unwrap_or_else(|| u64::from(active_check_mask.count_ones()));

    let worst_check = match obj
        .get("worst_check")
        .or_else(|| obj.get("worst_check_tag"))
    {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_ascii_lowercase(),
        Some(_) => return Err(format!("{ctx}.worst_check must be a string")),
    };

    let checks = parse_checks(obj, &ctx)?;

    let mut row = McuVisionComplianceRow {
        label,
        overall,
        vision_score_permille,
        active_count,
        pass_count,
        warn_count,
        fail_count,
        active_check_mask,
        active_check_mask_hex: fmt_vision_mask_hex(active_check_mask),
        worst_check,
        checks,
        passed: false,
        violations: Vec::new(),
    };
    validate_row_invariants(&row, &ctx)?;
    let viols = evaluate_row_violations(&row, ceilings);
    row.passed = viols.is_empty();
    row.violations = viols;
    Ok(row)
}

/// Evaluates raw Daedalus `/v1/vision/compliance` JSON (single object, `{ "targets": [...] }`,
/// or `[...]`) against `ceilings` into a deterministic [`McuVisionComplianceGateReport`].
pub fn evaluate_mcu_vision_compliance_gate(
    product: &str,
    raw_json: &[u8],
    ceilings: McuVisionComplianceCeilings,
) -> Result<McuVisionComplianceGateReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".into());
    }
    validate_ceilings(ceilings)?;

    let val: Value = serde_json::from_slice(raw_json)
        .map_err(|e| format!("parsing vision-compliance telemetry JSON: {e}"))?;
    reject_vision_compliance_forbidden_min_keys(&val, "")?;

    let target_vals: Vec<&Value> = match &val {
        Value::Array(arr) => {
            if arr.is_empty() {
                return Err("vision-compliance telemetry array must be non-empty".into());
            }
            arr.iter().collect()
        }
        Value::Object(map) => {
            if let Some(t) = map.get("targets") {
                let arr = t
                    .as_array()
                    .ok_or_else(|| "`targets` must be a non-empty JSON array".to_string())?;
                if arr.is_empty() {
                    return Err("`targets` array must be non-empty".into());
                }
                arr.iter().collect()
            } else {
                vec![&val]
            }
        }
        _ => {
            return Err(
                "vision-compliance telemetry JSON must be an object or array of objects".into(),
            );
        }
    };

    let mut targets = Vec::with_capacity(target_vals.len());
    for (idx, tv) in target_vals.iter().enumerate() {
        targets.push(parse_target_row(tv, idx, ceilings)?);
    }
    targets.sort_by(|a, b| a.label.cmp(&b.label));

    let mut seen_labels = BTreeSet::new();
    for t in &targets {
        if !seen_labels.insert(t.label.clone()) {
            return Err(format!(
                "duplicate vision-compliance target label `{}`",
                t.label
            ));
        }
    }

    let target_count = targets.len();
    let passed_targets = targets.iter().filter(|t| t.passed).count();
    let failed_targets = target_count.saturating_sub(passed_targets);

    let mut worst_overall = VisionComplianceVerdict::Pass;
    let mut floor_vision_score_permille = 1_000u64;
    let mut floor_active_count = VISION_COMPLIANCE_CHECK_COUNT as u64;
    let mut common_active_mask = VISION_COMPLIANCE_FULL_MASK;
    let mut total_pass_count = 0u64;
    let mut total_warn_count = 0u64;
    let mut total_fail_count = 0u64;
    let mut worst_check = String::new();
    let mut violations = Vec::new();

    for t in &targets {
        if t.overall > worst_overall {
            worst_overall = t.overall;
            worst_check = t.worst_check.clone();
        } else if t.overall == worst_overall && worst_check.is_empty() && !t.worst_check.is_empty()
        {
            worst_check = t.worst_check.clone();
        }
        floor_vision_score_permille = floor_vision_score_permille.min(t.vision_score_permille);
        floor_active_count = floor_active_count.min(t.active_count);
        common_active_mask &= t.active_check_mask;
        total_pass_count = total_pass_count.saturating_add(t.pass_count);
        total_warn_count = total_warn_count.saturating_add(t.warn_count);
        total_fail_count = total_fail_count.saturating_add(t.fail_count);
        violations.extend(t.violations.iter().cloned());
    }

    let pass = failed_targets == 0 && violations.is_empty();
    Ok(McuVisionComplianceGateReport {
        format: MCU_VISION_COMPLIANCE_GATE_FORMAT.into(),
        version: MCU_VISION_COMPLIANCE_GATE_VERSION,
        product: product.into(),
        pass,
        passed: pass,
        verified: true,
        ceilings,
        target_count,
        passed_targets,
        failed_targets,
        worst_overall,
        floor_vision_score_permille,
        floor_active_count,
        common_active_mask,
        common_active_mask_hex: fmt_vision_mask_hex(common_active_mask),
        total_pass_count,
        total_warn_count,
        total_fail_count,
        worst_check,
        targets,
        violations,
    })
}

/// Renders a deterministic Markdown summary of [`McuVisionComplianceGateReport`].
pub fn render_mcu_vision_compliance_gate_markdown(r: &McuVisionComplianceGateReport) -> String {
    let mut md = String::new();
    let status = if r.pass { "PASS" } else { "FAIL" };
    let _ = writeln!(
        md,
        "# MCU Vision Compliance Gate — `{}` ({status})\n",
        r.product
    );
    let _ = writeln!(
        md,
        "- **Overall**: `{}` | **Score Floor**: {} ({} permille) | **Active Checks**: {}/6 (`{}`) | **Totals**: {}P / {}W / {}F | **Worst Check**: `{}`",
        r.worst_overall.as_str(),
        fmt_vision_permille_pct(r.floor_vision_score_permille),
        r.floor_vision_score_permille,
        r.floor_active_count,
        r.common_active_mask_hex,
        r.total_pass_count,
        r.total_warn_count,
        r.total_fail_count,
        if r.worst_check.is_empty() {
            "none"
        } else {
            &r.worst_check
        }
    );
    let _ = writeln!(
        md,
        "- **Policy**: required_score >= {} ({}), required_active >= {}, max_warn <= {}, require_zero_fail = {}\n",
        fmt_vision_permille_pct(r.ceilings.required_vision_score_permille),
        r.ceilings.required_vision_score_permille,
        r.ceilings.required_active_checks,
        r.ceilings.max_warn_count,
        r.ceilings.require_zero_fail_count
    );

    md.push_str("| Target | Overall | Score | Active | Mask | Pass | Warn | Fail | Worst Check | Status |\n");
    md.push_str("| --- | --- | ---: | ---: | --- | ---: | ---: | ---: | --- | --- |\n");
    for t in &r.targets {
        let st = if t.passed { "PASS" } else { "FAIL" };
        let wc = if t.worst_check.is_empty() {
            "-"
        } else {
            &t.worst_check
        };
        let _ = writeln!(
            md,
            "| `{}` | `{}` | {} | {}/6 | `{}` | {} | {} | {} | `{wc}` | {st} |",
            t.label,
            t.overall.as_str(),
            fmt_vision_permille_pct(t.vision_score_permille),
            t.active_count,
            t.active_check_mask_hex,
            t.pass_count,
            t.warn_count,
            t.fail_count
        );
    }

    md.push_str("\n## Per-Check Breakdown\n\n");
    md.push_str("| Target | ID | Check | Verdict | Detail |\n");
    md.push_str("| --- | ---: | --- | --- | ---: |\n");
    for t in &r.targets {
        for c in &t.checks {
            let _ = writeln!(
                md,
                "| `{}` | {} | `{}` | `{}` | {} |",
                t.label,
                c.id,
                c.name,
                c.verdict.as_str(),
                c.detail
            );
        }
    }

    if !r.violations.is_empty() {
        md.push_str("\n## Violations\n\n");
        for v in &r.violations {
            let _ = writeln!(md, "- {v}");
        }
    }
    md
}

/// Fail-closed verifier for [`McuVisionComplianceGateReport`] JSON bytes.
pub fn verify_mcu_vision_compliance_gate_bytes(
    raw_json: &[u8],
    ceilings: McuVisionComplianceCeilings,
) -> Result<McuVisionComplianceGateVerifyReport, String> {
    validate_ceilings(ceilings)?;
    let val: Value = serde_json::from_slice(raw_json)
        .map_err(|e| format!("parsing vision-compliance gate receipt JSON: {e}"))?;
    reject_vision_compliance_forbidden_min_keys(&val, "")?;

    let report: McuVisionComplianceGateReport = serde_json::from_value(val)
        .map_err(|e| format!("decoding McuVisionComplianceGateReport: {e}"))?;

    if report.format != MCU_VISION_COMPLIANCE_GATE_FORMAT {
        return Err(format!(
            "unexpected format `{}` (expected `{MCU_VISION_COMPLIANCE_GATE_FORMAT}`)",
            report.format
        ));
    }
    if report.version != MCU_VISION_COMPLIANCE_GATE_VERSION {
        return Err(format!(
            "unsupported version {} (expected {MCU_VISION_COMPLIANCE_GATE_VERSION})",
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
            "target_count ({}) != targets.len() ({})",
            report.target_count,
            report.targets.len()
        ));
    }

    let mut seen_labels = BTreeSet::new();
    let mut calc_passed = 0usize;
    let mut calc_worst = VisionComplianceVerdict::Pass;
    let mut calc_floor_score = 1_000u64;
    let mut calc_floor_active = VISION_COMPLIANCE_CHECK_COUNT as u64;
    let mut calc_common_mask = VISION_COMPLIANCE_FULL_MASK;
    let mut calc_pass = 0u64;
    let mut calc_warn = 0u64;
    let mut calc_fail = 0u64;
    let mut all_viols = Vec::new();

    for (idx, t) in report.targets.iter().enumerate() {
        if !seen_labels.insert(t.label.clone()) {
            return Err(format!("duplicate target label `{}`", t.label));
        }
        let ctx = format!("targets[{idx}]");
        if t.active_check_mask_hex != fmt_vision_mask_hex(t.active_check_mask) {
            return Err(format!(
                "{ctx}.active_check_mask_hex `{}` != `{}`",
                t.active_check_mask_hex,
                fmt_vision_mask_hex(t.active_check_mask)
            ));
        }
        validate_row_invariants(t, &ctx)?;
        let row_viols = evaluate_row_violations(t, ceilings);
        if row_viols.is_empty() {
            calc_passed += 1;
        }
        all_viols.extend(row_viols);

        if t.overall > calc_worst {
            calc_worst = t.overall;
        }
        calc_floor_score = calc_floor_score.min(t.vision_score_permille);
        calc_floor_active = calc_floor_active.min(t.active_count);
        calc_common_mask &= t.active_check_mask;
        calc_pass = calc_pass.saturating_add(t.pass_count);
        calc_warn = calc_warn.saturating_add(t.warn_count);
        calc_fail = calc_fail.saturating_add(t.fail_count);
    }

    if report.worst_overall != calc_worst {
        return Err(format!(
            "worst_overall `{}` != recomputed `{}`",
            report.worst_overall.as_str(),
            calc_worst.as_str()
        ));
    }
    if report.floor_vision_score_permille != calc_floor_score {
        return Err(format!(
            "floor_vision_score_permille ({}) != recomputed ({calc_floor_score})",
            report.floor_vision_score_permille
        ));
    }
    if report.floor_active_count != calc_floor_active {
        return Err(format!(
            "floor_active_count ({}) != recomputed ({calc_floor_active})",
            report.floor_active_count
        ));
    }
    if report.common_active_mask != calc_common_mask {
        return Err(format!(
            "common_active_mask (0x{:02x}) != recomputed (0x{calc_common_mask:02x})",
            report.common_active_mask
        ));
    }
    if report.common_active_mask_hex != fmt_vision_mask_hex(calc_common_mask) {
        return Err(format!(
            "common_active_mask_hex `{}` != `{}`",
            report.common_active_mask_hex,
            fmt_vision_mask_hex(calc_common_mask)
        ));
    }
    if report.total_pass_count != calc_pass
        || report.total_warn_count != calc_warn
        || report.total_fail_count != calc_fail
    {
        return Err(format!(
            "total counts (P={}, W={}, F={}) != recomputed (P={calc_pass}, W={calc_warn}, F={calc_fail})",
            report.total_pass_count, report.total_warn_count, report.total_fail_count
        ));
    }
    if !report.pass || !report.passed || !report.verified || report.failed_targets > 0 {
        return Err("vision-compliance gate receipt reports pass=false / verified=false".into());
    }
    if !all_viols.is_empty() {
        return Err(format!(
            "vision-compliance gate verification failed policy: {}",
            all_viols.join("; ")
        ));
    }

    let report_sha256 = Digest::of_bytes(raw_json).hex();
    Ok(McuVisionComplianceGateVerifyReport {
        format: MCU_VISION_COMPLIANCE_GATE_VERIFY_FORMAT.into(),
        version: MCU_VISION_COMPLIANCE_GATE_VERIFY_VERSION,
        product: report.product,
        verified: true,
        pass: true,
        passed: true,
        report_sha256,
        ceilings,
        target_count: report.target_count,
        passed_targets: calc_passed,
        failed_targets: report.target_count.saturating_sub(calc_passed),
        worst_overall: calc_worst,
        floor_vision_score_permille: calc_floor_score,
        floor_active_count: calc_floor_active,
        common_active_mask: calc_common_mask,
        common_active_mask_hex: fmt_vision_mask_hex(calc_common_mask),
        total_pass_count: calc_pass,
        total_warn_count: calc_warn,
        total_fail_count: calc_fail,
        worst_check: report.worst_check,
    })
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod 0644 {}: {e}", path.display()))?;
    Ok(())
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
        for ent in
            std::fs::read_dir(&path).map_err(|e| format!("reading `{label}` artifact dir: {e}"))?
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

/// Daedalus node `gaia.report.mcu-vision-compliance-gate`.
#[node(
    id = "gaia.report.mcu-vision-compliance-gate",
    inputs(
        store,
        telemetry,
        product,
        required_vision_score_permille,
        required_active_checks,
        max_warn_count,
        require_zero_fail_count,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_vision_compliance_gate(
    store: &str,
    telemetry: Artifact,
    product: &str,
    required_vision_score_permille: i64,
    required_active_checks: i64,
    max_warn_count: i64,
    require_zero_fail_count: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NODE_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NODE_NAME, msg);
    let (tel_obj, tel_path) =
        resolve_artifact_file(&store, &telemetry, "telemetry").map_err(fail)?;
    let req_score = u64::try_from(required_vision_score_permille)
        .map_err(|_| fail("required_vision_score_permille must be >= 0".into()))?;
    let req_active = u64::try_from(required_active_checks)
        .map_err(|_| fail("required_active_checks must be >= 0".into()))?;
    let max_warn =
        u64::try_from(max_warn_count).map_err(|_| fail("max_warn_count must be >= 0".into()))?;
    let ceilings = McuVisionComplianceCeilings {
        required_vision_score_permille: req_score,
        required_active_checks: req_active,
        max_warn_count: max_warn,
        require_zero_fail_count,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NODE_NAME, RECIPE_VERSION)
        .input("telemetry", tel_obj.digest)
        .config("product", product)
        .config("required_vision_score_permille", req_score.to_string())
        .config("required_active_checks", req_active.to_string())
        .config("max_warn_count", max_warn.to_string())
        .config(
            "require_zero_fail_count",
            if require_zero_fail_count { "1" } else { "0" },
        )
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
            let report =
                evaluate_mcu_vision_compliance_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "mcu-vision-compliance-gate failed: {}",
                    report.violations.join("; ")
                )));
            }
            let json_bytes = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing report JSON: {e}")))?;
            let md = render_mcu_vision_compliance_gate_markdown(&report);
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

/// Daedalus node `gaia.check.mcu-vision-compliance-gate`.
#[node(
    id = "gaia.check.mcu-vision-compliance-gate",
    inputs(
        store,
        report,
        required_vision_score_permille,
        required_active_checks,
        max_warn_count,
        require_zero_fail_count
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_vision_compliance_gate(
    store: &str,
    report: Artifact,
    required_vision_score_permille: i64,
    required_active_checks: i64,
    max_warn_count: i64,
    require_zero_fail_count: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(VERIFY_NODE_NAME))?;
    let fail = |msg: String| StepError::body(VERIFY_NODE_NAME, msg);
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;
    let req_score = u64::try_from(required_vision_score_permille)
        .map_err(|_| fail("required_vision_score_permille must be >= 0".into()))?;
    let req_active = u64::try_from(required_active_checks)
        .map_err(|_| fail("required_active_checks must be >= 0".into()))?;
    let max_warn =
        u64::try_from(max_warn_count).map_err(|_| fail("max_warn_count must be >= 0".into()))?;
    let ceilings = McuVisionComplianceCeilings {
        required_vision_score_permille: req_score,
        required_active_checks: req_active,
        max_warn_count: max_warn,
        require_zero_fail_count,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(VERIFY_NODE_NAME, RECIPE_VERSION)
        .input("report", rep_obj.digest)
        .config("required_vision_score_permille", req_score.to_string())
        .config("required_active_checks", req_active.to_string())
        .config("max_warn_count", max_warn.to_string())
        .config(
            "require_zero_fail_count",
            if require_zero_fail_count { "1" } else { "0" },
        )
        .finish();

    let made = Step::new(&store, cx, VERIFY_NODE_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw =
                std::fs::read(&rep_path).map_err(|e| fail(format!("reading gate receipt: {e}")))?;
            let verified = verify_mcu_vision_compliance_gate_bytes(&raw, ceilings).map_err(fail)?;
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

    fn sample_daedalus_vision_compliance_json() -> Value {
        serde_json::from_str(
            r#"{
                "overall": "pass",
                "vision_score_permille": 1000,
                "active_count": 6,
                "pass_count": 6,
                "warn_count": 0,
                "fail_count": 0,
                "active_check_mask": 63,
                "worst_check": "",
                "checks": [
                    { "id": 0, "name": "pose",     "verdict": "pass", "detail": 200 },
                    { "id": 1, "name": "coplanar", "verdict": "pass", "detail": 1000 },
                    { "id": 2, "name": "latency",  "verdict": "pass", "detail": 1000 },
                    { "id": 3, "name": "pacer",    "verdict": "pass", "detail": 1000 },
                    { "id": 4, "name": "ae",       "verdict": "pass", "detail": 8500 },
                    { "id": 5, "name": "sync",     "verdict": "pass", "detail": 1000 }
                ]
            }"#,
        )
        .expect("sample vision compliance json")
    }

    fn strict_ceilings() -> McuVisionComplianceCeilings {
        McuVisionComplianceCeilings {
            required_vision_score_permille: 900,
            required_active_checks: 6,
            max_warn_count: 0,
            require_zero_fail_count: true,
        }
    }

    #[test]
    fn evaluates_and_verifies_verbatim_and_multi_target_vision_compliance_reproducibly() {
        let raw = serde_json::to_vec_pretty(&sample_daedalus_vision_compliance_json())
            .expect("serialize sample");
        let rep_a = evaluate_mcu_vision_compliance_gate("unit-prod", &raw, strict_ceilings())
            .expect("eval a");
        let rep_b = evaluate_mcu_vision_compliance_gate("unit-prod", &raw, strict_ceilings())
            .expect("eval b");
        assert_eq!(rep_a, rep_b);
        assert!(rep_a.pass);
        assert_eq!(rep_a.worst_overall, VisionComplianceVerdict::Pass);
        assert_eq!(rep_a.floor_vision_score_permille, 1000);
        assert_eq!(rep_a.floor_active_count, 6);
        assert_eq!(rep_a.common_active_mask, 0x3F);
        assert_eq!(rep_a.common_active_mask_hex, "0x3f");
        assert_eq!(rep_a.total_pass_count, 6);
        assert_eq!(rep_a.total_warn_count, 0);
        assert_eq!(rep_a.total_fail_count, 0);
        assert_eq!(rep_a.worst_check, "");

        let bytes = serde_json::to_vec_pretty(&rep_a).expect("ser rep");
        let ver =
            verify_mcu_vision_compliance_gate_bytes(&bytes, strict_ceilings()).expect("verify ok");
        assert!(ver.verified);
        assert_eq!(ver.format, MCU_VISION_COMPLIANCE_GATE_VERIFY_FORMAT);
        assert_eq!(ver.common_active_mask_hex, "0x3f");
        assert_eq!(ver.floor_vision_score_permille, 1000);

        let md = render_mcu_vision_compliance_gate_markdown(&rep_a);
        assert!(md.contains("MCU Vision Compliance Gate"));
        assert!(md.contains("0x3f"));
        assert!(md.contains("`coplanar`"));

        // Multi-target wrapper + hex mask + sparse warn subset allowed under relaxed ceilings.
        let sparse: Value = serde_json::from_str(
            r#"{
                "label": "sparse-node",
                "overall": "warn",
                "vision_score_permille": 875,
                "active_count": 2,
                "pass_count": 1,
                "warn_count": 1,
                "fail_count": 0,
                "active_check_mask": "0x11",
                "worst_check": "pose",
                "checks": [
                    { "id": 4, "name": "ae",   "verdict": "pass", "detail": 8200 },
                    { "id": 0, "name": "pose", "verdict": "warn", "detail": 2000 }
                ]
            }"#,
        )
        .expect("sparse json");
        let multi = serde_json::json!({ "targets": [sparse] });
        let relaxed = McuVisionComplianceCeilings {
            required_vision_score_permille: 850,
            required_active_checks: 2,
            max_warn_count: 1,
            require_zero_fail_count: true,
        };
        let rep_sparse = evaluate_mcu_vision_compliance_gate(
            "unit-prod",
            &serde_json::to_vec(&multi).expect("ser"),
            relaxed,
        )
        .expect("sparse multi-target must pass under relaxed ceilings");
        assert!(rep_sparse.pass);
        assert_eq!(rep_sparse.common_active_mask, 0x11);
        assert_eq!(rep_sparse.worst_check, "pose");
        // Checks deterministically sorted by id.
        assert_eq!(rep_sparse.targets[0].checks[0].id, 0);
        assert_eq!(rep_sparse.targets[0].checks[1].id, 4);
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_all_four_policy_thresholds() {
        // 1. Forbidden `min` key anywhere.
        let mut bad_min = sample_daedalus_vision_compliance_json();
        bad_min["min_score"] = serde_json::json!(900);
        let err = evaluate_mcu_vision_compliance_gate(
            "unit-prod",
            &serde_json::to_vec(&bad_min).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("min_score must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Count invariant violation: pass_count + warn_count + fail_count != active_check_mask.count_ones().
        let mut bad_sum = sample_daedalus_vision_compliance_json();
        bad_sum["pass_count"] = serde_json::json!(5);
        let err = evaluate_mcu_vision_compliance_gate(
            "unit-prod",
            &serde_json::to_vec(&bad_sum).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("count sum mismatch must fail");
        assert!(err.contains("active_check_mask.count_ones()"), "{err}");

        // 3. Overall verdict contradiction (overall=pass with fail_count=1).
        let bad_overall: Value = serde_json::from_str(
            r#"{
                "overall": "pass",
                "vision_score_permille": 650,
                "active_count": 2,
                "pass_count": 1,
                "warn_count": 0,
                "fail_count": 1,
                "active_check_mask": 3,
                "worst_check": "",
                "checks": [
                    { "id": 0, "name": "pose",     "verdict": "pass", "detail": 100 },
                    { "id": 1, "name": "coplanar", "verdict": "fail", "detail": 400 }
                ]
            }"#,
        )
        .expect("bad_overall json");
        let err = evaluate_mcu_vision_compliance_gate(
            "unit-prod",
            &serde_json::to_vec(&bad_overall).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("overall contradiction must fail");
        assert!(err.contains("contradicts verdict counts"), "{err}");

        // 4. All 4 policy thresholds fail closed.
        let bad_pol: Value = serde_json::from_str(
            r#"{
                "overall": "fail",
                "vision_score_permille": 525,
                "active_count": 4,
                "pass_count": 2,
                "warn_count": 1,
                "fail_count": 1,
                "active_check_mask": 15,
                "worst_check": "latency",
                "checks": [
                    { "id": 0, "name": "pose",     "verdict": "pass", "detail": 200 },
                    { "id": 1, "name": "coplanar", "verdict": "warn", "detail": 750 },
                    { "id": 2, "name": "latency",  "verdict": "fail", "detail": 600 },
                    { "id": 3, "name": "pacer",    "verdict": "pass", "detail": 995 }
                ]
            }"#,
        )
        .expect("bad_pol json");
        let rep = evaluate_mcu_vision_compliance_gate(
            "unit-prod",
            &serde_json::to_vec(&bad_pol).expect("ser"),
            strict_ceilings(),
        )
        .expect("eval returns failing report");
        assert!(!rep.pass);
        let joined = rep.violations.join(" | ");
        assert!(
            joined.contains("required_vision_score_permille"),
            "{joined}"
        );
        assert!(joined.contains("required_active_checks"), "{joined}");
        assert!(joined.contains("max_warn_count"), "{joined}");
        assert!(joined.contains("require_zero_fail_count"), "{joined}");

        // Verifier also rejects failing receipt.
        let err = verify_mcu_vision_compliance_gate_bytes(
            &serde_json::to_vec(&rep).expect("ser"),
            strict_ceilings(),
        )
        .expect_err("verifier must reject failing receipt");
        assert!(err.contains("pass=false"), "{err}");
    }
}
