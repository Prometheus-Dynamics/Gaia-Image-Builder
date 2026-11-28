//! `gaia.report.mcu-fleet-manifest` & `gaia.check.mcu-fleet-manifest`: pure-Rust,
//! zero-external-tool, zero-unsafe multi-architecture MCU fleet release manifest
//! aggregator and fail-closed offline verifier (schemas
//! `gaia.mcu-fleet-manifest` v1 / `gaia.mcu-fleet-manifest-verify` v1).
//!
//! Aggregates per-target factory/OTA build receipts across >= 1 MCU target
//! architectures (e.g. RISC-V / Xtensa / ARM Cortex-M classes):
//! - `gaia.mcu-ota-bundle` v1 (`gaia.firmware.mcu-image-pack`)
//! - `gaia.flash-image-compose` v1 (`gaia.firmware.flash-image-compose`)
//! - `gaia.ota-sector-diff` v1 (`gaia.firmware.ota-sector-diff`)
//! - `gaia.mcu-calib-gate` v1 (`gaia.report.mcu-calib-gate`)
//! - `gaia.nvs-pack` v1 (`gaia.firmware.nvs-pack`)
//! - `gaia.mcu-latency-gate` v1 (`gaia.report.mcu-latency-gate`)
//!
//! Enforces fail-closed invariants:
//! - Unique `(target_triple, role)` pairs across the fleet.
//! - Valid 64-char lowercase SHA-256 digests and 8-char lowercase `DMCA` CRC-32C
//!   with cross-artifact digest consistency (`flash` app == `ota` target,
//!   `flash` nvs == `nvs` binary when present, `calib` DMCA == `nvs` DMCA).
//! - Consistent schema formats & versions (`v1`).
//! - Hard worst-case `MAX` latency ceilings (`max_frame_us`, `max_det_us`) across
//!   every target and guaranteed floor FPS (`10_000_000 / worst_max_us`).
//! - Strictly rejects any forbidden `min` / `min_*` latency metric keys in any
//!   input or emitted manifest.
//!
//! Emits deterministic, fan-in-order-independent `fleet-manifest.json` and
//! `fleet-manifest.md` with zero host paths and zero timestamps.

use crate::mcu_calib_gate::{MCU_CALIB_GATE_FORMAT, MCU_CALIB_GATE_VERSION};
use crate::mcu_image_pack::{MCU_OTA_BUNDLE_FORMAT, MCU_OTA_BUNDLE_VERSION};
use crate::mcu_latency_gate::{
    MCU_LATENCY_GATE_FORMAT, MCU_LATENCY_GATE_VERSION, reject_forbidden_min_keys,
};
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const REPORT_NAME: &str = "gaia.report.mcu-fleet-manifest";
const CHECK_NAME: &str = "gaia.check.mcu-fleet-manifest";
const RECIPE_VERSION: u32 = 1;

const MANIFEST_FILE: &str = "fleet-manifest.json";
const SUMMARY_FILE: &str = "fleet-manifest.md";
const VERIFY_FILE: &str = "fleet-manifest-verify.json";

const FLASH_IMAGE_COMPOSE_FORMAT: &str = "gaia.flash-image-compose";
const OTA_SECTOR_DIFF_FORMAT: &str = "gaia.ota-sector-diff";
const NVS_PACK_FORMAT: &str = "gaia.nvs-pack";

/// Schema identifier of [`McuFleetManifest`].
pub const MCU_FLEET_MANIFEST_FORMAT: &str = "gaia.mcu-fleet-manifest";
/// Schema version of [`McuFleetManifest`].
pub const MCU_FLEET_MANIFEST_VERSION: u32 = 1;

/// Schema identifier of [`McuFleetManifestVerifyReport`].
pub const MCU_FLEET_MANIFEST_VERIFY_FORMAT: &str = "gaia.mcu-fleet-manifest-verify";
/// Schema version of [`McuFleetManifestVerifyReport`].
pub const MCU_FLEET_MANIFEST_VERIFY_VERSION: u32 = 1;

/// Fleet-wide worst-case latency ceilings enforced across every target.
/// A value of `0` disables that individual ceiling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetLatencyCeilings {
    pub max_frame_us: u64,
    pub max_det_us: u64,
}

/// Validated per-target Flash, SRAM, and PSRAM headroom summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetMemoryHeadroom {
    pub flash_used_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_budget_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_headroom_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_headroom_pct_x10: Option<u32>,
    pub sram_used_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sram_budget_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sram_headroom_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sram_headroom_pct_x10: Option<u32>,
    pub psram_used_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub psram_budget_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub psram_headroom_bytes: Option<i64>,
}

/// Validated per-target cryptographic digests and calibration CRC-32C.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetTargetDigests {
    pub elf_sha256: String,
    pub app_sha256: String,
    pub factory_image_sha256: String,
    pub nvs_sha256: String,
    pub ota_delta_sha256: String,
    pub calib_dmca_sha256: String,
    pub dmca_crc32c: String,
}

/// One validated MCU target entry inside [`McuFleetManifest`], canonically
/// sorted by `(target_triple, role)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetTargetEntry {
    pub target_triple: String,
    pub role: String,
    pub arch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isa: Option<String>,
    pub profile: String,
    pub flash_size_bytes: u64,
    pub factory_image_size_bytes: u64,
    pub ota_delta_size_bytes: u64,
    pub ota_wire_savings_pct_x10: i32,
    pub nvs_size_bytes: usize,
    pub nvs_entry_count: usize,
    pub ab_ota_enabled: bool,
    pub symbol_hygiene_passed: bool,
    pub memory: McuFleetMemoryHeadroom,
    pub digests: McuFleetTargetDigests,
    pub worst_p99_us: u64,
    pub worst_max_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_det_us: Option<u64>,
    pub worst_spike_ratio_x100: u64,
    /// Worst-case guaranteed frame-rate floor in tenths of FPS (`10_000_000 / worst_max_us`).
    pub floor_fps_x10: u64,
    pub pack_passed: bool,
    pub calib_passed: bool,
    pub nvs_passed: bool,
    pub latency_passed: bool,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic cross-architecture MCU fleet release manifest (`fleet-manifest.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetManifest {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub release_version: String,
    pub git_rev: String,
    pub target_count: usize,
    pub architecture_count: usize,
    pub architectures: Vec<String>,
    pub ceilings: McuFleetLatencyCeilings,
    pub fleet_worst_max_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_worst_det_us: Option<u64>,
    /// Lowest guaranteed floor FPS across the fleet in tenths of FPS (`10_000_000 / fleet_worst_max_us`).
    pub fleet_floor_fps_x10: u64,
    pub all_pass: bool,
    pub pass: bool,
    pub verified: bool,
    pub targets: Vec<McuFleetTargetEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`fleet-manifest-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuFleetManifestVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub all_pass: bool,
    pub product: String,
    pub release_version: String,
    pub git_rev: String,
    pub target_count: usize,
    pub architecture_count: usize,
    pub fleet_worst_max_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_worst_det_us: Option<u64>,
    pub fleet_floor_fps_x10: u64,
    pub manifest_sha256: String,
}

/// Raw JSON byte slices for one target supplied to [`assemble_mcu_fleet_manifest`].
#[derive(Debug, Clone, Copy)]
pub struct McuFleetTargetInputs<'a> {
    /// Optional explicit `"target_triple"` or `"target_triple:role"` selector.
    pub target_spec: &'a str,
    pub pack_json: &'a [u8],
    pub flash_json: &'a [u8],
    pub ota_json: &'a [u8],
    pub calib_json: &'a [u8],
    pub nvs_json: &'a [u8],
    pub latency_json: &'a [u8],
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

/// Returns `true` iff `hex` is a 64-character lowercase hexadecimal SHA-256 digest.
pub fn is_valid_sha256_hex(hex: &str) -> bool {
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Returns `true` iff `hex` is an 8-character lowercase hexadecimal CRC-32/CRC-32C string.
pub fn is_valid_crc32_hex(hex: &str) -> bool {
    hex.len() == 8
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_clean_token(field: &str, raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(format!("`{field}` must not be empty"));
    }
    if s.chars().any(|c| c.is_control()) || s.contains('/') || s.contains('\\') || s.contains("..")
    {
        return Err(format!(
            "`{field}` `{s}` contains forbidden control or path characters"
        ));
    }
    Ok(s.to_string())
}

fn parse_target_specs(raw: &str) -> Vec<String> {
    raw.split([',', ';', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn parse_checked_json(
    label: &str,
    bytes: &[u8],
    expected_format: &str,
    expected_ver: u32,
) -> Result<Value, String> {
    let val: Value =
        serde_json::from_slice(bytes).map_err(|e| format!("parsing {label} JSON: {e}"))?;
    reject_forbidden_min_keys(&val, label)?;
    let fmt = val
        .get("format")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{label} missing string `format` field"))?;
    let ver = val
        .get("version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| format!("{label} missing integer `version` field"))?;
    if fmt != expected_format || ver != expected_ver {
        return Err(format!(
            "{label} has format `{fmt}` v{ver}, expected `{expected_format}` v{expected_ver}"
        ));
    }
    Ok(val)
}

fn require_sha256(val: &Value, ptr: &[&str], label: &str) -> Result<String, String> {
    let mut cur = val;
    for key in ptr {
        cur = cur
            .get(*key)
            .ok_or_else(|| format!("{label} missing `{}`", ptr.join(".")))?;
    }
    let s = cur
        .as_str()
        .ok_or_else(|| format!("{label} `{}` must be a string", ptr.join(".")))?;
    if !is_valid_sha256_hex(s) {
        return Err(format!(
            "{label} `{}` `{s}` is not a valid 64-char lowercase SHA-256 hex digest",
            ptr.join(".")
        ));
    }
    Ok(s.to_string())
}

fn require_crc32(val: &Value, key: &str, label: &str) -> Result<String, String> {
    let s = val
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{label} missing string `{key}`"))?;
    if !is_valid_crc32_hex(s) {
        return Err(format!(
            "{label} `{key}` `{s}` is not a valid 8-char lowercase CRC-32 hex value"
        ));
    }
    Ok(s.to_string())
}

fn require_u64(val: &Value, ptr: &[&str], label: &str) -> Result<u64, String> {
    let mut cur = val;
    for key in ptr {
        cur = cur
            .get(*key)
            .ok_or_else(|| format!("{label} missing `{}`", ptr.join(".")))?;
    }
    cur.as_u64()
        .ok_or_else(|| format!("{label} `{}` must be an unsigned integer", ptr.join(".")))
}

fn require_bool(val: &Value, ptr: &[&str], label: &str) -> Result<bool, String> {
    let mut cur = val;
    for key in ptr {
        cur = cur
            .get(*key)
            .ok_or_else(|| format!("{label} missing `{}`", ptr.join(".")))?;
    }
    cur.as_bool()
        .ok_or_else(|| format!("{label} `{}` must be a boolean", ptr.join(".")))
}

fn compute_floor_fps_x10(max_us: u64) -> u64 {
    10_000_000u64.checked_div(max_us).unwrap_or(0)
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

fn fmt_headroom_opt(used: u64, budget: Option<u64>, headroom: Option<i64>) -> String {
    match (budget, headroom) {
        (Some(b), Some(h)) => format!("{used}/{b} B ({h:+} B)"),
        _ => format!("{used} B"),
    }
}

/// Pure-Rust cross-architecture MCU fleet manifest assembler.
///
/// Validates every target's 6 receipts (`mcu-image-pack`, `flash-image-compose`,
/// `ota-sector-diff`, `mcu-calib-gate`, `nvs-pack`, `mcu-latency-gate`), enforces
/// unique `(target_triple, role)` pairs, digest consistency, worst-case `MAX`
/// latency ceilings, and zero forbidden `min` keys, and emits a canonically
/// sorted [`McuFleetManifest`].
pub fn assemble_mcu_fleet_manifest(
    product: &str,
    release_version: &str,
    git_rev: &str,
    targets_in: &[McuFleetTargetInputs<'_>],
    ceilings: McuFleetLatencyCeilings,
    fail_on_violation: bool,
) -> Result<McuFleetManifest, String> {
    let product = validate_clean_token("product", product)?;
    let release_version = validate_clean_token("release_version", release_version)?;
    let git_rev = validate_clean_token("git_rev", git_rev)?;
    if targets_in.is_empty() {
        return Err("at least one MCU target is required to build a fleet manifest".into());
    }

    let mut seen_keys: BTreeSet<(String, String)> = BTreeSet::new();
    let mut assembled = Vec::with_capacity(targets_in.len());

    for (idx, item) in targets_in.iter().enumerate() {
        let pfx = format!("target[{idx}]");
        let pack = parse_checked_json(
            &format!("{pfx}.pack"),
            item.pack_json,
            MCU_OTA_BUNDLE_FORMAT,
            MCU_OTA_BUNDLE_VERSION,
        )?;
        let flash = parse_checked_json(
            &format!("{pfx}.flash"),
            item.flash_json,
            FLASH_IMAGE_COMPOSE_FORMAT,
            1,
        )?;
        let ota = parse_checked_json(
            &format!("{pfx}.ota"),
            item.ota_json,
            OTA_SECTOR_DIFF_FORMAT,
            1,
        )?;
        let calib = parse_checked_json(
            &format!("{pfx}.calib"),
            item.calib_json,
            MCU_CALIB_GATE_FORMAT,
            MCU_CALIB_GATE_VERSION,
        )?;
        let nvs = parse_checked_json(&format!("{pfx}.nvs"), item.nvs_json, NVS_PACK_FORMAT, 1)?;
        let lat = parse_checked_json(
            &format!("{pfx}.latency"),
            item.latency_json,
            MCU_LATENCY_GATE_FORMAT,
            MCU_LATENCY_GATE_VERSION,
        )?;

        let arch = pack
            .get("elf")
            .and_then(|e| e.get("arch"))
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{pfx}.pack missing `elf.arch`"))?
            .trim()
            .to_string();
        if arch.is_empty() {
            return Err(format!("{pfx}.pack `elf.arch` must not be empty"));
        }
        let isa = pack
            .get("elf")
            .and_then(|e| e.get("isa"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let profile = validate_clean_token(
            &format!("{pfx}.pack.profile"),
            pack.get("profile")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{pfx}.pack missing `profile`"))?,
        )?;

        // Resolve (target_triple, role) from target_spec or single-target fallback.
        let spec = item.target_spec.trim();
        let (target_triple, role) = if spec.is_empty() {
            if targets_in.len() > 1 {
                return Err(format!(
                    "{pfx} missing explicit `target_triple[:role]` entry in multi-target fleet"
                ));
            }
            let inferred_triple = isa.clone().unwrap_or_else(|| arch.clone());
            (
                validate_clean_token(&format!("{pfx}.target_triple"), &inferred_triple)?,
                profile.clone(),
            )
        } else if let Some((t, r)) = spec.split_once(':') {
            (
                validate_clean_token(&format!("{pfx}.target_triple"), t)?,
                validate_clean_token(&format!("{pfx}.role"), r)?,
            )
        } else {
            (
                validate_clean_token(&format!("{pfx}.target_triple"), spec)?,
                profile.clone(),
            )
        };

        if !seen_keys.insert((target_triple.clone(), role.clone())) {
            return Err(format!(
                "duplicate MCU fleet target `(target_triple={target_triple}, role={role})` is forbidden"
            ));
        }

        let tlabel = format!("{target_triple}:{role}");

        // Extract and validate all digests.
        let elf_sha256 = require_sha256(&pack, &["elf", "sha256"], &format!("{tlabel}.pack"))?;
        let factory_image_sha256 =
            require_sha256(&flash, &["image_sha256"], &format!("{tlabel}.flash"))?;
        let ota_target_sha256 = require_sha256(&ota, &["target_sha256"], &format!("{tlabel}.ota"))?;
        let ota_delta_sha256 = require_sha256(&ota, &["patch_sha256"], &format!("{tlabel}.ota"))?;
        let calib_dmca_sha256 =
            require_sha256(&calib, &["blob_sha256"], &format!("{tlabel}.calib"))?;
        let dmca_crc32c = require_crc32(&calib, "blob_crc32c", &format!("{tlabel}.calib"))?;
        let nvs_sha256 = require_sha256(&nvs, &["nvs_sha256"], &format!("{tlabel}.nvs"))?;
        let nvs_calib_sha256 =
            require_sha256(&nvs, &["calib_dmca_sha256"], &format!("{tlabel}.nvs"))?;
        let nvs_calib_crc32c = require_crc32(&nvs, "calib_dmca_crc32c", &format!("{tlabel}.nvs"))?;

        // Cross-check calib DMCA <-> nvs DMCA digests & CRC-32C.
        if calib_dmca_sha256 != nvs_calib_sha256 {
            return Err(format!(
                "{tlabel}: calib DMCA SHA-256 `{calib_dmca_sha256}` != nvs DMCA SHA-256 `{nvs_calib_sha256}`"
            ));
        }
        if dmca_crc32c != nvs_calib_crc32c {
            return Err(format!(
                "{tlabel}: calib DMCA CRC-32C `{dmca_crc32c}` != nvs DMCA CRC-32C `{nvs_calib_crc32c}`"
            ));
        }

        // Cross-check app & nvs segments inside flash-image.json if present.
        let segments = flash
            .get("segments")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{tlabel}.flash missing array `segments`"))?;
        let flash_app_sha = segments
            .iter()
            .find(|s| s.get("role").and_then(Value::as_str) == Some("app"))
            .and_then(|s| s.get("sha256"))
            .and_then(Value::as_str);
        if let Some(app_sha) = flash_app_sha {
            if !is_valid_sha256_hex(app_sha) {
                return Err(format!(
                    "{tlabel}.flash app segment sha256 `{app_sha}` is invalid"
                ));
            }
            if app_sha != ota_target_sha256 {
                return Err(format!(
                    "{tlabel}: flash app segment SHA-256 `{app_sha}` != ota target SHA-256 `{ota_target_sha256}`"
                ));
            }
        }
        let flash_nvs_sha = segments
            .iter()
            .find(|s| s.get("label").and_then(Value::as_str) == Some("nvs"))
            .and_then(|s| s.get("sha256"))
            .and_then(Value::as_str);
        if let Some(seg_nvs_sha) = flash_nvs_sha {
            if !is_valid_sha256_hex(seg_nvs_sha) {
                return Err(format!(
                    "{tlabel}.flash nvs segment sha256 `{seg_nvs_sha}` is invalid"
                ));
            }
            if seg_nvs_sha != nvs_sha256 {
                return Err(format!(
                    "{tlabel}: flash nvs segment SHA-256 `{seg_nvs_sha}` != nvs-pack SHA-256 `{nvs_sha256}`"
                ));
            }
        }
        let app_sha256 = flash_app_sha
            .map(String::from)
            .unwrap_or_else(|| ota_target_sha256.clone());

        // Memory headroom from pack manifest.
        let ft = pack
            .get("flash_total")
            .ok_or_else(|| format!("{tlabel}.pack missing `flash_total`"))?;
        let sr = pack
            .get("sram")
            .ok_or_else(|| format!("{tlabel}.pack missing `sram`"))?;
        let ps = pack
            .get("psram")
            .ok_or_else(|| format!("{tlabel}.pack missing `psram`"))?;

        let memory = McuFleetMemoryHeadroom {
            flash_used_bytes: require_u64(
                ft,
                &["used_bytes"],
                &format!("{tlabel}.pack.flash_total"),
            )?,
            flash_budget_bytes: ft.get("budget_bytes").and_then(Value::as_u64),
            flash_headroom_bytes: ft.get("headroom_bytes").and_then(Value::as_i64),
            flash_headroom_pct_x10: ft
                .get("headroom_pct_x10")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok()),
            sram_used_bytes: require_u64(sr, &["used_bytes"], &format!("{tlabel}.pack.sram"))?,
            sram_budget_bytes: sr.get("budget_bytes").and_then(Value::as_u64),
            sram_headroom_bytes: sr.get("headroom_bytes").and_then(Value::as_i64),
            sram_headroom_pct_x10: sr
                .get("headroom_pct_x10")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok()),
            psram_used_bytes: require_u64(ps, &["used_bytes"], &format!("{tlabel}.pack.psram"))?,
            psram_budget_bytes: ps.get("budget_bytes").and_then(Value::as_u64),
            psram_headroom_bytes: ps.get("headroom_bytes").and_then(Value::as_i64),
        };

        let flash_size_bytes =
            require_u64(&flash, &["flash_size_bytes"], &format!("{tlabel}.flash"))?;
        let factory_image_size_bytes =
            require_u64(&flash, &["image_size_bytes"], &format!("{tlabel}.flash"))?;
        let ab_ota_enabled = require_bool(&flash, &["ab_ota_enabled"], &format!("{tlabel}.flash"))?;
        let ota_delta_size_bytes =
            require_u64(&ota, &["patch_size_bytes"], &format!("{tlabel}.ota"))?;
        let ota_wire_savings_pct_x10 = ota
            .get("wire_savings_pct_x10")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .ok_or_else(|| format!("{tlabel}.ota missing integer `wire_savings_pct_x10`"))?;
        let nvs_size_bytes = usize::try_from(require_u64(
            &nvs,
            &["partition_size_bytes"],
            &format!("{tlabel}.nvs"),
        )?)
        .map_err(|_| format!("{tlabel}.nvs `partition_size_bytes` overflow"))?;
        let nvs_entry_count = usize::try_from(require_u64(
            &nvs,
            &["entry_count"],
            &format!("{tlabel}.nvs"),
        )?)
        .map_err(|_| format!("{tlabel}.nvs `entry_count` overflow"))?;

        let worst_p99_us = require_u64(&lat, &["worst_p99_us"], &format!("{tlabel}.latency"))?;
        let worst_max_us = require_u64(&lat, &["worst_max_us"], &format!("{tlabel}.latency"))?;
        if worst_max_us == 0 {
            return Err(format!("{tlabel}.latency `worst_max_us` must be > 0"));
        }
        let worst_det_us = lat.get("worst_det_us").and_then(Value::as_u64);
        let worst_spike_ratio_x100 = require_u64(
            &lat,
            &["worst_spike_ratio_x100"],
            &format!("{tlabel}.latency"),
        )?;
        let floor_fps_x10 = compute_floor_fps_x10(worst_max_us);
        if let Some(reported_fps) = lat.get("worst_guaranteed_fps_x10").and_then(Value::as_u64)
            && reported_fps != floor_fps_x10
        {
            return Err(format!(
                "{tlabel}.latency `worst_guaranteed_fps_x10` ({reported_fps}) != floor_fps_x10 ({floor_fps_x10})"
            ));
        }

        let pack_passed = require_bool(&pack, &["passed"], &format!("{tlabel}.pack"))?;
        let symbol_hygiene_passed = require_bool(
            &pack,
            &["symbol_hygiene", "passed"],
            &format!("{tlabel}.pack"),
        )?;
        let flash_headroom_passed =
            require_bool(ft, &["passed"], &format!("{tlabel}.pack.flash_total"))?;
        let sram_headroom_passed = require_bool(sr, &["passed"], &format!("{tlabel}.pack.sram"))?;
        let psram_headroom_passed = require_bool(ps, &["passed"], &format!("{tlabel}.pack.psram"))?;
        let calib_passed = require_bool(&calib, &["pass"], &format!("{tlabel}.calib"))?
            && require_bool(&calib, &["verified"], &format!("{tlabel}.calib"))?;
        let nvs_passed = require_bool(&nvs, &["pass"], &format!("{tlabel}.nvs"))?
            && require_bool(&nvs, &["verified"], &format!("{tlabel}.nvs"))?;
        let latency_passed = require_bool(&lat, &["passed"], &format!("{tlabel}.latency"))?;

        let mut violations = Vec::new();
        if !pack_passed {
            violations.push(format!("{tlabel}: mcu-image-pack passed=false"));
        }
        if !symbol_hygiene_passed {
            violations.push(format!("{tlabel}: symbol_hygiene passed=false"));
        }
        if !flash_headroom_passed {
            violations.push(format!("{tlabel}: flash_total budget exceeded"));
        }
        if !sram_headroom_passed {
            violations.push(format!("{tlabel}: sram budget exceeded"));
        }
        if !psram_headroom_passed {
            violations.push(format!("{tlabel}: psram budget exceeded"));
        }
        if !calib_passed {
            violations.push(format!("{tlabel}: mcu-calib-gate pass/verified=false"));
        }
        if !nvs_passed {
            violations.push(format!("{tlabel}: nvs-pack pass/verified=false"));
        }
        if !latency_passed {
            violations.push(format!("{tlabel}: mcu-latency-gate passed=false"));
        }
        if ceilings.max_frame_us > 0 && worst_max_us > ceilings.max_frame_us {
            violations.push(format!(
                "{tlabel}: worst_max_us {worst_max_us} exceeds fleet ceiling {} us",
                ceilings.max_frame_us
            ));
        }
        if ceilings.max_det_us > 0
            && let Some(det) = worst_det_us
            && det > ceilings.max_det_us
        {
            violations.push(format!(
                "{tlabel}: worst_det_us {det} exceeds fleet ceiling {} us",
                ceilings.max_det_us
            ));
        }

        let passed = violations.is_empty();
        assembled.push(McuFleetTargetEntry {
            target_triple,
            role,
            arch,
            isa,
            profile,
            flash_size_bytes,
            factory_image_size_bytes,
            ota_delta_size_bytes,
            ota_wire_savings_pct_x10,
            nvs_size_bytes,
            nvs_entry_count,
            ab_ota_enabled,
            symbol_hygiene_passed,
            memory,
            digests: McuFleetTargetDigests {
                elf_sha256,
                app_sha256,
                factory_image_sha256,
                nvs_sha256,
                ota_delta_sha256,
                calib_dmca_sha256,
                dmca_crc32c,
            },
            worst_p99_us,
            worst_max_us,
            worst_det_us,
            worst_spike_ratio_x100,
            floor_fps_x10,
            pack_passed,
            calib_passed,
            nvs_passed,
            latency_passed,
            passed,
            violations,
        });
    }

    // Canonical order independent of FanIn ordering.
    assembled.sort_by(|a, b| {
        a.target_triple
            .cmp(&b.target_triple)
            .then_with(|| a.role.cmp(&b.role))
    });

    let architectures: Vec<String> = assembled
        .iter()
        .map(|t| t.target_triple.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let fleet_worst_max_us = assembled.iter().map(|t| t.worst_max_us).max().unwrap_or(0);
    let fleet_worst_det_us = assembled.iter().filter_map(|t| t.worst_det_us).max();
    let fleet_floor_fps_x10 = compute_floor_fps_x10(fleet_worst_max_us);

    let mut fleet_violations = Vec::new();
    for t in &assembled {
        fleet_violations.extend(t.violations.iter().cloned());
    }
    let all_pass = assembled.iter().all(|t| t.passed) && fleet_violations.is_empty();

    let manifest = McuFleetManifest {
        format: MCU_FLEET_MANIFEST_FORMAT.into(),
        version: MCU_FLEET_MANIFEST_VERSION,
        product,
        release_version,
        git_rev,
        target_count: assembled.len(),
        architecture_count: architectures.len(),
        architectures,
        ceilings,
        fleet_worst_max_us,
        fleet_worst_det_us,
        fleet_floor_fps_x10,
        all_pass,
        pass: all_pass,
        verified: all_pass,
        targets: assembled,
        violations: fleet_violations,
    };

    if fail_on_violation && !manifest.all_pass {
        return Err(format!(
            "MCU fleet manifest gate failed ({} violation(s)): {}",
            manifest.violations.len(),
            manifest.violations.join("; ")
        ));
    }

    Ok(manifest)
}

/// Renders a deterministic, host-path-free Markdown release summary for [`McuFleetManifest`].
pub fn render_mcu_fleet_manifest_markdown(m: &McuFleetManifest) -> String {
    let mut out = String::new();
    let badge = if m.all_pass { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# MCU Fleet Release Manifest: {} v{} (`{}`) — {badge}\n",
        m.product, m.release_version, m.git_rev
    );
    let _ = writeln!(
        out,
        "- **Targets:** {} across {} architecture(s) (`{}`)",
        m.target_count,
        m.architecture_count,
        m.architectures.join(", ")
    );
    let det_txt = m
        .fleet_worst_det_us
        .map(|d| format!("{d} us"))
        .unwrap_or_else(|| "-".into());
    let _ = writeln!(
        out,
        "- **Fleet Worst-Case Latency:** MAX {} us | Floor FPS {}.{} | MAX Det {} | Ceilings: frame={} us, det={} us\n",
        m.fleet_worst_max_us,
        m.fleet_floor_fps_x10 / 10,
        m.fleet_floor_fps_x10 % 10,
        det_txt,
        m.ceilings.max_frame_us,
        m.ceilings.max_det_us
    );
    out.push_str(
        "| Target Triple | Role | Profile | Flash Headroom | SRAM Headroom | PSRAM | App SHA-256 | Factory SHA-256 | NVS SHA-256 | OTA Delta SHA-256 | MAX us | Floor FPS | DMCA CRC-32C | Status |\n",
    );
    out.push_str("|---|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---|---|\n");
    for t in &m.targets {
        let fl = fmt_headroom_opt(
            t.memory.flash_used_bytes,
            t.memory.flash_budget_bytes,
            t.memory.flash_headroom_bytes,
        );
        let sr = fmt_headroom_opt(
            t.memory.sram_used_bytes,
            t.memory.sram_budget_bytes,
            t.memory.sram_headroom_bytes,
        );
        let ps = fmt_headroom_opt(
            t.memory.psram_used_bytes,
            t.memory.psram_budget_bytes,
            t.memory.psram_headroom_bytes,
        );
        let st = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | `{}` | `{}` | {} | {} | {} | `{}` | `{}` | `{}` | `{}` | {} | {}.{} | `{}` | {} |",
            t.target_triple,
            t.role,
            t.profile,
            fl,
            sr,
            ps,
            short_sha(&t.digests.app_sha256),
            short_sha(&t.digests.factory_image_sha256),
            short_sha(&t.digests.nvs_sha256),
            short_sha(&t.digests.ota_delta_sha256),
            t.worst_max_us,
            t.floor_fps_x10 / 10,
            t.floor_fps_x10 % 10,
            t.digests.dmca_crc32c,
            st,
        );
    }
    if !m.violations.is_empty() {
        out.push_str("\n## Violations\n");
        for v in &m.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

/// Pure-Rust fail-closed verifier for `fleet-manifest.json` (`gaia.mcu-fleet-manifest` v1).
pub fn verify_mcu_fleet_manifest_bytes(
    manifest_bytes: &[u8],
    ceilings: McuFleetLatencyCeilings,
) -> Result<McuFleetManifestVerifyReport, String> {
    let val: Value = serde_json::from_slice(manifest_bytes)
        .map_err(|e| format!("parsing fleet-manifest.json: {e}"))?;
    reject_forbidden_min_keys(&val, "fleet-manifest")?;

    let m: McuFleetManifest = serde_json::from_value(val)
        .map_err(|e| format!("deserializing fleet-manifest.json: {e}"))?;

    if m.format != MCU_FLEET_MANIFEST_FORMAT || m.version != MCU_FLEET_MANIFEST_VERSION {
        return Err(format!(
            "fleet-manifest.json has format `{}` v{}, expected `{MCU_FLEET_MANIFEST_FORMAT}` v{MCU_FLEET_MANIFEST_VERSION}",
            m.format, m.version
        ));
    }
    validate_clean_token("product", &m.product)?;
    validate_clean_token("release_version", &m.release_version)?;
    validate_clean_token("git_rev", &m.git_rev)?;

    if m.targets.is_empty() {
        return Err("fleet-manifest.json must contain at least one target entry".into());
    }
    if m.target_count != m.targets.len() {
        return Err(format!(
            "target_count ({}) does not match targets.len() ({})",
            m.target_count,
            m.targets.len()
        ));
    }

    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut prev_key: Option<(String, String)> = None;
    let mut expected_archs: BTreeSet<String> = BTreeSet::new();

    for (idx, t) in m.targets.iter().enumerate() {
        let pfx = format!("targets[{idx}]");
        validate_clean_token(&format!("{pfx}.target_triple"), &t.target_triple)?;
        validate_clean_token(&format!("{pfx}.role"), &t.role)?;
        validate_clean_token(&format!("{pfx}.profile"), &t.profile)?;
        if t.arch.trim().is_empty() {
            return Err(format!("{pfx}.arch must not be empty"));
        }

        let key = (t.target_triple.clone(), t.role.clone());
        if !seen.insert(key.clone()) {
            return Err(format!(
                "duplicate MCU fleet target `(target_triple={}, role={})`",
                t.target_triple, t.role
            ));
        }
        if let Some(prev) = &prev_key
            && &key < prev
        {
            return Err(format!(
                "targets array is not canonically sorted by (target_triple, role): {:?} before {:?}",
                prev, key
            ));
        }
        prev_key = Some(key);
        expected_archs.insert(t.target_triple.clone());

        for (name, sha) in [
            ("elf_sha256", &t.digests.elf_sha256),
            ("app_sha256", &t.digests.app_sha256),
            ("factory_image_sha256", &t.digests.factory_image_sha256),
            ("nvs_sha256", &t.digests.nvs_sha256),
            ("ota_delta_sha256", &t.digests.ota_delta_sha256),
            ("calib_dmca_sha256", &t.digests.calib_dmca_sha256),
        ] {
            if !is_valid_sha256_hex(sha) {
                return Err(format!(
                    "{pfx}.digests.{name} `{sha}` is not a valid 64-char lowercase SHA-256 hex digest"
                ));
            }
        }
        if !is_valid_crc32_hex(&t.digests.dmca_crc32c) {
            return Err(format!(
                "{pfx}.digests.dmca_crc32c `{}` is not a valid 8-char lowercase CRC-32C hex value",
                t.digests.dmca_crc32c
            ));
        }

        if t.worst_max_us == 0 {
            return Err(format!("{pfx}.worst_max_us must be > 0"));
        }
        let expected_fps = compute_floor_fps_x10(t.worst_max_us);
        if t.floor_fps_x10 != expected_fps {
            return Err(format!(
                "{pfx}.floor_fps_x10 ({}) != expected ({expected_fps})",
                t.floor_fps_x10
            ));
        }

        // Enforce both manifest ceilings and caller verifier ceilings.
        for (src, cap) in [
            ("manifest", m.ceilings.max_frame_us),
            ("verifier", ceilings.max_frame_us),
        ] {
            if cap > 0 && t.worst_max_us > cap {
                return Err(format!(
                    "{pfx} ({}:{}): worst_max_us {} exceeds {src} ceiling {cap} us",
                    t.target_triple, t.role, t.worst_max_us
                ));
            }
        }
        for (src, cap) in [
            ("manifest", m.ceilings.max_det_us),
            ("verifier", ceilings.max_det_us),
        ] {
            if cap > 0
                && let Some(det) = t.worst_det_us
                && det > cap
            {
                return Err(format!(
                    "{pfx} ({}:{}): worst_det_us {det} exceeds {src} ceiling {cap} us",
                    t.target_triple, t.role
                ));
            }
        }

        if !t.pack_passed
            || !t.calib_passed
            || !t.nvs_passed
            || !t.latency_passed
            || !t.symbol_hygiene_passed
            || !t.passed
            || !t.violations.is_empty()
        {
            return Err(format!(
                "{pfx} ({}:{}) is not passing (pack={}, calib={}, nvs={}, latency={}, sym={}, passed={}, violations={})",
                t.target_triple,
                t.role,
                t.pack_passed,
                t.calib_passed,
                t.nvs_passed,
                t.latency_passed,
                t.symbol_hygiene_passed,
                t.passed,
                t.violations.len()
            ));
        }
    }

    let expected_arch_vec: Vec<String> = expected_archs.into_iter().collect();
    if m.architectures != expected_arch_vec || m.architecture_count != expected_arch_vec.len() {
        return Err(format!(
            "architectures ({:?}, count={}) does not match sorted unique target triples ({:?})",
            m.architectures, m.architecture_count, expected_arch_vec
        ));
    }

    let recomputed_max_us = m.targets.iter().map(|t| t.worst_max_us).max().unwrap_or(0);
    if m.fleet_worst_max_us != recomputed_max_us {
        return Err(format!(
            "fleet_worst_max_us ({}) != recomputed ({recomputed_max_us})",
            m.fleet_worst_max_us
        ));
    }
    let recomputed_det_us = m.targets.iter().filter_map(|t| t.worst_det_us).max();
    if m.fleet_worst_det_us != recomputed_det_us {
        return Err(format!(
            "fleet_worst_det_us ({:?}) != recomputed ({:?})",
            m.fleet_worst_det_us, recomputed_det_us
        ));
    }
    let recomputed_floor_fps = compute_floor_fps_x10(recomputed_max_us);
    if m.fleet_floor_fps_x10 != recomputed_floor_fps {
        return Err(format!(
            "fleet_floor_fps_x10 ({}) != recomputed ({recomputed_floor_fps})",
            m.fleet_floor_fps_x10
        ));
    }

    if !m.all_pass || !m.pass || !m.verified || !m.violations.is_empty() {
        return Err(format!(
            "fleet manifest is not passing (all_pass={}, pass={}, verified={}, violations={})",
            m.all_pass,
            m.pass,
            m.verified,
            m.violations.len()
        ));
    }

    Ok(McuFleetManifestVerifyReport {
        format: MCU_FLEET_MANIFEST_VERIFY_FORMAT.into(),
        version: MCU_FLEET_MANIFEST_VERIFY_VERSION,
        pass: true,
        verified: true,
        all_pass: true,
        product: m.product,
        release_version: m.release_version,
        git_rev: m.git_rev,
        target_count: m.target_count,
        architecture_count: m.architecture_count,
        fleet_worst_max_us: m.fleet_worst_max_us,
        fleet_worst_det_us: m.fleet_worst_det_us,
        fleet_floor_fps_x10: m.fleet_floor_fps_x10,
        manifest_sha256: Digest::of_bytes(manifest_bytes).hex(),
    })
}

/// Aggregates >= 1 MCU architectures' factory/OTA build manifests into one
/// deterministic cross-architecture release index (`fleet-manifest.json` +
/// `fleet-manifest.md`).
///
/// `artifacts` carries `6 * N` JSON receipt artifacts (one 6-artifact group per
/// MCU target, in any order within each group, dispatched by schema `format`:
/// `gaia.mcu-ota-bundle`, `gaia.flash-image-compose`, `gaia.ota-sector-diff`,
/// `gaia.mcu-calib-gate`, `gaia.nvs-pack`, `gaia.mcu-latency-gate`).
#[node(
    id = "gaia.report.mcu-fleet-manifest",
    inputs(
        store,
        product,
        release_version,
        git_rev,
        targets,
        artifacts,
        max_frame_us,
        max_det_us,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_fleet_manifest(
    store: &str,
    product: &str,
    release_version: &str,
    git_rev: &str,
    targets: &str,
    artifacts: FanIn<'_, Artifact>,
    max_frame_us: u64,
    max_det_us: u64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    const RECEIPTS_PER_TARGET: usize = 6;

    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let all_arts: Vec<Artifact> = artifacts.iter().map(|a| (*a).clone()).collect();
    if all_arts.is_empty() {
        return Err(fail(
            "at least one MCU target receipt group (6 artifacts) is required on `artifacts`".into(),
        ));
    }
    if !all_arts.len().is_multiple_of(RECEIPTS_PER_TARGET) {
        return Err(fail(format!(
            "`artifacts` count ({}) must be a multiple of {RECEIPTS_PER_TARGET} (pack, flash, ota, calib, nvs, latency per target)",
            all_arts.len()
        )));
    }
    let n = all_arts.len() / RECEIPTS_PER_TARGET;

    let specs = parse_target_specs(targets);
    if !specs.is_empty() && specs.len() != n {
        return Err(fail(format!(
            "`targets` lists {} entries but {} target artifact groups were connected",
            specs.len(),
            n
        )));
    }
    if specs.is_empty() && n > 1 {
        return Err(fail(format!(
            "`targets` must list {n} comma-separated `target_triple[:role]` entries for multi-target fleets"
        )));
    }

    let mut target_groups: Vec<(String, Vec<gaia_store::ObjectRef>)> = Vec::with_capacity(n);
    for (i, chunk) in all_arts
        .as_chunks::<RECEIPTS_PER_TARGET>()
        .0
        .iter()
        .enumerate()
    {
        let spec = specs.get(i).cloned().unwrap_or_default();
        let mut objs = Vec::with_capacity(RECEIPTS_PER_TARGET);
        for (j, art) in chunk.iter().enumerate() {
            let obj = art.object.object_ref().ok_or_else(|| {
                fail(format!(
                    "`artifacts[{}]` artifact is not in the store",
                    i * RECEIPTS_PER_TARGET + j
                ))
            })?;
            objs.push(obj);
        }
        target_groups.push((spec, objs));
    }

    // Sort groups and per-group digests deterministically before hashing into
    // KeyBuilder so permuted target order or per-target receipt order yields
    // the exact same step key and store cache hit.
    let mut key_tuples: Vec<(String, Vec<Digest>)> = target_groups
        .iter()
        .map(|(spec, objs)| {
            let mut digests: Vec<Digest> = objs.iter().map(|o| o.digest).collect();
            digests.sort();
            (spec.clone(), digests)
        })
        .collect();
    key_tuples.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product.trim())
        .config("release_version", release_version.trim())
        .config("git_rev", git_rev.trim())
        .config("max_frame_us", max_frame_us.to_string())
        .config("max_det_us", max_det_us.to_string())
        .config("fail_on_violation", fail_on_violation.to_string());
    for (idx, (spec, digests)) in key_tuples.iter().enumerate() {
        key = key.config(&format!("target[{idx}].spec"), spec);
        for (j, d) in digests.iter().enumerate() {
            key = key.input(&format!("target[{idx}].art[{j}]"), *d);
        }
    }

    let ceilings = McuFleetLatencyCeilings {
        max_frame_us,
        max_det_us,
    };

    let made = Step::new(&store, cx, REPORT_NAME, key.finish()).look_up_or_make(
        &[
            ("report", Path::new(MANIFEST_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let mut owned = Vec::with_capacity(target_groups.len());
            for (i, (spec, objs)) in target_groups.iter().enumerate() {
                let mut pack: Option<Vec<u8>> = None;
                let mut flash: Option<Vec<u8>> = None;
                let mut ota: Option<Vec<u8>> = None;
                let mut calib: Option<Vec<u8>> = None;
                let mut nvs: Option<Vec<u8>> = None;
                let mut latency: Option<Vec<u8>> = None;

                for (j, obj) in objs.iter().enumerate() {
                    let p = resolve_artifact_file(&store.path(obj)).map_err(fail)?;
                    let bytes = std::fs::read(&p)
                        .map_err(|e| fail(format!("reading target[{i}].artifact[{j}]: {e}")))?;
                    let val: Value = serde_json::from_slice(&bytes).map_err(|e| {
                        fail(format!("parsing target[{i}].artifact[{j}] JSON: {e}"))
                    })?;
                    reject_forbidden_min_keys(&val, &format!("target[{i}].artifact[{j}]"))
                        .map_err(fail)?;
                    let fmt = val.get("format").and_then(Value::as_str).ok_or_else(|| {
                        fail(format!(
                            "target[{i}].artifact[{j}] missing string `format` field"
                        ))
                    })?;
                    let slot = match fmt {
                        MCU_OTA_BUNDLE_FORMAT => &mut pack,
                        FLASH_IMAGE_COMPOSE_FORMAT => &mut flash,
                        OTA_SECTOR_DIFF_FORMAT => &mut ota,
                        MCU_CALIB_GATE_FORMAT => &mut calib,
                        NVS_PACK_FORMAT => &mut nvs,
                        MCU_LATENCY_GATE_FORMAT => &mut latency,
                        other => {
                            return Err(fail(format!(
                                "target[{i}].artifact[{j}] has unsupported receipt format `{other}`"
                            )));
                        }
                    };
                    if slot.is_some() {
                        return Err(fail(format!(
                            "target[{i}] received duplicate `{fmt}` receipt artifact"
                        )));
                    }
                    *slot = Some(bytes);
                }

                owned.push((
                    spec.as_str(),
                    pack.ok_or_else(|| {
                        fail(format!("target[{i}] missing `{MCU_OTA_BUNDLE_FORMAT}`"))
                    })?,
                    flash.ok_or_else(|| {
                        fail(format!(
                            "target[{i}] missing `{FLASH_IMAGE_COMPOSE_FORMAT}`"
                        ))
                    })?,
                    ota.ok_or_else(|| {
                        fail(format!("target[{i}] missing `{OTA_SECTOR_DIFF_FORMAT}`"))
                    })?,
                    calib.ok_or_else(|| {
                        fail(format!("target[{i}] missing `{MCU_CALIB_GATE_FORMAT}`"))
                    })?,
                    nvs.ok_or_else(|| fail(format!("target[{i}] missing `{NVS_PACK_FORMAT}`")))?,
                    latency.ok_or_else(|| {
                        fail(format!("target[{i}] missing `{MCU_LATENCY_GATE_FORMAT}`"))
                    })?,
                ));
            }
            let borrowed: Vec<McuFleetTargetInputs<'_>> = owned
                .iter()
                .map(|(spec, p, f, o, c, v, l)| McuFleetTargetInputs {
                    target_spec: spec,
                    pack_json: p,
                    flash_json: f,
                    ota_json: o,
                    calib_json: c,
                    nvs_json: v,
                    latency_json: l,
                })
                .collect();

            let manifest = assemble_mcu_fleet_manifest(
                product,
                release_version,
                git_rev,
                &borrowed,
                ceilings,
                fail_on_violation,
            )
            .map_err(fail)?;

            let mut json_bytes = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;
            json_bytes.push(b'\n');
            let md = render_mcu_fleet_manifest_markdown(&manifest);

            write_file_0644(&work.dir().join(MANIFEST_FILE), &json_bytes).map_err(fail)?;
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

/// Offline fail-closed verifier for `gaia.mcu-fleet-manifest` v1: checks every
/// target entry, SHA-256 / CRC-32C digest formatting, zero duplicate targets,
/// canonical sorting, worst-case `MAX` ceilings, zero forbidden `min` keys, and
/// `all_pass == true`.
#[node(
    id = "gaia.check.mcu-fleet-manifest",
    inputs(store, manifest, max_frame_us, max_det_us),
    outputs(report)
)]
pub fn check_mcu_fleet_manifest(
    store: &str,
    manifest: Artifact,
    max_frame_us: u64,
    max_det_us: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let man_obj = manifest
        .object
        .object_ref()
        .ok_or_else(|| fail("`manifest` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("manifest", man_obj.digest)
        .config("max_frame_us", max_frame_us.to_string())
        .config("max_det_us", max_det_us.to_string())
        .finish();

    let ceilings = McuFleetLatencyCeilings {
        max_frame_us,
        max_det_us,
    };

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let p = resolve_artifact_file(&store.path(&man_obj)).map_err(fail)?;
            let raw = std::fs::read(&p).map_err(|e| fail(format!("reading manifest: {e}")))?;
            let report = verify_mcu_fleet_manifest_bytes(&raw, ceilings).map_err(fail)?;
            let mut out = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            out.push(b'\n');
            write_file_0644(&work.dir().join(VERIFY_FILE), &out).map_err(fail)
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

    struct FixtureSet {
        spec: String,
        pack: Vec<u8>,
        flash: Vec<u8>,
        ota: Vec<u8>,
        calib: Vec<u8>,
        nvs: Vec<u8>,
        lat: Vec<u8>,
    }

    fn hex64(byte: u8) -> String {
        format!("{byte:02x}").repeat(32)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_target_fixture(
        triple: &str,
        role: &str,
        arch: &str,
        isa: &str,
        profile: &str,
        seed: u8,
        worst_max_us: u64,
        worst_det_us: u64,
    ) -> FixtureSet {
        let elf_sha = hex64(seed);
        let app_sha = hex64(seed.wrapping_add(1));
        let factory_sha = hex64(seed.wrapping_add(2));
        let nvs_sha = hex64(seed.wrapping_add(3));
        let patch_sha = hex64(seed.wrapping_add(4));
        let dmca_sha = hex64(seed.wrapping_add(5));
        let dmca_crc = format!("{:08x}", 0xA1B2_C300u32 + u32::from(seed));
        let floor_fps = compute_floor_fps_x10(worst_max_us);

        let pack = serde_json::to_vec(&json!({
            "format": "gaia.mcu-ota-bundle",
            "version": 1,
            "profile": profile,
            "web_mode": "paired",
            "passed": true,
            "elf": {
                "sha256": elf_sha,
                "arch": arch,
                "isa": isa
            },
            "flash_total": {
                "budget_bytes": 2359296,
                "used_bytes": 524288 + u64::from(seed) * 4096,
                "headroom_bytes": 1835008 - i64::from(seed) * 4096,
                "headroom_pct_x10": 778,
                "passed": true
            },
            "sram": {
                "budget_bytes": 327680,
                "used_bytes": 65536 + u64::from(seed) * 1024,
                "headroom_bytes": 262144 - i64::from(seed) * 1024,
                "headroom_pct_x10": 800,
                "passed": true
            },
            "psram": {
                "budget_bytes": 0,
                "used_bytes": 0,
                "headroom_bytes": 0,
                "passed": true
            },
            "symbol_hygiene": {
                "passed": true
            }
        }))
        .expect("pack");

        let flash = serde_json::to_vec(&json!({
            "format": "gaia.flash-image-compose",
            "version": 1,
            "profile": profile,
            "flash_size_bytes": 4194304,
            "image_size_bytes": 1048576,
            "image_sha256": factory_sha,
            "ab_ota_enabled": true,
            "segments": [
                { "role": "app", "label": "ota_0", "sha256": app_sha },
                { "role": "data", "label": "nvs", "sha256": nvs_sha }
            ]
        }))
        .expect("flash");

        let ota = serde_json::to_vec(&json!({
            "format": "gaia.ota-sector-diff",
            "version": 1,
            "target_sha256": app_sha,
            "patch_sha256": patch_sha,
            "patch_size_bytes": 12288,
            "wire_savings_pct_x10": 812
        }))
        .expect("ota");

        let calib = serde_json::to_vec(&json!({
            "format": "gaia.mcu-calib-gate",
            "version": 1,
            "pass": true,
            "verified": true,
            "blob_sha256": dmca_sha,
            "blob_crc32c": dmca_crc
        }))
        .expect("calib");

        let nvs = serde_json::to_vec(&json!({
            "format": "gaia.nvs-pack",
            "version": 1,
            "pass": true,
            "verified": true,
            "partition_size_bytes": 24576,
            "entry_count": 5,
            "nvs_sha256": nvs_sha,
            "calib_dmca_sha256": dmca_sha,
            "calib_dmca_crc32c": dmca_crc
        }))
        .expect("nvs");

        let lat = serde_json::to_vec(&json!({
            "format": "gaia.mcu-latency-gate",
            "version": 1,
            "passed": true,
            "worst_p99_us": worst_max_us - 1000,
            "worst_max_us": worst_max_us,
            "worst_det_us": worst_det_us,
            "worst_spike_ratio_x100": 135,
            "worst_guaranteed_fps_x10": floor_fps
        }))
        .expect("lat");

        FixtureSet {
            spec: format!("{triple}:{role}"),
            pack,
            flash,
            ota,
            calib,
            nvs,
            lat,
        }
    }

    fn as_inputs(sets: &[FixtureSet]) -> Vec<McuFleetTargetInputs<'_>> {
        sets.iter()
            .map(|s| McuFleetTargetInputs {
                target_spec: &s.spec,
                pack_json: &s.pack,
                flash_json: &s.flash,
                ota_json: &s.ota,
                calib_json: &s.calib,
                nvs_json: &s.nvs,
                latency_json: &s.lat,
            })
            .collect()
    }

    #[test]
    fn aggregates_four_mcu_architectures_order_independently_and_verifies() {
        let fixtures = vec![
            make_target_fixture(
                "xtensa-esp32s3-none-elf",
                "edge-hub",
                "xtensa",
                "xtensa",
                "flash-8m-dual",
                0x20,
                16600,
                5400,
            ),
            make_target_fixture(
                "riscv32imafc-unknown-none-elf",
                "vision-node",
                "riscv32",
                "riscv32imafc",
                "flash-4m-fpu",
                0x10,
                12500,
                4200,
            ),
            make_target_fixture(
                "riscv32imc-unknown-none-elf",
                "beacon",
                "riscv32",
                "riscv32imc",
                "flash-4m-lean",
                0x40,
                25000,
                8000,
            ),
            make_target_fixture(
                "riscv32imac-unknown-none-elf",
                "io-bridge",
                "riscv32",
                "riscv32imac",
                "flash-4m-core",
                0x30,
                20000,
                6100,
            ),
        ];
        let mut reversed = fixtures.iter().rev().collect::<Vec<_>>();
        let rev_owned: Vec<McuFleetTargetInputs<'_>> = reversed
            .drain(..)
            .map(|s| McuFleetTargetInputs {
                target_spec: &s.spec,
                pack_json: &s.pack,
                flash_json: &s.flash,
                ota_json: &s.ota,
                calib_json: &s.calib,
                nvs_json: &s.nvs,
                latency_json: &s.lat,
            })
            .collect();

        let ceilings = McuFleetLatencyCeilings {
            max_frame_us: 33333,
            max_det_us: 10000,
        };
        let m1 = assemble_mcu_fleet_manifest(
            "fleet-release",
            "2.4.0",
            "deadbeef1234",
            &as_inputs(&fixtures),
            ceilings,
            true,
        )
        .expect("assemble forward");
        let m2 = assemble_mcu_fleet_manifest(
            "fleet-release",
            "2.4.0",
            "deadbeef1234",
            &rev_owned,
            ceilings,
            true,
        )
        .expect("assemble reversed");

        let j1 = serde_json::to_vec_pretty(&m1).expect("j1");
        let j2 = serde_json::to_vec_pretty(&m2).expect("j2");
        assert_eq!(j1, j2, "manifest JSON must be FanIn-order independent");
        assert_eq!(
            render_mcu_fleet_manifest_markdown(&m1),
            render_mcu_fleet_manifest_markdown(&m2)
        );
        assert!(m1.all_pass);
        assert_eq!(m1.target_count, 4);
        assert_eq!(m1.architecture_count, 4);
        assert_eq!(
            m1.architectures,
            vec![
                "riscv32imac-unknown-none-elf",
                "riscv32imafc-unknown-none-elf",
                "riscv32imc-unknown-none-elf",
                "xtensa-esp32s3-none-elf",
            ]
        );
        assert_eq!(m1.fleet_worst_max_us, 25000);
        assert_eq!(m1.fleet_worst_det_us, Some(8000));
        assert_eq!(m1.fleet_floor_fps_x10, 400); // 40.0 FPS

        // Zero forbidden `min` keys in emitted JSON.
        let parsed: Value = serde_json::from_slice(&j1).expect("val");
        reject_forbidden_min_keys(&parsed, "").expect("zero min keys");

        let ver = verify_mcu_fleet_manifest_bytes(&j1, ceilings).expect("verify");
        assert!(ver.verified && ver.pass && ver.all_pass);
        assert_eq!(ver.target_count, 4);
        assert_eq!(ver.architecture_count, 4);
        assert_eq!(ver.fleet_worst_max_us, 25000);
    }

    #[test]
    fn fails_closed_on_duplicates_bad_digests_ceilings_min_keys_and_tampering() {
        let f1 = make_target_fixture(
            "riscv32imafc-unknown-none-elf",
            "sensor",
            "riscv32",
            "riscv32imafc",
            "flash-4m",
            0x10,
            15000,
            4000,
        );
        let f2 = make_target_fixture(
            "riscv32imafc-unknown-none-elf",
            "sensor",
            "riscv32",
            "riscv32imafc",
            "flash-4m",
            0x12,
            16000,
            4500,
        );
        let ceilings = McuFleetLatencyCeilings {
            max_frame_us: 33333,
            max_det_us: 10000,
        };

        // 1. Duplicate (target_triple, role) rejected fail-closed.
        let err = assemble_mcu_fleet_manifest(
            "fleet",
            "1.0.0",
            "abc1234",
            &as_inputs(&[f1, f2]),
            ceilings,
            true,
        )
        .expect_err("duplicate target must fail");
        assert!(err.contains("duplicate"), "{err}");

        // 2. MAX ceiling violation rejected fail-closed.
        let slow = make_target_fixture(
            "riscv32imc-unknown-none-elf",
            "slow-node",
            "riscv32",
            "riscv32imc",
            "flash-4m",
            0x50,
            40000,
            5000,
        );
        let err = assemble_mcu_fleet_manifest(
            "fleet",
            "1.0.0",
            "abc1234",
            &as_inputs(&[slow]),
            ceilings,
            true,
        )
        .expect_err("ceiling overrun must fail");
        assert!(err.contains("exceeds fleet ceiling"), "{err}");

        // 3. Forbidden `min` key inside any input rejected fail-closed.
        let mut with_min = make_target_fixture(
            "xtensa-esp32s3-none-elf",
            "hub",
            "xtensa",
            "xtensa",
            "flash-8m",
            0x60,
            14000,
            3000,
        );
        let mut lat_val: Value = serde_json::from_slice(&with_min.lat).expect("lat");
        lat_val["min_us"] = json!(1000);
        with_min.lat = serde_json::to_vec(&lat_val).expect("w");
        let err = assemble_mcu_fleet_manifest(
            "fleet",
            "1.0.0",
            "abc1234",
            &as_inputs(&[with_min]),
            ceilings,
            true,
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 4. Verifier fails closed on tampered digest, all_pass=false, duplicate, and min key.
        let good = make_target_fixture(
            "riscv32imac-unknown-none-elf",
            "core",
            "riscv32",
            "riscv32imac",
            "flash-4m",
            0x70,
            12000,
            3000,
        );
        let manifest = assemble_mcu_fleet_manifest(
            "fleet",
            "1.0.0",
            "abc1234",
            &as_inputs(&[good]),
            ceilings,
            true,
        )
        .expect("ok");

        let mut bad_sha = manifest.clone();
        bad_sha.targets[0].digests.nvs_sha256 = "not-a-sha".into();
        let err =
            verify_mcu_fleet_manifest_bytes(&serde_json::to_vec(&bad_sha).expect("s"), ceilings)
                .expect_err("bad sha must fail");
        assert!(err.contains("SHA-256"), "{err}");

        let mut bad_pass = manifest.clone();
        bad_pass.all_pass = false;
        let err =
            verify_mcu_fleet_manifest_bytes(&serde_json::to_vec(&bad_pass).expect("s"), ceilings)
                .expect_err("all_pass=false must fail");
        assert!(err.contains("not passing"), "{err}");

        let mut v_min: Value = serde_json::to_value(&manifest).expect("v");
        v_min["min_frame_us"] = json!(900);
        let err =
            verify_mcu_fleet_manifest_bytes(&serde_json::to_vec(&v_min).expect("s"), ceilings)
                .expect_err("manifest min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");
    }
}
