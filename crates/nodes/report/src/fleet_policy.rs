//! `gaia.check.fleet-policy`: pure-Rust, zero-unsafe unified fleet compliance
//! gate aggregator.
//!
//! Takes a fan-in of Gaia gate JSON reports (`gaia.firmware-bundle-verify`,
//! `gaia.release-verify`, `gaia.fleet-budget`, `gaia.fleet-size-diff`,
//! `gaia.cargo-sbom-diff`, `gaia.fleet-bench-gate`,
//! `gaia.firmware-image-verify`, `gaia.ota-bundle-verify`), verifies every
//! provided gate's schema/status and checks that every format listed in
//! `required_formats` is present and passing.
//!
//! Emits deterministic `policy-report.json` (`gaia.fleet-policy` v1) and a
//! PR-ready `policy-report.md` scorecard with zero host paths and fan-in
//! order-independent output. When `fail_on_policy_violation` is `true`, any
//! failed or missing gate fails the step naming every violation; when `false`,
//! the full `passed: false` scorecard is emitted for CI reporting.

use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.check.fleet-policy";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "policy-report.json";
const SUMMARY_FILE: &str = "policy-report.md";

/// Schema identifier of [`FleetPolicyReport`].
pub const FLEET_POLICY_FORMAT: &str = "gaia.fleet-policy";
/// Schema version of [`FleetPolicyReport`].
pub const FLEET_POLICY_VERSION: u32 = 1;

/// All recognized Gaia gate report schema identifiers.
pub const SUPPORTED_GATE_FORMATS: &[&str] = &[
    "gaia.bench-compare",
    "gaia.bench-trend",
    "gaia.bloat-diff",
    "gaia.boot-health-pack",
    "gaia.boot-health-pack-verify",
    "gaia.calibration-bundle-verify",
    "gaia.cargo-sbom-diff",
    "gaia.clip-bundle-verify",
    "gaia.elf-repro",
    "gaia.elf-strings-audit",
    "gaia.esp-merged-verify",
    "gaia.firmware-bundle-verify",
    "gaia.firmware-image-verify",
    "gaia.flash-image-compose-verify",
    "gaia.flash-manifest-verify",
    "gaia.fleet-bench-gate",
    "gaia.fleet-budget",
    "gaia.fleet-size-diff",
    "gaia.hardware-proof",
    "gaia.hardware-proof-verify",
    "gaia.image-compose",
    "gaia.image-inspect",
    "gaia.mcu-alert-gate",
    "gaia.mcu-alert-gate-verify",
    "gaia.mcu-arch-audit-gate",
    "gaia.mcu-arch-audit-gate-verify",
    "gaia.mcu-budget-diff-verify",
    "gaia.mcu-calib-gate",
    "gaia.mcu-calib-gate-verify",
    "gaia.mcu-calib-session-gate",
    "gaia.mcu-calib-session-gate-verify",
    "gaia.mcu-camera-integrity-gate",
    "gaia.mcu-camera-integrity-gate-verify",
    "gaia.mcu-clock-sync-gate",
    "gaia.mcu-clock-sync-gate-verify",
    "gaia.mcu-compute-efficiency-gate",
    "gaia.mcu-compute-efficiency-gate-verify",
    "gaia.mcu-core-balance-gate",
    "gaia.mcu-core-balance-gate-verify",
    "gaia.mcu-display-health-gate",
    "gaia.mcu-display-health-gate-verify",
    "gaia.mcu-display-subsystem-gate",
    "gaia.mcu-display-subsystem-gate-verify",
    "gaia.mcu-dma-contention-gate",
    "gaia.mcu-dma-contention-gate-verify",
    "gaia.mcu-exposure-gate",
    "gaia.mcu-exposure-gate-verify",
    "gaia.mcu-fleet-beacons-gate",
    "gaia.mcu-fleet-beacons-gate-verify",
    "gaia.mcu-fleet-executive-gate",
    "gaia.mcu-fleet-executive-gate-verify",
    "gaia.mcu-fleet-manifest",
    "gaia.mcu-fleet-manifest-verify",
    "gaia.mcu-fleet-peers-gate",
    "gaia.mcu-fleet-peers-gate-verify",
    "gaia.mcu-frame-budget-gate",
    "gaia.mcu-frame-budget-gate-verify",
    "gaia.mcu-frame-pacer-gate",
    "gaia.mcu-frame-pacer-gate-verify",
    "gaia.mcu-full-fleet-health-gate",
    "gaia.mcu-full-fleet-health-gate-verify",
    "gaia.mcu-full-node-health-gate",
    "gaia.mcu-full-node-health-gate-verify",
    "gaia.mcu-health-rollup-gate",
    "gaia.mcu-health-rollup-gate-verify",
    "gaia.mcu-image-pack-verify",
    "gaia.mcu-latency-gate",
    "gaia.mcu-latency-gate-verify",
    "gaia.mcu-link-health-gate",
    "gaia.mcu-link-health-gate-verify",
    "gaia.mcu-max-latency-sla-gate",
    "gaia.mcu-max-latency-sla-gate-verify",
    "gaia.mcu-media-receipt-gate",
    "gaia.mcu-media-receipt-gate-verify",
    "gaia.mcu-memory-headroom-gate",
    "gaia.mcu-memory-headroom-gate-verify",
    "gaia.mcu-node-executive-gate",
    "gaia.mcu-node-executive-gate-verify",
    "gaia.mcu-nvram-health-gate",
    "gaia.mcu-nvram-health-gate-verify",
    "gaia.mcu-ops-health-gate",
    "gaia.mcu-ops-health-gate-verify",
    "gaia.mcu-optics-gate",
    "gaia.mcu-optics-gate-verify",
    "gaia.mcu-ota-rollout-gate",
    "gaia.mcu-ota-rollout-gate-verify",
    "gaia.mcu-peripherals-health-gate",
    "gaia.mcu-peripherals-health-gate-verify",
    "gaia.mcu-power-rails-gate",
    "gaia.mcu-power-rails-gate-verify",
    "gaia.mcu-quad-stability-gate",
    "gaia.mcu-quad-stability-gate-verify",
    "gaia.mcu-relay-link-gate",
    "gaia.mcu-relay-link-gate-verify",
    "gaia.mcu-reliability-gate",
    "gaia.mcu-reliability-gate-verify",
    "gaia.mcu-stage-profiler-gate",
    "gaia.mcu-stage-profiler-gate-verify",
    "gaia.mcu-thermal-power-gate",
    "gaia.mcu-thermal-power-gate-verify",
    "gaia.mcu-vision-budget-gate",
    "gaia.mcu-vision-budget-gate-verify",
    "gaia.mcu-vision-compliance-gate",
    "gaia.mcu-vision-compliance-gate-verify",
    "gaia.mcu-vision-pacing-gate",
    "gaia.mcu-vision-pacing-gate-verify",
    "gaia.mcu-watchdog-gate",
    "gaia.mcu-watchdog-gate-verify",
    "gaia.mcu-work-scheduler-gate",
    "gaia.mcu-work-scheduler-gate-verify",
    "gaia.memory-budget",
    "gaia.nvs-pack",
    "gaia.nvs-pack-verify",
    "gaia.ota-apply-verify",
    "gaia.ota-apply-verify-check",
    "gaia.ota-bundle-verify",
    "gaia.ota-delta-verify",
    "gaia.ota-manifest-verify",
    "gaia.ota-sector-diff-verify",
    "gaia.ota-verify-chain",
    "gaia.partition-plan-verify",
    "gaia.partition-table-verify",
    "gaia.release-merkle-seal",
    "gaia.release-merkle-seal-verify",
    "gaia.release-verify",
    "gaia.sbom",
    "gaia.sbom-verify",
    "gaia.soak-summary",
    "gaia.stack-budget",
    "gaia.symbol-audit",
    "gaia.web-bundle-verify",
];

/// Outcome of one evaluated gate inside [`FleetPolicyReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PolicyGateStatus {
    Pass,
    Fail,
    Missing,
}

impl PolicyGateStatus {
    /// Lowercase label matching JSON serialization.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Missing => "missing",
        }
    }

    fn badge(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Missing => "MISSING",
        }
    }
}

/// Evaluation result for one gate artifact (or missing required format).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyGateResult {
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_sha256: Option<String>,
    pub status: PolicyGateStatus,
    pub detail: String,
}

/// Deterministic unified fleet compliance report (`policy-report.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetPolicyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub total_gates: usize,
    pub passed_gates: usize,
    pub failed_gates: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_formats: Vec<String>,
    pub gates: Vec<PolicyGateResult>,
}

fn parse_required_formats(raw: &str) -> Vec<String> {
    let set: BTreeSet<String> = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    set.into_iter().collect()
}

fn fmt_signed(n: i64) -> String {
    if n > 0 {
        format!("+{n}")
    } else {
        n.to_string()
    }
}

fn evaluate_one_gate(bytes: &[u8], sha256: String) -> PolicyGateResult {
    let val: Value = match serde_json::from_slice(bytes) {
        Ok(v) => v,
        Err(e) => {
            return PolicyGateResult {
                format: "<invalid-json>".into(),
                version: None,
                artifact_sha256: Some(sha256),
                status: PolicyGateStatus::Fail,
                detail: format!("invalid JSON: {e}"),
            };
        }
    };

    let Some(format) = val.get("format").and_then(Value::as_str).map(String::from) else {
        return PolicyGateResult {
            format: "<missing-format>".into(),
            version: None,
            artifact_sha256: Some(sha256),
            status: PolicyGateStatus::Fail,
            detail: "gate JSON is missing string `format` field".into(),
        };
    };

    let version = val
        .get("version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    if version != Some(1) {
        return PolicyGateResult {
            format,
            version,
            artifact_sha256: Some(sha256),
            status: PolicyGateStatus::Fail,
            detail: format!("unsupported schema version {:?} (expected 1)", version),
        };
    }

    let (status, detail) = match format.as_str() {
        "gaia.firmware-bundle-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let images = val.get("image_count").and_then(Value::as_u64).unwrap_or(0);
                let flash = val
                    .get("total_flash_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ram = val
                    .get("total_ram_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{images} images, {flash} B flash, {ram} B RAM"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.release-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let files = val.get("file_count").and_then(Value::as_u64).unwrap_or(0);
                let bytes_total = val.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
                let sig = val
                    .get("signature_verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let sbom = val
                    .get("sbom_verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let fm = val
                    .get("flash_manifest_verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut detail = format!(
                    "{files} files, {bytes_total} B, sig={}, sbom={}",
                    if sig { "yes" } else { "no" },
                    if sbom { "yes" } else { "no" }
                );
                if fm {
                    detail.push_str(", flash_manifest=yes");
                }
                if val
                    .get("ota_manifest_verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    detail.push_str(", ota_manifest=yes");
                }
                (PolicyGateStatus::Pass, detail)
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.fleet-budget" => match val.get("passed").and_then(Value::as_bool) {
            Some(true) => {
                let totals = val.get("totals");
                let boards = totals
                    .and_then(|t| t.get("board_count"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let flash = totals
                    .and_then(|t| t.get("flash_bytes"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ram = totals
                    .and_then(|t| t.get("ram_bytes"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{boards} boards, {flash} B flash, {ram} B RAM"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "passed=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `passed` field".into(),
            ),
        },
        "gaia.fleet-size-diff" => {
            let flash_delta = val
                .get("total_flash")
                .and_then(|m| m.get("delta"))
                .and_then(Value::as_i64);
            let ram_delta = val
                .get("total_ram")
                .and_then(|m| m.get("delta"))
                .and_then(Value::as_i64);
            match (flash_delta, ram_delta) {
                (Some(fd), Some(rd)) => {
                    let added = val
                        .get("added")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    let removed = val
                        .get("removed")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    let changed = val
                        .get("changed")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    (
                        PolicyGateStatus::Pass,
                        format!(
                            "flash {} B, RAM {} B (+{added} -{removed} ~{changed})",
                            fmt_signed(fd),
                            fmt_signed(rd)
                        ),
                    )
                }
                _ => (
                    PolicyGateStatus::Fail,
                    "missing `total_flash.delta` or `total_ram.delta`".into(),
                ),
            }
        }
        "gaia.cargo-sbom-diff" => {
            let total = val.get("current_total").and_then(Value::as_u64);
            let added = val.get("added").and_then(Value::as_array).map(Vec::len);
            let removed = val.get("removed").and_then(Value::as_array).map(Vec::len);
            match (total, added, removed) {
                (Some(t), Some(a), Some(r)) => {
                    let up = val
                        .get("upgraded")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    let down = val
                        .get("downgraded")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    let src = val
                        .get("source_changed")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    (
                        PolicyGateStatus::Pass,
                        format!("{t} crates (+{a} -{r} up={up} down={down} src={src})"),
                    )
                }
                _ => (
                    PolicyGateStatus::Fail,
                    "missing `current_total`, `added`, or `removed`".into(),
                ),
            }
        }
        "gaia.bench-compare" => match val.get("passed").and_then(Value::as_bool) {
            Some(true) => {
                let rows = val.get("row_count").and_then(Value::as_u64).unwrap_or(0);
                let paired = val
                    .get("compared_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{rows} row(s), {paired} paired"),
                )
            }
            Some(false) => {
                let regs = val
                    .get("regressions")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("passed=false ({regs} regression(s))"),
                )
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `passed` field".into(),
            ),
        },
        "gaia.bench-trend" => match val.get("passed").and_then(Value::as_bool) {
            Some(passed) => {
                let snaps = val
                    .get("snapshot_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let series = val.get("series_count").and_then(Value::as_u64).unwrap_or(0);
                if passed {
                    (
                        PolicyGateStatus::Pass,
                        format!("{snaps} snapshots, {series} series"),
                    )
                } else {
                    (
                        PolicyGateStatus::Fail,
                        format!("passed=false ({snaps} snapshots, {series} series)"),
                    )
                }
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `passed` field".into(),
            ),
        },
        "gaia.fleet-bench-gate" => match val.get("passed").and_then(Value::as_bool) {
            Some(passed) => {
                let row_count = val.get("row_count").and_then(Value::as_u64).unwrap_or(0);
                let passed_rows = val
                    .get("rows")
                    .and_then(Value::as_array)
                    .map(|rows| {
                        rows.iter()
                            .filter(|r| r.get("passed").and_then(Value::as_bool) == Some(true))
                            .count()
                    })
                    .unwrap_or(0);
                if passed {
                    (
                        PolicyGateStatus::Pass,
                        format!("{passed_rows}/{row_count} rows passed"),
                    )
                } else {
                    (
                        PolicyGateStatus::Fail,
                        format!("passed=false ({passed_rows}/{row_count} rows passed)"),
                    )
                }
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `passed` field".into(),
            ),
        },
        "gaia.firmware-image-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let img_fmt = val
                    .get("image_format")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let size = val.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
                let mut parts = vec![format!("{img_fmt}, {size} B")];
                if let Some(chip) = val.get("esp_chip_id").and_then(Value::as_u64) {
                    parts.push(format!("chip_id={chip:#06x}"));
                }
                if let Some(desc) = val.get("esp_app_desc").and_then(Value::as_object) {
                    let proj = desc
                        .get("project_name")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let ver = desc.get("version").and_then(Value::as_str).unwrap_or("");
                    if !proj.is_empty() || !ver.is_empty() {
                        parts.push(format!("app={proj}@{ver}"));
                    }
                }
                (PolicyGateStatus::Pass, parts.join(", "))
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.flash-manifest-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let images = val.get("image_count").and_then(Value::as_u64).unwrap_or(0);
                let bytes_total = val.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{images} images, {bytes_total} B"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.sbom" => {
            let bom_fmt = val.get("bomFormat").and_then(Value::as_str);
            let spec = val.get("specVersion").and_then(Value::as_str);
            let comps = val
                .get("components")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            if bom_fmt == Some("CycloneDX") && spec.is_some() && comps > 0 {
                (
                    PolicyGateStatus::Pass,
                    format!("CycloneDX {}, {comps} components", spec.unwrap_or("?")),
                )
            } else {
                (
                    PolicyGateStatus::Fail,
                    "invalid CycloneDX metadata or zero components".into(),
                )
            }
        }
        "gaia.sbom-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let comps = val
                    .get("component_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let elf_ok = val
                    .get("elf_sha256_verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{comps} components, elf={}",
                        if elf_ok { "verified" } else { "unchecked" }
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.memory-budget" => match val.get("passed").and_then(Value::as_bool) {
            Some(true) => {
                let regions = val.get("region_count").and_then(Value::as_u64).unwrap_or(0);
                let warns = val.get("warn_count").and_then(Value::as_u64).unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{regions} regions ({warns} warn, 0 fail)"),
                )
            }
            Some(false) => {
                let fails = val.get("fail_count").and_then(Value::as_u64).unwrap_or(0);
                (
                    PolicyGateStatus::Fail,
                    format!("passed=false ({fails} region overrun(s))"),
                )
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `passed` field".into(),
            ),
        },
        "gaia.stack-budget" => match val.get("passed").and_then(Value::as_bool) {
            Some(true) => {
                let present = val
                    .get("section_present")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if present {
                    let fns = val
                        .get("total_functions")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let max_b = val
                        .get("max_stack_bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    (
                        PolicyGateStatus::Pass,
                        format!("{fns} functions, max frame {max_b} B"),
                    )
                } else {
                    (
                        PolicyGateStatus::Pass,
                        ".stack_sizes absent (optional)".into(),
                    )
                }
            }
            Some(false) => {
                let st = val
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("exceeded");
                let exc = val
                    .get("exceeded_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Fail,
                    format!("passed=false (status={st}, exceeded={exc})"),
                )
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `passed` field".into(),
            ),
        },
        "gaia.elf-strings-audit" => match val.get("passed").and_then(Value::as_bool) {
            Some(true) => {
                let scanned = val
                    .get("total_strings_scanned")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let panics = val
                    .get("panic_string_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{scanned} strings scanned, 0 leaks ({panics} panic/debug strings)"),
                )
            }
            Some(false) => {
                let leaks = val
                    .get("host_path_leak_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let forb = val
                    .get("forbidden_match_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!(
                        "passed=false ({leaks} host-path leak(s), {forb} forbidden literal(s), {viols} violation(s))"
                    ),
                )
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `passed` field".into(),
            ),
        },
        "gaia.elf-repro" => match val.get("reproducible").and_then(Value::as_bool) {
            Some(true) => {
                let identical = val
                    .get("identical_sections")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let total = val
                    .get("total_sections")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ignored = val
                    .get("ignored_diff_sections")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{identical}/{total} sections identical, {ignored} ignored"),
                )
            }
            Some(false) => {
                let diffs = val
                    .get("diff_sections")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Fail,
                    format!("reproducible=false ({diffs} differing section(s))"),
                )
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `reproducible` field".into(),
            ),
        },
        "gaia.clip-bundle-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let name = val.get("name").and_then(Value::as_str).unwrap_or("?");
                let w = val.get("width").and_then(Value::as_u64).unwrap_or(0);
                let h = val.get("height").and_then(Value::as_u64).unwrap_or(0);
                let fc = val.get("fourcc").and_then(Value::as_str).unwrap_or("?");
                let n = val.get("frame_count").and_then(Value::as_u64).unwrap_or(0);
                let fps = val.get("fps_x10").and_then(Value::as_u64).unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{name} ({w}x{h} {fc}, {n} frames @ {}.{} fps)",
                        fps / 10,
                        fps % 10
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.hardware-proof" => match val.get("passed").and_then(Value::as_bool) {
            Some(true) => {
                let imgs = val
                    .get("flashed_images")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                let rows = val
                    .get("bench_rows")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                let sha = val
                    .get("dossier_sha256")
                    .and_then(Value::as_str)
                    .map(|s| s.get(..12).unwrap_or(s))
                    .unwrap_or("-");
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{imgs} flashed image(s), {rows} bench row(s), zero anomalies, dossier={sha}"
                    ),
                )
            }
            Some(false) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("passed=false ({viols} violation(s))"),
                )
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `passed` field".into(),
            ),
        },
        "gaia.hardware-proof-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let imgs = val
                    .get("flashed_image_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rows = val
                    .get("bench_row_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let sig = val
                    .get("signature_verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let clip = val
                    .get("clip_verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{imgs} flashed image(s), {rows} bench row(s), clip={}, sig={}",
                        if clip { "yes" } else { "no" },
                        if sig { "yes" } else { "no" }
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.ota-delta-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let copied = val
                    .get("copied_blocks")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let written = val
                    .get("written_blocks")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let pay = val
                    .get("payload_size_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let pct = val
                    .get("savings_pct_x10")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{copied} copy / {written} write blocks, payload {pay} B ({}.{}% saved)",
                        pct / 10,
                        pct.unsigned_abs() % 10
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.ota-verify-chain" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let blocks = val
                    .get("crc32c_verified_blocks")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let total = val.get("total_blocks").and_then(Value::as_u64).unwrap_or(0);
                let bv = val
                    .get("base_version")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let tv = val
                    .get("target_version")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let pct = val
                    .get("savings_pct_x10")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{bv} -> {tv}, {blocks}/{total} CRC-32C blocks, bit-for-bit match ({}.{}% saved)",
                        pct / 10,
                        pct.unsigned_abs() % 10
                    ),
                )
            }
            Some(false) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("verified=false ({viols} violation(s))"),
                )
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.bloat-diff" => match val.get("passed").and_then(Value::as_bool) {
            Some(true) => {
                let fd = val.get("flash_delta").and_then(Value::as_i64).unwrap_or(0);
                let rd = val.get("ram_delta").and_then(Value::as_i64).unwrap_or(0);
                let added = val.get("added_count").and_then(Value::as_u64).unwrap_or(0);
                let grown = val.get("grown_count").and_then(Value::as_u64).unwrap_or(0);
                let shrunk = val.get("shrunk_count").and_then(Value::as_u64).unwrap_or(0);
                let removed = val
                    .get("removed_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "flash {} B, RAM {} B (+{added} ^{grown} v{shrunk} -{removed} syms)",
                        fmt_signed(fd),
                        fmt_signed(rd)
                    ),
                )
            }
            Some(false) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("passed=false ({viols} violation(s))"),
                )
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `passed` field".into(),
            ),
        },
        "gaia.calibration-bundle-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let name = val.get("name").and_then(Value::as_str).unwrap_or("-");
                let w = val.get("width").and_then(Value::as_u64).unwrap_or(0);
                let h = val.get("height").and_then(Value::as_u64).unwrap_or(0);
                let tag = val.get("tag_size_um").and_then(Value::as_u64).unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{name} ({w}x{h}, tag={tag} um, const_rs verified)"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.image-compose" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let segs = val
                    .get("segment_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let sz = val
                    .get("image_size_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let chip = val.get("esp_chip_id").and_then(Value::as_u64).unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{segs} segments, {sz} B, chip_id={chip}, esp-merged verified"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.image-inspect" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let parts = val
                    .get("partition_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let pop = val
                    .get("populated_partition_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let used = val
                    .get("total_used_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let chip = val
                    .get("bootloader_chip_id")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{pop}/{parts} partitions populated, {used} B used, chip_id={chip}"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.partition-plan-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let parts = val
                    .get("partition_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ota = val
                    .get("ota_slot_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let used = val.get("used_bytes").and_then(Value::as_u64).unwrap_or(0);
                let flash = val
                    .get("flash_size_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let md5_ok = val
                    .get("md5_verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{parts} partitions ({ota} OTA slots), {used}/{flash} B, md5={}",
                        if md5_ok { "ok" } else { "no" }
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.symbol-audit" => match val.get("passed").and_then(Value::as_bool) {
            Some(true) => {
                let scanned = val
                    .get("total_symbols_scanned")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let allow = val
                    .get("allowlisted_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{scanned} symbols scanned, 0 offending ({allow} allowlisted)"),
                )
            }
            Some(false) => {
                let off = val
                    .get("offending_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let bytes = val
                    .get("offending_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Fail,
                    format!("{off} offending symbol(s) ({bytes} B)"),
                )
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `passed` field".into(),
            ),
        },
        "gaia.soak-summary" => match val.get("passed").and_then(Value::as_bool) {
            Some(true) => {
                let boards = val.get("board_count").and_then(Value::as_u64).unwrap_or(0);
                let frames = val.get("total_frames").and_then(Value::as_u64).unwrap_or(0);
                let dur = val
                    .get("shortest_soak_duration_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{boards} board(s), {frames} frames, soak>={dur} ms, 0 faults"),
                )
            }
            Some(false) => {
                let faults = val.get("total_faults").and_then(Value::as_u64).unwrap_or(0);
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("passed=false ({faults} fault(s), {viols} violation(s))"),
                )
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `passed` field".into(),
            ),
        },
        "gaia.mcu-latency-gate" => match val.get("passed").and_then(Value::as_bool) {
            Some(true) => {
                let rows = val.get("row_count").and_then(Value::as_u64).unwrap_or(0);
                let max_us = val.get("worst_max_us").and_then(Value::as_u64).unwrap_or(0);
                let p99_us = val.get("worst_p99_us").and_then(Value::as_u64).unwrap_or(0);
                let spike = val
                    .get("worst_spike_ratio_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{rows} target(s), worst MAX={max_us} us, P99={p99_us} us, spike={}.{:02}x",
                        spike / 100,
                        spike % 100
                    ),
                )
            }
            Some(false) => {
                let failed = val.get("failed_rows").and_then(Value::as_u64).unwrap_or(0);
                (
                    PolicyGateStatus::Fail,
                    format!("passed=false ({failed} target(s) exceeded MAX/P99/spike ceiling)"),
                )
            }
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `passed` field".into(),
            ),
        },
        "gaia.mcu-latency-gate-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let max_us = val.get("worst_max_us").and_then(Value::as_u64).unwrap_or(0);
                let p99_us = val.get("worst_p99_us").and_then(Value::as_u64).unwrap_or(0);
                let spike = val
                    .get("worst_spike_ratio_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "worst MAX={max_us} us, P99={p99_us} us, spike={}.{:02}x, verified",
                        spike / 100,
                        spike % 100
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-budget-diff-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let fd = val
                    .get("flash_total_delta_bytes")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let sd = val
                    .get("sram_delta_bytes")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let pd = val
                    .get("psram_delta_bytes")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let added = val
                    .get("added_forbidden_symbol_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "flash={fd:+} B, sram={sd:+} B, psram={pd:+} B, added_bad_syms={added}"
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.nvs-pack" | "gaia.nvs-pack-verify" => {
            let ok = val.get("verified").and_then(Value::as_bool);
            let pass = val.get("pass").and_then(Value::as_bool).unwrap_or(false);
            match ok {
                Some(true) if pass => {
                    let ns = val.get("namespace").and_then(Value::as_str).unwrap_or("?");
                    let pages = val.get("page_count").and_then(Value::as_u64).unwrap_or(0);
                    let entries = val.get("entry_count").and_then(Value::as_u64).unwrap_or(0);
                    let sz = val
                        .get("partition_size_bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let crc = val.get("nvs_crc32c").and_then(Value::as_str).unwrap_or("-");
                    (
                        PolicyGateStatus::Pass,
                        format!(
                            "NVS v2 ns={ns}, {pages} pages ({sz} B), {entries} entries, crc32c={crc}"
                        ),
                    )
                }
                Some(_) => (
                    PolicyGateStatus::Fail,
                    format!("verified={ok:?}, pass={pass}"),
                ),
                None => (
                    PolicyGateStatus::Fail,
                    "missing boolean `verified` field".into(),
                ),
            }
        }
        "gaia.mcu-calib-gate" | "gaia.mcu-calib-gate-verify" => {
            let ok = val.get("verified").and_then(Value::as_bool);
            let pass = val.get("pass").and_then(Value::as_bool).unwrap_or(false);
            match ok {
                Some(true) if pass => {
                    let cam = val.get("camera_id").and_then(Value::as_u64).unwrap_or(0);
                    let w = val.get("width").and_then(Value::as_u64).unwrap_or(0);
                    let h = val.get("height").and_then(Value::as_u64).unwrap_or(0);
                    let err = val
                        .get("reproj_err_milli_px")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let crc = val
                        .get("blob_crc32c")
                        .and_then(Value::as_str)
                        .unwrap_or("-");
                    (
                        PolicyGateStatus::Pass,
                        format!("cam#{cam} {w}x{h}, reproj={err} mpx, 128 B DMCA v1 crc32c={crc}"),
                    )
                }
                Some(_) => (
                    PolicyGateStatus::Fail,
                    format!("verified={ok:?}, pass={pass}"),
                ),
                None => (
                    PolicyGateStatus::Fail,
                    "missing boolean `verified` field".into(),
                ),
            }
        }
        "gaia.ota-apply-verify" | "gaia.ota-apply-verify-check" => {
            let ok = val.get("verified").and_then(Value::as_bool);
            let pass = val.get("pass").and_then(Value::as_bool).unwrap_or(false);
            let exact = val
                .get("byte_exact")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match ok {
                Some(true) if pass && exact => {
                    let total = val
                        .get("total_sectors")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let copied = val
                        .get("copied_sectors")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let erased = val
                        .get("erased_sectors")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let written = val
                        .get("written_sectors")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let sha = val
                        .get("reconstructed_sha256")
                        .and_then(Value::as_str)
                        .unwrap_or("-");
                    let short = sha.get(..12).unwrap_or(sha);
                    (
                        PolicyGateStatus::Pass,
                        format!(
                            "GSPD v1 byte-exact round-trip ({total} sectors: {copied}C/{erased}E/{written}W, sha256={short})"
                        ),
                    )
                }
                Some(_) => (
                    PolicyGateStatus::Fail,
                    format!("verified={ok:?}, pass={pass}, byte_exact={exact}"),
                ),
                None => (
                    PolicyGateStatus::Fail,
                    "missing boolean `verified` field".into(),
                ),
            }
        }
        "gaia.ota-sector-diff-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let total = val
                    .get("total_sectors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let modified = val
                    .get("modified_sectors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let erased = val
                    .get("erased_sectors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let pct = val
                    .get("wire_savings_pct_x10")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{total} sectors (mod={modified}, erased={erased}), wire savings {}.{}%, exact apply verified",
                        pct / 10,
                        pct.unsigned_abs() % 10
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.flash-image-compose-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let profile = val.get("profile").and_then(Value::as_str).unwrap_or("?");
                let segs = val
                    .get("segment_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let img_sz = val
                    .get("image_size_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let gaps = val
                    .get("gap_bytes_verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "profile={profile}, {segs} segments, {img_sz} B, 0xFF gaps verified={gaps}"
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.partition-table-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let profile = val.get("profile").and_then(Value::as_str).unwrap_or("?");
                let count = val
                    .get("partition_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ota = val
                    .get("ota_slot_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let md5 = val
                    .get("md5_verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "profile={profile}, {count} partitions, {ota} OTA slots, md5_verified={md5}"
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-image-pack-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let profile = val.get("profile").and_then(Value::as_str).unwrap_or("?");
                let used = val
                    .get("flash_used_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let headroom = val
                    .get("flash_headroom_bytes")
                    .and_then(Value::as_i64)
                    .map(|h| format!(", {h} B headroom"))
                    .unwrap_or_default();
                (
                    PolicyGateStatus::Pass,
                    format!("profile={profile}, flash={used} B{headroom}, symbols clean"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.web-bundle-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let assets = val.get("asset_count").and_then(Value::as_u64).unwrap_or(0);
                let bytes = val.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{assets} asset(s), {bytes} B, index_rs verified"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.esp-merged-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let boot = val
                    .get("bootloader_offset_hex")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let chip = val
                    .get("bootloader_chip_id")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let apps = val.get("app_count").and_then(Value::as_u64).unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("boot={boot}, chip_id={chip:#06x}, {apps} app(s)"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.ota-manifest-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let entries = val.get("entry_count").and_then(Value::as_u64).unwrap_or(0);
                let ofw1 = val.get("ofw1_count").and_then(Value::as_u64).unwrap_or(0);
                let bytes_total = val.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!("{entries} entries ({ofw1} OFW1), {bytes_total} B"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-fleet-manifest" => match (
            val.get("all_pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let targets = val.get("target_count").and_then(Value::as_u64).unwrap_or(0);
                let archs = val
                    .get("architecture_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let max_us = val
                    .get("fleet_worst_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let fps = val
                    .get("fleet_floor_fps_x10")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{targets} target(s), {archs} arch, MAX {max_us} us (floor {}.{} FPS)",
                        fps / 10,
                        fps % 10
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                (PolicyGateStatus::Fail, "all_pass/verified=false".into())
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `all_pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-fleet-manifest-verify" => match (
            val.get("verified").and_then(Value::as_bool),
            val.get("all_pass").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let targets = val.get("target_count").and_then(Value::as_u64).unwrap_or(0);
                let archs = val
                    .get("architecture_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let max_us = val
                    .get("fleet_worst_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let fps = val
                    .get("fleet_floor_fps_x10")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{targets} target(s), {archs} arch verified, MAX {max_us} us (floor {}.{} FPS)",
                        fps / 10,
                        fps % 10
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                (PolicyGateStatus::Fail, "verified/all_pass=false".into())
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` / `all_pass` field".into(),
            ),
        },
        "gaia.release-merkle-seal" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let leaves = val.get("leaf_count").and_then(Value::as_u64).unwrap_or(0);
                let depth = val.get("tree_depth").and_then(Value::as_u64).unwrap_or(0);
                let root = val
                    .get("merkle_root_sha256")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let short_root = root.get(..12).unwrap_or(root);
                (
                    PolicyGateStatus::Pass,
                    format!("root={short_root}, {leaves} leaves (depth {depth})"),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                (PolicyGateStatus::Fail, "pass/verified=false".into())
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.release-merkle-seal-verify" => match (
            val.get("verified").and_then(Value::as_bool),
            val.get("all_proofs_verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let leaves = val.get("leaf_count").and_then(Value::as_u64).unwrap_or(0);
                let depth = val.get("tree_depth").and_then(Value::as_u64).unwrap_or(0);
                let root = val
                    .get("merkle_root_sha256")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let short_root = root.get(..12).unwrap_or(root);
                (
                    PolicyGateStatus::Pass,
                    format!("root={short_root}, {leaves} leaves verified (depth {depth})"),
                )
            }
            (Some(false), _) | (_, Some(false)) => (
                PolicyGateStatus::Fail,
                "verified/all_proofs_verified=false".into(),
            ),
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` / `all_proofs_verified` field".into(),
            ),
        },
        "gaia.mcu-quad-stability-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let jitter = val
                    .get("worst_jitter_max_mpx")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let skew = val
                    .get("worst_skew_max_pct_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let flips = val
                    .get("total_pose_flips")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let drift = val
                    .get("total_drift_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "jitter {}px, skew {}%, {flips} flips, {drift} drift",
                        crate::mcu_quad_stability_gate::fmt_mpx_2dp(jitter),
                        crate::mcu_quad_stability_gate::fmt_pct_x100_2dp(skew)
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                (PolicyGateStatus::Fail, "pass/verified=false".into())
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-quad-stability-gate-verify" => match val.get("verified").and_then(Value::as_bool)
        {
            Some(true) => {
                let jitter = val
                    .get("worst_jitter_max_mpx")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let skew = val
                    .get("worst_skew_max_pct_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let flips = val
                    .get("total_pose_flips")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let drift = val
                    .get("total_drift_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "verified jitter {}px, skew {}%, {flips} flips, {drift} drift",
                        crate::mcu_quad_stability_gate::fmt_mpx_2dp(jitter),
                        crate::mcu_quad_stability_gate::fmt_pct_x100_2dp(skew)
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-link-health-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let tr = val
                    .get("primary_transport")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let rtt = val
                    .get("worst_rtt_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let crc = val
                    .get("total_crc_errors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ok_api = val.get("total_api_ok").and_then(Value::as_u64).unwrap_or(0);
                let tot_api = val
                    .get("total_api_total")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{tr}, RTT {}, {crc} CRC, API {ok_api}/{tot_api}",
                        crate::mcu_link_health_gate::fmt_rtt_compact(rtt)
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-link-health-gate-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let tr = val
                    .get("primary_transport")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let rtt = val
                    .get("worst_rtt_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let crc = val
                    .get("total_crc_errors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let loss = val
                    .get("worst_loss_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{tr} verified, RTT {}, {crc} CRC, {loss} permille loss",
                        crate::mcu_link_health_gate::fmt_rtt_compact(rtt)
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-optics-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let sharp = val
                    .get("floor_sharpness_p50_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let clip = val
                    .get("worst_highlight_clip_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cct = val
                    .get("representative_cct_kelvin")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "sharp {}, clip {}, AWB {cct}K",
                        crate::mcu_optics_gate::fmt_x100_2dp(sharp),
                        crate::mcu_optics_gate::fmt_permille_1dp(clip)
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-optics-gate-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let sharp = val
                    .get("floor_sharpness_p50_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let clip = val
                    .get("worst_highlight_clip_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cct = val
                    .get("representative_cct_kelvin")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "verified sharp {}, clip {}, AWB {cct}K",
                        crate::mcu_optics_gate::fmt_x100_2dp(sharp),
                        crate::mcu_optics_gate::fmt_permille_1dp(clip)
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-clock-sync-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let locked = val
                    .get("all_locked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let p99 = val
                    .get("worst_residual_p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let skew = val
                    .get("worst_trigger_skew_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let missed = val
                    .get("total_triggers_missed")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let lock_str = if locked { "locked" } else { "unlocked" };
                (
                    PolicyGateStatus::Pass,
                    format!("{lock_str}, res p99 {p99}us, skew {skew}us, {missed} miss"),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-clock-sync-gate-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let locked = val
                    .get("all_locked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let p99 = val
                    .get("worst_residual_p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let skew = val
                    .get("worst_trigger_skew_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let missed = val
                    .get("total_triggers_missed")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let lock_str = if locked { "locked" } else { "unlocked" };
                (
                    PolicyGateStatus::Pass,
                    format!("verified {lock_str}, res p99 {p99}us, skew {skew}us, {missed} miss"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-frame-budget-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let total_us = val
                    .get("worst_total_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let det_us = val
                    .get("worst_detect_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ovr = val
                    .get("total_deadline_overruns")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let healthy = val
                    .get("all_camera_healthy")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mask = val
                    .get("union_active_fault_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u16;
                let cam = if healthy && mask == 0 {
                    "cam healthy"
                } else {
                    "cam fault"
                };
                (
                    PolicyGateStatus::Pass,
                    format!("total {total_us}us, det {det_us}us, {ovr} ovr, {cam}"),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-frame-budget-gate-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let total_us = val
                    .get("worst_total_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let det_us = val
                    .get("worst_detect_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ovr = val
                    .get("total_deadline_overruns")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let healthy = val
                    .get("all_camera_healthy")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mask = val
                    .get("union_active_fault_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u16;
                let cam = if healthy && mask == 0 {
                    "cam healthy"
                } else {
                    "cam fault"
                };
                (
                    PolicyGateStatus::Pass,
                    format!("verified total {total_us}us, det {det_us}us, {ovr} ovr, {cam}"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-ota-rollout-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let conf = val
                    .get("confirmed_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tot = val.get("target_count").and_then(Value::as_u64).unwrap_or(0);
                let rb = val
                    .get("rollback_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let phase = val
                    .get("primary_phase")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                (
                    PolicyGateStatus::Pass,
                    format!("{conf}/{tot} confirmed, {rb} rb, phase={phase}"),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-ota-rollout-gate-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let conf = val
                    .get("confirmed_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tot = val.get("target_count").and_then(Value::as_u64).unwrap_or(0);
                let rb = val
                    .get("rollback_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let phase = val
                    .get("primary_phase")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                (
                    PolicyGateStatus::Pass,
                    format!("verified {conf}/{tot} confirmed, {rb} rb, phase={phase}"),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-watchdog-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let tasks = val.get("total_tasks").and_then(Value::as_u64).unwrap_or(0);
                let crit = val
                    .get("total_critical_tasks")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let util = val
                    .get("worst_critical_utilization_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let starve = val
                    .get("total_starvation_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let soak = val
                    .get("floor_soak_duration_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{tasks} tasks ({crit} crit), util {}, {starve} starve, soak {soak}ms",
                        crate::mcu_watchdog_gate::fmt_watchdog_utilization_1dp(util)
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-watchdog-gate-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let tasks = val.get("total_tasks").and_then(Value::as_u64).unwrap_or(0);
                let crit = val
                    .get("total_critical_tasks")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let util = val
                    .get("worst_critical_utilization_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let starve = val
                    .get("total_starvation_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let soak = val
                    .get("floor_soak_duration_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "verified {tasks} tasks ({crit} crit), util {}, {starve} starve, soak {soak}ms",
                        crate::mcu_watchdog_gate::fmt_watchdog_utilization_1dp(util)
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-thermal-power-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let zone = val.get("worst_zone").and_then(Value::as_str).unwrap_or("-");
                let tmax = val
                    .get("worst_temp_max_c_x10")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let pmax = val
                    .get("worst_power_max_mw")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let thr = val
                    .get("worst_throttle_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let crit = val
                    .get("total_critical_entries")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "zone={zone}, max {}, {pmax}mW, thr {}, {crit} crit",
                        crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tmax),
                        crate::mcu_thermal_power_gate::fmt_throttle_permille_1dp(thr)
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-thermal-power-gate-verify" => {
            match val.get("verified").and_then(Value::as_bool) {
                Some(true) => {
                    let zone = val.get("worst_zone").and_then(Value::as_str).unwrap_or("-");
                    let tmax = val
                        .get("worst_temp_max_c_x10")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let pmax = val
                        .get("worst_power_max_mw")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let thr = val
                        .get("worst_throttle_permille")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let crit = val
                        .get("total_critical_entries")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    (
                        PolicyGateStatus::Pass,
                        format!(
                            "verified zone={zone}, max {}, {pmax}mW, thr {}, {crit} crit",
                            crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tmax),
                            crate::mcu_thermal_power_gate::fmt_throttle_permille_1dp(thr)
                        ),
                    )
                }
                Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                None => (
                    PolicyGateStatus::Fail,
                    "missing boolean `verified` field".into(),
                ),
            }
        }
        "gaia.mcu-nvram-health-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let valid = val
                    .get("total_valid_records")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cap = val
                    .get("total_slot_capacity")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let corrupt = val
                    .get("total_corrupt_discarded")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let wdt = val
                    .get("total_wdt_starve_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let crit = val
                    .get("total_thermal_critical_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rb = val
                    .get("total_ota_rollback_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "valid {valid}/{cap}, corrupt {corrupt}, wdt {wdt}, therm {crit}, rb {rb}"
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-nvram-health-gate-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let valid = val
                    .get("total_valid_records")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cap = val
                    .get("total_slot_capacity")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let corrupt = val
                    .get("total_corrupt_discarded")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let wdt = val
                    .get("total_wdt_starve_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let crit = val
                    .get("total_thermal_critical_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rb = val
                    .get("total_ota_rollback_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "verified valid {valid}/{cap}, corrupt {corrupt}, wdt {wdt}, therm {crit}, rb {rb}"
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-alert-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let sev = val
                    .get("worst_severity")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let mask = val
                    .get("combined_alert_bitmask")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(0);
                let fatal = val
                    .get("total_fatal_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let crit = val
                    .get("total_critical_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let warn = val
                    .get("total_warning_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "sev={sev}, mask={}, fatal {fatal}, crit {crit}, warn {warn}",
                        crate::mcu_alert_gate::fmt_alert_mask_hex(mask)
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-alert-gate-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let sev = val
                    .get("worst_severity")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let mask = val
                    .get("combined_alert_bitmask")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(0);
                let fatal = val
                    .get("total_fatal_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let crit = val
                    .get("total_critical_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let warn = val
                    .get("total_warning_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "verified sev={sev}, mask={}, fatal {fatal}, crit {crit}, warn {warn}",
                        crate::mcu_alert_gate::fmt_alert_mask_hex(mask)
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-calib-session-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let cells = val
                    .get("floor_cells_covered")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let shots = val
                    .get("floor_shots_accepted")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rms = val
                    .get("worst_reprojection_rms_mpx")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let max = val
                    .get("worst_reprojection_max_mpx")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let sm = val
                    .get("common_scale_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tm = val
                    .get("common_tilt_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{cells}/48 cells, {shots} shots, s=0x{sm:x}/t=0x{tm:x}, RMS {}, MAX {}",
                        crate::mcu_calib_session_gate::fmt_reproj_mpx_3dp(rms),
                        crate::mcu_calib_session_gate::fmt_reproj_mpx_3dp(max)
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-calib-session-gate-verify" => {
            match val.get("verified").and_then(Value::as_bool) {
                Some(true) => {
                    let cells = val
                        .get("floor_cells_covered")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let shots = val
                        .get("floor_shots_accepted")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let rms = val
                        .get("worst_reprojection_rms_mpx")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let max = val
                        .get("worst_reprojection_max_mpx")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let sm = val
                        .get("common_scale_mask")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let tm = val
                        .get("common_tilt_mask")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    (
                        PolicyGateStatus::Pass,
                        format!(
                            "verified {cells}/48 cells, {shots} shots, s=0x{sm:x}/t=0x{tm:x}, RMS {}, MAX {}",
                            crate::mcu_calib_session_gate::fmt_reproj_mpx_3dp(rms),
                            crate::mcu_calib_session_gate::fmt_reproj_mpx_3dp(max)
                        ),
                    )
                }
                Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                None => (
                    PolicyGateStatus::Fail,
                    "missing boolean `verified` field".into(),
                ),
            }
        }
        "gaia.mcu-power-rails-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let pwr = val
                    .get("worst_total_power_mw")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let util = val
                    .get("worst_poe_utilization_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let faulted = val
                    .get("total_faulted_rails")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let bo = val
                    .get("total_brownout_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let mask = val
                    .get("combined_faulted_rail_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{pwr}mW, PoE {}, {faulted} faulted (mask {}), {bo} bo",
                        crate::mcu_power_rails_gate::fmt_poe_permille_1dp(util),
                        crate::mcu_power_rails_gate::fmt_rail_mask_hex(mask)
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-power-rails-gate-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let pwr = val
                    .get("worst_total_power_mw")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let util = val
                    .get("worst_poe_utilization_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let faulted = val
                    .get("total_faulted_rails")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let bo = val
                    .get("total_brownout_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let mask = val
                    .get("combined_faulted_rail_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "verified {pwr}mW, PoE {}, {faulted} faulted (mask {}), {bo} bo",
                        crate::mcu_power_rails_gate::fmt_poe_permille_1dp(util),
                        crate::mcu_power_rails_gate::fmt_rail_mask_hex(mask)
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-fleet-peers-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let online = val
                    .get("floor_online_peers")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let deg = val
                    .get("total_degraded_peers")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let coords = val
                    .get("coordinators_present")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let targets = val.get("target_count").and_then(Value::as_u64).unwrap_or(0);
                let rtt_p99 = val
                    .get("worst_rtt_p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tmax = val
                    .get("worst_temp_max_c_x10")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{online} online, {deg} deg, coord {coords}/{targets}, RTT p99 {}, {}",
                        crate::mcu_link_health_gate::fmt_rtt_compact(rtt_p99),
                        crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tmax)
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-fleet-peers-gate-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let online = val
                    .get("floor_online_peers")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let deg = val
                    .get("total_degraded_peers")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let coords = val
                    .get("coordinators_present")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let targets = val.get("target_count").and_then(Value::as_u64).unwrap_or(0);
                let rtt_p99 = val
                    .get("worst_rtt_p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tmax = val
                    .get("worst_temp_max_c_x10")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "verified {online} online, {deg} deg, coord {coords}/{targets}, RTT p99 {}, {}",
                        crate::mcu_link_health_gate::fmt_rtt_compact(rtt_p99),
                        crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tmax)
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-stage-profiler-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let p99 = val
                    .get("worst_total_p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let max = val
                    .get("worst_total_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let spikes = val
                    .get("total_spike_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let dom = val
                    .get("worst_dominant_stage")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("none");
                let share = val
                    .get("worst_dominant_share_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "p99 {}, max {}, dom {dom} {}, {spikes} spikes",
                        crate::mcu_link_health_gate::fmt_rtt_compact(p99),
                        crate::mcu_link_health_gate::fmt_rtt_compact(max),
                        crate::mcu_stage_profiler_gate::fmt_share_permille_pct(share)
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-stage-profiler-gate-verify" => {
            match val.get("verified").and_then(Value::as_bool) {
                Some(true) => {
                    let p99 = val
                        .get("worst_total_p99_us")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let max = val
                        .get("worst_total_max_us")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let spikes = val
                        .get("total_spike_count")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let dom = val
                        .get("worst_dominant_stage")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("none");
                    let share = val
                        .get("worst_dominant_share_permille")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    (
                        PolicyGateStatus::Pass,
                        format!(
                            "verified p99 {}, max {}, dom {dom} {}, {spikes} spikes",
                            crate::mcu_link_health_gate::fmt_rtt_compact(p99),
                            crate::mcu_link_health_gate::fmt_rtt_compact(max),
                            crate::mcu_stage_profiler_gate::fmt_share_permille_pct(share)
                        ),
                    )
                }
                Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                None => (
                    PolicyGateStatus::Fail,
                    "missing boolean `verified` field".into(),
                ),
            }
        }
        "gaia.mcu-frame-pacer-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let verdict = val
                    .get("worst_pacing_verdict")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let pm = val
                    .get("floor_on_time_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let max = val
                    .get("worst_frame_period_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let sev = val
                    .get("total_severe_slip_frames")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let to = val
                    .get("total_vsync_timeout_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ur = val
                    .get("total_underrun_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{verdict}, {} on-time, max {}, {sev} sev, {to} to, {ur} ur",
                        crate::mcu_stage_profiler_gate::fmt_share_permille_pct(pm),
                        crate::mcu_link_health_gate::fmt_rtt_compact(max)
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-frame-pacer-gate-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let verdict = val
                    .get("worst_pacing_verdict")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let pm = val
                    .get("floor_on_time_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let max = val
                    .get("worst_frame_period_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let sev = val
                    .get("total_severe_slip_frames")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let to = val
                    .get("total_vsync_timeout_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ur = val
                    .get("total_underrun_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "verified {verdict}, {} on-time, max {}, {sev} sev, {to} to, {ur} ur",
                        crate::mcu_stage_profiler_gate::fmt_share_permille_pct(pm),
                        crate::mcu_link_health_gate::fmt_rtt_compact(max)
                    ),
                )
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        "gaia.mcu-memory-headroom-gate" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let health = val
                    .get("worst_health")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let sram = val
                    .get("worst_sram_util_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let psram_targets = val
                    .get("psram_present_targets")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let psram = val
                    .get("worst_psram_util_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let stack = val
                    .get("worst_stack_util_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let frag = val
                    .get("worst_heap_frag_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let oom = val
                    .get("total_oom_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let psram_txt = if psram_targets > 0 {
                    crate::mcu_stage_profiler_gate::fmt_share_permille_pct(psram)
                } else {
                    "none".to_string()
                };
                (
                    PolicyGateStatus::Pass,
                    format!(
                        "{health}, SRAM {}, PSRAM {psram_txt}, stack {}, frag {}, {oom} OOM",
                        crate::mcu_stage_profiler_gate::fmt_share_permille_pct(sram),
                        crate::mcu_stage_profiler_gate::fmt_share_permille_pct(stack),
                        crate::mcu_stage_profiler_gate::fmt_share_permille_pct(frag),
                    ),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                let viols = val
                    .get("violations")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (
                    PolicyGateStatus::Fail,
                    format!("pass/verified=false ({viols} violation(s))"),
                )
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.mcu-memory-headroom-gate-verify" => {
            match val.get("verified").and_then(Value::as_bool) {
                Some(true) => {
                    let health = val
                        .get("worst_health")
                        .and_then(Value::as_str)
                        .unwrap_or("?");
                    let sram = val
                        .get("worst_sram_util_permille")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let psram_targets = val
                        .get("psram_present_targets")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let psram = val
                        .get("worst_psram_util_permille")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let stack = val
                        .get("worst_stack_util_permille")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let frag = val
                        .get("worst_heap_frag_permille")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let oom = val
                        .get("total_oom_events")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let psram_txt = if psram_targets > 0 {
                        crate::mcu_stage_profiler_gate::fmt_share_permille_pct(psram)
                    } else {
                        "none".to_string()
                    };
                    (
                        PolicyGateStatus::Pass,
                        format!(
                            "verified {health}, SRAM {}, PSRAM {psram_txt}, stack {}, frag {}, {oom} OOM",
                            crate::mcu_stage_profiler_gate::fmt_share_permille_pct(sram),
                            crate::mcu_stage_profiler_gate::fmt_share_permille_pct(stack),
                            crate::mcu_stage_profiler_gate::fmt_share_permille_pct(frag),
                        ),
                    )
                }
                Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                None => (
                    PolicyGateStatus::Fail,
                    "missing boolean `verified` field".into(),
                ),
            }
        }
        "gaia.mcu-exposure-gate" => {
            if let Err(err) = crate::mcu_exposure_gate::reject_exposure_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match (
                    val.get("pass").and_then(Value::as_bool),
                    val.get("verified").and_then(Value::as_bool),
                ) {
                    (Some(true), Some(true)) => {
                        let health = val
                            .get("worst_health")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let p99 = val
                            .get("worst_exposure_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let max_us = val
                            .get("worst_exposure_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let budget = val
                            .get("total_budget_exceeded_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let clipped = val
                            .get("total_clipped_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let faults = val
                            .get("total_fault_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{health}, exp P99 {} / MAX {}, {budget} budget, {clipped} clipped, {faults} faults",
                                crate::mcu_exposure_gate::fmt_us_compact(p99),
                                crate::mcu_exposure_gate::fmt_us_compact(max_us),
                            ),
                        )
                    }
                    (Some(false), _) | (_, Some(false)) => {
                        let viols = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        (
                            PolicyGateStatus::Fail,
                            format!("pass/verified=false ({viols} violation(s))"),
                        )
                    }
                    _ => (
                        PolicyGateStatus::Fail,
                        "missing boolean `pass` / `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-exposure-gate-verify" => {
            if let Err(err) = crate::mcu_exposure_gate::reject_exposure_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let health = val
                            .get("worst_health")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let p99 = val
                            .get("worst_exposure_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let max_us = val
                            .get("worst_exposure_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let budget = val
                            .get("total_budget_exceeded_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let clipped = val
                            .get("total_clipped_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let faults = val
                            .get("total_fault_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {health}, exp P99 {} / MAX {}, {budget} budget, {clipped} clipped, {faults} faults",
                                crate::mcu_exposure_gate::fmt_us_compact(p99),
                                crate::mcu_exposure_gate::fmt_us_compact(max_us),
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-max-latency-sla-gate" => {
            if let Err(err) =
                crate::mcu_max_latency_sla_gate::reject_sla_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match (
                    val.get("pass").and_then(Value::as_bool),
                    val.get("verified").and_then(Value::as_bool),
                ) {
                    (Some(true), Some(true)) => {
                        let verdict = val
                            .get("worst_verdict")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let comp = val
                            .get("floor_compliance_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let breaches = val
                            .get("total_breach_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let streak = val
                            .get("worst_consecutive_breach_streak")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let action = val
                            .get("worst_recommended_action")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{verdict}, {} comp, {breaches} breach, streak {streak}, action {action}",
                                crate::mcu_max_latency_sla_gate::fmt_permille_pct(comp),
                            ),
                        )
                    }
                    (Some(false), _) | (_, Some(false)) => {
                        let viols = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        (
                            PolicyGateStatus::Fail,
                            format!("pass/verified=false ({viols} violation(s))"),
                        )
                    }
                    _ => (
                        PolicyGateStatus::Fail,
                        "missing boolean `pass` / `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-max-latency-sla-gate-verify" => {
            if let Err(err) =
                crate::mcu_max_latency_sla_gate::reject_sla_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let verdict = val
                            .get("worst_verdict")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let comp = val
                            .get("floor_compliance_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let breaches = val
                            .get("total_breach_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let streak = val
                            .get("worst_consecutive_breach_streak")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let action = val
                            .get("worst_recommended_action")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {verdict}, {} comp, {breaches} breach, streak {streak}, action {action}",
                                crate::mcu_max_latency_sla_gate::fmt_permille_pct(comp),
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-core-balance-gate" => {
            if let Err(err) =
                crate::mcu_core_balance_gate::reject_core_balance_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match (
                    val.get("pass").and_then(Value::as_bool),
                    val.get("verified").and_then(Value::as_bool),
                ) {
                    (Some(true), Some(true)) => {
                        let health = val
                            .get("worst_health")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let eff = val
                            .get("floor_parallel_efficiency_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let imb_p99 = val
                            .get("worst_imbalance_p99_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let starved = val
                            .get("total_starved_peer_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let sat = val
                            .get("total_saturated_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{health}, eff {}, imb p99 {}, {starved} starve, {sat} sat",
                                crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(eff),
                                crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(
                                    imb_p99
                                ),
                            ),
                        )
                    }
                    (Some(false), _) | (_, Some(false)) => {
                        let viols = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        (
                            PolicyGateStatus::Fail,
                            format!("pass/verified=false ({viols} violation(s))"),
                        )
                    }
                    _ => (
                        PolicyGateStatus::Fail,
                        "missing boolean `pass` / `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-core-balance-gate-verify" => {
            if let Err(err) =
                crate::mcu_core_balance_gate::reject_core_balance_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let health = val
                            .get("worst_health")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let eff = val
                            .get("floor_parallel_efficiency_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let imb_p99 = val
                            .get("worst_imbalance_p99_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let starved = val
                            .get("total_starved_peer_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let sat = val
                            .get("total_saturated_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {health}, eff {}, imb p99 {}, {starved} starve, {sat} sat",
                                crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(eff),
                                crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(
                                    imb_p99
                                ),
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-dma-contention-gate" => {
            if let Err(err) =
                crate::mcu_dma_contention_gate::reject_dma_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match (
                    val.get("pass").and_then(Value::as_bool),
                    val.get("verified").and_then(Value::as_bool),
                ) {
                    (Some(true), Some(true)) => {
                        let health = val
                            .get("worst_health")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let util_p99 = val
                            .get("worst_bus_util_p99_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let st_p99 = val
                            .get("worst_stall_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let st_max = val
                            .get("worst_stall_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ur = val
                            .get("total_underruns")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let to = val
                            .get("total_timeouts")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{health}, util p99 {}, stall p99 {st_p99} us, max {st_max} us, {ur} ur, {to} to",
                                crate::mcu_dma_contention_gate::fmt_dma_permille_pct(util_p99),
                            ),
                        )
                    }
                    (Some(false), _) | (_, Some(false)) => {
                        let viols = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        (
                            PolicyGateStatus::Fail,
                            format!("pass/verified=false ({viols} violation(s))"),
                        )
                    }
                    _ => (
                        PolicyGateStatus::Fail,
                        "missing boolean `pass` / `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-dma-contention-gate-verify" => {
            if let Err(err) =
                crate::mcu_dma_contention_gate::reject_dma_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let health = val
                            .get("worst_health")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let util_p99 = val
                            .get("worst_bus_util_p99_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let st_p99 = val
                            .get("worst_stall_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let st_max = val
                            .get("worst_stall_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ur = val
                            .get("total_underruns")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let to = val
                            .get("total_timeouts")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {health}, util p99 {}, stall p99 {st_p99} us, max {st_max} us, {ur} ur, {to} to",
                                crate::mcu_dma_contention_gate::fmt_dma_permille_pct(util_p99),
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-health-rollup-gate" => {
            if let Err(err) =
                crate::mcu_health_rollup_gate::reject_health_rollup_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match (
                    val.get("pass").and_then(Value::as_bool),
                    val.get("verified").and_then(Value::as_bool),
                ) {
                    (Some(true), Some(true)) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_health_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_subsystems")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let mask_hex = val
                            .get("common_active_subsystem_mask_hex")
                            .and_then(Value::as_str)
                            .unwrap_or("0x0000");
                        let warn = val
                            .get("total_warn_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let deg = val
                            .get("total_degraded_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let crit = val
                            .get("total_critical_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, score {}, {active}/16 ({mask_hex}), {warn}W/{deg}D/{crit}C",
                                crate::mcu_health_rollup_gate::fmt_rollup_permille_pct(score),
                            ),
                        )
                    }
                    (Some(false), _) | (_, Some(false)) => {
                        let viols = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        (
                            PolicyGateStatus::Fail,
                            format!("pass/verified=false ({viols} violation(s))"),
                        )
                    }
                    _ => (
                        PolicyGateStatus::Fail,
                        "missing boolean `pass` / `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-health-rollup-gate-verify" => {
            if let Err(err) =
                crate::mcu_health_rollup_gate::reject_health_rollup_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_health_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_subsystems")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let mask_hex = val
                            .get("common_active_subsystem_mask_hex")
                            .and_then(Value::as_str)
                            .unwrap_or("0x0000");
                        let warn = val
                            .get("total_warn_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let deg = val
                            .get("total_degraded_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let crit = val
                            .get("total_critical_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, score {}, {active}/16 ({mask_hex}), {warn}W/{deg}D/{crit}C",
                                crate::mcu_health_rollup_gate::fmt_rollup_permille_pct(score),
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-work-scheduler-gate" => {
            if let Err(err) =
                crate::mcu_work_scheduler_gate::reject_work_scheduler_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match (
                    val.get("pass").and_then(Value::as_bool),
                    val.get("verified").and_then(Value::as_bool),
                ) {
                    (Some(true), Some(true)) => {
                        let health = val
                            .get("worst_health")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let ovr = val
                            .get("worst_deadline_overrides")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let p99 = val
                            .get("worst_deferral_p99_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let max_d = val
                            .get("worst_deferral_max_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ewma = val
                            .get("worst_job_ewma_cost_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let col = val
                            .get("total_heavy_collisions_avoided")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{health}, {ovr} ovr, def p99 {p99}f/max {max_d}f, ewma {ewma} us, {col} col"
                            ),
                        )
                    }
                    (Some(false), _) | (_, Some(false)) => {
                        let viols = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        (
                            PolicyGateStatus::Fail,
                            format!("pass/verified=false ({viols} violation(s))"),
                        )
                    }
                    _ => (
                        PolicyGateStatus::Fail,
                        "missing boolean `pass` / `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-work-scheduler-gate-verify" => {
            if let Err(err) =
                crate::mcu_work_scheduler_gate::reject_work_scheduler_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let health = val
                            .get("worst_health")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let ovr = val
                            .get("worst_deadline_overrides")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let p99 = val
                            .get("worst_deferral_p99_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let max_d = val
                            .get("worst_deferral_max_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ewma = val
                            .get("worst_job_ewma_cost_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let col = val
                            .get("total_heavy_collisions_avoided")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {health}, {ovr} ovr, def p99 {p99}f/max {max_d}f, ewma {ewma} us, {col} col"
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-fleet-beacons-gate" => {
            if let Err(err) =
                crate::mcu_fleet_beacons_gate::reject_fleet_beacons_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match (
                    val.get("pass").and_then(Value::as_bool),
                    val.get("verified").and_then(Value::as_bool),
                ) {
                    (Some(true), Some(true)) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let online = val
                            .get("floor_online_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let stale = val
                            .get("total_stale_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let score = val
                            .get("floor_fleet_health_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let lp = val
                            .get("worst_loop_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let dt = val
                            .get("worst_det_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let crit = val
                            .get("total_critical_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, {online} online/{stale} stale, score {}, loop {lp} us, det {dt} us, {crit} crit",
                                crate::mcu_health_rollup_gate::fmt_rollup_permille_pct(score),
                            ),
                        )
                    }
                    (Some(false), _) | (_, Some(false)) => {
                        let viols = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        (
                            PolicyGateStatus::Fail,
                            format!("pass/verified=false ({viols} violation(s))"),
                        )
                    }
                    _ => (
                        PolicyGateStatus::Fail,
                        "missing boolean `pass` / `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-fleet-beacons-gate-verify" => {
            if let Err(err) =
                crate::mcu_fleet_beacons_gate::reject_fleet_beacons_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let online = val
                            .get("floor_online_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let stale = val
                            .get("total_stale_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let score = val
                            .get("floor_fleet_health_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let lp = val
                            .get("worst_loop_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let dt = val
                            .get("worst_det_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let crit = val
                            .get("total_critical_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, {online} online/{stale} stale, score {}, loop {lp} us, det {dt} us, {crit} crit",
                                crate::mcu_health_rollup_gate::fmt_rollup_permille_pct(score),
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-vision-budget-gate" => {
            if let Err(err) =
                crate::mcu_vision_budget_gate::reject_vision_budget_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match (
                    val.get("pass").and_then(Value::as_bool),
                    val.get("verified").and_then(Value::as_bool),
                ) {
                    (Some(true), Some(true)) => {
                        let verdict = val
                            .get("worst_verdict")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let dom = val
                            .get("dominant_stage")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let util = val
                            .get("worst_loop_utilization_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let p99 = val
                            .get("worst_total_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let max = val
                            .get("worst_total_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ovr = val
                            .get("worst_overrun_rate_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{verdict}, util {}, p99 {p99} us, max {max} us, dom {dom}, ovr {}",
                                crate::mcu_vision_budget_gate::fmt_vision_budget_permille_pct(util),
                                crate::mcu_vision_budget_gate::fmt_vision_budget_permille_pct(ovr),
                            ),
                        )
                    }
                    (Some(false), _) | (_, Some(false)) => {
                        let viols = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        (
                            PolicyGateStatus::Fail,
                            format!("pass/verified=false ({viols} violation(s))"),
                        )
                    }
                    _ => (
                        PolicyGateStatus::Fail,
                        "missing boolean `pass` / `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-vision-budget-gate-verify" => {
            if let Err(err) =
                crate::mcu_vision_budget_gate::reject_vision_budget_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let verdict = val
                            .get("worst_verdict")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let dom = val
                            .get("dominant_stage")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let util = val
                            .get("worst_loop_utilization_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let p99 = val
                            .get("worst_total_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let max = val
                            .get("worst_total_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ovr = val
                            .get("worst_overrun_rate_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {verdict}, util {}, p99 {p99} us, max {max} us, dom {dom}, ovr {}",
                                crate::mcu_vision_budget_gate::fmt_vision_budget_permille_pct(util),
                                crate::mcu_vision_budget_gate::fmt_vision_budget_permille_pct(ovr),
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-camera-integrity-gate" => {
            if let Err(err) =
                crate::mcu_camera_integrity_gate::reject_camera_integrity_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let verdict = val
                            .get("worst_verdict")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let drop_pm = val
                            .get("worst_drop_rate_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let crc_pm = val
                            .get("worst_crc_err_rate_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let sof = val
                            .get("worst_sof_skip_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let dma = val
                            .get("worst_dma_underrun_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let p99 = val
                            .get("worst_jitter_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{verdict}, drop {}.{}%, crc {}.{}%, sof {sof}, dma {dma}, jP99 {p99} us",
                                drop_pm / 10,
                                drop_pm % 10,
                                crc_pm / 10,
                                crc_pm % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let viols = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        (
                            PolicyGateStatus::Fail,
                            format!("passed=false ({viols} violation(s))"),
                        )
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-camera-integrity-gate-verify" => {
            if let Err(err) =
                crate::mcu_camera_integrity_gate::reject_camera_integrity_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let verdict = val
                            .get("worst_verdict")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let drop_pm = val
                            .get("worst_drop_rate_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let crc_pm = val
                            .get("worst_crc_err_rate_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let sof = val
                            .get("worst_sof_skip_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let dma = val
                            .get("worst_dma_underrun_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let p99 = val
                            .get("worst_jitter_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {verdict}, drop {}.{}%, crc {}.{}%, sof {sof}, dma {dma}, jP99 {p99} us",
                                drop_pm / 10,
                                drop_pm % 10,
                                crc_pm / 10,
                                crc_pm % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-relay-link-gate" => {
            if let Err(err) =
                crate::mcu_relay_link_gate::reject_relay_link_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let verdict = val
                            .get("worst_verdict")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let enabled = val
                            .get("total_enabled_sinks")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let stale = val
                            .get("total_stale_sinks")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let crc_pm = val
                            .get("worst_crc_err_rate_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let drop_pm = val
                            .get("worst_drop_rate_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let p99 = val
                            .get("worst_tx_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let kbps = val
                            .get("total_tx_throughput_kbps")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{verdict}, {enabled}s/{stale} stale, crc {}.{}%, drop {}.{}%, txP99 {p99} us, {kbps} kbps",
                                crc_pm / 10,
                                crc_pm % 10,
                                drop_pm / 10,
                                drop_pm % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let viols = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        (
                            PolicyGateStatus::Fail,
                            format!("passed=false ({viols} violation(s))"),
                        )
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-relay-link-gate-verify" => {
            if let Err(err) =
                crate::mcu_relay_link_gate::reject_relay_link_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let verdict = val
                            .get("worst_verdict")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let enabled = val
                            .get("total_enabled_sinks")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let stale = val
                            .get("total_stale_sinks")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let crc_pm = val
                            .get("worst_crc_err_rate_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let drop_pm = val
                            .get("worst_drop_rate_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let p99 = val
                            .get("worst_tx_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let kbps = val
                            .get("total_tx_throughput_kbps")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {verdict}, {enabled}s/{stale} stale, crc {}.{}%, drop {}.{}%, txP99 {p99} us, {kbps} kbps",
                                crc_pm / 10,
                                crc_pm % 10,
                                drop_pm / 10,
                                drop_pm % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-display-health-gate" => {
            if let Err(err) =
                crate::mcu_display_health_gate::reject_display_health_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let verdict = val
                            .get("worst_verdict")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let fps = val
                            .get("floor_refresh_fps_x10")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ur = val
                            .get("total_underrun_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let to = val
                            .get("total_vsync_timeout_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let vs_p99 = val
                            .get("worst_vsync_wait_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let rd_p99 = val
                            .get("worst_redraw_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{verdict}, {}.{} FPS, {ur} ur, {to} to, vsP99 {vs_p99} us, rdP99 {rd_p99} us",
                                fps / 10,
                                fps % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let viols = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        (
                            PolicyGateStatus::Fail,
                            format!("passed=false ({viols} violation(s))"),
                        )
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-display-health-gate-verify" => {
            if let Err(err) =
                crate::mcu_display_health_gate::reject_display_health_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let verdict = val
                            .get("worst_verdict")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let fps = val
                            .get("floor_refresh_fps_x10")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ur = val
                            .get("total_underrun_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let to = val
                            .get("total_vsync_timeout_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let vs_p99 = val
                            .get("worst_vsync_wait_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let rd_p99 = val
                            .get("worst_redraw_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {verdict}, {}.{} FPS, {ur} ur, {to} to, vsP99 {vs_p99} us, rdP99 {rd_p99} us",
                                fps / 10,
                                fps % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-media-receipt-gate" => {
            if let Err(err) =
                crate::mcu_media_receipt_gate::reject_media_receipt_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_media_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_stages")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let mask = val
                            .get("common_active_stage_mask")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let max_us = val
                            .get("worst_total_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let crc = val
                            .get("total_crc_errors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ur = val
                            .get("total_underruns")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, score {}.{}%, {active}/4 0x{mask:02x}, max {max_us} us, {crc} crc, {ur} ur",
                                score / 10,
                                score % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let detail = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.first())
                            .and_then(Value::as_str)
                            .unwrap_or("passed=false");
                        (PolicyGateStatus::Fail, detail.to_string())
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-media-receipt-gate-verify" => {
            if let Err(err) =
                crate::mcu_media_receipt_gate::reject_media_receipt_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_media_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_stages")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let mask = val
                            .get("common_active_stage_mask")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let max_us = val
                            .get("worst_total_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let crc = val
                            .get("total_crc_errors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ur = val
                            .get("total_underruns")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, score {}.{}%, {active}/4 0x{mask:02x}, max {max_us} us, {crc} crc, {ur} ur",
                                score / 10,
                                score % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-fleet-executive-gate" => {
            if let Err(err) =
                crate::mcu_fleet_executive_gate::reject_fleet_executive_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let verdict = val
                            .get("worst_verdict")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_fleet_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ready = val
                            .get("total_ready_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("total_active_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let stale = val
                            .get("total_stale_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let lat_us = val
                            .get("worst_latency_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{verdict}, score {}.{}%, {ready}/{active} ready ({stale} stale), lat {lat_us} us",
                                score / 10,
                                score % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let detail = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.first())
                            .and_then(Value::as_str)
                            .unwrap_or("passed=false");
                        (PolicyGateStatus::Fail, detail.to_string())
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-fleet-executive-gate-verify" => {
            if let Err(err) =
                crate::mcu_fleet_executive_gate::reject_fleet_executive_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let verdict = val
                            .get("worst_verdict")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_fleet_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ready = val
                            .get("total_ready_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("total_active_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let stale = val
                            .get("total_stale_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let lat_us = val
                            .get("worst_latency_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {verdict}, score {}.{}%, {ready}/{active} ready ({stale} stale), lat {lat_us} us",
                                score / 10,
                                score % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-ops-health-gate" => {
            if let Err(err) =
                crate::mcu_ops_health_gate::reject_ops_health_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_ops_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_monitors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let throttle = val
                            .get("worst_throttle_level")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let brownouts = val
                            .get("total_brownouts")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let conflicts = val
                            .get("total_net_conflicts")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, score {}.{}%, {active}/4 monitors, thr {throttle}, brownouts {brownouts}, conflicts {conflicts}",
                                score / 10,
                                score % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let detail = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.first())
                            .and_then(Value::as_str)
                            .unwrap_or("passed=false");
                        (PolicyGateStatus::Fail, detail.to_string())
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-ops-health-gate-verify" => {
            if let Err(err) =
                crate::mcu_ops_health_gate::reject_ops_health_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_ops_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_monitors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let throttle = val
                            .get("worst_throttle_level")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let brownouts = val
                            .get("total_brownouts")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let conflicts = val
                            .get("total_net_conflicts")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, score {}.{}%, {active}/4 monitors, thr {throttle}, brownouts {brownouts}, conflicts {conflicts}",
                                score / 10,
                                score % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-reliability-gate" => {
            if let Err(err) =
                crate::mcu_reliability_gate::reject_reliability_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_reliability_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_monitors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let wear = val
                            .get("worst_wear_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let rollbacks = val
                            .get("total_rollbacks")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let resets = val
                            .get("total_unexpected_resets")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, score {}.{}%, {active}/3 monitors, wear {}.{}%, rollbacks {rollbacks}, resets {resets}",
                                score / 10,
                                score % 10,
                                wear / 10,
                                wear % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let detail = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.first())
                            .and_then(Value::as_str)
                            .unwrap_or("passed=false");
                        (PolicyGateStatus::Fail, detail.to_string())
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-reliability-gate-verify" => {
            if let Err(err) =
                crate::mcu_reliability_gate::reject_reliability_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_reliability_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_monitors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let wear = val
                            .get("worst_wear_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let rollbacks = val
                            .get("total_rollbacks")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let resets = val
                            .get("total_unexpected_resets")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, score {}.{}%, {active}/3 monitors, wear {}.{}%, rollbacks {rollbacks}, resets {resets}",
                                score / 10,
                                score % 10,
                                wear / 10,
                                wear % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-peripherals-health-gate" => {
            if let Err(err) =
                crate::mcu_peripherals_health_gate::reject_peripherals_health_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_peripherals_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_monitors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let blur = val
                            .get("worst_motion_blur_risk_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let i2c = val
                            .get("total_i2c_errors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let touch = val
                            .get("worst_touch_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, score {}.{}%, {active}/3 monitors, blur {}.{}%, i2c {i2c}, touch {touch} us",
                                score / 10,
                                score % 10,
                                blur / 10,
                                blur % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let detail = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.first())
                            .and_then(Value::as_str)
                            .unwrap_or("passed=false");
                        (PolicyGateStatus::Fail, detail.to_string())
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-peripherals-health-gate-verify" => {
            if let Err(err) =
                crate::mcu_peripherals_health_gate::reject_peripherals_health_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_peripherals_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_monitors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let blur = val
                            .get("worst_motion_blur_risk_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let i2c = val
                            .get("total_i2c_errors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let touch = val
                            .get("worst_touch_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, score {}.{}%, {active}/3 monitors, blur {}.{}%, i2c {i2c}, touch {touch} us",
                                score / 10,
                                score % 10,
                                blur / 10,
                                blur % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-full-fleet-health-gate" => {
            if let Err(err) =
                crate::mcu_full_fleet_health_gate::reject_full_fleet_health_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_fleet_full_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let nom = val
                            .get("total_nominal_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let deg = val
                            .get("total_degraded_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let flt = val
                            .get("total_faulted_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let stale = val
                            .get("total_stale_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let doms = val
                            .get("floor_union_active_domains")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let faults = val
                            .get("total_fleet_faults")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, score {}.{}%, {nom}N/{deg}D/{flt}F/{stale}S, {doms}/7 dom, {faults} faults",
                                score / 10,
                                score % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let detail = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join("; ")
                            })
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "passed=false".into());
                        (PolicyGateStatus::Fail, detail)
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-full-fleet-health-gate-verify" => {
            if let Err(err) =
                crate::mcu_full_fleet_health_gate::reject_full_fleet_health_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_fleet_full_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let nom = val
                            .get("total_nominal_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let deg = val
                            .get("total_degraded_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let flt = val
                            .get("total_faulted_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let stale = val
                            .get("total_stale_nodes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let doms = val
                            .get("floor_union_active_domains")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let faults = val
                            .get("total_fleet_faults")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, score {}.{}%, {nom}N/{deg}D/{flt}F/{stale}S, {doms}/7 dom, {faults} faults",
                                score / 10,
                                score % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-full-node-health-gate" => {
            if let Err(err) =
                crate::mcu_full_node_health_gate::reject_full_node_health_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_full_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let dom_score = val
                            .get("floor_domain_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_domains")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let faults = val.get("total_faults").and_then(Value::as_u64).unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, score {}.{}%, dom floor {}.{}%, {active}/7 domains, {faults} faults",
                                score / 10,
                                score % 10,
                                dom_score / 10,
                                dom_score % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let detail = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.first())
                            .and_then(Value::as_str)
                            .unwrap_or("passed=false");
                        (PolicyGateStatus::Fail, detail.to_string())
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-full-node-health-gate-verify" => {
            if let Err(err) =
                crate::mcu_full_node_health_gate::reject_full_node_health_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_full_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let dom_score = val
                            .get("floor_domain_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_domains")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let faults = val.get("total_faults").and_then(Value::as_u64).unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, score {}.{}%, dom floor {}.{}%, {active}/7 domains, {faults} faults",
                                score / 10,
                                score % 10,
                                dom_score / 10,
                                dom_score % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-node-executive-gate" => {
            if let Err(err) =
                crate::mcu_node_executive_gate::reject_node_executive_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_executive_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_domains")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let mask = val
                            .get("common_active_domain_mask")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let lat_us = val
                            .get("worst_latency_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let faults = val
                            .get("total_fault_events")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, score {}.{}%, {active}/4 0x{mask:02x}, lat {lat_us} us, {faults} faults",
                                score / 10,
                                score % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let detail = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.first())
                            .and_then(Value::as_str)
                            .unwrap_or("passed=false");
                        (PolicyGateStatus::Fail, detail.to_string())
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-node-executive-gate-verify" => {
            if let Err(err) =
                crate::mcu_node_executive_gate::reject_node_executive_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_executive_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_domains")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let mask = val
                            .get("common_active_domain_mask")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let lat_us = val
                            .get("worst_latency_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let faults = val
                            .get("total_fault_events")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, score {}.{}%, {active}/4 0x{mask:02x}, lat {lat_us} us, {faults} faults",
                                score / 10,
                                score % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-vision-pacing-gate" => {
            if let Err(err) =
                crate::mcu_vision_pacing_gate::reject_vision_pacing_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let action = val
                            .get("worst_action")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let hdrm = val
                            .get("floor_headroom_us")
                            .and_then(Value::as_i64)
                            .unwrap_or(0);
                        let loop_max = val
                            .get("worst_loop_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let det_max = val
                            .get("worst_det_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let spikes = val
                            .get("total_spike_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, hdrm {hdrm} us, loop {loop_max} us, det {det_max} us, {spikes} spk, {action}",
                            ),
                        )
                    }
                    Some(false) => {
                        let detail = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join("; ")
                            })
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "passed=false".into());
                        (PolicyGateStatus::Fail, detail)
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-vision-pacing-gate-verify" => {
            if let Err(err) =
                crate::mcu_vision_pacing_gate::reject_vision_pacing_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let action = val
                            .get("worst_action")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let hdrm = val
                            .get("floor_headroom_us")
                            .and_then(Value::as_i64)
                            .unwrap_or(0);
                        let loop_max = val
                            .get("worst_loop_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let det_max = val
                            .get("worst_det_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let spikes = val
                            .get("total_spike_frames")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, hdrm {hdrm} us, loop {loop_max} us, det {det_max} us, {spikes} spk, {action}",
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-compute-efficiency-gate" => {
            if let Err(err) =
                crate::mcu_compute_efficiency_gate::reject_compute_efficiency_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let bus = val
                            .get("floor_bus_mode")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let mhz = val
                            .get("floor_flash_mhz")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let stall = val
                            .get("worst_xip_stall_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let core_p99 = val
                            .get("worst_core_util_p99_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let imb = val
                            .get("worst_imbalance_max_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let bar = val
                            .get("worst_barrier_wait_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let bn = val
                            .get("primary_bottleneck_tag")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, score {}.{}%, {bus}@{mhz}MHz, stall {stall} us, core {}.{}%, imb {}.{}%, bar {bar} us, {bn}",
                                score / 10,
                                score % 10,
                                core_p99 / 10,
                                core_p99 % 10,
                                imb / 10,
                                imb % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let detail = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join("; ")
                            })
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "passed=false".into());
                        (PolicyGateStatus::Fail, detail)
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-compute-efficiency-gate-verify" => {
            if let Err(err) =
                crate::mcu_compute_efficiency_gate::reject_compute_efficiency_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let bus = val
                            .get("floor_bus_mode")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let mhz = val
                            .get("floor_flash_mhz")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let stall = val
                            .get("worst_xip_stall_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let bn = val
                            .get("primary_bottleneck_tag")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, score {}.{}%, {bus}@{mhz}MHz, stall {stall} us, {bn}",
                                score / 10,
                                score % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-display-subsystem-gate" => {
            if let Err(err) =
                crate::mcu_display_subsystem_gate::reject_display_subsystem_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_monitors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ur = val
                            .get("total_underruns")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let tear = val
                            .get("total_tear_events")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let p99 = val
                            .get("worst_commit_or_wait_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let spi = val
                            .get("floor_spi_overlap_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, score {}.{}%, {active}/3, {ur} ur, {tear} tear, p99 {p99} us, spi {}.{}%",
                                score / 10,
                                score % 10,
                                spi / 10,
                                spi % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let detail = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join("; ")
                            })
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "passed=false".into());
                        (PolicyGateStatus::Fail, detail)
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-display-subsystem-gate-verify" => {
            if let Err(err) =
                crate::mcu_display_subsystem_gate::reject_display_subsystem_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_monitors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ur = val
                            .get("total_underruns")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let tear = val
                            .get("total_tear_events")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let p99 = val
                            .get("worst_commit_or_wait_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let spi = val
                            .get("floor_spi_overlap_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, score {}.{}%, {active}/3, {ur} ur, {tear} tear, p99 {p99} us, spi {}.{}%",
                                score / 10,
                                score % 10,
                                spi / 10,
                                spi % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-arch-audit-gate" => {
            if let Err(err) =
                crate::mcu_arch_audit_gate::reject_arch_audit_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("passed").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_monitors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let bus = val
                            .get("floor_bus_mode")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let mhz = val
                            .get("floor_flash_mhz")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let iram = val
                            .get("floor_hot_iram_text_bytes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let spills = val
                            .get("total_ext_spills")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let hd = val
                            .get("worst_abs_heap_delta_bytes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let imb = val
                            .get("worst_imbalance_max_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let xip = val
                            .get("worst_xip_stall_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, score {}.{}%, {active}/3, {bus}@{mhz}MHz, iram {iram} B, {spills} sp, {hd} hd, imb {}.{}%, xip {xip} us",
                                score / 10,
                                score % 10,
                                imb / 10,
                                imb % 10,
                            ),
                        )
                    }
                    Some(false) => {
                        let detail = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join("; ")
                            })
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "passed=false".into());
                        (PolicyGateStatus::Fail, detail)
                    }
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `passed` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-arch-audit-gate-verify" => {
            if let Err(err) =
                crate::mcu_arch_audit_gate::reject_arch_audit_forbidden_min_keys(&val, "")
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_monitors")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let bus = val
                            .get("floor_bus_mode")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let mhz = val
                            .get("floor_flash_mhz")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let iram = val
                            .get("floor_hot_iram_text_bytes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let spills = val
                            .get("total_ext_spills")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let hd = val
                            .get("worst_abs_heap_delta_bytes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let imb = val
                            .get("worst_imbalance_max_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let xip = val
                            .get("worst_xip_stall_p99_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, score {}.{}%, {active}/3, {bus}@{mhz}MHz, iram {iram} B, {spills} sp, {hd} hd, imb {}.{}%, xip {xip} us",
                                score / 10,
                                score % 10,
                                imb / 10,
                                imb % 10,
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-vision-compliance-gate" => {
            if let Err(err) =
                crate::mcu_vision_compliance_gate::reject_vision_compliance_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match (
                    val.get("pass").and_then(Value::as_bool),
                    val.get("verified").and_then(Value::as_bool),
                ) {
                    (Some(true), Some(true)) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_vision_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let mask = val
                            .get("common_active_mask_hex")
                            .and_then(Value::as_str)
                            .unwrap_or("0x00");
                        let pass_c = val
                            .get("total_pass_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let warn_c = val
                            .get("total_warn_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let fail_c = val
                            .get("total_fail_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "{overall}, score {}, {active}/6 {mask}, {pass_c}P/{warn_c}W/{fail_c}F",
                                crate::mcu_vision_compliance_gate::fmt_vision_permille_pct(score),
                            ),
                        )
                    }
                    (Some(false), _) | (_, Some(false)) => {
                        let viols = val
                            .get("violations")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        (
                            PolicyGateStatus::Fail,
                            format!("pass/verified=false ({viols} violation(s))"),
                        )
                    }
                    _ => (
                        PolicyGateStatus::Fail,
                        "missing boolean `pass` / `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.mcu-vision-compliance-gate-verify" => {
            if let Err(err) =
                crate::mcu_vision_compliance_gate::reject_vision_compliance_forbidden_min_keys(
                    &val, "",
                )
            {
                (PolicyGateStatus::Fail, err)
            } else {
                match val.get("verified").and_then(Value::as_bool) {
                    Some(true) => {
                        let overall = val
                            .get("worst_overall")
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let score = val
                            .get("floor_vision_score_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let active = val
                            .get("floor_active_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let mask = val
                            .get("common_active_mask_hex")
                            .and_then(Value::as_str)
                            .unwrap_or("0x00");
                        let pass_c = val
                            .get("total_pass_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let warn_c = val
                            .get("total_warn_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let fail_c = val
                            .get("total_fail_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        (
                            PolicyGateStatus::Pass,
                            format!(
                                "verified {overall}, score {}, {active}/6 {mask}, {pass_c}P/{warn_c}W/{fail_c}F",
                                crate::mcu_vision_compliance_gate::fmt_vision_permille_pct(score),
                            ),
                        )
                    }
                    Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
                    None => (
                        PolicyGateStatus::Fail,
                        "missing boolean `verified` field".into(),
                    ),
                }
            }
        }
        "gaia.boot-health-pack" => match (
            val.get("pass").and_then(Value::as_bool),
            val.get("verified").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let slot = val
                    .get("active_slot")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let state = val.get("state").and_then(Value::as_str).unwrap_or("?");
                let crc = val
                    .get("confirmed_image_crc32c")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                (
                    PolicyGateStatus::Pass,
                    format!("slot {slot} ({state}), 64 B DMBH, app crc={crc}"),
                )
            }
            (Some(false), _) | (_, Some(false)) => {
                (PolicyGateStatus::Fail, "pass/verified=false".into())
            }
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `pass` / `verified` field".into(),
            ),
        },
        "gaia.boot-health-pack-verify" => match (
            val.get("verified").and_then(Value::as_bool),
            val.get("app_crc32c_exact").and_then(Value::as_bool),
        ) {
            (Some(true), Some(true)) => {
                let slot = val
                    .get("active_slot")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let state = val.get("state").and_then(Value::as_str).unwrap_or("?");
                let crc = val
                    .get("confirmed_image_crc32c")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                (
                    PolicyGateStatus::Pass,
                    format!("slot {slot} ({state}) verified, app crc={crc} exact"),
                )
            }
            (Some(false), _) | (_, Some(false)) => (
                PolicyGateStatus::Fail,
                "verified/app_crc32c_exact=false".into(),
            ),
            _ => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` / `app_crc32c_exact` field".into(),
            ),
        },
        "gaia.ota-bundle-verify" => match val.get("verified").and_then(Value::as_bool) {
            Some(true) => {
                let board = val.get("board").and_then(Value::as_str).unwrap_or("?");
                let bytes_total = val.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
                let chunks = val.get("chunk_count").and_then(Value::as_u64).unwrap_or(0);
                let mut detail = format!("board={board}, {bytes_total} B, {chunks} chunks");
                if let Some(esp_fmt) = val.get("esp_image_format").and_then(Value::as_str) {
                    let _ = write!(detail, ", esp={esp_fmt}");
                }
                if let Some(ofw) = val.get("ofw1").and_then(Value::as_object) {
                    let tgt = ofw.get("target_id").and_then(Value::as_str).unwrap_or("?");
                    let ver = ofw
                        .get("firmware_version")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let _ = write!(detail, ", ofw1={tgt}@v{ver}");
                }
                (PolicyGateStatus::Pass, detail)
            }
            Some(false) => (PolicyGateStatus::Fail, "verified=false".into()),
            None => (
                PolicyGateStatus::Fail,
                "missing boolean `verified` field".into(),
            ),
        },
        other => (
            PolicyGateStatus::Fail,
            format!("unrecognized gate format `{other}`"),
        ),
    };

    PolicyGateResult {
        format,
        version,
        artifact_sha256: Some(sha256),
        status,
        detail,
    }
}

/// Evaluates raw `(bytes, sha256)` gate payloads against `required_formats` and
/// returns a deterministic [`FleetPolicyReport`].
pub fn evaluate_gate_payloads(
    product: &str,
    payloads: &[(&[u8], String)],
    required_formats: &[String],
) -> Result<FleetPolicyReport, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".into());
    }
    if payloads.is_empty() && required_formats.is_empty() {
        return Err("at least one gate report or `required_formats` entry must be provided".into());
    }

    let mut gates: Vec<PolicyGateResult> = payloads
        .iter()
        .map(|(bytes, sha)| evaluate_one_gate(bytes, sha.clone()))
        .collect();

    let present_formats: BTreeSet<String> = gates.iter().map(|g| g.format.clone()).collect();
    let mut missing_formats = Vec::new();
    for req in required_formats {
        if !present_formats.contains(req) {
            missing_formats.push(req.clone());
            gates.push(PolicyGateResult {
                format: req.clone(),
                version: None,
                artifact_sha256: None,
                status: PolicyGateStatus::Missing,
                detail: "required gate report not provided".into(),
            });
        }
    }
    missing_formats.sort();
    missing_formats.dedup();

    gates.sort_by(|a, b| {
        a.format
            .cmp(&b.format)
            .then_with(|| a.status.cmp(&b.status))
            .then_with(|| a.artifact_sha256.cmp(&b.artifact_sha256))
            .then_with(|| a.detail.cmp(&b.detail))
    });

    let total_gates = gates.len();
    let passed_gates = gates
        .iter()
        .filter(|g| g.status == PolicyGateStatus::Pass)
        .count();
    let failed_gates = total_gates - passed_gates;
    let passed = failed_gates == 0 && missing_formats.is_empty();

    Ok(FleetPolicyReport {
        format: FLEET_POLICY_FORMAT.into(),
        version: FLEET_POLICY_VERSION,
        product: product.into(),
        passed,
        total_gates,
        passed_gates,
        failed_gates,
        missing_formats,
        gates,
    })
}

/// Formats [`FleetPolicyReport`] as a deterministic, PR-ready Markdown scorecard.
pub fn render_fleet_policy_markdown(report: &FleetPolicyReport) -> String {
    let mut out = String::new();
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(out, "# Fleet Policy Scorecard: `{}`", report.product);
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "**Verdict:** {verdict} ({}/{} gates passed, {} failed/missing)",
        report.passed_gates, report.total_gates, report.failed_gates
    );
    if !report.missing_formats.is_empty() {
        let _ = writeln!(
            out,
            "**Missing required gates:** {}",
            report.missing_formats.join(", ")
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "| Gate Format | Status | Artifact SHA-256 | Detail |");
    let _ = writeln!(out, "| --- | --- | --- | --- |");
    for gate in &report.gates {
        let sha_short = gate
            .artifact_sha256
            .as_deref()
            .map(|h| &h[..h.len().min(12)])
            .unwrap_or("-");
        let _ = writeln!(
            out,
            "| `{}` | {} | `{}` | {} |",
            gate.format,
            gate.status.badge(),
            sha_short,
            gate.detail
        );
    }
    out
}

/// Unified fleet compliance gate node aggregating Gaia verification, budget,
/// size-diff, SBOM-diff, benchmark, firmware-image, and OTA-bundle JSON reports
/// into `policy-report.json` and `policy-report.md`.
#[node(
    id = "gaia.check.fleet-policy",
    inputs(store, product, gates, required_formats, fail_on_policy_violation),
    outputs(report, summary)
)]
pub fn check_fleet_policy(
    store: &str,
    product: &str,
    gates: FanIn<'_, Artifact>,
    required_formats: &str,
    fail_on_policy_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let list: Vec<Artifact> = gates.iter().map(|a| (*a).clone()).collect();
    evaluate_fleet_policy(
        store,
        product,
        &list,
        required_formats,
        fail_on_policy_violation,
        cx,
    )
}

/// Slice helper for [`check_fleet_policy`] when callers already hold gate report
/// artifacts.
pub fn evaluate_fleet_policy(
    store: &str,
    product: &str,
    gates: &[Artifact],
    required_formats: &str,
    fail_on_policy_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let product = product.trim();
    if product.is_empty() {
        return Err(fail("`product` must be non-empty".into()));
    }
    let required = parse_required_formats(required_formats);
    if gates.is_empty() && required.is_empty() {
        return Err(fail(
            "at least one gate report or `required_formats` entry must be provided".into(),
        ));
    }

    // Sort gate objects by digest so fan-in delivery order never perturbs the
    // step key or output bytes.
    let mut gate_objs = Vec::with_capacity(gates.len());
    for (idx, art) in gates.iter().enumerate() {
        let obj = art
            .object
            .object_ref()
            .ok_or_else(|| fail(format!("gate artifact[{idx}] is not in the store")))?;
        gate_objs.push(obj);
    }
    gate_objs.sort_by_key(|o| o.digest);

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("product", product)
        .config("required_formats", required.join(","))
        .config(
            "fail_on_policy_violation",
            fail_on_policy_violation.to_string(),
        );
    for (idx, obj) in gate_objs.iter().enumerate() {
        key = key.input(&format!("gate[{idx}]"), obj.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let mut raw_owned = Vec::with_capacity(gate_objs.len());
            for obj in &gate_objs {
                let path = store.path(obj);
                let bytes =
                    std::fs::read(&path).map_err(|e| fail(format!("reading gate report: {e}")))?;
                let sha = file_digest(&path)
                    .map_err(|e| fail(format!("digesting gate report: {e}")))?
                    .hex();
                raw_owned.push((bytes, sha));
            }
            let raw_refs: Vec<(&[u8], String)> = raw_owned
                .iter()
                .map(|(b, s)| (b.as_slice(), s.clone()))
                .collect();
            let report = evaluate_gate_payloads(product, &raw_refs, &required).map_err(fail)?;
            if fail_on_policy_violation && !report.passed {
                let reasons: Vec<String> = report
                    .gates
                    .iter()
                    .filter(|g| g.status != PolicyGateStatus::Pass)
                    .map(|g| format!("{} [{}]: {}", g.format, g.status.as_str(), g.detail))
                    .collect();
                return Err(fail(format!(
                    "fleet policy violation for `{product}`: {}",
                    reasons.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_fleet_policy_markdown(&report);
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
            std::fs::write(work.dir().join(SUMMARY_FILE), md)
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

#[cfg(test)]
mod tests {
    use super::*;
    use gaia_step::{logs_dir, step_records};
    use serde_json::json;

    fn put_json(store: &Store, dir: &Path, name: &str, val: &Value) -> Artifact {
        let p = dir.join(name);
        std::fs::write(&p, serde_json::to_vec_pretty(val).expect("json")).expect("write");
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: store.put_file(&p).expect("put").into(),
        }
    }

    fn sample_gate_docs() -> Vec<(&'static str, Value)> {
        vec![
            (
                "release-verify.json",
                json!({
                    "format": "gaia.release-verify",
                    "version": 1,
                    "verified": true,
                    "file_count": 7,
                    "total_bytes": 123456,
                    "signature_verified": true,
                    "sbom_verified": true
                }),
            ),
            (
                "fleet-budget.json",
                json!({
                    "format": "gaia.fleet-budget",
                    "version": 1,
                    "passed": true,
                    "totals": {
                        "board_count": 5,
                        "flash_bytes": 420000,
                        "ram_bytes": 64000
                    }
                }),
            ),
            (
                "sbom-diff.json",
                json!({
                    "format": "gaia.cargo-sbom-diff",
                    "version": 1,
                    "current_total": 42,
                    "added": [],
                    "removed": [],
                    "upgraded": [],
                    "downgraded": [],
                    "source_changed": []
                }),
            ),
            (
                "bench-gate.json",
                json!({
                    "format": "gaia.fleet-bench-gate",
                    "version": 1,
                    "passed": true,
                    "row_count": 2,
                    "rows": [
                        {"passed": true},
                        {"passed": true}
                    ]
                }),
            ),
            (
                "ota-verify.json",
                json!({
                    "format": "gaia.ota-bundle-verify",
                    "version": 1,
                    "verified": true,
                    "board": "mcu-alpha",
                    "total_bytes": 8192,
                    "chunk_count": 2,
                    "esp_image_format": "esp-app"
                }),
            ),
        ]
    }

    #[test]
    fn aggregates_gates_order_independently_caches_and_reproduces_across_stores() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let docs = sample_gate_docs();
        let arts_a: Vec<Artifact> = docs
            .iter()
            .map(|(n, v)| put_json(&store_a, work.path(), n, v))
            .collect();
        let mut arts_a_rev = arts_a.clone();
        arts_a_rev.reverse();
        let arts_b: Vec<Artifact> = docs
            .iter()
            .map(|(n, v)| put_json(&store_b, work.path(), n, v))
            .collect();

        let req = "gaia.release-verify, gaia.fleet-budget, gaia.cargo-sbom-diff, gaia.fleet-bench-gate, gaia.ota-bundle-verify";
        let (rep_a1, md_a1) =
            evaluate_fleet_policy(&sa, "lab-fleet", &arts_a, req, true, &Ctx::new()).expect("a1");
        let (rep_a2, md_a2) =
            evaluate_fleet_policy(&sa, "lab-fleet", &arts_a_rev, req, true, &Ctx::new())
                .expect("a2 reversed order hits cache");
        assert_eq!(rep_a1.object, rep_a2.object);
        assert_eq!(md_a1.object, md_a2.object);

        let (rep_b, md_b) =
            evaluate_fleet_policy(&sb, "lab-fleet", &arts_b, req, true, &Ctx::new())
                .expect("fresh store b");
        assert_eq!(rep_a1.object, rep_b.object);
        assert_eq!(md_a1.object, md_b.object);

        let parsed: FleetPolicyReport = serde_json::from_slice(
            &std::fs::read(rep_a1.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, FLEET_POLICY_FORMAT);
        assert_eq!(parsed.version, FLEET_POLICY_VERSION);
        assert_eq!(parsed.product, "lab-fleet");
        assert!(parsed.passed);
        assert_eq!(parsed.total_gates, 5);
        assert_eq!(parsed.passed_gates, 5);
        assert_eq!(parsed.failed_gates, 0);
        assert!(parsed.missing_formats.is_empty());

        let md_text = std::fs::read_to_string(md_a1.object.path_in(&store_a).expect("in store"))
            .expect("read md");
        assert!(
            md_text.contains("**Verdict:** PASS (5/5 gates passed"),
            "{md_text}"
        );
        assert!(
            md_text.contains("`gaia.ota-bundle-verify` | PASS"),
            "{md_text}"
        );
        assert!(md_text.contains("esp=esp-app"), "{md_text}");
        assert!(!md_text.contains(work.path().to_str().unwrap_or("")));

        let records = step_records(&logs_dir(&store_a));
        let made: Vec<bool> = records.iter().map(|r| r.made).collect();
        assert_eq!(made, [true, false]);
    }

    #[test]
    fn enforces_missing_required_and_failing_gates_and_supports_report_only_mode() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_path = work.path().join("store");
        let store = Store::open(&store_path).expect("store");
        let sp = store_path.display().to_string();

        let ok_release = put_json(
            &store,
            work.path(),
            "rel.json",
            &json!({
                "format": "gaia.release-verify",
                "version": 1,
                "verified": true,
                "file_count": 3,
                "total_bytes": 1024,
                "signature_verified": true,
                "sbom_verified": false
            }),
        );
        let bad_budget = put_json(
            &store,
            work.path(),
            "bad-budget.json",
            &json!({
                "format": "gaia.fleet-budget",
                "version": 1,
                "passed": false
            }),
        );

        let req = "gaia.release-verify, gaia.fleet-budget, gaia.ota-bundle-verify";
        // Strict mode fails naming both the failing gate and the missing gate.
        let err = evaluate_fleet_policy(
            &sp,
            "lab-fleet",
            &[ok_release.clone(), bad_budget.clone()],
            req,
            true,
            &Ctx::new(),
        )
        .expect_err("strict policy violation");
        let msg = err.to_string();
        assert!(msg.contains("gaia.fleet-budget [fail]"), "{msg}");
        assert!(msg.contains("gaia.ota-bundle-verify [missing]"), "{msg}");

        // Report-only mode emits the full failed scorecard cleanly.
        let (rep_art, md_art) = evaluate_fleet_policy(
            &sp,
            "lab-fleet",
            &[ok_release, bad_budget],
            req,
            false,
            &Ctx::new(),
        )
        .expect("report-only emits failed scorecard");
        let parsed: FleetPolicyReport = serde_json::from_slice(
            &std::fs::read(rep_art.object.path_in(&store).expect("in store")).expect("read"),
        )
        .expect("json");
        assert!(!parsed.passed);
        assert_eq!(parsed.total_gates, 3);
        assert_eq!(parsed.passed_gates, 1);
        assert_eq!(parsed.failed_gates, 2);
        assert_eq!(parsed.missing_formats, vec!["gaia.ota-bundle-verify"]);

        let md = std::fs::read_to_string(md_art.object.path_in(&store).expect("in store"))
            .expect("read md");
        assert!(md.contains("**Verdict:** FAIL (1/3 gates passed"), "{md}");
        assert!(md.contains("`gaia.fleet-budget` | FAIL"), "{md}");
        assert!(md.contains("`gaia.ota-bundle-verify` | MISSING"), "{md}");
    }
}
