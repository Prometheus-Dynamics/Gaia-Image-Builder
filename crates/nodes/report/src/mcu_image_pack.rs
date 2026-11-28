//! `gaia.firmware.mcu-image-pack` & `gaia.check.mcu-image-pack`: pure-Rust,
//! zero-external-tool, zero-unsafe MCU firmware + static web-bundle packer,
//! budget/headroom evaluator, ELF symbol-hygiene gate, and fail-closed offline
//! verifier (schemas `gaia.mcu-ota-bundle` v1 / `gaia.mcu-image-pack-verify` v1).
//!
//! Layout of the emitted `bundle` `Tree` (`mcu-image-pack/`):
//! - `firmware.elf` (`0o644`, exact input MCU ELF binary)
//! - `assets.bin` (`0o644`, flat concatenated web assets from `gaia.firmware.web-bundle`)
//! - `web-bundle.json` (`0o644`, verified `gaia.web-bundle` v1 manifest)
//! - `web_bundle_index.rs` (`0o644`, verified zero-alloc `no_std` Rust const index)
//! - `mcu-ota-bundle.json` (`0o644`, deterministic `gaia.mcu-ota-bundle` v1 manifest
//!   with SHA-256, CRC-32C, exact Flash/SRAM/PSRAM bytes used, headroom bytes &
//!   tenths-of-percent, and symbol hygiene summary)
//! - `mcu-ota-bundle.md` (`0o644`, deterministic Markdown headroom & hygiene summary)
//!
//! Reproduces byte-for-byte across fresh stores under `PATH=""` and fails closed
//! on budget overruns, forbidden ELF symbols (`no-soft-f64`, `no-u64-div`, etc.),
//! corrupt web bundles, or any single-bit tamper in the emitted bundle.

use crate::flash_manifest::crc32c;
use crate::web_bundle::{WebBundleManifest, verify_web_bundle_bytes, verify_web_bundle_dir};
use daedalus::prelude::*;
use gaia_size::elf::{SectionCategory, analyze as analyze_elf, machine_name};
use gaia_size::symbol_audit::{
    SymbolAuditRules, audit_elf_symbols_bytes, parse_symbol_audit_profiles,
};
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const MAKE_NAME: &str = "gaia.firmware.mcu-image-pack";
const CHECK_NAME: &str = "gaia.check.mcu-image-pack";
const RECIPE_VERSION: u32 = 1;

const BUNDLE_DIR: &str = "mcu-image-pack";
const ELF_FILE: &str = "firmware.elf";
const ASSETS_FILE: &str = "assets.bin";
const WEB_MANIFEST_FILE: &str = "web-bundle.json";
const WEB_INDEX_RS_FILE: &str = "web_bundle_index.rs";
const MANIFEST_FILE: &str = "mcu-ota-bundle.json";
const SUMMARY_FILE: &str = "mcu-ota-bundle.md";
const VERIFY_FILE: &str = "mcu-image-pack-verify.json";

/// Schema identifier of [`McuOtaBundleManifest`].
pub const MCU_OTA_BUNDLE_FORMAT: &str = "gaia.mcu-ota-bundle";
/// Schema version of [`McuOtaBundleManifest`].
pub const MCU_OTA_BUNDLE_VERSION: u32 = 1;

/// Schema identifier of [`McuImagePackVerifyReport`].
pub const MCU_IMAGE_PACK_VERIFY_FORMAT: &str = "gaia.mcu-image-pack-verify";
/// Schema version of [`McuImagePackVerifyReport`].
pub const MCU_IMAGE_PACK_VERIFY_VERSION: u32 = 1;

/// How the static web UI bundle is stored relative to the MCU firmware ELF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McuWebAssetMode {
    /// Web assets live in a dedicated flash partition paired with the firmware app
    /// (`total_flash_used = elf.flash_bytes + web_bundle.total_bytes`).
    Paired,
    /// Web assets are already compiled into the ELF's `.rodata` via `include_bytes!`
    /// (`total_flash_used = elf.flash_bytes`, avoiding double-counting).
    Embedded,
}

impl McuWebAssetMode {
    /// Parses `"paired"` (or empty) / `"embedded"` case-insensitively.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "paired" => Ok(Self::Paired),
            "embedded" => Ok(Self::Embedded),
            other => Err(format!(
                "unsupported web_mode `{other}` (expected `paired` or `embedded`)"
            )),
        }
    }

    /// Lowercase canonical label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Paired => "paired",
            Self::Embedded => "embedded",
        }
    }
}

/// Configuration options for [`evaluate_mcu_image_pack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McuImagePackOptions {
    /// Caller-defined memory/partition profile label (e.g. `"compact-4m"`, `"full-16m"`).
    pub profile: String,
    /// Whether `assets.bin` is paired alongside or embedded inside the ELF.
    pub web_mode: McuWebAssetMode,
    /// Total combined Flash budget in bytes (`0` disables cap).
    pub total_flash_budget_bytes: u64,
    /// Firmware app partition Flash budget in bytes (`0` disables cap).
    pub app_flash_budget_bytes: u64,
    /// Web asset Flash budget in bytes (`0` disables cap).
    pub web_flash_budget_bytes: u64,
    /// Internal SRAM budget (`.data` + `.bss` outside PSRAM) in bytes (`0` disables cap).
    pub sram_budget_bytes: u64,
    /// External PSRAM budget (`.psram*` / `.ext_ram*` / `.spiram*` / `.external_ram*`).
    /// When `0`, any non-zero PSRAM section fails closed (enforces PSRAM-free MCU builds).
    pub psram_budget_bytes: u64,
    /// Built-in symbol-audit hygiene profiles (e.g. `["no-soft-f64", "no-u64-div"]`).
    pub symbol_profiles: Vec<String>,
    /// When `true`, any budget or symbol hygiene violation fails closed.
    pub fail_on_violation: bool,
}

impl Default for McuImagePackOptions {
    fn default() -> Self {
        Self {
            profile: "default".into(),
            web_mode: McuWebAssetMode::Paired,
            total_flash_budget_bytes: 0,
            app_flash_budget_bytes: 0,
            web_flash_budget_bytes: 0,
            sram_budget_bytes: 0,
            psram_budget_bytes: 0,
            symbol_profiles: Vec::new(),
            fail_on_violation: true,
        }
    }
}

/// Exact integer budget usage and headroom report for one memory resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetHeadroom {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_bytes: Option<u64>,
    pub used_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headroom_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_pct_x10: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headroom_pct_x10: Option<u32>,
    pub passed: bool,
}

/// Summarized MCU firmware ELF metrics inside [`McuOtaBundleManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuElfArtifactSummary {
    pub file: String,
    pub sha256: String,
    pub crc32c: String,
    pub file_bytes: u64,
    pub arch: String,
    pub class: String,
    pub endian: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isa: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub float_abi: Option<String>,
    pub text_bytes: u64,
    pub rodata_bytes: u64,
    pub data_bytes: u64,
    pub bss_bytes: u64,
    pub flash_bytes: u64,
    pub sram_bytes: u64,
    pub psram_bytes: u64,
}

/// Summarized paired/embedded static web-bundle metrics inside [`McuOtaBundleManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuWebBundleSummary {
    pub assets_file: String,
    pub manifest_file: String,
    pub index_rs_file: String,
    pub asset_count: usize,
    pub total_bytes: u64,
    pub prefer_gzip: bool,
    pub gzip_asset_count: usize,
    pub immutable_asset_count: usize,
    pub skipped_duplicate_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spa_fallback: Option<String>,
    pub assets_sha256: String,
    pub assets_crc32c: String,
}

/// Summarized ELF symbol hygiene results inside [`McuOtaBundleManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuSymbolHygieneSummary {
    pub profiles: Vec<String>,
    pub passed: bool,
    pub total_symbols_scanned: usize,
    pub offending_count: usize,
    pub offending_bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offending_symbols: Vec<String>,
}

/// Deterministic MCU firmware + web-bundle OTA manifest (`mcu-ota-bundle.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuOtaBundleManifest {
    pub format: String,
    pub version: u32,
    pub profile: String,
    pub web_mode: McuWebAssetMode,
    pub passed: bool,
    pub bundle_sha256: String,
    pub bundle_crc32c: String,
    pub elf: McuElfArtifactSummary,
    pub web_bundle: McuWebBundleSummary,
    pub flash_total: BudgetHeadroom,
    pub flash_app: BudgetHeadroom,
    pub flash_web: BudgetHeadroom,
    pub sram: BudgetHeadroom,
    pub psram: BudgetHeadroom,
    pub symbol_hygiene: McuSymbolHygieneSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`mcu-image-pack-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuImagePackVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub profile: String,
    pub web_mode: McuWebAssetMode,
    pub bundle_sha256: String,
    pub bundle_crc32c: String,
    pub elf_sha256: String,
    pub elf_crc32c: String,
    pub web_assets_sha256: String,
    pub web_assets_crc32c: String,
    pub flash_used_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_budget_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_headroom_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_headroom_pct_x10: Option<u32>,
    pub sram_used_bytes: u64,
    pub psram_used_bytes: u64,
    pub symbol_hygiene_passed: bool,
    pub web_bundle_verified: bool,
    pub summary_md_verified: bool,
}

fn fmt_crc32c(v: u32) -> String {
    format!("{v:08x}")
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn mkdir_0755(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| format!("mkdir {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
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
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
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
                walk(&p, out)?;
            } else if m.is_file() {
                out.push(p);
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

fn is_psram_section(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(".psram")
        || lower.starts_with(".ext_ram")
        || lower.starts_with(".spiram")
        || lower.starts_with(".external_ram")
}

fn compute_bundle_digests(elf_bytes: &[u8], assets_bytes: &[u8]) -> (String, String) {
    let mut framed = Vec::with_capacity(16 + elf_bytes.len() + assets_bytes.len());
    framed.extend_from_slice(&(elf_bytes.len() as u64).to_le_bytes());
    framed.extend_from_slice(elf_bytes);
    framed.extend_from_slice(&(assets_bytes.len() as u64).to_le_bytes());
    framed.extend_from_slice(assets_bytes);
    let sha = Digest::of_bytes(&framed).hex();
    let crc = fmt_crc32c(crc32c(&framed));
    (sha, crc)
}

fn compute_headroom(used_bytes: u64, budget_bytes: u64, zero_means_forbid: bool) -> BudgetHeadroom {
    if budget_bytes == 0 {
        if zero_means_forbid {
            let passed = used_bytes == 0;
            let headroom_bytes = if used_bytes == 0 {
                0i64
            } else {
                -(i64::try_from(used_bytes).unwrap_or(i64::MAX))
            };
            return BudgetHeadroom {
                budget_bytes: Some(0),
                used_bytes,
                headroom_bytes: Some(headroom_bytes),
                used_pct_x10: Some(if used_bytes == 0 { 0 } else { 1000 }),
                headroom_pct_x10: Some(if used_bytes == 0 { 1000 } else { 0 }),
                passed,
            };
        }
        return BudgetHeadroom {
            budget_bytes: None,
            used_bytes,
            headroom_bytes: None,
            used_pct_x10: None,
            headroom_pct_x10: None,
            passed: true,
        };
    }

    let passed = used_bytes <= budget_bytes;
    let headroom_i128 = i128::from(budget_bytes) - i128::from(used_bytes);
    let headroom_bytes = i64::try_from(headroom_i128).unwrap_or(if headroom_i128 < 0 {
        i64::MIN
    } else {
        i64::MAX
    });
    let used_pct_x10 = u32::try_from(
        (u128::from(used_bytes) * 1000 + u128::from(budget_bytes) / 2) / u128::from(budget_bytes),
    )
    .unwrap_or(u32::MAX);
    let headroom_pct_x10 = if passed {
        let free = budget_bytes - used_bytes;
        u32::try_from(
            (u128::from(free) * 1000 + u128::from(budget_bytes) / 2) / u128::from(budget_bytes),
        )
        .unwrap_or(0)
    } else {
        0
    };

    BudgetHeadroom {
        budget_bytes: Some(budget_bytes),
        used_bytes,
        headroom_bytes: Some(headroom_bytes),
        used_pct_x10: Some(used_pct_x10),
        headroom_pct_x10: Some(headroom_pct_x10),
        passed,
    }
}

fn fmt_pct_x10(v: u32) -> String {
    format!("{}.{}%", v / 10, v % 10)
}

/// Renders a deterministic, host-path-free Markdown summary (`mcu-ota-bundle.md`)
/// from a [`McuOtaBundleManifest`].
pub fn render_mcu_ota_bundle_markdown(manifest: &McuOtaBundleManifest) -> String {
    let mut out = String::with_capacity(1536);
    let status = if manifest.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(out, "# MCU Image Pack (`{}`)", manifest.profile);
    let _ = writeln!(
        out,
        "\n- **Status:** `{status}` | **Web Mode:** `{}` | **Arch:** `{}` ({}/{})",
        manifest.web_mode.as_str(),
        manifest.elf.arch,
        manifest.elf.class,
        manifest.elf.endian
    );
    let _ = writeln!(
        out,
        "- **Bundle SHA-256:** `{}` | **CRC-32C:** `{}`",
        manifest.bundle_sha256, manifest.bundle_crc32c
    );
    let _ = writeln!(
        out,
        "- **ELF (`{}`):** {} B file | `.text` {} B | `.rodata` {} B | `.data` {} B | `.bss` {} B | SHA-256 `{}` | CRC-32C `{}`",
        manifest.elf.file,
        manifest.elf.file_bytes,
        manifest.elf.text_bytes,
        manifest.elf.rodata_bytes,
        manifest.elf.data_bytes,
        manifest.elf.bss_bytes,
        manifest.elf.sha256,
        manifest.elf.crc32c
    );
    let _ = writeln!(
        out,
        "- **Web Bundle (`{}`):** {} routes, {} B (gzip: {}, immutable: {}, skipped: {}, spa_fallback: `{}`) | SHA-256 `{}` | CRC-32C `{}`",
        manifest.web_bundle.assets_file,
        manifest.web_bundle.asset_count,
        manifest.web_bundle.total_bytes,
        manifest.web_bundle.gzip_asset_count,
        manifest.web_bundle.immutable_asset_count,
        manifest.web_bundle.skipped_duplicate_count,
        manifest
            .web_bundle
            .spa_fallback
            .as_deref()
            .unwrap_or("none"),
        manifest.web_bundle.assets_sha256,
        manifest.web_bundle.assets_crc32c
    );

    out.push_str("\n## Memory & Partition Headroom\n\n");
    out.push_str(
        "| Region | Used (B) | Budget (B) | Headroom (B) | Used % | Headroom % | Status |\n",
    );
    out.push_str("| --- | ---: | ---: | ---: | ---: | ---: | --- |\n");
    for (label, m) in [
        ("Flash (Total)", &manifest.flash_total),
        ("Flash (App)", &manifest.flash_app),
        ("Flash (Web)", &manifest.flash_web),
        ("SRAM (Static)", &manifest.sram),
        ("PSRAM (Static)", &manifest.psram),
    ] {
        let budget = m
            .budget_bytes
            .map(|b| b.to_string())
            .unwrap_or_else(|| "-".into());
        let headroom = m
            .headroom_bytes
            .map(|h| h.to_string())
            .unwrap_or_else(|| "-".into());
        let used_pct = m
            .used_pct_x10
            .map(fmt_pct_x10)
            .unwrap_or_else(|| "-".into());
        let free_pct = m
            .headroom_pct_x10
            .map(fmt_pct_x10)
            .unwrap_or_else(|| "-".into());
        let st = if m.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| {label} | {} | {budget} | {headroom} | {used_pct} | {free_pct} | `{st}` |",
            m.used_bytes
        );
    }

    out.push_str("\n## Symbol Hygiene\n\n");
    let profiles = if manifest.symbol_hygiene.profiles.is_empty() {
        "(none)".to_string()
    } else {
        manifest.symbol_hygiene.profiles.join(", ")
    };
    let _ = writeln!(
        out,
        "- **Profiles:** `{profiles}` | **Scanned:** {} symbols | **Offending:** {} ({} B) | **Status:** `{}`",
        manifest.symbol_hygiene.total_symbols_scanned,
        manifest.symbol_hygiene.offending_count,
        manifest.symbol_hygiene.offending_bytes,
        if manifest.symbol_hygiene.passed {
            "PASS"
        } else {
            "FAIL"
        }
    );
    if !manifest.symbol_hygiene.offending_symbols.is_empty() {
        for sym in &manifest.symbol_hygiene.offending_symbols {
            let _ = writeln!(out, "  - `{sym}`");
        }
    }

    if !manifest.violations.is_empty() {
        out.push_str("\n## Violations\n\n");
        for v in &manifest.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

/// Evaluates an MCU firmware ELF and a verified `web-bundle/` directory against
/// explicit Flash/SRAM/PSRAM partition budgets and ELF symbol-hygiene profiles.
pub fn evaluate_mcu_image_pack(
    elf_bytes: &[u8],
    web_bundle_dir: &Path,
    opts: &McuImagePackOptions,
) -> Result<(McuOtaBundleManifest, String), String> {
    // 1. Fail-closed verification of the input web-bundle directory.
    let _web_verify = verify_web_bundle_dir(web_bundle_dir, 0)?;
    let web_manifest: WebBundleManifest = serde_json::from_slice(
        &std::fs::read(web_bundle_dir.join(WEB_MANIFEST_FILE))
            .map_err(|e| format!("reading `{WEB_MANIFEST_FILE}`: {e}"))?,
    )
    .map_err(|e| format!("parsing `{WEB_MANIFEST_FILE}`: {e}"))?;
    let assets_bytes = std::fs::read(web_bundle_dir.join(ASSETS_FILE))
        .map_err(|e| format!("reading `{ASSETS_FILE}`: {e}"))?;
    evaluate_mcu_image_pack_verified(elf_bytes, &web_manifest, &assets_bytes, opts)
}

fn evaluate_mcu_image_pack_verified(
    elf_bytes: &[u8],
    web_manifest: &WebBundleManifest,
    assets_bytes: &[u8],
    opts: &McuImagePackOptions,
) -> Result<(McuOtaBundleManifest, String), String> {
    let profile = opts.profile.trim();
    if profile.is_empty() {
        return Err("`profile` must not be empty".into());
    }

    // 2. Pure-Rust ELF section & memory analysis.
    let elf_sha256 = Digest::of_bytes(elf_bytes).hex();
    let elf_crc32c = fmt_crc32c(crc32c(elf_bytes));
    let elf_report = analyze_elf(ELF_FILE, &elf_sha256, elf_bytes, 0)?;

    let mut sram_bytes = 0u64;
    let mut psram_bytes = 0u64;
    for sec in &elf_report.sections {
        if matches!(sec.category, SectionCategory::Data | SectionCategory::Bss) {
            if is_psram_section(&sec.name) {
                psram_bytes = psram_bytes.saturating_add(sec.size);
            } else {
                sram_bytes = sram_bytes.saturating_add(sec.size);
            }
        }
    }

    // 3. Symbol hygiene audit (no-soft-f64, no-u64-div, etc.).
    let mut sorted_profiles = opts.symbol_profiles.clone();
    sorted_profiles.sort();
    sorted_profiles.dedup();

    let symbol_hygiene = if sorted_profiles.is_empty() {
        McuSymbolHygieneSummary {
            profiles: Vec::new(),
            passed: true,
            total_symbols_scanned: 0,
            offending_count: 0,
            offending_bytes: 0,
            offending_symbols: Vec::new(),
        }
    } else {
        let audit = audit_elf_symbols_bytes(
            elf_bytes,
            &SymbolAuditRules {
                profiles: sorted_profiles.clone(),
                forbidden_prefixes: Vec::new(),
                forbidden_exact: Vec::new(),
                allowlist: Vec::new(),
            },
        )?;
        let mut offending_symbols: Vec<String> = audit
            .offending
            .iter()
            .map(|f| format!("{} [{}] ({} B)", f.name, f.rule, f.size_bytes))
            .collect();
        offending_symbols.sort();
        McuSymbolHygieneSummary {
            profiles: audit.profiles,
            passed: audit.passed,
            total_symbols_scanned: audit.total_symbols_scanned,
            offending_count: audit.offending_count,
            offending_bytes: audit.offending_bytes,
            offending_symbols,
        }
    };

    // 4. Combined Flash accounting & budget headroom evaluation.
    let mut violations = Vec::new();
    let total_flash_used = match opts.web_mode {
        McuWebAssetMode::Paired => elf_report
            .flash_bytes
            .saturating_add(web_manifest.total_bytes),
        McuWebAssetMode::Embedded => {
            if elf_report.flash_bytes < web_manifest.total_bytes {
                violations.push(format!(
                    "web_mode=`embedded` but ELF flash_bytes ({} B) is smaller than web bundle ({} B)",
                    elf_report.flash_bytes, web_manifest.total_bytes
                ));
            }
            elf_report.flash_bytes
        }
    };

    let flash_total = compute_headroom(total_flash_used, opts.total_flash_budget_bytes, false);
    let flash_app = compute_headroom(elf_report.flash_bytes, opts.app_flash_budget_bytes, false);
    let flash_web = compute_headroom(web_manifest.total_bytes, opts.web_flash_budget_bytes, false);
    let sram = compute_headroom(sram_bytes, opts.sram_budget_bytes, false);
    let psram = compute_headroom(psram_bytes, opts.psram_budget_bytes, true);

    if !flash_total.passed {
        let b = flash_total.budget_bytes.unwrap_or(0);
        violations.push(format!(
            "total flash used {} B exceeds total_flash_budget_bytes {} B by {} B",
            flash_total.used_bytes,
            b,
            flash_total.used_bytes.saturating_sub(b)
        ));
    }
    if !flash_app.passed {
        let b = flash_app.budget_bytes.unwrap_or(0);
        violations.push(format!(
            "app flash used {} B exceeds app_flash_budget_bytes {} B by {} B",
            flash_app.used_bytes,
            b,
            flash_app.used_bytes.saturating_sub(b)
        ));
    }
    if !flash_web.passed {
        let b = flash_web.budget_bytes.unwrap_or(0);
        violations.push(format!(
            "web bundle flash used {} B exceeds web_flash_budget_bytes {} B by {} B",
            flash_web.used_bytes,
            b,
            flash_web.used_bytes.saturating_sub(b)
        ));
    }
    if !sram.passed {
        let b = sram.budget_bytes.unwrap_or(0);
        violations.push(format!(
            "static SRAM used {} B exceeds sram_budget_bytes {} B by {} B",
            sram.used_bytes,
            b,
            sram.used_bytes.saturating_sub(b)
        ));
    }
    if !psram.passed {
        let b = psram.budget_bytes.unwrap_or(0);
        violations.push(format!(
            "static PSRAM used {} B exceeds psram_budget_bytes {} B by {} B",
            psram.used_bytes,
            b,
            psram.used_bytes.saturating_sub(b)
        ));
    }
    if !symbol_hygiene.passed {
        violations.push(format!(
            "ELF symbol hygiene failed ({} offending symbol(s), {} B): {}",
            symbol_hygiene.offending_count,
            symbol_hygiene.offending_bytes,
            symbol_hygiene.offending_symbols.join(", ")
        ));
    }

    let passed = violations.is_empty();
    let (bundle_sha256, bundle_crc32c) = compute_bundle_digests(elf_bytes, assets_bytes);

    let manifest = McuOtaBundleManifest {
        format: MCU_OTA_BUNDLE_FORMAT.into(),
        version: MCU_OTA_BUNDLE_VERSION,
        profile: profile.to_string(),
        web_mode: opts.web_mode,
        passed,
        bundle_sha256,
        bundle_crc32c,
        elf: McuElfArtifactSummary {
            file: ELF_FILE.into(),
            sha256: elf_sha256,
            crc32c: elf_crc32c,
            file_bytes: elf_report.elf_bytes,
            arch: machine_name(elf_report.machine).into(),
            class: elf_report.class,
            endian: elf_report.endian,
            isa: elf_report.isa,
            float_abi: elf_report.float_abi,
            text_bytes: elf_report.text_bytes,
            rodata_bytes: elf_report.rodata_bytes,
            data_bytes: elf_report.data_bytes,
            bss_bytes: elf_report.bss_bytes,
            flash_bytes: elf_report.flash_bytes,
            sram_bytes,
            psram_bytes,
        },
        web_bundle: McuWebBundleSummary {
            assets_file: web_manifest.assets_file.clone(),
            manifest_file: WEB_MANIFEST_FILE.into(),
            index_rs_file: web_manifest.index_rs_file.clone(),
            asset_count: web_manifest.asset_count,
            total_bytes: web_manifest.total_bytes,
            prefer_gzip: web_manifest.prefer_gzip,
            gzip_asset_count: web_manifest.gzip_asset_count,
            immutable_asset_count: web_manifest.immutable_asset_count,
            skipped_duplicate_count: web_manifest.skipped_duplicate_count,
            spa_fallback: web_manifest.spa_fallback.clone(),
            assets_sha256: web_manifest.assets_sha256.clone(),
            assets_crc32c: web_manifest.assets_crc32c.clone(),
        },
        flash_total,
        flash_app,
        flash_web,
        sram,
        psram,
        symbol_hygiene,
        violations,
    };

    let summary_md = render_mcu_ota_bundle_markdown(&manifest);
    Ok((manifest, summary_md))
}

/// Fail-closed offline verifier for a produced `mcu-image-pack/` bundle directory.
pub fn verify_mcu_image_pack_dir(
    bundle_dir: &Path,
    max_total_flash_bytes: u64,
    max_sram_bytes: u64,
    max_psram_bytes: Option<u64>,
    required_symbol_profiles: &str,
) -> Result<McuImagePackVerifyReport, String> {
    if !bundle_dir.is_dir() {
        return Err("mcu-image-pack root is not a directory".into());
    }

    let mut entries: Vec<_> = std::fs::read_dir(bundle_dir)
        .map_err(|e| format!("reading mcu-image-pack directory: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating mcu-image-pack directory: {e}"))?;
    entries.sort_by_key(|e| e.file_name());

    let mut found = BTreeSet::new();
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("non-UTF-8 filename in mcu-image-pack tree".into());
        };
        let meta = std::fs::symlink_metadata(entry.path())
            .map_err(|e| format!("stat `{name_str}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "symlink `{name_str}` is forbidden in mcu-image-pack tree"
            ));
        }
        if !meta.is_file() {
            return Err(format!(
                "non-regular file `{name_str}` is forbidden in mcu-image-pack tree"
            ));
        }
        found.insert(name_str.to_string());
    }

    let allowed: BTreeSet<String> = [
        ELF_FILE,
        ASSETS_FILE,
        WEB_MANIFEST_FILE,
        WEB_INDEX_RS_FILE,
        MANIFEST_FILE,
        SUMMARY_FILE,
    ]
    .into_iter()
    .map(String::from)
    .collect();
    if found != allowed {
        return Err(format!(
            "mcu-image-pack tree must contain exact files {:?}, found {:?}",
            allowed, found
        ));
    }

    let manifest_bytes = std::fs::read(bundle_dir.join(MANIFEST_FILE))
        .map_err(|e| format!("reading `{MANIFEST_FILE}`: {e}"))?;
    let disk_manifest: McuOtaBundleManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("parsing `{MANIFEST_FILE}`: {e}"))?;
    if disk_manifest.format != MCU_OTA_BUNDLE_FORMAT
        || disk_manifest.version != MCU_OTA_BUNDLE_VERSION
    {
        return Err(format!(
            "`{MANIFEST_FILE}` has format `{}` version {}, expected `{MCU_OTA_BUNDLE_FORMAT}` version {MCU_OTA_BUNDLE_VERSION}",
            disk_manifest.format, disk_manifest.version
        ));
    }

    // Pure in-memory fail-closed verification of the bundled web-bundle files.
    let web_man_bytes = std::fs::read(bundle_dir.join(WEB_MANIFEST_FILE))
        .map_err(|e| format!("reading `{WEB_MANIFEST_FILE}`: {e}"))?;
    let assets_bytes = std::fs::read(bundle_dir.join(ASSETS_FILE))
        .map_err(|e| format!("reading `{ASSETS_FILE}`: {e}"))?;
    let web_index_rs = std::fs::read_to_string(bundle_dir.join(WEB_INDEX_RS_FILE))
        .map_err(|e| format!("reading `{WEB_INDEX_RS_FILE}`: {e}"))?;
    let (web_manifest, _web_ver) =
        verify_web_bundle_bytes(&web_man_bytes, &assets_bytes, &web_index_rs, 0)?;

    let elf_bytes = std::fs::read(bundle_dir.join(ELF_FILE))
        .map_err(|e| format!("reading `{ELF_FILE}`: {e}"))?;

    // Recompute the full manifest from disk inputs using the recorded budgets & profiles,
    // and assert exact equality with `mcu-ota-bundle.json` and `mcu-ota-bundle.md`.
    let recompute_opts = McuImagePackOptions {
        profile: disk_manifest.profile.clone(),
        web_mode: disk_manifest.web_mode,
        total_flash_budget_bytes: disk_manifest.flash_total.budget_bytes.unwrap_or(0),
        app_flash_budget_bytes: disk_manifest.flash_app.budget_bytes.unwrap_or(0),
        web_flash_budget_bytes: disk_manifest.flash_web.budget_bytes.unwrap_or(0),
        sram_budget_bytes: disk_manifest.sram.budget_bytes.unwrap_or(0),
        psram_budget_bytes: disk_manifest.psram.budget_bytes.unwrap_or(0),
        symbol_profiles: disk_manifest.symbol_hygiene.profiles.clone(),
        fail_on_violation: false,
    };
    let (expected_manifest, expected_md) = evaluate_mcu_image_pack_verified(
        &elf_bytes,
        &web_manifest,
        &assets_bytes,
        &recompute_opts,
    )?;

    if disk_manifest != expected_manifest {
        return Err(format!(
            "`{MANIFEST_FILE}` does not match recomputed ELF/web-bundle digests, budgets, or symbol hygiene"
        ));
    }

    let disk_md = std::fs::read_to_string(bundle_dir.join(SUMMARY_FILE))
        .map_err(|e| format!("reading `{SUMMARY_FILE}`: {e}"))?;
    if disk_md != expected_md {
        return Err(format!(
            "`{SUMMARY_FILE}` does not match canonical generated summary for `{MANIFEST_FILE}`"
        ));
    }

    if !expected_manifest.passed {
        return Err(format!(
            "mcu-image-pack `{}` failed policy checks: {}",
            expected_manifest.profile,
            expected_manifest.violations.join("; ")
        ));
    }

    // Enforce optional stricter verifier-side policy caps and required symbol profiles.
    if max_total_flash_bytes > 0 && expected_manifest.flash_total.used_bytes > max_total_flash_bytes
    {
        return Err(format!(
            "mcu-image-pack total flash {} B exceeds verifier max_total_flash_bytes ({max_total_flash_bytes} B)",
            expected_manifest.flash_total.used_bytes
        ));
    }
    if max_sram_bytes > 0 && expected_manifest.sram.used_bytes > max_sram_bytes {
        return Err(format!(
            "mcu-image-pack static SRAM {} B exceeds verifier max_sram_bytes ({max_sram_bytes} B)",
            expected_manifest.sram.used_bytes
        ));
    }
    if let Some(psram_cap) = max_psram_bytes
        && expected_manifest.psram.used_bytes > psram_cap
    {
        return Err(format!(
            "mcu-image-pack static PSRAM {} B exceeds verifier max_psram_bytes ({psram_cap} B)",
            expected_manifest.psram.used_bytes
        ));
    }
    let req_profiles = parse_symbol_audit_profiles(required_symbol_profiles)?;
    if !req_profiles.is_empty() {
        let audit = audit_elf_symbols_bytes(
            &elf_bytes,
            &SymbolAuditRules {
                profiles: req_profiles,
                forbidden_prefixes: Vec::new(),
                forbidden_exact: Vec::new(),
                allowlist: Vec::new(),
            },
        )?;
        if !audit.passed {
            let names: Vec<String> = audit
                .offending
                .iter()
                .map(|f| format!("{} [{}]", f.name, f.rule))
                .collect();
            return Err(format!(
                "mcu-image-pack ELF failed verifier symbol hygiene ({} offending): {}",
                audit.offending_count,
                names.join(", ")
            ));
        }
    }

    Ok(McuImagePackVerifyReport {
        format: MCU_IMAGE_PACK_VERIFY_FORMAT.into(),
        version: MCU_IMAGE_PACK_VERIFY_VERSION,
        verified: true,
        profile: expected_manifest.profile,
        web_mode: expected_manifest.web_mode,
        bundle_sha256: expected_manifest.bundle_sha256,
        bundle_crc32c: expected_manifest.bundle_crc32c,
        elf_sha256: expected_manifest.elf.sha256,
        elf_crc32c: expected_manifest.elf.crc32c,
        web_assets_sha256: expected_manifest.web_bundle.assets_sha256,
        web_assets_crc32c: expected_manifest.web_bundle.assets_crc32c,
        flash_used_bytes: expected_manifest.flash_total.used_bytes,
        flash_budget_bytes: expected_manifest.flash_total.budget_bytes,
        flash_headroom_bytes: expected_manifest.flash_total.headroom_bytes,
        flash_headroom_pct_x10: expected_manifest.flash_total.headroom_pct_x10,
        sram_used_bytes: expected_manifest.sram.used_bytes,
        psram_used_bytes: expected_manifest.psram.used_bytes,
        symbol_hygiene_passed: expected_manifest.symbol_hygiene.passed,
        web_bundle_verified: true,
        summary_md_verified: true,
    })
}

/// Pure-Rust zero-external-tool MCU firmware ELF + static web-bundle packer,
/// Flash/SRAM/PSRAM budget evaluator, and ELF symbol-hygiene gate.
#[node(
    id = "gaia.firmware.mcu-image-pack",
    inputs(
        store,
        profile,
        elf,
        web_bundle,
        web_mode,
        total_flash_budget_bytes,
        app_flash_budget_bytes,
        web_flash_budget_bytes,
        sram_budget_bytes,
        psram_budget_bytes,
        symbol_profiles,
        fail_on_violation
    ),
    outputs(bundle, manifest, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_mcu_image_pack(
    store: &str,
    profile: &str,
    elf: Artifact,
    web_bundle: Tree,
    web_mode: &str,
    total_flash_budget_bytes: u64,
    app_flash_budget_bytes: u64,
    web_flash_budget_bytes: u64,
    sram_budget_bytes: u64,
    psram_budget_bytes: u64,
    symbol_profiles: &str,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Tree, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);
    let elf_obj = elf
        .object
        .object_ref()
        .ok_or_else(|| fail("`elf` artifact is not in the store".into()))?;
    let web_obj = web_bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`web_bundle` tree is not in the store".into()))?;
    let parsed_mode = McuWebAssetMode::parse(web_mode).map_err(fail)?;
    let parsed_profiles = parse_symbol_audit_profiles(symbol_profiles).map_err(fail)?;
    let clean_profile = profile.trim();
    if clean_profile.is_empty() {
        return Err(fail("`profile` must not be empty".into()));
    }

    let key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("profile", clean_profile)
        .config("web_mode", parsed_mode.as_str())
        .config(
            "total_flash_budget_bytes",
            total_flash_budget_bytes.to_string(),
        )
        .config("app_flash_budget_bytes", app_flash_budget_bytes.to_string())
        .config("web_flash_budget_bytes", web_flash_budget_bytes.to_string())
        .config("sram_budget_bytes", sram_budget_bytes.to_string())
        .config("psram_budget_bytes", psram_budget_bytes.to_string())
        .config("symbol_profiles", parsed_profiles.join(","))
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("elf", elf_obj.digest)
        .input("web_bundle", web_obj.digest)
        .finish();

    let made = Step::new(&store, cx, MAKE_NAME, key).look_up_or_make(
        &[
            ("bundle", Path::new(BUNDLE_DIR)),
            ("manifest", Path::new(MANIFEST_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let elf_path = resolve_artifact_file(&store.path(&elf_obj)).map_err(fail)?;
            let elf_bytes =
                std::fs::read(&elf_path).map_err(|e| fail(format!("reading input ELF: {e}")))?;
            let web_dir = store.path(&web_obj);

            let opts = McuImagePackOptions {
                profile: clean_profile.to_string(),
                web_mode: parsed_mode,
                total_flash_budget_bytes,
                app_flash_budget_bytes,
                web_flash_budget_bytes,
                sram_budget_bytes,
                psram_budget_bytes,
                symbol_profiles: parsed_profiles.clone(),
                fail_on_violation,
            };

            let (manifest, summary_md) =
                evaluate_mcu_image_pack(&elf_bytes, &web_dir, &opts).map_err(fail)?;
            if fail_on_violation && !manifest.passed {
                return Err(fail(format!(
                    "mcu-image-pack `{}` failed: {}",
                    manifest.profile,
                    manifest.violations.join("; ")
                )));
            }

            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;

            let root = work.dir().join(BUNDLE_DIR);
            mkdir_0755(&root).map_err(fail)?;
            write_file_0644(&root.join(ELF_FILE), &elf_bytes).map_err(fail)?;
            for f in [ASSETS_FILE, WEB_MANIFEST_FILE, WEB_INDEX_RS_FILE] {
                let bytes = std::fs::read(web_dir.join(f))
                    .map_err(|e| fail(format!("reading web-bundle `{f}`: {e}")))?;
                write_file_0644(&root.join(f), &bytes).map_err(fail)?;
            }
            write_file_0644(&root.join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&root.join(SUMMARY_FILE), summary_md.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), summary_md.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Tree {
            object: made.outputs["bundle"].into(),
            entries: Vec::new(),
        },
        Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: made.outputs["manifest"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("markdown"),
            object: made.outputs["summary"].into(),
        },
    ))
}

/// Fail-closed offline verifier node for a `gaia.firmware.mcu-image-pack` `Tree`,
/// re-verifying the ELF, paired/embedded web bundle, Flash/SRAM/PSRAM headroom,
/// ELF symbol hygiene, digests, and Markdown summary.
#[node(
    id = "gaia.check.mcu-image-pack",
    inputs(
        store,
        bundle,
        max_total_flash_bytes,
        max_sram_bytes,
        max_psram_bytes,
        required_symbol_profiles
    ),
    outputs(report)
)]
pub fn check_mcu_image_pack(
    store: &str,
    bundle: Tree,
    max_total_flash_bytes: u64,
    max_sram_bytes: u64,
    max_psram_bytes: i64,
    required_symbol_profiles: &str,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let bun_obj = bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`bundle` tree is not in the store".into()))?;
    let parsed_profiles = parse_symbol_audit_profiles(required_symbol_profiles).map_err(fail)?;
    let psram_opt = if max_psram_bytes < 0 {
        None
    } else {
        Some(max_psram_bytes as u64)
    };

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config("max_total_flash_bytes", max_total_flash_bytes.to_string())
        .config("max_sram_bytes", max_sram_bytes.to_string())
        .config("max_psram_bytes", max_psram_bytes.to_string())
        .config("required_symbol_profiles", parsed_profiles.join(","))
        .input("bundle", bun_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let report = verify_mcu_image_pack_dir(
                &store.path(&bun_obj),
                max_total_flash_bytes,
                max_sram_bytes,
                psram_opt,
                &parsed_profiles.join(","),
            )
            .map_err(fail)?;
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
    use crate::web_bundle::firmware_web_bundle;

    struct TestSec<'a> {
        name: &'a str,
        sh_type: u32,
        flags: u64,
        addr: u32,
        size: u32,
    }

    struct TestSym<'a> {
        name: &'a str,
        sec_idx: u16,
        size: u32,
    }

    /// Builds a minimal valid little-endian ELF32 RISC-V binary with arbitrary
    /// alloc sections and `.symtab` / `.strtab` entries for pure-Rust tests.
    fn build_synthetic_elf32(secs: &[TestSec<'_>], syms: &[TestSym<'_>]) -> Vec<u8> {
        // Section indices:
        // 0: SHT_NULL
        // 1..=secs.len(): user sections
        // secs.len()+1: .shstrtab
        // secs.len()+2: .strtab
        // secs.len()+3: .symtab
        let shstrtab_idx = (secs.len() + 1) as u16;
        let strtab_idx = (secs.len() + 2) as u16;
        let total_shnum = (secs.len() + 4) as u16;

        let mut shstrtab = vec![0u8];
        let mut sec_name_offs = Vec::with_capacity(secs.len());
        for s in secs {
            sec_name_offs.push(shstrtab.len() as u32);
            shstrtab.extend_from_slice(s.name.as_bytes());
            shstrtab.push(0);
        }
        let shstrtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".shstrtab\0");
        let strtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".strtab\0");
        let symtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".symtab\0");

        let mut strtab = vec![0u8];
        let mut symtab = vec![0u8; 16]; // STN_UNDEF
        for sym in syms {
            let name_off = strtab.len() as u32;
            strtab.extend_from_slice(sym.name.as_bytes());
            strtab.push(0);
            let mut ent = [0u8; 16];
            ent[0..4].copy_from_slice(&name_off.to_le_bytes());
            ent[4..8].copy_from_slice(&0x4200_0000u32.to_le_bytes()); // st_value
            ent[8..12].copy_from_slice(&sym.size.to_le_bytes());
            ent[12] = (1 << 4) | 2; // STB_GLOBAL | STT_FUNC
            ent[13] = 0;
            ent[14..16].copy_from_slice(&sym.sec_idx.to_le_bytes());
            symtab.extend_from_slice(&ent);
        }

        let mut out = vec![0u8; 52]; // ELF32 header placeholder
        // Section payload offsets (only for non-NOBITS sections; NOBITS keep file offset 52).
        let mut sec_file_offs = Vec::with_capacity(secs.len());
        for s in secs {
            if s.sh_type == 8 {
                sec_file_offs.push(52u32);
            } else {
                // Keep synthetic ELF compact: for large test sections, store zeroed payload
                // in file only up to section size (here sizes are modest or realistic).
                let off = out.len() as u32;
                sec_file_offs.push(off);
                out.resize(out.len() + s.size as usize, 0x13);
            }
        }
        let shstrtab_off = out.len() as u32;
        out.extend_from_slice(&shstrtab);
        let strtab_off = out.len() as u32;
        out.extend_from_slice(&strtab);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let symtab_off = out.len() as u32;
        out.extend_from_slice(&symtab);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }

        let shoff = out.len() as u32;
        // Write 40-byte Elf32_Shdr entries
        let push_shdr = |buf: &mut Vec<u8>,
                         name: u32,
                         kind: u32,
                         flags: u32,
                         addr: u32,
                         offset: u32,
                         size: u32,
                         link: u32,
                         entsize: u32| {
            buf.extend_from_slice(&name.to_le_bytes());
            buf.extend_from_slice(&kind.to_le_bytes());
            buf.extend_from_slice(&flags.to_le_bytes());
            buf.extend_from_slice(&addr.to_le_bytes());
            buf.extend_from_slice(&offset.to_le_bytes());
            buf.extend_from_slice(&size.to_le_bytes());
            buf.extend_from_slice(&link.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes()); // sh_info
            buf.extend_from_slice(&4u32.to_le_bytes()); // sh_addralign
            buf.extend_from_slice(&entsize.to_le_bytes());
        };

        // 0: SHT_NULL
        push_shdr(&mut out, 0, 0, 0, 0, 0, 0, 0, 0);
        for (i, s) in secs.iter().enumerate() {
            push_shdr(
                &mut out,
                sec_name_offs[i],
                s.sh_type,
                s.flags as u32,
                s.addr,
                sec_file_offs[i],
                s.size,
                0,
                0,
            );
        }
        // .shstrtab
        push_shdr(
            &mut out,
            shstrtab_name_off,
            3,
            0,
            0,
            shstrtab_off,
            shstrtab.len() as u32,
            0,
            0,
        );
        // .strtab
        push_shdr(
            &mut out,
            strtab_name_off,
            3,
            0,
            0,
            strtab_off,
            strtab.len() as u32,
            0,
            0,
        );
        // .symtab
        push_shdr(
            &mut out,
            symtab_name_off,
            2,
            0,
            0,
            symtab_off,
            symtab.len() as u32,
            u32::from(strtab_idx),
            16,
        );

        // Fill ELF32 header
        out[0..4].copy_from_slice(b"\x7fELF");
        out[4] = 1; // ELFCLASS32
        out[5] = 1; // ELFDATA2LSB
        out[6] = 1; // EV_CURRENT
        out[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        out[18..20].copy_from_slice(&243u16.to_le_bytes()); // EM_RISCV
        out[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
        out[32..36].copy_from_slice(&shoff.to_le_bytes());
        out[40..42].copy_from_slice(&52u16.to_le_bytes()); // e_ehsize
        out[46..48].copy_from_slice(&40u16.to_le_bytes()); // e_shentsize
        out[48..50].copy_from_slice(&total_shnum.to_le_bytes());
        out[50..52].copy_from_slice(&shstrtab_idx.to_le_bytes());
        out
    }

    fn minimal_gz(payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03];
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn packs_verifies_paired_and_embedded_profiles_reproduces_and_fails_closed() {
        let work = tempfile::tempdir().expect("tempdir");
        let ui_dir = work.path().join("ui");
        std::fs::create_dir_all(ui_dir.join("_app/immutable/entry")).expect("mkdir");
        std::fs::write(ui_dir.join("index.html"), "<!doctype html><html></html>").expect("w html");
        std::fs::write(ui_dir.join("index.html.gz"), minimal_gz(b"index-payload"))
            .expect("w html.gz");
        std::fs::write(
            ui_dir.join("_app/immutable/entry/app.js"),
            "export const x = 1;\n",
        )
        .expect("w js");
        std::fs::write(
            ui_dir.join("_app/immutable/entry/app.js.gz"),
            minimal_gz(&vec![b'J'; 2048]),
        )
        .expect("w js.gz");

        // Clean ELF32 RISC-V: .text=16384, .rodata=8192, .data=512, .bss=4096 (no PSRAM, clean symbols).
        let clean_elf = build_synthetic_elf32(
            &[
                TestSec {
                    name: ".text",
                    sh_type: 1,
                    flags: 0x6,
                    addr: 0x4200_0000,
                    size: 16384,
                },
                TestSec {
                    name: ".rodata",
                    sh_type: 1,
                    flags: 0x2,
                    addr: 0x3c00_0000,
                    size: 8192,
                },
                TestSec {
                    name: ".data",
                    sh_type: 1,
                    flags: 0x3,
                    addr: 0x3fc8_0000,
                    size: 512,
                },
                TestSec {
                    name: ".bss",
                    sh_type: 8,
                    flags: 0x3,
                    addr: 0x3fc8_0200,
                    size: 4096,
                },
            ],
            &[TestSym {
                name: "main_loop",
                sec_idx: 1,
                size: 256,
            }],
        );
        let elf_path = work.path().join("firmware.elf");
        std::fs::write(&elf_path, &clean_elf).expect("w elf");

        let sa_path = work.path().join("store-a");
        let sb_path = work.path().join("store-b");
        let store_a = Store::open(&sa_path).expect("store a");
        let store_b = Store::open(&sb_path).expect("store b");
        let sa = sa_path.display().to_string();
        let sb = sb_path.display().to_string();

        let run_paired = |store: &Store, sp: &str| {
            let ui_tree = Tree {
                object: store.put_tree(&ui_dir).expect("put ui").into(),
                entries: Vec::new(),
            };
            let (web_bun, _, _, _) =
                firmware_web_bundle(sp, ui_tree, None, 65536, true, "", &Ctx::new())
                    .expect("web bundle");
            let elf_art = Artifact {
                kind: ArtifactKind::parse("elf"),
                object: store.put_file(&elf_path).expect("put elf").into(),
            };
            let (pack_tree, man_art, md_art) = firmware_mcu_image_pack(
                sp,
                "compact-4m",
                elf_art,
                web_bun,
                "paired",
                65536,
                49152,
                16384,
                16384,
                0,
                "no-soft-f64,no-u64-div",
                true,
                &Ctx::new(),
            )
            .expect("pack paired");
            let ver_art = check_mcu_image_pack(
                sp,
                pack_tree.clone(),
                65536,
                16384,
                0,
                "no-soft-f64,no-u64-div",
                &Ctx::new(),
            )
            .expect("verify paired");
            (pack_tree, man_art, md_art, ver_art)
        };

        let (pa, ma, sda, va) = run_paired(&store_a, &sa);
        let (pb, mb, sdb, vb) = run_paired(&store_b, &sb);
        assert_eq!(pa.object, pb.object);
        assert_eq!(ma.object, mb.object);
        assert_eq!(sda.object, sdb.object);
        assert_eq!(va.object, vb.object);

        let man: McuOtaBundleManifest = serde_json::from_slice(
            &std::fs::read(ma.object.path_in(&store_a).expect("ma")).expect("read ma"),
        )
        .expect("parse ma");
        assert_eq!(man.format, MCU_OTA_BUNDLE_FORMAT);
        assert_eq!(man.version, MCU_OTA_BUNDLE_VERSION);
        assert!(man.passed);
        assert_eq!(man.profile, "compact-4m");
        assert_eq!(man.web_mode, McuWebAssetMode::Paired);
        // ELF flash = 16384 + 8192 + 512 = 25088; web = (10+13) + (10+2048) = 2081; total = 27169
        assert_eq!(man.elf.flash_bytes, 25088);
        assert_eq!(man.web_bundle.total_bytes, 2081);
        assert_eq!(man.flash_total.used_bytes, 27169);
        assert_eq!(man.flash_total.headroom_bytes, Some(65536 - 27169));
        assert_eq!(man.sram.used_bytes, 4608);
        assert_eq!(man.psram.used_bytes, 0);
        assert!(man.psram.passed);
        assert!(man.symbol_hygiene.passed);

        let ver: McuImagePackVerifyReport = serde_json::from_slice(
            &std::fs::read(va.object.path_in(&store_a).expect("va")).expect("read va"),
        )
        .expect("parse va");
        assert_eq!(ver.format, MCU_IMAGE_PACK_VERIFY_FORMAT);
        assert!(ver.verified);
        assert_eq!(ver.flash_used_bytes, 27169);
        assert_eq!(ver.flash_headroom_bytes, Some(65536 - 27169));

        // Embedded mode with PSRAM section: does NOT double-count web_bundle bytes.
        let psram_elf = build_synthetic_elf32(
            &[
                TestSec {
                    name: ".text",
                    sh_type: 1,
                    flags: 0x6,
                    addr: 0x4200_0000,
                    size: 16384,
                },
                TestSec {
                    name: ".rodata",
                    sh_type: 1,
                    flags: 0x2,
                    addr: 0x3c00_0000,
                    size: 16384,
                },
                TestSec {
                    name: ".bss",
                    sh_type: 8,
                    flags: 0x3,
                    addr: 0x3fc8_0000,
                    size: 2048,
                },
                TestSec {
                    name: ".psram.bss",
                    sh_type: 8,
                    flags: 0x3,
                    addr: 0x4800_0000,
                    size: 65536,
                },
            ],
            &[],
        );
        let web_dir_a = {
            let ui_tree = Tree {
                object: store_a.put_tree(&ui_dir).expect("put ui").into(),
                entries: Vec::new(),
            };
            let (wb, _, _, _) =
                firmware_web_bundle(&sa, ui_tree, None, 65536, true, "", &Ctx::new())
                    .expect("web bundle");
            wb.object.path_in(&store_a).expect("wb dir")
        };
        let (emb_man, _) = evaluate_mcu_image_pack(
            &psram_elf,
            &web_dir_a,
            &McuImagePackOptions {
                profile: "full-16m".into(),
                web_mode: McuWebAssetMode::Embedded,
                total_flash_budget_bytes: 65536,
                app_flash_budget_bytes: 65536,
                web_flash_budget_bytes: 8192,
                sram_budget_bytes: 16384,
                psram_budget_bytes: 131072,
                symbol_profiles: vec!["no-soft-f64".into(), "no-u64-div".into()],
                fail_on_violation: true,
            },
        )
        .expect("embedded eval");
        assert!(emb_man.passed);
        assert_eq!(emb_man.flash_total.used_bytes, 32768); // NOT 32768 + 2081
        assert_eq!(emb_man.sram.used_bytes, 2048);
        assert_eq!(emb_man.psram.used_bytes, 65536);

        // Non-zero PSRAM on a psram_budget_bytes = 0 profile fails closed.
        let (psram_fail, _) = evaluate_mcu_image_pack(
            &psram_elf,
            &web_dir_a,
            &McuImagePackOptions {
                profile: "no-psram-4m".into(),
                web_mode: McuWebAssetMode::Embedded,
                total_flash_budget_bytes: 65536,
                app_flash_budget_bytes: 65536,
                web_flash_budget_bytes: 8192,
                sram_budget_bytes: 16384,
                psram_budget_bytes: 0,
                symbol_profiles: Vec::new(),
                fail_on_violation: false,
            },
        )
        .expect("psram fail eval");
        assert!(!psram_fail.passed);
        assert!(!psram_fail.psram.passed);
        assert!(
            psram_fail
                .violations
                .iter()
                .any(|v| v.contains("psram_budget_bytes 0 B")),
            "{:?}",
            psram_fail.violations
        );

        // Forbidden soft-f64 and u64-div symbols fail closed.
        let bad_sym_elf = build_synthetic_elf32(
            &[TestSec {
                name: ".text",
                sh_type: 1,
                flags: 0x6,
                addr: 0x4200_0000,
                size: 4096,
            }],
            &[
                TestSym {
                    name: "__adddf3",
                    sec_idx: 1,
                    size: 120,
                },
                TestSym {
                    name: "__udivdi3",
                    sec_idx: 1,
                    size: 96,
                },
            ],
        );
        let (sym_fail, _) = evaluate_mcu_image_pack(
            &bad_sym_elf,
            &web_dir_a,
            &McuImagePackOptions {
                profile: "strict-syms".into(),
                web_mode: McuWebAssetMode::Paired,
                total_flash_budget_bytes: 65536,
                app_flash_budget_bytes: 65536,
                web_flash_budget_bytes: 8192,
                sram_budget_bytes: 16384,
                psram_budget_bytes: 0,
                symbol_profiles: vec!["no-soft-f64".into(), "no-u64-div".into()],
                fail_on_violation: false,
            },
        )
        .expect("sym fail eval");
        assert!(!sym_fail.passed);
        assert!(!sym_fail.symbol_hygiene.passed);
        assert_eq!(sym_fail.symbol_hygiene.offending_count, 2);

        // Single-bit tamper in firmware.elf inside packed bundle fails closed in verifier.
        let src_dir = pa.object.path_in(&store_a).expect("pa dir");
        let tam_dir = work.path().join("tampered-elf");
        std::fs::create_dir_all(&tam_dir).expect("mkdir tam");
        for f in [
            ELF_FILE,
            ASSETS_FILE,
            WEB_MANIFEST_FILE,
            WEB_INDEX_RS_FILE,
            MANIFEST_FILE,
            SUMMARY_FILE,
        ] {
            gaia_store::copy_file(src_dir.join(f), tam_dir.join(f)).expect("cp");
        }
        let mut raw_elf = std::fs::read(tam_dir.join(ELF_FILE)).expect("read elf");
        raw_elf[100] ^= 0x01;
        std::fs::write(tam_dir.join(ELF_FILE), raw_elf).expect("w bad elf");
        let err_tam = verify_mcu_image_pack_dir(&tam_dir, 0, 0, None, "")
            .expect_err("tampered ELF must fail verification");
        assert!(
            err_tam.contains("does not match recomputed"),
            "unexpected tamper error: {err_tam}"
        );
    }
}
