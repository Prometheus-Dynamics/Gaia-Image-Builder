//! `gaia.firmware.changelog`: pure-Rust, zero-unsafe, deterministic release
//! notes and fleet delta generator (`release-notes.json` + `release-notes.md`,
//! schema `gaia.changelog` v1).
//!
//! Compares baseline vs candidate `gaia.fleet-matrix` v1 reports alongside
//! optional:
//! - `gaia.bloat-diff` v1 (crate/symbol bloat breakdown),
//! - baseline & candidate CycloneDX 1.5 `gaia.sbom` v1 (`firmware-sbom.cdx.json`)
//!   for added / upgraded / downgraded / removed crates,
//! - `gaia.bench-compare` v1 for FPS & `AVG`/`P50`/`P90`/`P99`/`MAX` latency
//!   deltas (strictly omitting `min`), and
//! - `gaia.fleet-policy` v1 for overall gate status.
//!
//! Emits zero-host-path, zero-timestamp, cross-store byte-reproducible JSON
//! and PR-ready Markdown release notes.

use crate::firmware_sbom::{
    FIRMWARE_SBOM_FORMAT, FIRMWARE_SBOM_VERSION, FirmwareSbom, SbomVerifyPolicy,
    validate_firmware_sbom,
};
use crate::fleet_matrix::{FLEET_MATRIX_FORMAT, FLEET_MATRIX_VERSION, FleetMatrixReport};
use crate::fleet_policy::{FLEET_POLICY_FORMAT, FLEET_POLICY_VERSION, FleetPolicyReport};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::ObjectRef;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const NAME: &str = "gaia.firmware.changelog";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "release-notes.json";
const SUMMARY_FILE: &str = "release-notes.md";

/// Schema identifier of [`ChangelogReport`].
pub const CHANGELOG_FORMAT: &str = "gaia.changelog";
/// Schema version of [`ChangelogReport`].
pub const CHANGELOG_VERSION: u32 = 1;

/// Per-target presence/change classification between baseline and candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangelogTargetChangeKind {
    Added,
    Removed,
    Changed,
    Unchanged,
}

impl ChangelogTargetChangeKind {
    /// Uppercase badge for Markdown/HTML output.
    pub fn badge(self) -> &'static str {
        match self {
            Self::Added => "ADDED",
            Self::Removed => "REMOVED",
            Self::Changed => "CHANGED",
            Self::Unchanged => "UNCHANGED",
        }
    }
}

/// Per-target Flash/RAM/section/image byte delta inside [`ChangelogReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangelogTargetDelta {
    pub name: String,
    pub kind: ChangelogTargetChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    pub baseline_flash_bytes: u64,
    pub candidate_flash_bytes: u64,
    pub flash_delta: i64,
    pub baseline_ram_bytes: u64,
    pub candidate_ram_bytes: u64,
    pub ram_delta: i64,
    pub text_delta: i64,
    pub rodata_delta: i64,
    pub data_delta: i64,
    pub bss_delta: i64,
    pub baseline_image_bytes: u64,
    pub candidate_image_bytes: u64,
    pub image_delta: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_image_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_image_sha256: Option<String>,
}

/// One crate-level dependency change between baseline and candidate CycloneDX SBOMs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangelogCrateDiff {
    pub name: String,
    pub change: String,
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_version: Option<String>,
}

/// CycloneDX firmware SBOM diff rollup inside [`ChangelogReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangelogSbomSummary {
    pub baseline_component_count: usize,
    pub candidate_component_count: usize,
    pub added_count: usize,
    pub removed_count: usize,
    pub upgraded_count: usize,
    pub downgraded_count: usize,
    pub changed_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<ChangelogCrateDiff>,
}

/// Top crate delta extracted from `gaia.bloat-diff` v1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangelogBloatCrate {
    pub name: String,
    pub flash_delta: i64,
    pub ram_delta: i64,
}

/// Optional symbol/crate bloat diff rollup inside [`ChangelogReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangelogBloatSummary {
    pub passed: bool,
    pub arch: String,
    pub flash_delta: i64,
    pub ram_delta: i64,
    pub added_symbols: usize,
    pub grown_symbols: usize,
    pub shrunk_symbols: usize,
    pub removed_symbols: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_crates: Vec<ChangelogBloatCrate>,
}

/// One benchmark FPS & latency delta row inside [`ChangelogReport`]
/// (strictly `AVG`/`P50`/`P90`/`P99`/`MAX`, omitting `min`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangelogBenchDelta {
    pub board: String,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fourcc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_fps_x10: Option<u32>,
    pub candidate_fps_x10: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_delta_x10: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_ratio: Option<String>,
    pub avg_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_delta_us: Option<i64>,
    pub p50_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50_delta_us: Option<i64>,
    pub p90_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p90_delta_us: Option<i64>,
    pub p99_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_delta_us: Option<i64>,
    pub max_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_delta_us: Option<i64>,
    pub passed: bool,
}

/// Gate status summary inside [`ChangelogReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangelogGateSummary {
    pub overall_passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elf_repro_reproducible: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_budget_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bench_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bloat_diff_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_passed_gates: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_total_gates: Option<usize>,
}

/// Deterministic firmware release changelog (`release-notes.json`, `gaia.changelog` v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangelogReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    pub baseline_target_count: usize,
    pub candidate_target_count: usize,
    pub total_flash_delta: i64,
    pub total_ram_delta: i64,
    pub total_image_delta: i64,
    pub targets: Vec<ChangelogTargetDelta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bloat: Option<ChangelogBloatSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sbom: Option<ChangelogSbomSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub benchmarks: Vec<ChangelogBenchDelta>,
    pub gates: ChangelogGateSummary,
}

/// Parsed inputs for [`assemble_changelog`].
#[derive(Debug)]
pub struct ChangelogInputs<'a> {
    pub baseline_matrix: &'a FleetMatrixReport,
    pub candidate_matrix: &'a FleetMatrixReport,
    pub release_tag: Option<&'a str>,
    pub bloat_diff: Option<&'a Value>,
    pub baseline_sbom: Option<&'a FirmwareSbom>,
    pub candidate_sbom: Option<&'a FirmwareSbom>,
    pub bench_compare: Option<&'a Value>,
    pub policy: Option<&'a FleetPolicyReport>,
}

fn signed_delta(base: u64, cand: u64) -> i64 {
    (i128::from(cand) - i128::from(base)).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

fn fmt_fps_x10(x10: u32) -> String {
    format!("{}.{}", x10 / 10, x10 % 10)
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn parse_semver_core(v: &str) -> Option<(u64, u64, u64, &str)> {
    let clean = v.split('+').next().unwrap_or(v);
    let (core, pre) = match clean.split_once('-') {
        Some((c, p)) => (c, p),
        None => (clean, ""),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch, pre))
}

fn compare_semver_str(a: &str, b: &str) -> Ordering {
    match (parse_semver_core(a), parse_semver_core(b)) {
        (Some((ma, mia, pa, prea)), Some((mb, mib, pb, preb))) => {
            (ma, mia, pa).cmp(&(mb, mib, pb)).then_with(|| {
                match (prea.is_empty(), preb.is_empty()) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater, // release > prerelease
                    (false, true) => Ordering::Less,
                    (false, false) => prea.cmp(preb),
                }
            })
        }
        _ => a.cmp(b),
    }
}

fn diff_cyclonedx_sboms(base: &FirmwareSbom, cand: &FirmwareSbom) -> ChangelogSbomSummary {
    let origin_of = |c: &crate::firmware_sbom::CdxComponent| -> String {
        c.properties
            .iter()
            .find(|p| p.name == "gaia:source-kind")
            .map(|p| p.value.clone())
            .unwrap_or_else(|| "unknown".into())
    };

    // Map crate name -> sorted list of (version, origin)
    let mut base_map: BTreeMap<&str, Vec<(&str, String)>> = BTreeMap::new();
    for c in &base.components {
        base_map
            .entry(c.name.as_str())
            .or_default()
            .push((c.version.as_str(), origin_of(c)));
    }
    let mut cand_map: BTreeMap<&str, Vec<(&str, String)>> = BTreeMap::new();
    for c in &cand.components {
        cand_map
            .entry(c.name.as_str())
            .or_default()
            .push((c.version.as_str(), origin_of(c)));
    }

    let mut all_names: BTreeSet<&str> = BTreeSet::new();
    all_names.extend(base_map.keys().copied());
    all_names.extend(cand_map.keys().copied());

    let mut added_count = 0usize;
    let mut removed_count = 0usize;
    let mut upgraded_count = 0usize;
    let mut downgraded_count = 0usize;
    let mut changed_count = 0usize;
    let mut changes = Vec::new();

    for name in all_names {
        let b_list = base_map.get(name);
        let c_list = cand_map.get(name);
        match (b_list, c_list) {
            (None, Some(cl)) => {
                for (ver, orig) in cl {
                    added_count += 1;
                    changes.push(ChangelogCrateDiff {
                        name: name.to_string(),
                        change: "added".into(),
                        origin: orig.clone(),
                        baseline_version: None,
                        candidate_version: Some((*ver).to_string()),
                    });
                }
            }
            (Some(bl), None) => {
                for (ver, orig) in bl {
                    removed_count += 1;
                    changes.push(ChangelogCrateDiff {
                        name: name.to_string(),
                        change: "removed".into(),
                        origin: orig.clone(),
                        baseline_version: Some((*ver).to_string()),
                        candidate_version: None,
                    });
                }
            }
            (Some(bl), Some(cl)) => {
                let b_vers: Vec<&str> = bl.iter().map(|(v, _)| *v).collect();
                let c_vers: Vec<&str> = cl.iter().map(|(v, _)| *v).collect();
                if b_vers == c_vers {
                    continue;
                }
                if bl.len() == 1 && cl.len() == 1 {
                    let (bv, _) = &bl[0];
                    let (cv, co) = &cl[0];
                    let change = match compare_semver_str(bv, cv) {
                        Ordering::Less => {
                            upgraded_count += 1;
                            "upgraded"
                        }
                        Ordering::Greater => {
                            downgraded_count += 1;
                            "downgraded"
                        }
                        Ordering::Equal => {
                            changed_count += 1;
                            "changed"
                        }
                    };
                    changes.push(ChangelogCrateDiff {
                        name: name.to_string(),
                        change: change.into(),
                        origin: co.clone(),
                        baseline_version: Some((*bv).to_string()),
                        candidate_version: Some((*cv).to_string()),
                    });
                } else {
                    changed_count += 1;
                    changes.push(ChangelogCrateDiff {
                        name: name.to_string(),
                        change: "changed".into(),
                        origin: cl
                            .first()
                            .map(|(_, o)| o.clone())
                            .unwrap_or_else(|| "unknown".into()),
                        baseline_version: Some(b_vers.join(", ")),
                        candidate_version: Some(c_vers.join(", ")),
                    });
                }
            }
            (None, None) => {}
        }
    }

    ChangelogSbomSummary {
        baseline_component_count: base.components.len(),
        candidate_component_count: cand.components.len(),
        added_count,
        removed_count,
        upgraded_count,
        downgraded_count,
        changed_count,
        changes,
    }
}

fn parse_bloat_summary(val: &Value) -> Result<ChangelogBloatSummary, String> {
    if val.get("format").and_then(Value::as_str) != Some("gaia.bloat-diff")
        || val.get("version").and_then(Value::as_u64) != Some(1)
    {
        return Err("bloat_diff must be `gaia.bloat-diff` v1".into());
    }
    let passed = val.get("passed").and_then(Value::as_bool).unwrap_or(false);
    let arch = val
        .get("arch")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let flash_delta = val.get("flash_delta").and_then(Value::as_i64).unwrap_or(0);
    let ram_delta = val.get("ram_delta").and_then(Value::as_i64).unwrap_or(0);
    let added_symbols = val.get("added_count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let grown_symbols = val.get("grown_count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let shrunk_symbols = val.get("shrunk_count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let removed_symbols = val
        .get("removed_count")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;

    let mut top_crates = Vec::new();
    if let Some(arr) = val.get("crates").and_then(Value::as_array) {
        for c in arr.iter().take(10) {
            let name = c.get("name").and_then(Value::as_str).unwrap_or("-");
            let fd = c.get("flash_delta").and_then(Value::as_i64).unwrap_or(0);
            let rd = c.get("ram_delta").and_then(Value::as_i64).unwrap_or(0);
            if fd != 0 || rd != 0 {
                top_crates.push(ChangelogBloatCrate {
                    name: name.to_string(),
                    flash_delta: fd,
                    ram_delta: rd,
                });
            }
        }
    }

    Ok(ChangelogBloatSummary {
        passed,
        arch,
        flash_delta,
        ram_delta,
        added_symbols,
        grown_symbols,
        shrunk_symbols,
        removed_symbols,
        top_crates,
    })
}

fn parse_bench_deltas(val: &Value) -> Result<(Option<bool>, Vec<ChangelogBenchDelta>), String> {
    if val.get("format").and_then(Value::as_str) != Some("gaia.bench-compare")
        || val.get("version").and_then(Value::as_u64) != Some(1)
    {
        return Err("bench_compare must be `gaia.bench-compare` v1".into());
    }
    let bench_passed = val.get("passed").and_then(Value::as_bool);
    let mut out = Vec::new();
    if let Some(rows) = val.get("rows").and_then(Value::as_array) {
        for r in rows {
            let board = r
                .get("board")
                .and_then(Value::as_str)
                .unwrap_or("-")
                .to_string();
            let width = r.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
            let height = r.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
            let fourcc = r.get("fourcc").and_then(Value::as_str).map(String::from);
            let base = r.get("baseline");
            let cand = r.get("candidate").or(base);
            let Some(c) = cand else {
                continue;
            };
            let cand_fps = c.get("fps_x10").and_then(Value::as_u64).unwrap_or(0) as u32;
            let base_fps = base
                .and_then(|b| b.get("fps_x10"))
                .and_then(Value::as_u64)
                .map(|v| v as u32);
            let fps_delta_x10 = base_fps.map(|bf| i64::from(cand_fps) - i64::from(bf));
            let fps_ratio = r.get("fps_ratio").and_then(Value::as_str).map(String::from);

            let avg_us = c.get("avg_us").and_then(Value::as_u64).unwrap_or(0);
            let p50_us = c.get("p50_us").and_then(Value::as_u64).unwrap_or(0);
            let p90_us = c.get("p90_us").and_then(Value::as_u64).unwrap_or(0);
            let p99_us = c.get("p99_us").and_then(Value::as_u64).unwrap_or(0);
            let max_us = c.get("max_us").and_then(Value::as_u64).unwrap_or(0);

            let delta_opt = |field: &str, cv: u64| {
                base.and_then(|b| b.get(field))
                    .and_then(Value::as_u64)
                    .map(|bv| signed_delta(bv, cv))
            };
            let passed = r.get("passed").and_then(Value::as_bool).unwrap_or(true);

            out.push(ChangelogBenchDelta {
                board,
                width,
                height,
                fourcc,
                baseline_fps_x10: base_fps,
                candidate_fps_x10: cand_fps,
                fps_delta_x10,
                fps_ratio,
                avg_us,
                avg_delta_us: delta_opt("avg_us", avg_us),
                p50_us,
                p50_delta_us: delta_opt("p50_us", p50_us),
                p90_us,
                p90_delta_us: delta_opt("p90_us", p90_us),
                p99_us,
                p99_delta_us: delta_opt("p99_us", p99_us),
                max_us,
                max_delta_us: delta_opt("max_us", max_us),
                passed,
            });
        }
    }
    out.sort_by(|a, b| {
        a.board
            .cmp(&b.board)
            .then_with(|| a.width.cmp(&b.width))
            .then_with(|| a.height.cmp(&b.height))
            .then_with(|| a.fourcc.cmp(&b.fourcc))
    });
    Ok((bench_passed, out))
}

/// Assembles a deterministic [`ChangelogReport`] (`gaia.changelog` v1) comparing
/// baseline and candidate fleet matrices plus optional bloat, SBOM, benchmark,
/// and policy reports.
pub fn assemble_changelog(inputs: &ChangelogInputs<'_>) -> Result<ChangelogReport, String> {
    let base_map: BTreeMap<&str, &crate::fleet_matrix::FleetMatrixTarget> = inputs
        .baseline_matrix
        .targets
        .iter()
        .map(|t| (t.name.as_str(), t))
        .collect();
    let cand_map: BTreeMap<&str, &crate::fleet_matrix::FleetMatrixTarget> = inputs
        .candidate_matrix
        .targets
        .iter()
        .map(|t| (t.name.as_str(), t))
        .collect();

    let mut all_targets: BTreeSet<&str> = BTreeSet::new();
    all_targets.extend(base_map.keys().copied());
    all_targets.extend(cand_map.keys().copied());

    let mut targets = Vec::with_capacity(all_targets.len());
    for name in all_targets {
        match (base_map.get(name), cand_map.get(name)) {
            (None, Some(c)) => {
                targets.push(ChangelogTargetDelta {
                    name: name.to_string(),
                    kind: ChangelogTargetChangeKind::Added,
                    chip: c.chip.clone(),
                    arch: c.arch.clone(),
                    baseline_flash_bytes: 0,
                    candidate_flash_bytes: c.flash_bytes,
                    flash_delta: signed_delta(0, c.flash_bytes),
                    baseline_ram_bytes: 0,
                    candidate_ram_bytes: c.ram_bytes,
                    ram_delta: signed_delta(0, c.ram_bytes),
                    text_delta: signed_delta(0, c.text_bytes),
                    rodata_delta: signed_delta(0, c.rodata_bytes),
                    data_delta: signed_delta(0, c.data_bytes),
                    bss_delta: signed_delta(0, c.bss_bytes),
                    baseline_image_bytes: 0,
                    candidate_image_bytes: c.image_size_bytes,
                    image_delta: signed_delta(0, c.image_size_bytes),
                    baseline_image_sha256: None,
                    candidate_image_sha256: Some(c.image_sha256.clone()),
                });
            }
            (Some(b), None) => {
                targets.push(ChangelogTargetDelta {
                    name: name.to_string(),
                    kind: ChangelogTargetChangeKind::Removed,
                    chip: b.chip.clone(),
                    arch: b.arch.clone(),
                    baseline_flash_bytes: b.flash_bytes,
                    candidate_flash_bytes: 0,
                    flash_delta: signed_delta(b.flash_bytes, 0),
                    baseline_ram_bytes: b.ram_bytes,
                    candidate_ram_bytes: 0,
                    ram_delta: signed_delta(b.ram_bytes, 0),
                    text_delta: signed_delta(b.text_bytes, 0),
                    rodata_delta: signed_delta(b.rodata_bytes, 0),
                    data_delta: signed_delta(b.data_bytes, 0),
                    bss_delta: signed_delta(b.bss_bytes, 0),
                    baseline_image_bytes: b.image_size_bytes,
                    candidate_image_bytes: 0,
                    image_delta: signed_delta(b.image_size_bytes, 0),
                    baseline_image_sha256: Some(b.image_sha256.clone()),
                    candidate_image_sha256: None,
                });
            }
            (Some(b), Some(c)) => {
                let kind = if b.elf_sha256 == c.elf_sha256
                    && b.image_sha256 == c.image_sha256
                    && b.flash_bytes == c.flash_bytes
                    && b.ram_bytes == c.ram_bytes
                {
                    ChangelogTargetChangeKind::Unchanged
                } else {
                    ChangelogTargetChangeKind::Changed
                };
                targets.push(ChangelogTargetDelta {
                    name: name.to_string(),
                    kind,
                    chip: c.chip.clone().or_else(|| b.chip.clone()),
                    arch: c.arch.clone().or_else(|| b.arch.clone()),
                    baseline_flash_bytes: b.flash_bytes,
                    candidate_flash_bytes: c.flash_bytes,
                    flash_delta: signed_delta(b.flash_bytes, c.flash_bytes),
                    baseline_ram_bytes: b.ram_bytes,
                    candidate_ram_bytes: c.ram_bytes,
                    ram_delta: signed_delta(b.ram_bytes, c.ram_bytes),
                    text_delta: signed_delta(b.text_bytes, c.text_bytes),
                    rodata_delta: signed_delta(b.rodata_bytes, c.rodata_bytes),
                    data_delta: signed_delta(b.data_bytes, c.data_bytes),
                    bss_delta: signed_delta(b.bss_bytes, c.bss_bytes),
                    baseline_image_bytes: b.image_size_bytes,
                    candidate_image_bytes: c.image_size_bytes,
                    image_delta: signed_delta(b.image_size_bytes, c.image_size_bytes),
                    baseline_image_sha256: Some(b.image_sha256.clone()),
                    candidate_image_sha256: Some(c.image_sha256.clone()),
                });
            }
            (None, None) => {}
        }
    }

    let bloat = match inputs.bloat_diff {
        Some(v) => Some(parse_bloat_summary(v)?),
        None => None,
    };

    let sbom = match (inputs.baseline_sbom, inputs.candidate_sbom) {
        (Some(b), Some(c)) => Some(diff_cyclonedx_sboms(b, c)),
        (None, None) => None,
        _ => {
            return Err(
                "both `baseline_sbom` and `candidate_sbom` must be provided together (or neither)"
                    .into(),
            );
        }
    };

    let (bench_cmp_passed, benchmarks) = match inputs.bench_compare {
        Some(v) => parse_bench_deltas(v)?,
        None => (None, Vec::new()),
    };

    let elf_repro_reproducible = inputs.candidate_matrix.elf_repro_reproducible;
    let fleet_budget_passed = inputs.candidate_matrix.fleet_budget_passed;
    let bench_passed = bench_cmp_passed.or(inputs.candidate_matrix.bench_passed);
    let bloat_diff_passed = bloat.as_ref().map(|b| b.passed);
    let policy_passed = inputs.policy.map(|p| p.passed);
    let overall_passed = [
        elf_repro_reproducible,
        fleet_budget_passed,
        bench_passed,
        bloat_diff_passed,
        policy_passed,
    ]
    .into_iter()
    .flatten()
    .all(|ok| ok);

    Ok(ChangelogReport {
        format: CHANGELOG_FORMAT.into(),
        version: CHANGELOG_VERSION,
        product: inputs.candidate_matrix.product.clone(),
        release_tag: inputs
            .release_tag
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from),
        baseline_target_count: inputs.baseline_matrix.target_count,
        candidate_target_count: inputs.candidate_matrix.target_count,
        total_flash_delta: signed_delta(
            inputs.baseline_matrix.total_flash_bytes,
            inputs.candidate_matrix.total_flash_bytes,
        ),
        total_ram_delta: signed_delta(
            inputs.baseline_matrix.total_ram_bytes,
            inputs.candidate_matrix.total_ram_bytes,
        ),
        total_image_delta: signed_delta(
            inputs.baseline_matrix.total_image_bytes,
            inputs.candidate_matrix.total_image_bytes,
        ),
        targets,
        bloat,
        sbom,
        benchmarks,
        gates: ChangelogGateSummary {
            overall_passed,
            elf_repro_reproducible,
            fleet_budget_passed,
            bench_passed,
            bloat_diff_passed,
            policy_passed,
            policy_passed_gates: inputs.policy.map(|p| p.passed_gates),
            policy_total_gates: inputs.policy.map(|p| p.total_gates),
        },
    })
}

/// Renders PR-ready Markdown release notes (`release-notes.md`), strictly
/// omitting `MIN (us)`.
pub fn render_changelog_markdown(report: &ChangelogReport) -> String {
    let mut out = String::with_capacity(2048);
    let tag = report
        .release_tag
        .as_deref()
        .map(|t| format!(" `{t}`"))
        .unwrap_or_default();
    let verdict = if report.gates.overall_passed {
        "PASS"
    } else {
        "FAIL"
    };
    let _ = writeln!(
        out,
        "# Firmware Release Notes: `{}`{tag} ({verdict})\n",
        report.product
    );
    let _ = writeln!(
        out,
        "- Targets: {} -> {} | Total Flash Delta: `{:+} B` | Total RAM Delta: `{:+} B` | Packed Image Delta: `{:+} B`",
        report.baseline_target_count,
        report.candidate_target_count,
        report.total_flash_delta,
        report.total_ram_delta,
        report.total_image_delta
    );
    if let (Some(pg), Some(tg)) = (
        report.gates.policy_passed_gates,
        report.gates.policy_total_gates,
    ) {
        let _ = writeln!(
            out,
            "- Fleet Policy: **{}** ({pg}/{tg} gates passing)",
            if report.gates.policy_passed.unwrap_or(false) {
                "PASS"
            } else {
                "FAIL"
            }
        );
    }

    out.push_str("\n## Footprint Deltas by Target\n\n");
    out.push_str("| Target | Status | Chip | Flash (B) | Flash Delta | RAM (B) | RAM Delta | Image Delta |\n");
    out.push_str("| :--- | :--- | :--- | ---: | ---: | ---: | ---: | ---: |\n");
    for t in &report.targets {
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} | {:+} | {} | {:+} | {:+} |",
            t.name,
            t.kind.badge(),
            t.chip.as_deref().unwrap_or("-"),
            t.candidate_flash_bytes,
            t.flash_delta,
            t.candidate_ram_bytes,
            t.ram_delta,
            t.image_delta
        );
    }

    if let Some(b) = &report.bloat {
        out.push_str("\n## Symbol & Crate Bloat Attribution\n\n");
        let _ = writeln!(
            out,
            "- Arch: `{}` | Status: **{}** | Flash: `{:+} B` | RAM: `{:+} B` | Symbols: +{} added, {} grown, {} shrunk, -{} removed",
            b.arch,
            if b.passed { "PASS" } else { "FAIL" },
            b.flash_delta,
            b.ram_delta,
            b.added_symbols,
            b.grown_symbols,
            b.shrunk_symbols,
            b.removed_symbols
        );
        if !b.top_crates.is_empty() {
            out.push_str("\n| Crate | Flash Delta (B) | RAM Delta (B) |\n");
            out.push_str("| :--- | ---: | ---: |\n");
            for c in &b.top_crates {
                let _ = writeln!(
                    out,
                    "| `{}` | {:+} | {:+} |",
                    c.name, c.flash_delta, c.ram_delta
                );
            }
        }
    }

    if let Some(s) = &report.sbom {
        out.push_str("\n## Dependency Changes (CycloneDX SBOM)\n\n");
        let _ = writeln!(
            out,
            "- Components: {} -> {} (+{} added, {} upgraded, {} downgraded, -{} removed, {} changed)",
            s.baseline_component_count,
            s.candidate_component_count,
            s.added_count,
            s.upgraded_count,
            s.downgraded_count,
            s.removed_count,
            s.changed_count
        );
        if !s.changes.is_empty() {
            out.push_str("\n| Change | Crate | Origin | Baseline | Candidate |\n");
            out.push_str("| :--- | :--- | :--- | :--- | :--- |\n");
            for c in &s.changes {
                let _ = writeln!(
                    out,
                    "| {} | `{}` | `{}` | `{}` | `{}` |",
                    c.change.to_ascii_uppercase(),
                    c.name,
                    c.origin,
                    c.baseline_version.as_deref().unwrap_or("-"),
                    c.candidate_version.as_deref().unwrap_or("-")
                );
            }
        }
    }

    if !report.benchmarks.is_empty() {
        out.push_str("\n## Benchmark Deltas (AVG / P50 / P90 / P99 / MAX)\n\n");
        out.push_str("| Board | Resolution | FPS (Base -> Cand) | Speedup | AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us) | Status |\n");
        out.push_str("| :--- | :--- | :--- | :--- | ---: | ---: | ---: | ---: | ---: | :--- |\n");
        let fmt_lat = |val: u64, delta: Option<i64>| match delta {
            Some(d) => format!("{val} ({d:+})"),
            None => val.to_string(),
        };
        for b in &report.benchmarks {
            let res = match &b.fourcc {
                Some(f) => format!("{}x{} {f}", b.width, b.height),
                None => format!("{}x{}", b.width, b.height),
            };
            let fps_col = match b.baseline_fps_x10 {
                Some(bf) => format!(
                    "{} -> {}",
                    fmt_fps_x10(bf),
                    fmt_fps_x10(b.candidate_fps_x10)
                ),
                None => fmt_fps_x10(b.candidate_fps_x10),
            };
            let _ = writeln!(
                out,
                "| `{}` | `{res}` | {fps_col} | `{}` | {} | {} | {} | {} | {} | {} |",
                b.board,
                b.fps_ratio.as_deref().unwrap_or("-"),
                fmt_lat(b.avg_us, b.avg_delta_us),
                fmt_lat(b.p50_us, b.p50_delta_us),
                fmt_lat(b.p90_us, b.p90_delta_us),
                fmt_lat(b.p99_us, b.p99_delta_us),
                fmt_lat(b.max_us, b.max_delta_us),
                if b.passed { "PASS" } else { "FAIL" }
            );
        }
    }

    out
}

/// Deterministic firmware changelog node comparing baseline vs candidate
/// `fleet-matrix.json` plus optional `bloat-diff.json`, baseline/candidate
/// CycloneDX `firmware-sbom.cdx.json`, `bench-compare.json`, and
/// `policy-report.json`, emitting `release-notes.json` (`gaia.changelog` v1)
/// and PR-ready `release-notes.md`.
#[node(
    id = "gaia.firmware.changelog",
    inputs(
        store,
        baseline_matrix,
        candidate_matrix,
        release_tag,
        bloat_diff,
        baseline_sbom,
        candidate_sbom,
        bench_compare,
        policy_report
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_changelog(
    store: &str,
    baseline_matrix: Artifact,
    candidate_matrix: Artifact,
    release_tag: &str,
    bloat_diff: Option<&Artifact>,
    baseline_sbom: Option<&Artifact>,
    candidate_sbom: Option<&Artifact>,
    bench_compare: Option<&Artifact>,
    policy_report: Option<&Artifact>,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);

    let base_mat_obj = baseline_matrix
        .object
        .object_ref()
        .ok_or_else(|| fail("`baseline_matrix` artifact is not in the store".into()))?;
    let cand_mat_obj = candidate_matrix
        .object
        .object_ref()
        .ok_or_else(|| fail("`candidate_matrix` artifact is not in the store".into()))?;
    let opt_obj = |label: &str, art: Option<&Artifact>| -> Result<Option<ObjectRef>, StepError> {
        match art {
            Some(a) => Ok(Some(a.object.object_ref().ok_or_else(|| {
                fail(format!("`{label}` artifact is not in the store"))
            })?)),
            None => Ok(None),
        }
    };
    let bloat_obj = opt_obj("bloat_diff", bloat_diff)?;
    let base_sbom_obj = opt_obj("baseline_sbom", baseline_sbom)?;
    let cand_sbom_obj = opt_obj("candidate_sbom", candidate_sbom)?;
    let bench_obj = opt_obj("bench_compare", bench_compare)?;
    let pol_obj = opt_obj("policy_report", policy_report)?;

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("release_tag", release_tag.trim())
        .input("baseline_matrix", base_mat_obj.digest)
        .input("candidate_matrix", cand_mat_obj.digest);
    if let Some(o) = bloat_obj {
        key = key.input("bloat_diff", o.digest);
    }
    if let Some(o) = base_sbom_obj {
        key = key.input("baseline_sbom", o.digest);
    }
    if let Some(o) = cand_sbom_obj {
        key = key.input("candidate_sbom", o.digest);
    }
    if let Some(o) = bench_obj {
        key = key.input("bench_compare", o.digest);
    }
    if let Some(o) = pol_obj {
        key = key.input("policy_report", o.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let load_mat = |o: &ObjectRef, lbl: &str| -> Result<FleetMatrixReport, StepError> {
                let raw = std::fs::read(store.path(o))
                    .map_err(|e| fail(format!("reading {lbl}: {e}")))?;
                let parsed: FleetMatrixReport = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing {lbl}: {e}")))?;
                if parsed.format != FLEET_MATRIX_FORMAT || parsed.version != FLEET_MATRIX_VERSION {
                    return Err(fail(format!(
                        "{lbl} has format `{}` version {}, expected `{FLEET_MATRIX_FORMAT}` version {FLEET_MATRIX_VERSION}",
                        parsed.format, parsed.version
                    )));
                }
                Ok(parsed)
            };
            let base_mat = load_mat(&base_mat_obj, "baseline_matrix")?;
            let cand_mat = load_mat(&cand_mat_obj, "candidate_matrix")?;

            let bloat_val: Option<Value> = match bloat_obj {
                Some(o) => {
                    let raw = std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading bloat_diff: {e}")))?;
                    Some(
                        serde_json::from_slice(&raw)
                            .map_err(|e| fail(format!("parsing bloat_diff: {e}")))?,
                    )
                }
                None => None,
            };

            let load_sbom = |o: Option<ObjectRef>, lbl: &str| -> Result<Option<FirmwareSbom>, StepError> {
                let Some(o) = o else {
                    return Ok(None);
                };
                let raw = std::fs::read(store.path(&o))
                    .map_err(|e| fail(format!("reading {lbl}: {e}")))?;
                let parsed: FirmwareSbom = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing {lbl}: {e}")))?;
                if parsed.format != FIRMWARE_SBOM_FORMAT || parsed.version != FIRMWARE_SBOM_VERSION
                {
                    return Err(fail(format!(
                        "{lbl} has format `{}` version {}, expected `{FIRMWARE_SBOM_FORMAT}` version {FIRMWARE_SBOM_VERSION}",
                        parsed.format, parsed.version
                    )));
                }
                validate_firmware_sbom(&parsed, None, None, &SbomVerifyPolicy::default())
                    .map_err(|e| fail(format!("{lbl} invalid: {e}")))?;
                Ok(Some(parsed))
            };
            let base_sbom = load_sbom(base_sbom_obj, "baseline_sbom")?;
            let cand_sbom = load_sbom(cand_sbom_obj, "candidate_sbom")?;

            let bench_val: Option<Value> = match bench_obj {
                Some(o) => {
                    let raw = std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading bench_compare: {e}")))?;
                    Some(
                        serde_json::from_slice(&raw)
                            .map_err(|e| fail(format!("parsing bench_compare: {e}")))?,
                    )
                }
                None => None,
            };

            let pol_val: Option<FleetPolicyReport> = match pol_obj {
                Some(o) => {
                    let raw = std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading policy_report: {e}")))?;
                    let parsed: FleetPolicyReport = serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing policy_report: {e}")))?;
                    if parsed.format != FLEET_POLICY_FORMAT
                        || parsed.version != FLEET_POLICY_VERSION
                    {
                        return Err(fail(format!(
                            "policy_report has format `{}` version {}, expected `{FLEET_POLICY_FORMAT}` version {FLEET_POLICY_VERSION}",
                            parsed.format, parsed.version
                        )));
                    }
                    Some(parsed)
                }
                None => None,
            };

            let report = assemble_changelog(&ChangelogInputs {
                baseline_matrix: &base_mat,
                candidate_matrix: &cand_mat,
                release_tag: (!release_tag.trim().is_empty()).then_some(release_tag),
                bloat_diff: bloat_val.as_ref(),
                baseline_sbom: base_sbom.as_ref(),
                candidate_sbom: cand_sbom.as_ref(),
                bench_compare: bench_val.as_ref(),
                policy: pol_val.as_ref(),
            })
            .map_err(fail)?;

            let mut json = serde_json::to_string_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            json.push('\n');
            let md = render_changelog_markdown(&report);

            write_file_0644(&work.dir().join(REPORT_FILE), json.as_bytes()).map_err(fail)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::firmware_sbom::{FirmwareSbomExtras, build_firmware_sbom};
    use crate::fleet_matrix::FleetMatrixTarget;
    use crate::fleet_policy::{PolicyGateResult, PolicyGateStatus};
    use crate::sbom::parse_cargo_lock;
    use serde_json::json;

    fn mk_target(name: &str, flash: u64, ram: u64, img: u64, sha: &str) -> FleetMatrixTarget {
        FleetMatrixTarget {
            name: name.into(),
            chip: Some("rv32-soc".into()),
            target_triple: Some("riscv32imac-unknown-none-elf".into()),
            arch: Some("riscv32".into()),
            isa: Some("rv32imac".into()),
            float_abi: Some("soft".into()),
            elf_sha256: sha.into(),
            image_kind: "bin".into(),
            image_size_bytes: img,
            image_sha256: sha.into(),
            text_bytes: flash - 128,
            rodata_bytes: 64,
            data_bytes: 64,
            bss_bytes: ram - 64,
            flash_bytes: flash,
            ram_bytes: ram,
            section_map_crate_count: None,
            top_crate: None,
            flash_cap_bytes: None,
            flash_headroom_bytes: None,
            flash_used_pct_x10: None,
            ram_cap_bytes: None,
            ram_headroom_bytes: None,
            ram_used_pct_x10: None,
            flash_delta: None,
            ram_delta: None,
            flash_manifest_present: true,
            flash_offset_hex: Some("0x0".into()),
            flash_format: Some("esp-merged".into()),
            ota_manifest_present: true,
            ota_version: Some("1.0.0".into()),
            ota_ofw1_present: true,
            benchmarks: Vec::new(),
        }
    }

    fn mk_matrix(targets: Vec<FleetMatrixTarget>) -> FleetMatrixReport {
        let total_flash_bytes: u64 = targets.iter().map(|t| t.flash_bytes).sum();
        let total_ram_bytes: u64 = targets.iter().map(|t| t.ram_bytes).sum();
        let total_image_bytes: u64 = targets.iter().map(|t| t.image_size_bytes).sum();
        FleetMatrixReport {
            format: FLEET_MATRIX_FORMAT.into(),
            version: FLEET_MATRIX_VERSION,
            product: "demo-fleet".into(),
            target_count: targets.len(),
            total_text_bytes: targets.iter().map(|t| t.text_bytes).sum(),
            total_rodata_bytes: targets.iter().map(|t| t.rodata_bytes).sum(),
            total_data_bytes: targets.iter().map(|t| t.data_bytes).sum(),
            total_bss_bytes: targets.iter().map(|t| t.bss_bytes).sum(),
            total_flash_bytes,
            total_ram_bytes,
            total_image_bytes,
            flash_manifest_present: true,
            ota_manifest_present: true,
            sbom_present: true,
            clip_manifest_present: false,
            elf_repro_reproducible: Some(true),
            fleet_budget_passed: Some(true),
            bench_passed: Some(true),
            targets,
        }
    }

    #[test]
    fn generates_deterministic_changelog_diffing_matrix_sbom_bloat_and_bench_omitting_min() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();

        let base_mat = mk_matrix(vec![
            mk_target("node_a", 2000, 400, 4096, &"11".repeat(32)),
            mk_target("node_old", 1000, 200, 2048, &"22".repeat(32)),
        ]);
        let cand_mat = mk_matrix(vec![
            mk_target("node_a", 2256, 368, 4352, &"33".repeat(32)),
            mk_target("node_new", 1500, 256, 3072, &"44".repeat(32)),
        ]);

        let lock_base = parse_cargo_lock(
            "version = 4\n\n[[package]]\nname = \"dsp\"\nversion = \"0.9.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"1111111111111111111111111111111111111111111111111111111111111111\"\n\n[[package]]\nname = \"legacy-hal\"\nversion = \"0.2.0\"\n",
            "Cargo.lock",
            &"aa".repeat(32),
        )
        .expect("lock base");
        let lock_cand = parse_cargo_lock(
            "version = 4\n\n[[package]]\nname = \"dsp\"\nversion = \"0.10.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"2222222222222222222222222222222222222222222222222222222222222222\"\n\n[[package]]\nname = \"fast-codec\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"3333333333333333333333333333333333333333333333333333333333333333\"\n",
            "Cargo.lock",
            &"bb".repeat(32),
        )
        .expect("lock cand");

        let sbom_base = build_firmware_sbom(
            "demo-fleet",
            "1.0.0",
            &lock_base,
            &"11".repeat(32),
            4096,
            &FirmwareSbomExtras::default(),
        )
        .expect("sbom base");
        let sbom_cand = build_firmware_sbom(
            "demo-fleet",
            "1.1.0",
            &lock_cand,
            &"33".repeat(32),
            4352,
            &FirmwareSbomExtras::default(),
        )
        .expect("sbom cand");

        let bloat = json!({
            "format": "gaia.bloat-diff",
            "version": 1,
            "passed": true,
            "arch": "RISC-V",
            "flash_delta": 256,
            "ram_delta": -32,
            "added_count": 2,
            "grown_count": 1,
            "shrunk_count": 1,
            "removed_count": 0,
            "crates": [
                {"name": "dsp", "flash_delta": 256, "ram_delta": -32}
            ]
        });
        let bench_cmp = json!({
            "format": "gaia.bench-compare",
            "version": 1,
            "passed": true,
            "rows": [{
                "board": "node_a",
                "width": 160,
                "height": 120,
                "fourcc": "R8",
                "baseline": {"fps_x10": 250, "avg_us": 39000, "p50_us": 38500, "p90_us": 40000, "p99_us": 41200, "max_us": 42500},
                "candidate": {"fps_x10": 350, "avg_us": 28000, "p50_us": 27600, "p90_us": 28800, "p99_us": 29500, "max_us": 31000},
                "fps_ratio": "1.40x",
                "passed": true
            }]
        });
        let pol = FleetPolicyReport {
            format: FLEET_POLICY_FORMAT.into(),
            version: FLEET_POLICY_VERSION,
            product: "demo-fleet".into(),
            passed: true,
            total_gates: 4,
            passed_gates: 4,
            failed_gates: 0,
            missing_formats: Vec::new(),
            gates: vec![PolicyGateResult {
                format: "gaia.release-verify".into(),
                version: Some(1),
                artifact_sha256: Some("cc".repeat(32)),
                status: PolicyGateStatus::Pass,
                detail: "ok".into(),
            }],
        };

        let store_a = Store::open(root.join("store-a")).expect("store a");
        let store_b = Store::open(root.join("store-b")).expect("store b");
        let sa = root.join("store-a").display().to_string();
        let sb = root.join("store-b").display().to_string();

        let put = |store: &Store, name: &str, bytes: &[u8]| {
            let p = root.join(name);
            std::fs::write(&p, bytes).expect("w");
            Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&p).expect("put").into(),
            }
        };

        let run = |store: &Store, sp: &str| {
            let bm = put(
                store,
                "bm.json",
                &serde_json::to_vec(&base_mat).expect("json"),
            );
            let cm = put(
                store,
                "cm.json",
                &serde_json::to_vec(&cand_mat).expect("json"),
            );
            let bd = put(store, "bd.json", &serde_json::to_vec(&bloat).expect("json"));
            let sb1 = put(
                store,
                "sb1.json",
                &serde_json::to_vec(&sbom_base).expect("json"),
            );
            let sb2 = put(
                store,
                "sb2.json",
                &serde_json::to_vec(&sbom_cand).expect("json"),
            );
            let bc = put(
                store,
                "bc.json",
                &serde_json::to_vec(&bench_cmp).expect("json"),
            );
            let pl = put(store, "pl.json", &serde_json::to_vec(&pol).expect("json"));
            firmware_changelog(
                sp,
                bm,
                cm,
                "v1.1.0",
                Some(&bd),
                Some(&sb1),
                Some(&sb2),
                Some(&bc),
                Some(&pl),
                &Ctx::new(),
            )
            .expect("changelog")
        };

        let (rep_a, md_a) = run(&store_a, &sa);
        let (rep_b, md_b) = run(&store_b, &sb);
        assert_eq!(rep_a.object, rep_b.object, "JSON must reproduce");
        assert_eq!(md_a.object, md_b.object, "MD must reproduce");

        let rep: ChangelogReport = serde_json::from_slice(
            &std::fs::read(rep_a.object.path_in(&store_a).expect("rep")).expect("read rep"),
        )
        .expect("parse rep");
        assert_eq!(rep.format, CHANGELOG_FORMAT);
        assert_eq!(rep.version, CHANGELOG_VERSION);
        assert_eq!(rep.release_tag.as_deref(), Some("v1.1.0"));
        assert!(rep.gates.overall_passed);
        assert_eq!(rep.targets.len(), 3); // node_a (changed), node_new (added), node_old (removed)
        let sbom = rep.sbom.as_ref().expect("sbom diff");
        assert_eq!(sbom.added_count, 1);
        assert_eq!(sbom.upgraded_count, 1); // 0.9.0 -> 0.10.0 is upgraded!
        assert_eq!(sbom.removed_count, 1);
        assert_eq!(rep.benchmarks.len(), 1);
        assert_eq!(rep.benchmarks[0].fps_delta_x10, Some(100));
        assert_eq!(rep.benchmarks[0].avg_delta_us, Some(-11000));

        let md =
            std::fs::read_to_string(md_a.object.path_in(&store_a).expect("md")).expect("read md");
        assert!(md.contains("Firmware Release Notes: `demo-fleet` `v1.1.0` (PASS)"));
        assert!(md.contains("UPGRADED | `dsp`"));
        assert!(md.contains("ADDED | `fast-codec`"));
        assert!(md.contains("REMOVED | `legacy-hal`"));
        assert!(md.contains("1.40x"));
        assert!(md.contains("AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us)"));
        assert!(!md.contains("MIN (us)"));
        assert!(!md.contains("min (us)"));
        assert!(!md.contains(&root.display().to_string()));
    }
}
