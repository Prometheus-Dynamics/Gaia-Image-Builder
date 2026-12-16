//! Pure-Rust, zero-`unsafe`, zero-external-tool MCU 16-Subsystem Health Rollup Gate
//! (`gaia.report.mcu-health-rollup-gate` + fail-closed `gaia.check.mcu-health-rollup-gate`).
//!
//! Aligned directly with Daedalus `McuSystemHealthRollup` / `write_health_rollup_json`
//! (`/v1/health/rollup`, full 16-subsystem `0xFFFF` bitmask): ingests verbatim Daedalus
//! single-object JSON as well as multi-target `{ "targets": [...] }` and `[...]` arrays carrying:
//! - `overall`: `"ok" | "warn" | "degraded" | "critical"`
//! - `health_score_permille`: `0..=1000`
//! - `active_subsystem_mask`: `u16` integer or `"0x..."` hex string
//! - `active_count` (optional; verified against `subsystems.len()` and `mask.count_ones()`)
//! - `ok_count`, `warn_count`, `degraded_count`, `critical_count`
//! - `worst_subsystem` / `worst_subsystem_tag`
//! - `subsystems`: `[{ id / name, verdict, detail? }]` covering the 16 canonical MCU monitors
//!   (`power`, `peers`, `stages`, `net`, `pacer`, `memory`, `exposure`, `calib`, `serial`,
//!   `vision`, `latency`, `cores`, `dma`, `boot`, `optics`, `mode`).
//!
//! Enforces `required_health_score_permille`, `max_degraded_count`, `require_zero_critical`,
//! `required_active_subsystems`, exact count/mask/verdict/worst-subsystem consistency invariants,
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

const REPORT_NODE_NAME: &str = "gaia.report.mcu-health-rollup-gate";
const VERIFY_NODE_NAME: &str = "gaia.check.mcu-health-rollup-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-health-rollup-gate.json";
const SUMMARY_FILE: &str = "mcu-health-rollup-gate.md";
const VERIFY_FILE: &str = "mcu-health-rollup-gate-verify.json";

/// Schema identifier of [`McuHealthRollupGateReport`].
pub const MCU_HEALTH_ROLLUP_GATE_FORMAT: &str = "gaia.mcu-health-rollup-gate";
/// Schema version of [`McuHealthRollupGateReport`].
pub const MCU_HEALTH_ROLLUP_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuHealthRollupGateVerifyReport`].
pub const MCU_HEALTH_ROLLUP_GATE_VERIFY_FORMAT: &str = "gaia.mcu-health-rollup-gate-verify";
/// Schema version of [`McuHealthRollupGateVerifyReport`].
pub const MCU_HEALTH_ROLLUP_GATE_VERIFY_VERSION: u32 = 1;

/// Total canonical MCU subsystems in the 16-bit `0xFFFF` rollup bitmask.
pub const ROLLUP_SUBSYSTEM_COUNT: usize = 16;

/// Canonical 16 subsystem names ordered by bit position (`0..16`), matching Daedalus
/// `RollupSubsystem`.
pub const CANONICAL_SUBSYSTEM_NAMES: [&str; ROLLUP_SUBSYSTEM_COUNT] = [
    "power",    // bit 0
    "peers",    // bit 1
    "stages",   // bit 2
    "net",      // bit 3
    "pacer",    // bit 4
    "memory",   // bit 5
    "exposure", // bit 6
    "calib",    // bit 7
    "serial",   // bit 8
    "vision",   // bit 9
    "latency",  // bit 10
    "cores",    // bit 11
    "dma",      // bit 12
    "boot",     // bit 13
    "optics",   // bit 14
    "mode",     // bit 15
];

/// Unified four-level health verdict matching Daedalus `SubsystemVerdict`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollupVerdict {
    Ok,
    Warn,
    Degraded,
    Critical,
}

impl RollupVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Degraded => "degraded",
            Self::Critical => "critical",
        }
    }

    fn parse(raw: &str, ctx: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ok" => Ok(Self::Ok),
            "warn" => Ok(Self::Warn),
            "degraded" => Ok(Self::Degraded),
            "critical" => Ok(Self::Critical),
            other => Err(format!(
                "{ctx} verdict `{other}` is unsupported (expected ok|warn|degraded|critical)"
            )),
        }
    }
}

/// One validated subsystem row inside [`McuHealthRollupRow`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollupSubsystemRow {
    pub id: u8,
    pub name: String,
    pub verdict: RollupVerdict,
    pub detail: u64,
}

/// Active policy thresholds enforced by `gaia.report.mcu-health-rollup-gate` and
/// `gaia.check.mcu-health-rollup-gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuHealthRollupCeilings {
    /// Required floor on `health_score_permille` (`0..=1000`, `0` disables).
    pub required_health_score_permille: u64,
    /// Maximum permitted `degraded_count` per target (`0` requires zero degraded subsystems).
    pub max_degraded_count: u64,
    /// When `true`, rejects any target with `critical_count > 0` or `overall == critical`.
    pub require_zero_critical: bool,
    /// Minimum required active subsystems per target (`0..=16`, `0` disables).
    pub required_active_subsystems: u64,
}

/// One validated target row inside [`McuHealthRollupGateReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuHealthRollupRow {
    pub label: String,
    pub overall: RollupVerdict,
    pub health_score_permille: u64,
    pub active_count: u64,
    pub ok_count: u64,
    pub warn_count: u64,
    pub degraded_count: u64,
    pub critical_count: u64,
    pub active_subsystem_mask: u16,
    pub active_subsystem_mask_hex: String,
    pub worst_subsystem: String,
    pub subsystems: Vec<RollupSubsystemRow>,
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.report.mcu-health-rollup-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuHealthRollupGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub ceilings: McuHealthRollupCeilings,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub worst_overall: RollupVerdict,
    pub floor_health_score_permille: u64,
    pub floor_active_subsystems: u64,
    pub common_active_subsystem_mask: u16,
    pub common_active_subsystem_mask_hex: String,
    pub total_ok_count: u64,
    pub total_warn_count: u64,
    pub total_degraded_count: u64,
    pub total_critical_count: u64,
    pub worst_subsystem: String,
    pub targets: Vec<McuHealthRollupRow>,
    pub violations: Vec<String>,
}

/// Deterministic JSON receipt emitted by `gaia.check.mcu-health-rollup-gate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuHealthRollupGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub receipt_sha256: String,
    pub ceilings: McuHealthRollupCeilings,
    pub target_count: usize,
    pub worst_overall: RollupVerdict,
    pub floor_health_score_permille: u64,
    pub floor_active_subsystems: u64,
    pub common_active_subsystem_mask: u16,
    pub common_active_subsystem_mask_hex: String,
    pub total_ok_count: u64,
    pub total_warn_count: u64,
    pub total_degraded_count: u64,
    pub total_critical_count: u64,
    pub worst_subsystem: String,
}

/// Formats permille (`0..=1000`) as a deterministic one-decimal percentage string (`100.0%`).
pub fn fmt_rollup_permille_pct(permille: u64) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
}

/// Formats a 16-bit subsystem bitmask as lowercase `0x0000`..`0xffff`.
pub fn fmt_rollup_mask_hex(mask: u16) -> String {
    format!("0x{mask:04x}")
}

/// Recursively rejects any `min` / `min_*` / `*_min` JSON key anywhere in a health-rollup payload.
pub fn reject_health_rollup_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)
}

fn validate_ceilings(ceilings: McuHealthRollupCeilings) -> Result<(), String> {
    if ceilings.required_health_score_permille > 1_000 {
        return Err(format!(
            "required_health_score_permille ({}) exceeds 1000",
            ceilings.required_health_score_permille
        ));
    }
    if ceilings.required_active_subsystems > ROLLUP_SUBSYSTEM_COUNT as u64 {
        return Err(format!(
            "required_active_subsystems ({}) exceeds {}",
            ceilings.required_active_subsystems, ROLLUP_SUBSYSTEM_COUNT
        ));
    }
    Ok(())
}

fn canonical_name_for_id(id: u8) -> Option<&'static str> {
    CANONICAL_SUBSYSTEM_NAMES.get(usize::from(id)).copied()
}

fn canonical_id_for_name(name: &str) -> Option<u8> {
    let lower = name.trim().to_ascii_lowercase();
    CANONICAL_SUBSYSTEM_NAMES
        .iter()
        .position(|&c| c == lower)
        .and_then(|idx| u8::try_from(idx).ok())
}

fn req_u64(obj: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}.{key} missing or not an unsigned integer"))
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
            .ok_or_else(|| format!("{ctx}.{key} must be an unsigned integer")),
    }
}

fn parse_mask_u16(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<u16, String> {
    let raw = obj
        .get(key)
        .ok_or_else(|| format!("{ctx}.{key} is required"))?;
    let parsed: u64 = match raw {
        Value::Number(n) => n
            .as_u64()
            .ok_or_else(|| format!("{ctx}.{key} must be an unsigned integer or 0x hex string"))?,
        Value::String(s) => {
            let trimmed = s.trim();
            if let Some(hex) = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
            {
                if hex.is_empty() {
                    return Err(format!("{ctx}.{key} hex string is empty"));
                }
                u64::from_str_radix(hex, 16)
                    .map_err(|e| format!("{ctx}.{key} invalid hex mask `{trimmed}`: {e}"))?
            } else {
                trimmed
                    .parse::<u64>()
                    .map_err(|e| format!("{ctx}.{key} invalid integer mask `{trimmed}`: {e}"))?
            }
        }
        _ => {
            return Err(format!(
                "{ctx}.{key} must be an unsigned integer or 0x hex string"
            ));
        }
    };
    u16::try_from(parsed)
        .map_err(|_| format!("{ctx}.{key} ({parsed}) exceeds 16-bit subsystem mask 0xFFFF (65535)"))
}

fn parse_worst_subsystem(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<String, String> {
    let primary = obj.get("worst_subsystem");
    let alias = obj.get("worst_subsystem_tag");
    let chosen = match (primary, alias) {
        (Some(p), Some(a)) if !p.is_null() && !a.is_null() => {
            let ps = p
                .as_str()
                .ok_or_else(|| format!("{ctx}.worst_subsystem must be a string"))?
                .trim();
            let as_ = a
                .as_str()
                .ok_or_else(|| format!("{ctx}.worst_subsystem_tag must be a string"))?
                .trim();
            if ps != as_ {
                return Err(format!(
                    "{ctx}.worst_subsystem (`{ps}`) conflicts with worst_subsystem_tag (`{as_}`)"
                ));
            }
            return Ok(ps.to_ascii_lowercase());
        }
        (Some(p), _) if !p.is_null() => Some(p),
        (_, Some(a)) if !a.is_null() => Some(a),
        _ => None,
    };
    match chosen {
        None => Ok(String::new()),
        Some(v) => v
            .as_str()
            .map(|s| s.trim().to_ascii_lowercase())
            .ok_or_else(|| format!("{ctx}.worst_subsystem must be a string or null")),
    }
}

fn parse_subsystems(
    obj: &serde_json::Map<String, Value>,
    ctx: &str,
) -> Result<Vec<RollupSubsystemRow>, String> {
    let arr = obj
        .get("subsystems")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{ctx}.subsystems missing or not an array"))?;
    let mut rows = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let sctx = format!("{ctx}.subsystems[{idx}]");
        let sobj = item
            .as_object()
            .ok_or_else(|| format!("{sctx} must be a JSON object"))?;
        let raw_id = opt_u64(sobj, "id", &sctx)?;
        let raw_name = match sobj.get("name") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| format!("{sctx}.name must be a string"))?
                    .trim()
                    .to_ascii_lowercase(),
            ),
        };
        let (id, name) = match (raw_id, raw_name) {
            (Some(id_u64), Some(name_str)) => {
                let id = u8::try_from(id_u64)
                    .ok()
                    .filter(|&i| usize::from(i) < ROLLUP_SUBSYSTEM_COUNT)
                    .ok_or_else(|| {
                        format!(
                            "{sctx}.id ({id_u64}) out of range 0..{}",
                            ROLLUP_SUBSYSTEM_COUNT
                        )
                    })?;
                let expected = canonical_name_for_id(id)
                    .ok_or_else(|| format!("{sctx}.id ({id}) has no canonical name"))?;
                if name_str != expected {
                    return Err(format!(
                        "{sctx} id {id} expects canonical subsystem name `{expected}`, got `{name_str}`"
                    ));
                }
                (id, expected.to_string())
            }
            (Some(id_u64), None) => {
                let id = u8::try_from(id_u64)
                    .ok()
                    .filter(|&i| usize::from(i) < ROLLUP_SUBSYSTEM_COUNT)
                    .ok_or_else(|| {
                        format!(
                            "{sctx}.id ({id_u64}) out of range 0..{}",
                            ROLLUP_SUBSYSTEM_COUNT
                        )
                    })?;
                let expected = canonical_name_for_id(id)
                    .ok_or_else(|| format!("{sctx}.id ({id}) has no canonical name"))?;
                (id, expected.to_string())
            }
            (None, Some(name_str)) => {
                let id = canonical_id_for_name(&name_str).ok_or_else(|| {
                    format!("{sctx}.name `{name_str}` is not a recognized canonical subsystem")
                })?;
                (id, name_str)
            }
            (None, None) => {
                return Err(format!("{sctx} must specify `id` and/or `name`"));
            }
        };
        let verdict_raw = sobj
            .get("verdict")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{sctx}.verdict missing or not a string"))?;
        let verdict = RollupVerdict::parse(verdict_raw, &format!("{sctx}.verdict"))?;
        let detail = opt_u64(sobj, "detail", &sctx)?.unwrap_or(0);
        rows.push(RollupSubsystemRow {
            id,
            name,
            verdict,
            detail,
        });
    }
    Ok(rows)
}

fn validate_row_invariants(row: &McuHealthRollupRow, ctx: &str) -> Result<(), String> {
    if row.health_score_permille > 1_000 {
        return Err(format!(
            "{ctx}.health_score_permille ({}) exceeds 1000",
            row.health_score_permille
        ));
    }
    if row.active_count > ROLLUP_SUBSYSTEM_COUNT as u64 {
        return Err(format!(
            "{ctx}.active_count ({}) exceeds {}",
            row.active_count, ROLLUP_SUBSYSTEM_COUNT
        ));
    }
    let expected_hex = fmt_rollup_mask_hex(row.active_subsystem_mask);
    if row.active_subsystem_mask_hex != expected_hex {
        return Err(format!(
            "{ctx}.active_subsystem_mask_hex (`{}`) does not match mask `{expected_hex}`",
            row.active_subsystem_mask_hex
        ));
    }

    let count_sum = row
        .ok_count
        .saturating_add(row.warn_count)
        .saturating_add(row.degraded_count)
        .saturating_add(row.critical_count);
    if count_sum != row.active_count {
        return Err(format!(
            "{ctx} verdict counts (ok={} + warn={} + degraded={} + critical={} = {count_sum}) do not equal active_count ({})",
            row.ok_count, row.warn_count, row.degraded_count, row.critical_count, row.active_count
        ));
    }
    let mask_ones = u64::from(row.active_subsystem_mask.count_ones());
    if mask_ones != row.active_count {
        return Err(format!(
            "{ctx}.active_subsystem_mask ({expected_hex}) has {mask_ones} set bit(s), contradicting active_count ({})",
            row.active_count
        ));
    }
    if row.subsystems.len() as u64 != row.active_count {
        return Err(format!(
            "{ctx}.subsystems length ({}) contradicts active_count ({})",
            row.subsystems.len(),
            row.active_count
        ));
    }

    let mut seen_ids = BTreeSet::new();
    let mut computed_mask = 0u16;
    let mut c_ok = 0u64;
    let mut c_warn = 0u64;
    let mut c_deg = 0u64;
    let mut c_crit = 0u64;
    let mut computed_overall = RollupVerdict::Ok;
    for (idx, sub) in row.subsystems.iter().enumerate() {
        let sctx = format!("{ctx}.subsystems[{idx}]");
        let expected_name = canonical_name_for_id(sub.id).ok_or_else(|| {
            format!(
                "{sctx}.id ({}) out of range 0..{}",
                sub.id, ROLLUP_SUBSYSTEM_COUNT
            )
        })?;
        if sub.name != expected_name {
            return Err(format!(
                "{sctx}.name (`{}`) does not match canonical name `{expected_name}` for id {}",
                sub.name, sub.id
            ));
        }
        if !seen_ids.insert(sub.id) {
            return Err(format!(
                "{sctx} duplicate subsystem id {} (`{}`)",
                sub.id, sub.name
            ));
        }
        computed_mask |= 1u16 << sub.id;
        match sub.verdict {
            RollupVerdict::Ok => c_ok += 1,
            RollupVerdict::Warn => c_warn += 1,
            RollupVerdict::Degraded => c_deg += 1,
            RollupVerdict::Critical => c_crit += 1,
        }
        if sub.verdict > computed_overall {
            computed_overall = sub.verdict;
        }
    }

    if computed_mask != row.active_subsystem_mask {
        return Err(format!(
            "{ctx}.active_subsystem_mask ({expected_hex}) does not match subsystems bitmask ({})",
            fmt_rollup_mask_hex(computed_mask)
        ));
    }
    if (c_ok, c_warn, c_deg, c_crit)
        != (
            row.ok_count,
            row.warn_count,
            row.degraded_count,
            row.critical_count,
        )
    {
        return Err(format!(
            "{ctx} reported counts (ok={}, warn={}, degraded={}, critical={}) contradict subsystems (ok={c_ok}, warn={c_warn}, degraded={c_deg}, critical={c_crit})",
            row.ok_count, row.warn_count, row.degraded_count, row.critical_count
        ));
    }
    if computed_overall != row.overall {
        return Err(format!(
            "{ctx}.overall (`{}`) contradicts worst subsystem verdict (`{}`)",
            row.overall.as_str(),
            computed_overall.as_str()
        ));
    }

    if row.overall == RollupVerdict::Ok {
        if !row.worst_subsystem.is_empty() {
            return Err(format!(
                "{ctx}.overall is `ok` but worst_subsystem is non-empty (`{}`)",
                row.worst_subsystem
            ));
        }
        if row.health_score_permille != 1_000 {
            return Err(format!(
                "{ctx}.overall is `ok` with zero penalties, expected health_score_permille 1000, got {}",
                row.health_score_permille
            ));
        }
    } else {
        if row.worst_subsystem.is_empty() {
            return Err(format!(
                "{ctx}.overall is `{}` but worst_subsystem is empty",
                row.overall.as_str()
            ));
        }
        let matches_worst = row
            .subsystems
            .iter()
            .any(|s| s.name == row.worst_subsystem && s.verdict == row.overall);
        if !matches_worst {
            return Err(format!(
                "{ctx}.worst_subsystem (`{}`) does not match any active subsystem with verdict `{}`",
                row.worst_subsystem,
                row.overall.as_str()
            ));
        }
    }

    Ok(())
}

fn evaluate_row_violations(
    row: &McuHealthRollupRow,
    ceilings: McuHealthRollupCeilings,
) -> Vec<String> {
    let mut violations = Vec::new();
    if ceilings.required_health_score_permille > 0
        && row.health_score_permille < ceilings.required_health_score_permille
    {
        violations.push(format!(
            "{}: health_score_permille {} ({}) < required_health_score_permille {} ({})",
            row.label,
            row.health_score_permille,
            fmt_rollup_permille_pct(row.health_score_permille),
            ceilings.required_health_score_permille,
            fmt_rollup_permille_pct(ceilings.required_health_score_permille),
        ));
    }
    if row.degraded_count > ceilings.max_degraded_count {
        violations.push(format!(
            "{}: degraded_count {} > max_degraded_count {}",
            row.label, row.degraded_count, ceilings.max_degraded_count
        ));
    }
    if ceilings.require_zero_critical
        && (row.critical_count > 0 || row.overall == RollupVerdict::Critical)
    {
        violations.push(format!(
            "{}: critical_count {} (overall={}) violates require_zero_critical=true",
            row.label,
            row.critical_count,
            row.overall.as_str()
        ));
    }
    if ceilings.required_active_subsystems > 0
        && row.active_count < ceilings.required_active_subsystems
    {
        violations.push(format!(
            "{}: active_count {} ({}) < required_active_subsystems {}",
            row.label,
            row.active_count,
            row.active_subsystem_mask_hex,
            ceilings.required_active_subsystems
        ));
    }
    violations
}

fn parse_target_row(
    val: &Value,
    idx: usize,
    ceilings: McuHealthRollupCeilings,
) -> Result<McuHealthRollupRow, String> {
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

    let overall_raw = obj
        .get("overall")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}.overall missing or not a string"))?;
    let overall = RollupVerdict::parse(overall_raw, &format!("{ctx}.overall"))?;
    let health_score_permille = req_u64(obj, "health_score_permille", &ctx)?;
    let ok_count = req_u64(obj, "ok_count", &ctx)?;
    let warn_count = req_u64(obj, "warn_count", &ctx)?;
    let degraded_count = req_u64(obj, "degraded_count", &ctx)?;
    let critical_count = req_u64(obj, "critical_count", &ctx)?;
    let active_subsystem_mask = parse_mask_u16(obj, "active_subsystem_mask", &ctx)?;
    let mut subsystems = parse_subsystems(obj, &ctx)?;
    subsystems.sort_by_key(|s| s.id);

    let active_count = match opt_u64(obj, "active_count", &ctx)? {
        Some(n) => n,
        None => subsystems.len() as u64,
    };
    let worst_subsystem = parse_worst_subsystem(obj, &ctx)?;

    let mut row = McuHealthRollupRow {
        label,
        overall,
        health_score_permille,
        active_count,
        ok_count,
        warn_count,
        degraded_count,
        critical_count,
        active_subsystem_mask,
        active_subsystem_mask_hex: fmt_rollup_mask_hex(active_subsystem_mask),
        worst_subsystem,
        subsystems,
        passed: true,
        violations: Vec::new(),
    };
    validate_row_invariants(&row, &ctx)?;
    let violations = evaluate_row_violations(&row, ceilings);
    row.passed = violations.is_empty();
    row.violations = violations;
    Ok(row)
}

fn extract_target_slice(root: &Value) -> Result<Vec<&Value>, String> {
    if let Some(arr) = root.as_array() {
        if arr.is_empty() {
            return Err("health-rollup telemetry array is empty".into());
        }
        return Ok(arr.iter().collect());
    }
    let obj = root
        .as_object()
        .ok_or_else(|| "health-rollup telemetry must be a JSON object or array".to_string())?;
    if let Some(arr) = obj.get("targets").and_then(Value::as_array) {
        if arr.is_empty() {
            return Err("health-rollup `targets` array is empty".into());
        }
        return Ok(arr.iter().collect());
    }
    Ok(vec![root])
}

/// Evaluates raw Daedalus `/v1/health/rollup` JSON (single object or multi-target array/wrapper)
/// into a deterministic [`McuHealthRollupGateReport`].
pub fn evaluate_mcu_health_rollup_gate(
    product: &str,
    telemetry_bytes: &[u8],
    ceilings: McuHealthRollupCeilings,
) -> Result<McuHealthRollupGateReport, String> {
    if product.trim().is_empty() {
        return Err("product must not be empty".into());
    }
    validate_ceilings(ceilings)?;

    let root: Value = serde_json::from_slice(telemetry_bytes)
        .map_err(|e| format!("parsing health-rollup telemetry JSON: {e}"))?;
    reject_health_rollup_forbidden_min_keys(&root, "")?;

    let raw_targets = extract_target_slice(&root)?;
    let mut targets = Vec::with_capacity(raw_targets.len());
    let mut seen_labels = BTreeSet::new();
    for (idx, item) in raw_targets.into_iter().enumerate() {
        let row = parse_target_row(item, idx, ceilings)?;
        if !seen_labels.insert(row.label.clone()) {
            return Err(format!("duplicate target label `{}`", row.label));
        }
        targets.push(row);
    }
    targets.sort_by(|a, b| a.label.cmp(&b.label));

    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_overall = RollupVerdict::Ok;
    let mut floor_health_score_permille = 1_000u64;
    let mut floor_active_subsystems = ROLLUP_SUBSYSTEM_COUNT as u64;
    let mut common_active_subsystem_mask = u16::MAX;
    let mut total_ok_count = 0u64;
    let mut total_warn_count = 0u64;
    let mut total_degraded_count = 0u64;
    let mut total_critical_count = 0u64;
    let mut worst_subsystem = String::new();
    let mut violations = Vec::new();

    for t in &targets {
        if t.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
        }
        if t.overall > worst_overall {
            worst_overall = t.overall;
            worst_subsystem = t.worst_subsystem.clone();
        } else if t.overall == worst_overall
            && worst_subsystem.is_empty()
            && !t.worst_subsystem.is_empty()
        {
            worst_subsystem = t.worst_subsystem.clone();
        }
        floor_health_score_permille = floor_health_score_permille.min(t.health_score_permille);
        floor_active_subsystems = floor_active_subsystems.min(t.active_count);
        common_active_subsystem_mask &= t.active_subsystem_mask;
        total_ok_count = total_ok_count.saturating_add(t.ok_count);
        total_warn_count = total_warn_count.saturating_add(t.warn_count);
        total_degraded_count = total_degraded_count.saturating_add(t.degraded_count);
        total_critical_count = total_critical_count.saturating_add(t.critical_count);
        violations.extend(t.violations.iter().cloned());
    }

    let pass = violations.is_empty();
    Ok(McuHealthRollupGateReport {
        format: MCU_HEALTH_ROLLUP_GATE_FORMAT.into(),
        version: MCU_HEALTH_ROLLUP_GATE_VERSION,
        product: product.trim().into(),
        pass,
        passed: pass,
        verified: pass,
        ceilings,
        target_count: targets.len(),
        passed_targets,
        failed_targets,
        worst_overall,
        floor_health_score_permille,
        floor_active_subsystems,
        common_active_subsystem_mask,
        common_active_subsystem_mask_hex: fmt_rollup_mask_hex(common_active_subsystem_mask),
        total_ok_count,
        total_warn_count,
        total_degraded_count,
        total_critical_count,
        worst_subsystem,
        targets,
        violations,
    })
}

/// Renders a deterministic Markdown summary for [`McuHealthRollupGateReport`].
pub fn render_mcu_health_rollup_gate_markdown(report: &McuHealthRollupGateReport) -> String {
    let mut out = String::with_capacity(2048);
    let _ = writeln!(
        out,
        "# MCU 16-Subsystem Health Rollup Gate — {}",
        report.product
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- Verdict: **{}** (overall `{}` · score floor `{}` · active `{}/{}` mask `{}` · `{}W/{}D/{}C`)",
        if report.pass { "PASS" } else { "FAIL" },
        report.worst_overall.as_str(),
        fmt_rollup_permille_pct(report.floor_health_score_permille),
        report.floor_active_subsystems,
        ROLLUP_SUBSYSTEM_COUNT,
        report.common_active_subsystem_mask_hex,
        report.total_warn_count,
        report.total_degraded_count,
        report.total_critical_count,
    );
    let _ = writeln!(
        out,
        "- Policy: `required_health_score_permille={}`, `max_degraded_count={}`, `require_zero_critical={}`, `required_active_subsystems={}`",
        report.ceilings.required_health_score_permille,
        report.ceilings.max_degraded_count,
        report.ceilings.require_zero_critical,
        report.ceilings.required_active_subsystems,
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Target | Overall | Score | Active | Mask | OK/W/D/C | Worst | Status |"
    );
    let _ = writeln!(out, "|---|---|---:|---:|---|---|---|---:|");
    for t in &report.targets {
        let worst = if t.worst_subsystem.is_empty() {
            "-"
        } else {
            &t.worst_subsystem
        };
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {} | {}/{} | `{}` | {}/{}/{}/{} | `{}` | {} |",
            t.label,
            t.overall.as_str(),
            fmt_rollup_permille_pct(t.health_score_permille),
            t.active_count,
            ROLLUP_SUBSYSTEM_COUNT,
            t.active_subsystem_mask_hex,
            t.ok_count,
            t.warn_count,
            t.degraded_count,
            t.critical_count,
            worst,
            if t.passed { "PASS" } else { "FAIL" },
        );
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

/// Offline fail-closed verifier for [`McuHealthRollupGateReport`] JSON bytes.
pub fn verify_mcu_health_rollup_gate_bytes(
    receipt_bytes: &[u8],
    ceilings: McuHealthRollupCeilings,
) -> Result<McuHealthRollupGateVerifyReport, String> {
    validate_ceilings(ceilings)?;
    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing health-rollup gate receipt JSON: {e}"))?;
    reject_health_rollup_forbidden_min_keys(&raw_val, "")?;

    let report: McuHealthRollupGateReport = serde_json::from_value(raw_val)
        .map_err(|e| format!("decoding health-rollup gate receipt: {e}"))?;
    if report.format != MCU_HEALTH_ROLLUP_GATE_FORMAT {
        return Err(format!(
            "unexpected receipt format `{}` (expected `{}`)",
            report.format, MCU_HEALTH_ROLLUP_GATE_FORMAT
        ));
    }
    if report.version != MCU_HEALTH_ROLLUP_GATE_VERSION {
        return Err(format!(
            "unexpected receipt version {} (expected {})",
            report.version, MCU_HEALTH_ROLLUP_GATE_VERSION
        ));
    }
    if report.product.trim().is_empty() {
        return Err("receipt product must not be empty".into());
    }
    if report.targets.is_empty() {
        return Err("receipt targets array is empty".into());
    }
    if report.target_count != report.targets.len() {
        return Err(format!(
            "receipt target_count ({}) does not match targets.len() ({})",
            report.target_count,
            report.targets.len()
        ));
    }

    let mut seen_labels = BTreeSet::new();
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_overall = RollupVerdict::Ok;
    let mut floor_score = 1_000u64;
    let mut floor_active = ROLLUP_SUBSYSTEM_COUNT as u64;
    let mut common_mask = u16::MAX;
    let mut tot_ok = 0u64;
    let mut tot_warn = 0u64;
    let mut tot_deg = 0u64;
    let mut tot_crit = 0u64;
    let mut worst_sub = String::new();
    let mut active_violations = Vec::new();

    for (idx, t) in report.targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        if !seen_labels.insert(t.label.clone()) {
            return Err(format!("duplicate target label `{}` in receipt", t.label));
        }
        validate_row_invariants(t, &ctx)?;
        let expected_row_viols = evaluate_row_violations(t, report.ceilings);
        if t.passed != expected_row_viols.is_empty() {
            return Err(format!(
                "{ctx}.passed ({}) contradicts receipt ceilings evaluation",
                t.passed
            ));
        }
        let verifier_viols = evaluate_row_violations(t, ceilings);
        active_violations.extend(verifier_viols);

        if t.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
        }
        if t.overall > worst_overall {
            worst_overall = t.overall;
            worst_sub = t.worst_subsystem.clone();
        } else if t.overall == worst_overall
            && worst_sub.is_empty()
            && !t.worst_subsystem.is_empty()
        {
            worst_sub = t.worst_subsystem.clone();
        }
        floor_score = floor_score.min(t.health_score_permille);
        floor_active = floor_active.min(t.active_count);
        common_mask &= t.active_subsystem_mask;
        tot_ok = tot_ok.saturating_add(t.ok_count);
        tot_warn = tot_warn.saturating_add(t.warn_count);
        tot_deg = tot_deg.saturating_add(t.degraded_count);
        tot_crit = tot_crit.saturating_add(t.critical_count);
    }

    if report.passed_targets != passed_targets || report.failed_targets != failed_targets {
        return Err(format!(
            "receipt passed/failed target counts ({}/{}) contradict recomputed ({passed_targets}/{failed_targets})",
            report.passed_targets, report.failed_targets
        ));
    }
    if report.worst_overall != worst_overall {
        return Err(format!(
            "receipt worst_overall (`{}`) contradicts recomputed (`{}`)",
            report.worst_overall.as_str(),
            worst_overall.as_str()
        ));
    }
    if report.floor_health_score_permille != floor_score {
        return Err(format!(
            "receipt floor_health_score_permille ({}) contradicts recomputed ({floor_score})",
            report.floor_health_score_permille
        ));
    }
    if report.floor_active_subsystems != floor_active {
        return Err(format!(
            "receipt floor_active_subsystems ({}) contradicts recomputed ({floor_active})",
            report.floor_active_subsystems
        ));
    }
    if report.common_active_subsystem_mask != common_mask
        || report.common_active_subsystem_mask_hex != fmt_rollup_mask_hex(common_mask)
    {
        return Err(format!(
            "receipt common_active_subsystem_mask ({}) contradicts recomputed ({})",
            report.common_active_subsystem_mask_hex,
            fmt_rollup_mask_hex(common_mask)
        ));
    }
    if (
        report.total_ok_count,
        report.total_warn_count,
        report.total_degraded_count,
        report.total_critical_count,
    ) != (tot_ok, tot_warn, tot_deg, tot_crit)
    {
        return Err("receipt aggregate verdict counts contradict recomputed totals".into());
    }
    if report.worst_subsystem != worst_sub {
        return Err(format!(
            "receipt worst_subsystem (`{}`) contradicts recomputed (`{worst_sub}`)",
            report.worst_subsystem
        ));
    }
    if !(report.pass && report.passed && report.verified) {
        return Err(format!(
            "health-rollup gate receipt did not pass (pass={}, passed={}, verified={}, violations={})",
            report.pass,
            report.passed,
            report.verified,
            report.violations.len()
        ));
    }
    if !active_violations.is_empty() {
        return Err(format!(
            "health-rollup gate verifier rejected receipt: {}",
            active_violations.join("; ")
        ));
    }

    let receipt_sha256 = Digest::of_bytes(receipt_bytes).hex();
    Ok(McuHealthRollupGateVerifyReport {
        format: MCU_HEALTH_ROLLUP_GATE_VERIFY_FORMAT.into(),
        version: MCU_HEALTH_ROLLUP_GATE_VERIFY_VERSION,
        product: report.product,
        pass: true,
        passed: true,
        verified: true,
        receipt_sha256,
        ceilings,
        target_count: report.target_count,
        worst_overall,
        floor_health_score_permille: floor_score,
        floor_active_subsystems: floor_active,
        common_active_subsystem_mask: common_mask,
        common_active_subsystem_mask_hex: fmt_rollup_mask_hex(common_mask),
        total_ok_count: tot_ok,
        total_warn_count: tot_warn,
        total_degraded_count: tot_deg,
        total_critical_count: tot_crit,
        worst_subsystem: worst_sub,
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

/// Daedalus node `gaia.report.mcu-health-rollup-gate`.
#[node(
    id = "gaia.report.mcu-health-rollup-gate",
    inputs(
        store,
        telemetry,
        product,
        required_health_score_permille,
        max_degraded_count,
        require_zero_critical,
        required_active_subsystems,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_health_rollup_gate(
    store: &str,
    telemetry: Artifact,
    product: &str,
    required_health_score_permille: i64,
    max_degraded_count: i64,
    require_zero_critical: bool,
    required_active_subsystems: i64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NODE_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NODE_NAME, msg);
    let (tel_obj, tel_path) =
        resolve_artifact_file(&store, &telemetry, "telemetry").map_err(fail)?;
    let req_score = u64::try_from(required_health_score_permille)
        .map_err(|_| fail("required_health_score_permille must be >= 0".into()))?;
    let max_deg = u64::try_from(max_degraded_count)
        .map_err(|_| fail("max_degraded_count must be >= 0".into()))?;
    let req_active = u64::try_from(required_active_subsystems)
        .map_err(|_| fail("required_active_subsystems must be >= 0".into()))?;
    let ceilings = McuHealthRollupCeilings {
        required_health_score_permille: req_score,
        max_degraded_count: max_deg,
        require_zero_critical,
        required_active_subsystems: req_active,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(REPORT_NODE_NAME, RECIPE_VERSION)
        .input("telemetry", tel_obj.digest)
        .config("product", product)
        .config("required_health_score_permille", req_score.to_string())
        .config("max_degraded_count", max_deg.to_string())
        .config(
            "require_zero_critical",
            if require_zero_critical { "1" } else { "0" },
        )
        .config("required_active_subsystems", req_active.to_string())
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
            let report = evaluate_mcu_health_rollup_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "mcu-health-rollup-gate failed: {}",
                    report.violations.join("; ")
                )));
            }
            let json_bytes = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing report JSON: {e}")))?;
            let md = render_mcu_health_rollup_gate_markdown(&report);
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

/// Daedalus node `gaia.check.mcu-health-rollup-gate`.
#[node(
    id = "gaia.check.mcu-health-rollup-gate",
    inputs(
        store,
        report,
        required_health_score_permille,
        max_degraded_count,
        require_zero_critical,
        required_active_subsystems
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_mcu_health_rollup_gate(
    store: &str,
    report: Artifact,
    required_health_score_permille: i64,
    max_degraded_count: i64,
    require_zero_critical: bool,
    required_active_subsystems: i64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(VERIFY_NODE_NAME))?;
    let fail = |msg: String| StepError::body(VERIFY_NODE_NAME, msg);
    let (rep_obj, rep_path) = resolve_artifact_file(&store, &report, "report").map_err(fail)?;
    let req_score = u64::try_from(required_health_score_permille)
        .map_err(|_| fail("required_health_score_permille must be >= 0".into()))?;
    let max_deg = u64::try_from(max_degraded_count)
        .map_err(|_| fail("max_degraded_count must be >= 0".into()))?;
    let req_active = u64::try_from(required_active_subsystems)
        .map_err(|_| fail("required_active_subsystems must be >= 0".into()))?;
    let ceilings = McuHealthRollupCeilings {
        required_health_score_permille: req_score,
        max_degraded_count: max_deg,
        require_zero_critical,
        required_active_subsystems: req_active,
    };
    validate_ceilings(ceilings).map_err(fail)?;

    let key = KeyBuilder::new(VERIFY_NODE_NAME, RECIPE_VERSION)
        .input("report", rep_obj.digest)
        .config("required_health_score_permille", req_score.to_string())
        .config("max_degraded_count", max_deg.to_string())
        .config(
            "require_zero_critical",
            if require_zero_critical { "1" } else { "0" },
        )
        .config("required_active_subsystems", req_active.to_string())
        .finish();

    let made = Step::new(&store, cx, VERIFY_NODE_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw =
                std::fs::read(&rep_path).map_err(|e| fail(format!("reading gate receipt: {e}")))?;
            let verified = verify_mcu_health_rollup_gate_bytes(&raw, ceilings).map_err(fail)?;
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
    use serde_json::json;

    fn all_16_ok_daedalus_json() -> Value {
        let subsystems: Vec<Value> = CANONICAL_SUBSYSTEM_NAMES
            .iter()
            .enumerate()
            .map(|(id, name)| {
                json!({
                    "id": id,
                    "name": name,
                    "verdict": "ok",
                    "detail": 0
                })
            })
            .collect();
        json!({
            "overall": "ok",
            "health_score_permille": 1000,
            "active_count": 16,
            "ok_count": 16,
            "warn_count": 0,
            "degraded_count": 0,
            "critical_count": 0,
            "active_subsystem_mask": 65535,
            "worst_subsystem": "",
            "subsystems": subsystems
        })
    }

    fn default_ceilings() -> McuHealthRollupCeilings {
        McuHealthRollupCeilings {
            required_health_score_permille: 900,
            max_degraded_count: 0,
            require_zero_critical: true,
            required_active_subsystems: 16,
        }
    }

    #[test]
    fn evaluates_and_verifies_full_16_subsystem_daedalus_rollup_reproducibly() {
        let raw = serde_json::to_vec(&all_16_ok_daedalus_json()).expect("ser");
        let rep = evaluate_mcu_health_rollup_gate("demo", &raw, default_ceilings())
            .expect("eval clean 16-subsystem rollup");
        assert!(rep.pass);
        assert!(rep.verified);
        assert_eq!(rep.worst_overall, RollupVerdict::Ok);
        assert_eq!(rep.floor_health_score_permille, 1_000);
        assert_eq!(rep.floor_active_subsystems, 16);
        assert_eq!(rep.common_active_subsystem_mask, 0xFFFF);
        assert_eq!(rep.common_active_subsystem_mask_hex, "0xffff");
        assert_eq!(rep.total_ok_count, 16);
        assert_eq!(rep.total_warn_count, 0);
        assert_eq!(rep.total_degraded_count, 0);
        assert_eq!(rep.total_critical_count, 0);
        assert!(rep.worst_subsystem.is_empty());

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("ser rep");
        let ver = verify_mcu_health_rollup_gate_bytes(&rep_bytes, default_ceilings())
            .expect("verify clean");
        assert!(ver.verified);
        assert_eq!(ver.common_active_subsystem_mask, 0xFFFF);
        assert_eq!(ver.floor_health_score_permille, 1_000);

        // Also accept 0xFFFF hex mask + multi-target wrapper + worst_subsystem_tag alias.
        let mut hex_target = all_16_ok_daedalus_json();
        hex_target["label"] = json!("node-b");
        hex_target["active_subsystem_mask"] = json!("0xFFFF");
        hex_target["overall"] = json!("warn");
        hex_target["health_score_permille"] = json!(925);
        hex_target["ok_count"] = json!(15);
        hex_target["warn_count"] = json!(1);
        hex_target["worst_subsystem"] = Value::Null;
        hex_target["worst_subsystem_tag"] = json!("optics");
        hex_target["subsystems"][14]["verdict"] = json!("warn");
        let multi = json!({
            "targets": [hex_target, all_16_ok_daedalus_json()]
        });
        let multi_rep = evaluate_mcu_health_rollup_gate(
            "demo",
            &serde_json::to_vec(&multi).expect("ser multi"),
            default_ceilings(),
        )
        .expect("eval multi");
        assert!(multi_rep.pass);
        assert_eq!(multi_rep.target_count, 2);
        assert_eq!(multi_rep.worst_overall, RollupVerdict::Warn);
        assert_eq!(multi_rep.floor_health_score_permille, 925);
        assert_eq!(multi_rep.worst_subsystem, "optics");
        assert_eq!(multi_rep.total_warn_count, 1);

        // Tampering with receipt fails verifier closed.
        let mut tampered: McuHealthRollupGateReport =
            serde_json::from_slice(&rep_bytes).expect("dec");
        tampered.floor_health_score_permille = 500;
        let err = verify_mcu_health_rollup_gate_bytes(
            &serde_json::to_vec(&tampered).expect("ser tampered"),
            default_ceilings(),
        )
        .expect_err("tampered receipt must fail");
        assert!(err.contains("floor_health_score_permille"), "{err}");

        // Cross-store byte reproducibility.
        let tmp = tempfile::tempdir().expect("tempdir");
        let tel_path = tmp.path().join("health-rollup.json");
        std::fs::write(&tel_path, &raw).expect("write tel");
        let run = |store_name: &str| {
            let sp = tmp.path().join(store_name);
            let st = Store::open(&sp).expect("open");
            let tel = Artifact {
                kind: ArtifactKind::parse("report"),
                object: st.put_file(&tel_path).expect("put").into(),
            };
            let (r, m) = report_mcu_health_rollup_gate(
                &sp.display().to_string(),
                tel,
                "demo",
                900,
                0,
                true,
                16,
                true,
                &Ctx::new(),
            )
            .expect("node report");
            let v = check_mcu_health_rollup_gate(
                &sp.display().to_string(),
                r.clone(),
                900,
                0,
                true,
                16,
                &Ctx::new(),
            )
            .expect("node check");
            (
                std::fs::read(r.object.path_in(&st).expect("rp")).expect("rr"),
                std::fs::read(m.object.path_in(&st).expect("mp")).expect("rm"),
                std::fs::read(v.object.path_in(&st).expect("vp")).expect("rv"),
            )
        };
        assert_eq!(run("store-a"), run("store-b"));
    }

    #[test]
    fn fails_closed_on_min_keys_invariants_and_rollup_policy_violations() {
        // 1. Forbidden min key.
        let mut with_min = all_16_ok_daedalus_json();
        with_min["min_score"] = json!(800);
        let err = evaluate_mcu_health_rollup_gate(
            "demo",
            &serde_json::to_vec(&with_min).expect("ser"),
            default_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Policy violations across all 4 thresholds (score, degraded, critical, active count).
        let mut pol_bad = all_16_ok_daedalus_json();
        pol_bad["overall"] = json!("critical");
        pol_bad["health_score_permille"] = json!(400);
        pol_bad["active_count"] = json!(15);
        pol_bad["ok_count"] = json!(13);
        pol_bad["degraded_count"] = json!(1);
        pol_bad["critical_count"] = json!(1);
        pol_bad["active_subsystem_mask"] = json!(0x7FFF);
        pol_bad["worst_subsystem"] = json!("dma");
        pol_bad["subsystems"].as_array_mut().expect("arr").pop();
        pol_bad["subsystems"][11]["verdict"] = json!("degraded");
        pol_bad["subsystems"][12]["verdict"] = json!("critical");
        let rep = evaluate_mcu_health_rollup_gate(
            "demo",
            &serde_json::to_vec(&pol_bad).expect("ser"),
            default_ceilings(),
        )
        .expect("valid schema with policy violations");
        assert!(!rep.pass);
        let joined = rep.violations.join(" | ");
        assert!(
            joined.contains("required_health_score_permille"),
            "{joined}"
        );
        assert!(joined.contains("max_degraded_count"), "{joined}");
        assert!(joined.contains("require_zero_critical"), "{joined}");
        assert!(joined.contains("required_active_subsystems"), "{joined}");

        // 3. Mask mismatch invariant.
        let mut bad_mask = all_16_ok_daedalus_json();
        bad_mask["active_subsystem_mask"] = json!(0x7FFF);
        let err = evaluate_mcu_health_rollup_gate(
            "demo",
            &serde_json::to_vec(&bad_mask).expect("ser"),
            default_ceilings(),
        )
        .expect_err("mask mismatch must fail");
        assert!(err.contains("active_subsystem_mask"), "{err}");

        // 4. Overall verdict contradiction.
        let mut bad_overall = all_16_ok_daedalus_json();
        bad_overall["overall"] = json!("warn");
        bad_overall["worst_subsystem"] = json!("power");
        let err = evaluate_mcu_health_rollup_gate(
            "demo",
            &serde_json::to_vec(&bad_overall).expect("ser"),
            default_ceilings(),
        )
        .expect_err("overall contradiction must fail");
        assert!(err.contains("contradicts worst subsystem verdict"), "{err}");

        // 5. Count mismatch invariant.
        let mut bad_cnt = all_16_ok_daedalus_json();
        bad_cnt["ok_count"] = json!(15);
        bad_cnt["warn_count"] = json!(1);
        let err = evaluate_mcu_health_rollup_gate(
            "demo",
            &serde_json::to_vec(&bad_cnt).expect("ser"),
            default_ceilings(),
        )
        .expect_err("count mismatch must fail");
        assert!(err.contains("contradict subsystems"), "{err}");
    }
}
