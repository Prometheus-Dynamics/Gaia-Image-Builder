//! `gaia.report.mcu-budget-diff` & `gaia.check.mcu-budget-diff`: pure-Rust,
//! zero-external-tool, zero-unsafe MCU Flash/SRAM/PSRAM budget & symbol-hygiene
//! regression differ and fail-closed CI gate (schemas `gaia.mcu-budget-diff` v1
//! / `gaia.mcu-budget-diff-verify` v1).
//!
//! Compares a `baseline` and `candidate` `mcu-ota-bundle.json` (produced by
//! `gaia.firmware.mcu-image-pack`) and reports exact signed byte deltas for:
//! - Flash (total, app, web)
//! - Static internal SRAM & external PSRAM
//! - ELF section deltas (`.text`, `.rodata`, `.data`, `.bss`) & web asset count
//! - Newly introduced (`added_forbidden_symbols`) and resolved
//!   (`removed_forbidden_symbols`) forbidden ELF symbols
//!
//! Emits deterministic, host-path-free `mcu-budget-diff.json` and
//! `mcu-budget-diff.md`, reproducible byte-for-byte across fresh stores under
//! `PATH=""`. `gaia.check.mcu-budget-diff` enforces configurable signed growth
//! ceilings (`max_flash_growth_bytes`, `max_sram_growth_bytes`,
//! `max_psram_growth_bytes`, `forbid_new_bad_symbols`) fail-closed.

use crate::mcu_image_pack::{
    BudgetHeadroom, MCU_OTA_BUNDLE_FORMAT, MCU_OTA_BUNDLE_VERSION, McuOtaBundleManifest,
};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const DIFF_NAME: &str = "gaia.report.mcu-budget-diff";
const CHECK_NAME: &str = "gaia.check.mcu-budget-diff";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "mcu-budget-diff.json";
const SUMMARY_FILE: &str = "mcu-budget-diff.md";
const VERIFY_FILE: &str = "mcu-budget-diff-verify.json";

/// Schema identifier of [`McuBudgetDiffReport`].
pub const MCU_BUDGET_DIFF_FORMAT: &str = "gaia.mcu-budget-diff";
/// Schema version of [`McuBudgetDiffReport`].
pub const MCU_BUDGET_DIFF_VERSION: u32 = 1;

/// Schema identifier of [`McuBudgetDiffVerifyReport`].
pub const MCU_BUDGET_DIFF_VERIFY_FORMAT: &str = "gaia.mcu-budget-diff-verify";
/// Schema version of [`McuBudgetDiffVerifyReport`].
pub const MCU_BUDGET_DIFF_VERIFY_VERSION: u32 = 1;

/// Exact signed byte delta between a baseline and candidate memory metric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedBytesDelta {
    pub baseline_bytes: u64,
    pub candidate_bytes: u64,
    pub delta_bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_headroom_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_headroom_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headroom_delta_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_budget_bytes: Option<u64>,
    pub candidate_passed: bool,
}

/// Deterministic MCU Flash/SRAM/PSRAM & symbol-hygiene diff (`mcu-budget-diff.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuBudgetDiffReport {
    pub format: String,
    pub version: u32,
    pub baseline_profile: String,
    pub candidate_profile: String,
    pub baseline_bundle_sha256: String,
    pub candidate_bundle_sha256: String,
    pub baseline_elf_sha256: String,
    pub candidate_elf_sha256: String,
    pub baseline_web_sha256: String,
    pub candidate_web_sha256: String,
    pub baseline_passed: bool,
    pub candidate_passed: bool,
    pub flash_total: SignedBytesDelta,
    pub flash_app: SignedBytesDelta,
    pub flash_web: SignedBytesDelta,
    pub sram: SignedBytesDelta,
    pub psram: SignedBytesDelta,
    pub elf_text_delta_bytes: i64,
    pub elf_rodata_delta_bytes: i64,
    pub elf_data_delta_bytes: i64,
    pub elf_bss_delta_bytes: i64,
    pub web_asset_count_delta: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added_forbidden_symbols: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_forbidden_symbols: Vec<String>,
    pub candidate_offending_symbol_count: usize,
}

/// Regression ceilings enforced by [`evaluate_mcu_budget_diff_caps`].
///
/// Any numeric ceiling `< 0` disables that individual check; `0` enforces a
/// strict zero-growth ratchet; `> 0` caps signed growth to `<= cap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McuBudgetDiffCaps {
    pub max_flash_growth_bytes: i64,
    pub max_sram_growth_bytes: i64,
    pub max_psram_growth_bytes: i64,
    pub forbid_new_bad_symbols: bool,
}

/// Deterministic fail-closed regression gate report (`mcu-budget-diff-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuBudgetDiffVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub baseline_profile: String,
    pub candidate_profile: String,
    pub flash_total_delta_bytes: i64,
    pub flash_app_delta_bytes: i64,
    pub flash_web_delta_bytes: i64,
    pub sram_delta_bytes: i64,
    pub psram_delta_bytes: i64,
    pub added_forbidden_symbol_count: usize,
    pub removed_forbidden_symbol_count: usize,
    pub max_flash_growth_bytes: i64,
    pub max_sram_growth_bytes: i64,
    pub max_psram_growth_bytes: i64,
    pub forbid_new_bad_symbols: bool,
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn resolve_artifact_file(path: &Path) -> Result<PathBuf, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("stat artifact `{}`: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err("symlink artifact input is forbidden".into());
    }
    if meta.is_file() {
        return Ok(path.to_path_buf());
    }
    if !meta.is_dir() {
        return Err(format!(
            "artifact `{}` is neither a regular file nor a directory",
            path.display()
        ));
    }
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) -> Result<(), String> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| format!("reading directory: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("iterating directory: {e}"))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let m = std::fs::symlink_metadata(&p).map_err(|e| format!("stat: {e}"))?;
            if m.file_type().is_symlink() {
                return Err("symlink inside artifact directory is forbidden".into());
            }
            if m.is_dir() {
                walk(&p, found)?;
            } else if m.is_file() {
                found.push(p);
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    walk(path, &mut found)?;
    match found.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err("artifact directory contains no regular file".into()),
        many => Err(format!(
            "artifact directory contains {} regular files (expected 1)",
            many.len()
        )),
    }
}

fn signed_delta_u64(base: u64, cand: u64) -> i64 {
    let diff = i128::from(cand) - i128::from(base);
    i64::try_from(diff).unwrap_or(if diff < 0 { i64::MIN } else { i64::MAX })
}

fn signed_delta_usize(base: usize, cand: usize) -> i64 {
    let diff = i128::from(cand as u64) - i128::from(base as u64);
    i64::try_from(diff).unwrap_or(if diff < 0 { i64::MIN } else { i64::MAX })
}

fn diff_headroom(base: &BudgetHeadroom, cand: &BudgetHeadroom) -> SignedBytesDelta {
    let headroom_delta_bytes = match (base.headroom_bytes, cand.headroom_bytes) {
        (Some(bh), Some(ch)) => Some(ch.saturating_sub(bh)),
        _ => None,
    };
    SignedBytesDelta {
        baseline_bytes: base.used_bytes,
        candidate_bytes: cand.used_bytes,
        delta_bytes: signed_delta_u64(base.used_bytes, cand.used_bytes),
        baseline_headroom_bytes: base.headroom_bytes,
        candidate_headroom_bytes: cand.headroom_bytes,
        headroom_delta_bytes,
        candidate_budget_bytes: cand.budget_bytes,
        candidate_passed: cand.passed,
    }
}

fn fmt_signed(v: i64) -> String {
    if v > 0 {
        format!("+{v}")
    } else {
        v.to_string()
    }
}

fn validate_mcu_ota_manifest(label: &str, m: &McuOtaBundleManifest) -> Result<(), String> {
    if m.format != MCU_OTA_BUNDLE_FORMAT || m.version != MCU_OTA_BUNDLE_VERSION {
        return Err(format!(
            "`{label}` has format `{}` version {}, expected `{MCU_OTA_BUNDLE_FORMAT}` version {MCU_OTA_BUNDLE_VERSION}",
            m.format, m.version
        ));
    }
    Ok(())
}

/// Computes an exact signed memory & symbol-hygiene diff between `baseline`
/// and `candidate` [`McuOtaBundleManifest`]s.
pub fn diff_mcu_image_packs(
    baseline: &McuOtaBundleManifest,
    candidate: &McuOtaBundleManifest,
) -> Result<McuBudgetDiffReport, String> {
    validate_mcu_ota_manifest("baseline", baseline)?;
    validate_mcu_ota_manifest("candidate", candidate)?;

    let base_syms: BTreeSet<&str> = baseline
        .symbol_hygiene
        .offending_symbols
        .iter()
        .map(String::as_str)
        .collect();
    let cand_syms: BTreeSet<&str> = candidate
        .symbol_hygiene
        .offending_symbols
        .iter()
        .map(String::as_str)
        .collect();

    let added_forbidden_symbols: Vec<String> = cand_syms
        .difference(&base_syms)
        .map(|s| (*s).to_string())
        .collect();
    let removed_forbidden_symbols: Vec<String> = base_syms
        .difference(&cand_syms)
        .map(|s| (*s).to_string())
        .collect();

    Ok(McuBudgetDiffReport {
        format: MCU_BUDGET_DIFF_FORMAT.into(),
        version: MCU_BUDGET_DIFF_VERSION,
        baseline_profile: baseline.profile.clone(),
        candidate_profile: candidate.profile.clone(),
        baseline_bundle_sha256: baseline.bundle_sha256.clone(),
        candidate_bundle_sha256: candidate.bundle_sha256.clone(),
        baseline_elf_sha256: baseline.elf.sha256.clone(),
        candidate_elf_sha256: candidate.elf.sha256.clone(),
        baseline_web_sha256: baseline.web_bundle.assets_sha256.clone(),
        candidate_web_sha256: candidate.web_bundle.assets_sha256.clone(),
        baseline_passed: baseline.passed,
        candidate_passed: candidate.passed,
        flash_total: diff_headroom(&baseline.flash_total, &candidate.flash_total),
        flash_app: diff_headroom(&baseline.flash_app, &candidate.flash_app),
        flash_web: diff_headroom(&baseline.flash_web, &candidate.flash_web),
        sram: diff_headroom(&baseline.sram, &candidate.sram),
        psram: diff_headroom(&baseline.psram, &candidate.psram),
        elf_text_delta_bytes: signed_delta_u64(baseline.elf.text_bytes, candidate.elf.text_bytes),
        elf_rodata_delta_bytes: signed_delta_u64(
            baseline.elf.rodata_bytes,
            candidate.elf.rodata_bytes,
        ),
        elf_data_delta_bytes: signed_delta_u64(baseline.elf.data_bytes, candidate.elf.data_bytes),
        elf_bss_delta_bytes: signed_delta_u64(baseline.elf.bss_bytes, candidate.elf.bss_bytes),
        web_asset_count_delta: signed_delta_usize(
            baseline.web_bundle.asset_count,
            candidate.web_bundle.asset_count,
        ),
        added_forbidden_symbols,
        removed_forbidden_symbols,
        candidate_offending_symbol_count: candidate.symbol_hygiene.offending_count,
    })
}

/// Renders a deterministic, host-path-free Markdown summary
/// (`mcu-budget-diff.md`) from an [`McuBudgetDiffReport`].
pub fn render_mcu_budget_diff_markdown(diff: &McuBudgetDiffReport) -> String {
    let mut out = String::with_capacity(1280);
    let _ = writeln!(
        out,
        "# MCU Budget Diff (`{}` -> `{}`)",
        diff.baseline_profile, diff.candidate_profile
    );
    let _ = writeln!(
        out,
        "\n- **Baseline Bundle SHA-256:** `{}` (`passed={}`)",
        diff.baseline_bundle_sha256, diff.baseline_passed
    );
    let _ = writeln!(
        out,
        "- **Candidate Bundle SHA-256:** `{}` (`passed={}`)",
        diff.candidate_bundle_sha256, diff.candidate_passed
    );
    let _ = writeln!(
        out,
        "- **ELF Section Deltas:** `.text` {} B | `.rodata` {} B | `.data` {} B | `.bss` {} B | Web Routes: {}",
        fmt_signed(diff.elf_text_delta_bytes),
        fmt_signed(diff.elf_rodata_delta_bytes),
        fmt_signed(diff.elf_data_delta_bytes),
        fmt_signed(diff.elf_bss_delta_bytes),
        fmt_signed(diff.web_asset_count_delta)
    );

    out.push_str("\n## Memory & Partition Deltas\n\n");
    out.push_str(
        "| Region | Baseline (B) | Candidate (B) | Delta (B) | Cand. Headroom (B) | Status |\n",
    );
    out.push_str("| --- | ---: | ---: | ---: | ---: | --- |\n");
    for (label, d) in [
        ("Flash (Total)", &diff.flash_total),
        ("Flash (App)", &diff.flash_app),
        ("Flash (Web)", &diff.flash_web),
        ("SRAM (Static)", &diff.sram),
        ("PSRAM (Static)", &diff.psram),
    ] {
        let hr = d
            .candidate_headroom_bytes
            .map(|h| h.to_string())
            .unwrap_or_else(|| "-".into());
        let st = if d.candidate_passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| {label} | {} | {} | {} | {hr} | `{st}` |",
            d.baseline_bytes,
            d.candidate_bytes,
            fmt_signed(d.delta_bytes)
        );
    }

    out.push_str("\n## Forbidden Symbol Changes\n\n");
    let _ = writeln!(
        out,
        "- **Added:** {} | **Removed:** {} | **Candidate Total Offending:** {}",
        diff.added_forbidden_symbols.len(),
        diff.removed_forbidden_symbols.len(),
        diff.candidate_offending_symbol_count
    );
    for sym in &diff.added_forbidden_symbols {
        let _ = writeln!(out, "  - `+ {sym}`");
    }
    for sym in &diff.removed_forbidden_symbols {
        let _ = writeln!(out, "  - `- {sym}`");
    }
    out
}

/// Evaluates [`McuBudgetDiffCaps`] fail-closed against an [`McuBudgetDiffReport`].
pub fn evaluate_mcu_budget_diff_caps(
    diff: &McuBudgetDiffReport,
    caps: McuBudgetDiffCaps,
) -> Result<McuBudgetDiffVerifyReport, String> {
    if diff.format != MCU_BUDGET_DIFF_FORMAT || diff.version != MCU_BUDGET_DIFF_VERSION {
        return Err(format!(
            "diff report has format `{}` version {}, expected `{MCU_BUDGET_DIFF_FORMAT}` version {MCU_BUDGET_DIFF_VERSION}",
            diff.format, diff.version
        ));
    }

    let mut violations = Vec::new();
    if !diff.candidate_passed {
        violations.push("candidate mcu-ota-bundle itself failed budget/hygiene checks".into());
    }
    if caps.max_flash_growth_bytes >= 0
        && diff.flash_total.delta_bytes > caps.max_flash_growth_bytes
    {
        violations.push(format!(
            "total Flash grew by {} B, exceeding max_flash_growth_bytes ({} B)",
            fmt_signed(diff.flash_total.delta_bytes),
            caps.max_flash_growth_bytes
        ));
    }
    if caps.max_sram_growth_bytes >= 0 && diff.sram.delta_bytes > caps.max_sram_growth_bytes {
        violations.push(format!(
            "static SRAM grew by {} B, exceeding max_sram_growth_bytes ({} B)",
            fmt_signed(diff.sram.delta_bytes),
            caps.max_sram_growth_bytes
        ));
    }
    if caps.max_psram_growth_bytes >= 0 && diff.psram.delta_bytes > caps.max_psram_growth_bytes {
        violations.push(format!(
            "static PSRAM grew by {} B, exceeding max_psram_growth_bytes ({} B)",
            fmt_signed(diff.psram.delta_bytes),
            caps.max_psram_growth_bytes
        ));
    }
    if caps.forbid_new_bad_symbols && !diff.added_forbidden_symbols.is_empty() {
        violations.push(format!(
            "introduced {} newly forbidden ELF symbol(s): {}",
            diff.added_forbidden_symbols.len(),
            diff.added_forbidden_symbols.join(", ")
        ));
    }

    if !violations.is_empty() {
        return Err(format!(
            "mcu-budget-diff regression gate failed: {}",
            violations.join("; ")
        ));
    }

    Ok(McuBudgetDiffVerifyReport {
        format: MCU_BUDGET_DIFF_VERIFY_FORMAT.into(),
        version: MCU_BUDGET_DIFF_VERIFY_VERSION,
        verified: true,
        baseline_profile: diff.baseline_profile.clone(),
        candidate_profile: diff.candidate_profile.clone(),
        flash_total_delta_bytes: diff.flash_total.delta_bytes,
        flash_app_delta_bytes: diff.flash_app.delta_bytes,
        flash_web_delta_bytes: diff.flash_web.delta_bytes,
        sram_delta_bytes: diff.sram.delta_bytes,
        psram_delta_bytes: diff.psram.delta_bytes,
        added_forbidden_symbol_count: diff.added_forbidden_symbols.len(),
        removed_forbidden_symbol_count: diff.removed_forbidden_symbols.len(),
        max_flash_growth_bytes: caps.max_flash_growth_bytes,
        max_sram_growth_bytes: caps.max_sram_growth_bytes,
        max_psram_growth_bytes: caps.max_psram_growth_bytes,
        forbid_new_bad_symbols: caps.forbid_new_bad_symbols,
    })
}

/// Pure-Rust zero-external-tool MCU budget & symbol-hygiene regression differ
/// comparing `baseline` and `candidate` `mcu-ota-bundle.json` manifests.
#[node(
    id = "gaia.report.mcu-budget-diff",
    inputs(store, baseline, candidate),
    outputs(report, summary)
)]
pub fn report_mcu_budget_diff(
    store: &str,
    baseline: Artifact,
    candidate: Artifact,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(DIFF_NAME))?;
    let fail = |msg: String| StepError::body(DIFF_NAME, msg);
    let base_obj = baseline
        .object
        .object_ref()
        .ok_or_else(|| fail("`baseline` artifact is not in the store".into()))?;
    let cand_obj = candidate
        .object
        .object_ref()
        .ok_or_else(|| fail("`candidate` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(DIFF_NAME, RECIPE_VERSION)
        .input("baseline", base_obj.digest)
        .input("candidate", cand_obj.digest)
        .finish();

    let made = Step::new(&store, cx, DIFF_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let base_raw =
                std::fs::read(resolve_artifact_file(&store.path(&base_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading baseline mcu-ota-bundle.json: {e}")))?;
            let cand_raw =
                std::fs::read(resolve_artifact_file(&store.path(&cand_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading candidate mcu-ota-bundle.json: {e}")))?;
            let base_man: McuOtaBundleManifest = serde_json::from_slice(&base_raw)
                .map_err(|e| fail(format!("parsing baseline mcu-ota-bundle.json: {e}")))?;
            let cand_man: McuOtaBundleManifest = serde_json::from_slice(&cand_raw)
                .map_err(|e| fail(format!("parsing candidate mcu-ota-bundle.json: {e}")))?;

            let diff = diff_mcu_image_packs(&base_man, &cand_man).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&diff)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_mcu_budget_diff_markdown(&diff);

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

/// Fail-closed regression gate node enforcing signed Flash/SRAM/PSRAM growth
/// ceilings and forbidding newly introduced forbidden ELF symbols on a
/// `gaia.report.mcu-budget-diff` report.
#[node(
    id = "gaia.check.mcu-budget-diff",
    inputs(
        store,
        diff_report,
        max_flash_growth_bytes,
        max_sram_growth_bytes,
        max_psram_growth_bytes,
        forbid_new_bad_symbols
    ),
    outputs(report)
)]
pub fn check_mcu_budget_diff(
    store: &str,
    diff_report: Artifact,
    max_flash_growth_bytes: i64,
    max_sram_growth_bytes: i64,
    max_psram_growth_bytes: i64,
    forbid_new_bad_symbols: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let diff_obj = diff_report
        .object
        .object_ref()
        .ok_or_else(|| fail("`diff_report` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config("max_flash_growth_bytes", max_flash_growth_bytes.to_string())
        .config("max_sram_growth_bytes", max_sram_growth_bytes.to_string())
        .config("max_psram_growth_bytes", max_psram_growth_bytes.to_string())
        .config("forbid_new_bad_symbols", forbid_new_bad_symbols.to_string())
        .input("diff_report", diff_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw = std::fs::read(resolve_artifact_file(&store.path(&diff_obj)).map_err(fail)?)
                .map_err(|e| fail(format!("reading mcu-budget-diff.json: {e}")))?;
            let diff: McuBudgetDiffReport = serde_json::from_slice(&raw)
                .map_err(|e| fail(format!("parsing mcu-budget-diff.json: {e}")))?;
            let caps = McuBudgetDiffCaps {
                max_flash_growth_bytes,
                max_sram_growth_bytes,
                max_psram_growth_bytes,
                forbid_new_bad_symbols,
            };
            let report = evaluate_mcu_budget_diff_caps(&diff, caps).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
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
    use crate::mcu_image_pack::{
        McuElfArtifactSummary, McuSymbolHygieneSummary, McuWebAssetMode, McuWebBundleSummary,
    };

    fn sample_manifest(
        app_flash: u64,
        web_flash: u64,
        sram: u64,
        psram: u64,
        offending: Vec<String>,
        passed: bool,
    ) -> McuOtaBundleManifest {
        let total = app_flash + web_flash;
        let mk_hr = |used: u64, budget: u64| BudgetHeadroom {
            budget_bytes: Some(budget),
            used_bytes: used,
            headroom_bytes: Some(budget as i64 - used as i64),
            used_pct_x10: Some(((used * 1000) / budget.max(1)) as u32),
            headroom_pct_x10: Some(((budget.saturating_sub(used) * 1000) / budget.max(1)) as u32),
            passed: used <= budget,
        };
        McuOtaBundleManifest {
            format: MCU_OTA_BUNDLE_FORMAT.into(),
            version: MCU_OTA_BUNDLE_VERSION,
            profile: "flash-4m-core".into(),
            web_mode: McuWebAssetMode::Paired,
            passed,
            bundle_sha256: "11".repeat(32),
            bundle_crc32c: "12345678".into(),
            elf: McuElfArtifactSummary {
                file: "firmware.elf".into(),
                sha256: "22".repeat(32),
                crc32c: "22334455".into(),
                file_bytes: app_flash + 1024,
                arch: "RISC-V".into(),
                class: "elf32".into(),
                endian: "le".into(),
                isa: None,
                float_abi: None,
                text_bytes: app_flash - 4096,
                rodata_bytes: 3072,
                data_bytes: 1024,
                bss_bytes: sram.saturating_sub(1024),
                flash_bytes: app_flash,
                sram_bytes: sram,
                psram_bytes: psram,
            },
            web_bundle: McuWebBundleSummary {
                assets_file: "assets.bin".into(),
                manifest_file: "web-bundle.json".into(),
                index_rs_file: "web_bundle_index.rs".into(),
                asset_count: 27,
                total_bytes: web_flash,
                prefer_gzip: true,
                gzip_asset_count: 27,
                immutable_asset_count: 22,
                skipped_duplicate_count: 54,
                spa_fallback: Some("/index.html".into()),
                assets_sha256: "33".repeat(32),
                assets_crc32c: "87654321".into(),
            },
            flash_total: mk_hr(total, 2_097_152),
            flash_app: mk_hr(app_flash, 1_572_864),
            flash_web: mk_hr(web_flash, 655_360),
            sram: mk_hr(sram, 327_680),
            psram: mk_hr(psram, 8_388_608),
            symbol_hygiene: McuSymbolHygieneSummary {
                profiles: vec!["no-soft-f64".into(), "no-u64-div".into()],
                passed: offending.is_empty(),
                total_symbols_scanned: 120,
                offending_count: offending.len(),
                offending_bytes: (offending.len() as u64) * 96,
                offending_symbols: offending,
            },
            violations: Vec::new(),
        }
    }

    #[test]
    fn diffs_mcu_budgets_reproduces_and_fails_closed_on_growth_or_new_bad_symbols() {
        let work = tempfile::tempdir().expect("tempdir");
        let base = sample_manifest(
            400_000,
            580_000,
            64_000,
            1_048_576,
            vec!["__udivdi3 [no-u64-div] (96 B)".into()],
            true,
        );
        let cand_ok = sample_manifest(
            402_048,
            577_156,
            65_024,
            1_048_576,
            Vec::new(), // resolved __udivdi3!
            true,
        );
        let base_p = work.path().join("base.json");
        let cand_p = work.path().join("cand.json");
        std::fs::write(&base_p, serde_json::to_vec_pretty(&base).expect("json")).expect("w base");
        std::fs::write(&cand_p, serde_json::to_vec_pretty(&cand_ok).expect("json"))
            .expect("w cand");

        let sa_path = work.path().join("store-a");
        let sb_path = work.path().join("store-b");
        let store_a = Store::open(&sa_path).expect("store a");
        let store_b = Store::open(&sb_path).expect("store b");
        let sa = sa_path.display().to_string();
        let sb = sb_path.display().to_string();

        let run = |store: &Store, sp: &str| {
            let ba = Artifact {
                kind: ArtifactKind::parse("manifest"),
                object: store.put_file(&base_p).expect("put base").into(),
            };
            let ca = Artifact {
                kind: ArtifactKind::parse("manifest"),
                object: store.put_file(&cand_p).expect("put cand").into(),
            };
            let (rep, md) = report_mcu_budget_diff(sp, ba, ca, &Ctx::new()).expect("diff");
            let ver = check_mcu_budget_diff(sp, rep.clone(), 4096, 2048, 0, true, &Ctx::new())
                .expect("verify");
            (rep, md, ver)
        };

        let (ra, mda, va) = run(&store_a, &sa);
        let (rb, mdb, vb) = run(&store_b, &sb);
        assert_eq!(ra.object, rb.object);
        assert_eq!(mda.object, mdb.object);
        assert_eq!(va.object, vb.object);

        let diff: McuBudgetDiffReport = serde_json::from_slice(
            &std::fs::read(ra.object.path_in(&store_a).expect("ra")).expect("read ra"),
        )
        .expect("parse diff");
        assert_eq!(diff.flash_app.delta_bytes, 2048);
        assert_eq!(diff.flash_web.delta_bytes, -2844);
        assert_eq!(diff.flash_total.delta_bytes, -796);
        assert_eq!(diff.sram.delta_bytes, 1024);
        assert_eq!(diff.psram.delta_bytes, 0);
        assert!(diff.added_forbidden_symbols.is_empty());
        assert_eq!(
            diff.removed_forbidden_symbols,
            vec!["__udivdi3 [no-u64-div] (96 B)".to_string()]
        );

        let ver: McuBudgetDiffVerifyReport = serde_json::from_slice(
            &std::fs::read(va.object.path_in(&store_a).expect("va")).expect("read va"),
        )
        .expect("parse ver");
        assert!(ver.verified);
        assert_eq!(ver.flash_total_delta_bytes, -796);
        assert_eq!(ver.removed_forbidden_symbol_count, 1);

        // Fail-closed 1: Flash growth > max_flash_growth_bytes
        let cand_flash = sample_manifest(420_000, 580_000, 64_000, 1_048_576, Vec::new(), true);
        let d_flash = diff_mcu_image_packs(&base, &cand_flash).expect("diff flash");
        let err_f = evaluate_mcu_budget_diff_caps(
            &d_flash,
            McuBudgetDiffCaps {
                max_flash_growth_bytes: 8192,
                max_sram_growth_bytes: 4096,
                max_psram_growth_bytes: 0,
                forbid_new_bad_symbols: true,
            },
        )
        .expect_err("flash growth over cap must fail");
        assert!(err_f.contains("total Flash grew by +20000 B"), "{err_f}");

        // Fail-closed 2: SRAM growth > max_sram_growth_bytes
        let cand_sram = sample_manifest(400_000, 580_000, 72_000, 1_048_576, Vec::new(), true);
        let d_sram = diff_mcu_image_packs(&base, &cand_sram).expect("diff sram");
        let err_s = evaluate_mcu_budget_diff_caps(
            &d_sram,
            McuBudgetDiffCaps {
                max_flash_growth_bytes: 4096,
                max_sram_growth_bytes: 2048,
                max_psram_growth_bytes: 0,
                forbid_new_bad_symbols: true,
            },
        )
        .expect_err("sram growth over cap must fail");
        assert!(err_s.contains("static SRAM grew by +8000 B"), "{err_s}");

        // Fail-closed 3: PSRAM growth > max_psram_growth_bytes
        let cand_psram = sample_manifest(400_000, 580_000, 64_000, 1_100_000, Vec::new(), true);
        let d_psram = diff_mcu_image_packs(&base, &cand_psram).expect("diff psram");
        let err_p = evaluate_mcu_budget_diff_caps(
            &d_psram,
            McuBudgetDiffCaps {
                max_flash_growth_bytes: 4096,
                max_sram_growth_bytes: 2048,
                max_psram_growth_bytes: 0,
                forbid_new_bad_symbols: true,
            },
        )
        .expect_err("psram growth over cap must fail");
        assert!(err_p.contains("static PSRAM grew by +51424 B"), "{err_p}");

        // Fail-closed 4: Newly introduced forbidden ELF symbol fails when forbid_new_bad_symbols=true
        let cand_sym = sample_manifest(
            400_000,
            580_000,
            64_000,
            1_048_576,
            vec!["__adddf3 [no-soft-f64] (128 B)".into()],
            true,
        );
        let d_sym = diff_mcu_image_packs(&base, &cand_sym).expect("diff sym");
        let err_sym = evaluate_mcu_budget_diff_caps(
            &d_sym,
            McuBudgetDiffCaps {
                max_flash_growth_bytes: 4096,
                max_sram_growth_bytes: 2048,
                max_psram_growth_bytes: 0,
                forbid_new_bad_symbols: true,
            },
        )
        .expect_err("new forbidden symbol must fail");
        assert!(err_sym.contains("newly forbidden ELF symbol"), "{err_sym}");
        assert!(err_sym.contains("__adddf3"), "{err_sym}");
    }
}
