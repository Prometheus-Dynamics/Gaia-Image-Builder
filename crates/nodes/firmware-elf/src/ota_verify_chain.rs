//! `gaia.firmware.ota-verify-chain` & `gaia.check.ota-verify-chain`: pure-Rust,
//! zero-unsafe, fail-closed end-to-end OTA upgrade chain verifier (schema
//! `gaia.ota-verify-chain` v1).
//!
//! Given a baseline firmware image (`v1`), a deterministic block-diff OTA patch
//! tree (`gaia.firmware.ota-delta` / `gaia.ota-delta` v1), a target firmware
//! image (`v2`), and an optional target manifest (`gaia.ota-manifest` v1,
//! `gaia.ota-bundle` v1, `gaia.ofw1-header` v1, or `gaia.firmware-manifest` v1):
//!
//! 1. Validates the delta tree (no symlinks, no subdirectories, exact
//!    `delta.bin` + `delta-manifest.json`).
//! 2. Applies the 4 KiB (or configured `block_size`) block-diff delta patch in
//!    memory onto `v1` while verifying every `copy` and `write` block's
//!    Castagnoli CRC-32C (plus per-block SHA-256 on written blocks) and whole
//!    base/payload/target digests.
//! 3. Proves the reconstructed v2 bytes are **bit-for-bit identical** to
//!    `target_image` (`reconstructed == target`, matching SHA-256 and CRC-32C).
//! 4. Validates optional `target_manifest` SHA-256 / CRC-32C / size against
//!    `target_image`.
//! 5. Detects and verifies any `OFW1` headers/trailers or `esp_app_desc_t`
//!    descriptors on `v1` and `v2`, rejecting corrupt headers or cross-target
//!    `OFW1` `target_id` mismatches.
//! 6. Enforces strict anti-downgrade (`v2 > v1`) over SemVer 2.0.0, dotted
//!    numeric tuples, or monotonic integer firmware versions.
//!
//! Emits deterministic, cross-store byte-reproducible `ota-verify-chain.json`
//! (`gaia.ota-verify-chain` v1) and `ota-verify-chain.md` with zero host paths
//! and zero timestamps.

use crate::ofw1::{Ofw1HeaderInfo, detect_and_verify_ofw1};
use crate::ota::crc32c;
use crate::ota_delta::{OtaDeltaManifest, apply_ota_delta};
use crate::verify::{EspAppDescriptor, parse_esp_app_desc};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const GEN_NAME: &str = "gaia.firmware.ota-verify-chain";
const CHECK_NAME: &str = "gaia.check.ota-verify-chain";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "ota-verify-chain.json";
const SUMMARY_FILE: &str = "ota-verify-chain.md";
const DELTA_MANIFEST_FILE: &str = "delta-manifest.json";
const DELTA_PAYLOAD_FILE: &str = "delta.bin";

/// Schema identifier of [`OtaVerifyChainReport`].
pub const OTA_VERIFY_CHAIN_FORMAT: &str = "gaia.ota-verify-chain";
/// Schema version of [`OtaVerifyChainReport`].
pub const OTA_VERIFY_CHAIN_VERSION: u32 = 1;

/// Outcome of anti-downgrade version comparison (`target` vs `base`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionComparison {
    Upgrade,
    Equal,
    Downgrade,
    Unchecked,
    Missing,
}

impl VersionComparison {
    /// Human-readable badge for Markdown reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upgrade => "upgrade",
            Self::Equal => "equal",
            Self::Downgrade => "downgrade",
            Self::Unchecked => "unchecked",
            Self::Missing => "missing",
        }
    }
}

/// Deterministic OTA upgrade chain verification report (`ota-verify-chain.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaVerifyChainReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub passed: bool,
    pub block_size: u32,
    pub base_size_bytes: u64,
    pub base_sha256: String,
    pub base_crc32c: String,
    pub target_size_bytes: u64,
    pub target_sha256: String,
    pub target_crc32c: String,
    pub reconstructed_sha256: String,
    pub reconstructed_crc32c: String,
    pub delta_payload_size_bytes: u64,
    pub delta_payload_sha256: String,
    pub delta_payload_crc32c: String,
    pub total_blocks: u32,
    pub copied_blocks: u32,
    pub written_blocks: u32,
    pub crc32c_verified_blocks: u32,
    pub crc32c_all_blocks_verified: bool,
    pub savings_bytes: i64,
    pub savings_pct_x10: i32,
    pub bit_for_bit_match: bool,
    pub target_manifest_checked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_manifest_format: Option<String>,
    pub target_manifest_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_version_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version_source: Option<String>,
    pub require_version_bump: bool,
    pub version_comparison: VersionComparison,
    pub anti_downgrade_passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ofw1_target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ofw1_target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ofw1_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ofw1_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Configuration options for [`verify_ota_chain_dir`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OtaVerifyChainOptions {
    pub base_version: Option<String>,
    pub target_version: Option<String>,
    pub require_version_bump: bool,
}

fn fmt_crc32c(v: u32) -> String {
    format!("{v:08x}")
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn resolve_artifact_file(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if !path.is_dir() {
        return Err(format!(
            "artifact path `{}` is not a file or directory",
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
            let meta = std::fs::symlink_metadata(&p).map_err(|e| format!("stat: {e}"))?;
            if meta.file_type().is_symlink() {
                return Err("symlink inside artifact tree is forbidden".into());
            }
            if meta.is_dir() {
                walk(&p, found)?;
            } else if meta.is_file() {
                found.push(p);
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    walk(path, &mut found)?;
    match found.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err("artifact tree contains no regular file".into()),
        many => Err(format!(
            "artifact tree contains {} regular files (expected exactly 1)",
            many.len()
        )),
    }
}

/// Parsed firmware version supporting monotonic integers (`"2"`), dotted
/// numeric tuples (`"1.2"`, `"1.2.3"`, `"v1.2.3"`), and SemVer 2.0.0
/// pre-release identifiers (`"1.2.3-rc.1" < "1.2.3"`), ignoring `+build`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedVersion {
    nums: Vec<u64>,
    prerelease: Vec<PreId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreId {
    Num(u64),
    Alpha(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Num(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Num(_)) => Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ParsedVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        let max_len = self.nums.len().max(other.nums.len());
        for i in 0..max_len {
            let a = self.nums.get(i).copied().unwrap_or(0);
            let b = other.nums.get(i).copied().unwrap_or(0);
            let ord = a.cmp(&b);
            if ord != Ordering::Equal {
                return ord;
            }
        }
        match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater, // release > pre-release
            (false, true) => Ordering::Less,
            (false, false) => self.prerelease.cmp(&other.prerelease),
        }
    }
}

impl PartialOrd for ParsedVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Parses a firmware version string (monotonic integer, dotted numeric tuple,
/// or SemVer 2.0.0 with optional leading `v`/`V`).
pub fn parse_firmware_version(raw: &str) -> Result<Vec<u64>, String> {
    parse_version_internal(raw).map(|v| v.nums)
}

fn parse_version_internal(raw: &str) -> Result<ParsedVersion, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty firmware version string".into());
    }
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let no_build = stripped.split_once('+').map(|(a, _)| a).unwrap_or(stripped);
    let (core, pre_opt) = match no_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (no_build, None),
    };
    if core.is_empty() {
        return Err(format!("invalid firmware version `{raw}`"));
    }
    let mut nums = Vec::new();
    for part in core.split('.') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!(
                "invalid numeric component `{part}` in firmware version `{raw}`"
            ));
        }
        let n = part
            .parse::<u64>()
            .map_err(|_| format!("version component `{part}` overflows u64 in `{raw}`"))?;
        nums.push(n);
    }
    let mut prerelease = Vec::new();
    if let Some(pre) = pre_opt {
        if pre.is_empty() {
            return Err(format!("empty pre-release suffix in version `{raw}`"));
        }
        for part in pre.split('.') {
            if part.is_empty() {
                return Err(format!("empty pre-release identifier in version `{raw}`"));
            }
            if part.bytes().all(|b| b.is_ascii_digit()) {
                let n = part.parse::<u64>().map_err(|_| {
                    format!("pre-release numeric identifier `{part}` overflows u64 in `{raw}`")
                })?;
                prerelease.push(PreId::Num(n));
            } else {
                prerelease.push(PreId::Alpha(part.to_string()));
            }
        }
    }
    Ok(ParsedVersion { nums, prerelease })
}

/// Compares two firmware version strings (`candidate` vs `baseline`).
pub fn compare_firmware_versions(baseline: &str, candidate: &str) -> Result<Ordering, String> {
    let base = parse_version_internal(baseline)?;
    let cand = parse_version_internal(candidate)?;
    Ok(cand.cmp(&base))
}

fn find_esp_app_desc(image: &[u8]) -> Option<EspAppDescriptor> {
    // Check standalone Espressif app image first segment payload (24-byte header + 8-byte seg header = offset 32).
    if image.len() >= 32 + 256
        && image[0] == 0xE9
        && let Ok(Some(desc)) = parse_esp_app_desc(&image[32..32 + 256])
    {
        return Some(desc);
    }
    // Check at 0x0 directly if raw segment bytes were passed.
    if image.len() >= 256
        && let Ok(Some(desc)) = parse_esp_app_desc(&image[..256])
    {
        return Some(desc);
    }
    None
}

struct TargetManifestOutcome {
    format: String,
    verified: bool,
    extracted_version: Option<String>,
    violation: Option<String>,
}

fn verify_target_manifest_bytes(
    manifest_bytes: &[u8],
    target_sha256: &str,
    target_crc32c: &str,
    target_size: u64,
) -> Result<TargetManifestOutcome, String> {
    let val: Value = serde_json::from_slice(manifest_bytes)
        .map_err(|e| format!("parsing target_manifest JSON: {e}"))?;
    let fmt = val
        .get("format")
        .and_then(Value::as_str)
        .ok_or_else(|| "target_manifest is missing string `format` field".to_string())?;
    let ver = val.get("version").and_then(Value::as_u64);
    if ver != Some(1) {
        return Err(format!(
            "target_manifest `{fmt}` has unsupported version {ver:?} (expected 1)"
        ));
    }

    match fmt {
        "gaia.ota-manifest" => {
            let entries = val
                .get("entries")
                .and_then(Value::as_array)
                .ok_or_else(|| "gaia.ota-manifest is missing `entries` array".to_string())?;
            if entries.is_empty() {
                return Ok(TargetManifestOutcome {
                    format: fmt.into(),
                    verified: false,
                    extracted_version: None,
                    violation: Some("gaia.ota-manifest contains zero entries".into()),
                });
            }
            let matched = entries
                .iter()
                .find(|e| e.get("sha256").and_then(Value::as_str) == Some(target_sha256));
            let Some(entry) = matched else {
                return Ok(TargetManifestOutcome {
                    format: fmt.into(),
                    verified: false,
                    extracted_version: None,
                    violation: Some(format!(
                        "gaia.ota-manifest has no entry matching target_image SHA-256 {target_sha256}"
                    )),
                });
            };
            if let Some(sz) = entry.get("size_bytes").and_then(Value::as_u64)
                && sz != target_size
            {
                return Ok(TargetManifestOutcome {
                    format: fmt.into(),
                    verified: false,
                    extracted_version: None,
                    violation: Some(format!(
                        "gaia.ota-manifest entry size_bytes={sz} does not match target_image ({target_size} B)"
                    )),
                });
            }
            if let Some(crc) = entry.get("crc32c").and_then(Value::as_str)
                && !crc.eq_ignore_ascii_case(target_crc32c)
            {
                return Ok(TargetManifestOutcome {
                    format: fmt.into(),
                    verified: false,
                    extracted_version: None,
                    violation: Some(format!(
                        "gaia.ota-manifest entry crc32c={crc} does not match target_image ({target_crc32c})"
                    )),
                });
            }
            let extracted_version = entry
                .get("version")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
                .or_else(|| {
                    entry
                        .pointer("/ofw1/firmware_version")
                        .and_then(Value::as_u64)
                        .map(|n| n.to_string())
                });
            Ok(TargetManifestOutcome {
                format: fmt.into(),
                verified: true,
                extracted_version,
                violation: None,
            })
        }
        "gaia.ota-bundle" => {
            let want_sha = val.get("sha256").and_then(Value::as_str).unwrap_or("");
            if want_sha != target_sha256 {
                return Ok(TargetManifestOutcome {
                    format: fmt.into(),
                    verified: false,
                    extracted_version: None,
                    violation: Some(format!(
                        "gaia.ota-bundle sha256 ({want_sha}) does not match target_image ({target_sha256})"
                    )),
                });
            }
            if let Some(sz) = val.get("total_bytes").and_then(Value::as_u64)
                && sz != target_size
            {
                return Ok(TargetManifestOutcome {
                    format: fmt.into(),
                    verified: false,
                    extracted_version: None,
                    violation: Some(format!(
                        "gaia.ota-bundle total_bytes ({sz}) does not match target_image ({target_size})"
                    )),
                });
            }
            if let Some(crc) = val.get("crc32c").and_then(Value::as_str)
                && !crc.eq_ignore_ascii_case(target_crc32c)
            {
                return Ok(TargetManifestOutcome {
                    format: fmt.into(),
                    verified: false,
                    extracted_version: None,
                    violation: Some(format!(
                        "gaia.ota-bundle crc32c ({crc}) does not match target_image ({target_crc32c})"
                    )),
                });
            }
            let extracted_version = val
                .get("firmware_version")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(String::from);
            Ok(TargetManifestOutcome {
                format: fmt.into(),
                verified: true,
                extracted_version,
                violation: None,
            })
        }
        "gaia.ofw1-header" => {
            let payload_len = val.get("payload_len").and_then(Value::as_u64).unwrap_or(0);
            if payload_len != target_size {
                return Ok(TargetManifestOutcome {
                    format: fmt.into(),
                    verified: false,
                    extracted_version: None,
                    violation: Some(format!(
                        "gaia.ofw1-header payload_len ({payload_len}) does not match target_image ({target_size})"
                    )),
                });
            }
            let extracted_version = val
                .get("firmware_version")
                .and_then(Value::as_u64)
                .map(|n| n.to_string());
            Ok(TargetManifestOutcome {
                format: fmt.into(),
                verified: true,
                extracted_version,
                violation: None,
            })
        }
        "gaia.firmware-manifest" => {
            let want_sha = val
                .pointer("/image/sha256")
                .and_then(Value::as_str)
                .unwrap_or("");
            if want_sha != target_sha256 {
                return Ok(TargetManifestOutcome {
                    format: fmt.into(),
                    verified: false,
                    extracted_version: None,
                    violation: Some(format!(
                        "gaia.firmware-manifest image.sha256 ({want_sha}) does not match target_image ({target_sha256})"
                    )),
                });
            }
            if let Some(sz) = val.pointer("/image/size_bytes").and_then(Value::as_u64)
                && sz != target_size
            {
                return Ok(TargetManifestOutcome {
                    format: fmt.into(),
                    verified: false,
                    extracted_version: None,
                    violation: Some(format!(
                        "gaia.firmware-manifest image.size_bytes ({sz}) does not match target_image ({target_size})"
                    )),
                });
            }
            Ok(TargetManifestOutcome {
                format: fmt.into(),
                verified: true,
                extracted_version: None,
                violation: None,
            })
        }
        other => Err(format!(
            "unsupported target_manifest format `{other}` (expected gaia.ota-manifest, gaia.ota-bundle, gaia.ofw1-header, or gaia.firmware-manifest v1)"
        )),
    }
}

fn load_delta_dir(delta_dir: &Path) -> Result<(OtaDeltaManifest, Vec<u8>), String> {
    if !delta_dir.is_dir() {
        return Err("ota-delta root is not a directory".into());
    }
    let mut entries: Vec<_> = std::fs::read_dir(delta_dir)
        .map_err(|e| format!("reading ota-delta directory: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating ota-delta directory: {e}"))?;
    entries.sort_by_key(|e| e.file_name());

    let mut found = BTreeSet::new();
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("non-UTF-8 filename in ota-delta tree".into());
        };
        let meta = std::fs::symlink_metadata(entry.path())
            .map_err(|e| format!("stat `{name_str}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "symlink `{name_str}` is forbidden in ota-delta tree"
            ));
        }
        if !meta.is_file() {
            return Err(format!(
                "non-regular file `{name_str}` is forbidden in ota-delta tree"
            ));
        }
        found.insert(name_str.to_string());
    }

    let allowed: BTreeSet<String> = [
        DELTA_MANIFEST_FILE.to_string(),
        DELTA_PAYLOAD_FILE.to_string(),
    ]
    .into_iter()
    .collect();
    if found != allowed {
        return Err(format!(
            "ota-delta tree must contain exactly `{DELTA_MANIFEST_FILE}` and `{DELTA_PAYLOAD_FILE}`, found {:?}",
            found
        ));
    }

    let man_bytes = std::fs::read(delta_dir.join(DELTA_MANIFEST_FILE))
        .map_err(|e| format!("reading `{DELTA_MANIFEST_FILE}`: {e}"))?;
    let manifest: OtaDeltaManifest = serde_json::from_slice(&man_bytes)
        .map_err(|e| format!("parsing `{DELTA_MANIFEST_FILE}`: {e}"))?;
    let payload = std::fs::read(delta_dir.join(DELTA_PAYLOAD_FILE))
        .map_err(|e| format!("reading `{DELTA_PAYLOAD_FILE}`: {e}"))?;
    Ok((manifest, payload))
}

/// Pure-Rust offline verifier for an OTA upgrade chain (`v1` + `ota-delta` ->
/// reconstructed `v2` == `target_image`), checking every block's Castagnoli
/// CRC-32C, bit-for-bit SHA-256 equality, optional `target_manifest`, `OFW1`
/// compatibility, and strict anti-downgrade (`v2 > v1`).
///
/// Structural/I/O/malformed-input errors return `Err(...)`. Semantic chain
/// violations (corrupted CRC-32C, target mismatch, manifest mismatch,
/// anti-downgrade failure, OFW1 target mismatch) are captured in
/// `report.violations` with `verified: false, passed: false` so callers can
/// either fail closed or inspect the structured report.
pub fn verify_ota_chain_dir(
    base_bytes: &[u8],
    delta_dir: &Path,
    target_bytes: &[u8],
    target_manifest_bytes: Option<&[u8]>,
    opts: &OtaVerifyChainOptions,
) -> Result<OtaVerifyChainReport, String> {
    if base_bytes.is_empty() {
        return Err("baseline firmware image is empty".into());
    }
    if target_bytes.is_empty() {
        return Err("target firmware image is empty".into());
    }

    let (manifest, payload) = load_delta_dir(delta_dir)?;

    let base_sha256 = Digest::of_bytes(base_bytes).hex();
    let base_crc32c = fmt_crc32c(crc32c(base_bytes));
    let target_sha256 = Digest::of_bytes(target_bytes).hex();
    let target_crc32c = fmt_crc32c(crc32c(target_bytes));

    let mut violations = Vec::new();

    // 1) Apply delta patch in memory, verifying every block's Castagnoli CRC-32C and SHA-256.
    let (reconstructed_sha256, reconstructed_crc32c, crc32c_verified_blocks, bit_for_bit_match) =
        match apply_ota_delta(base_bytes, &manifest, &payload) {
            Ok(reconstructed) => {
                let rec_sha = Digest::of_bytes(&reconstructed).hex();
                let rec_crc = fmt_crc32c(crc32c(&reconstructed));
                let exact = reconstructed == target_bytes
                    && rec_sha == target_sha256
                    && rec_crc == target_crc32c;
                if !exact {
                    violations.push(format!(
                        "reconstructed v2 image ({} B, sha256={rec_sha}) is not bit-for-bit identical to target_image ({} B, sha256={target_sha256})",
                        reconstructed.len(),
                        target_bytes.len()
                    ));
                }
                (rec_sha, rec_crc, manifest.total_blocks, exact)
            }
            Err(e) => {
                violations.push(format!("delta apply/CRC-32C verification failed: {e}"));
                (String::new(), String::new(), 0, false)
            }
        };
    let crc32c_all_blocks_verified =
        crc32c_verified_blocks == manifest.total_blocks && manifest.total_blocks > 0;

    // 2) Optional target_manifest verification.
    let (target_manifest_checked, target_manifest_format, target_manifest_verified, man_version) =
        match target_manifest_bytes {
            Some(bytes) => {
                let out = verify_target_manifest_bytes(
                    bytes,
                    &target_sha256,
                    &target_crc32c,
                    target_bytes.len() as u64,
                )?;
                if let Some(v) = out.violation {
                    violations.push(v);
                }
                (true, Some(out.format), out.verified, out.extracted_version)
            }
            None => (false, None, false, None),
        };

    // 3) OFW1 header/trailer integrity + cross-target compatibility.
    let base_ofw1: Option<Ofw1HeaderInfo> = match detect_and_verify_ofw1(base_bytes) {
        Ok(Some((info, _))) => Some(info),
        Ok(None) => None,
        Err(e) => {
            violations.push(format!("baseline OFW1 header invalid: {e}"));
            None
        }
    };
    let target_ofw1: Option<Ofw1HeaderInfo> = match detect_and_verify_ofw1(target_bytes) {
        Ok(Some((info, _))) => Some(info),
        Ok(None) => None,
        Err(e) => {
            violations.push(format!("target OFW1 header invalid: {e}"));
            None
        }
    };
    if let (Some(b), Some(t)) = (&base_ofw1, &target_ofw1)
        && b.target_id != t.target_id
    {
        violations.push(format!(
            "OFW1 target_id mismatch: baseline is `{}` but target is `{}`",
            b.target_id, t.target_id
        ));
    }

    // 4) Resolve baseline (v1) and target (v2) versions and enforce strict anti-downgrade.
    let resolve_ver = |explicit: &Option<String>,
                       ofw1: &Option<Ofw1HeaderInfo>,
                       img: &[u8],
                       manifest_ver: Option<String>|
     -> (Option<String>, Option<String>) {
        if let Some(s) = explicit.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return (Some(s.to_string()), Some("explicit".into()));
        }
        if let Some(m) = manifest_ver
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return (Some(m.to_string()), Some("target_manifest".into()));
        }
        if let Some(o) = ofw1 {
            return (Some(o.firmware_version.to_string()), Some("ofw1".into()));
        }
        if let Some(desc) = find_esp_app_desc(img)
            && !desc.version.trim().is_empty()
        {
            return (Some(desc.version), Some("esp_app_desc".into()));
        }
        (None, None)
    };

    let (base_version, base_version_source) =
        resolve_ver(&opts.base_version, &base_ofw1, base_bytes, None);
    let (target_version, target_version_source) = resolve_ver(
        &opts.target_version,
        &target_ofw1,
        target_bytes,
        man_version,
    );

    let (version_comparison, anti_downgrade_passed) = match (&base_version, &target_version) {
        (Some(bv), Some(tv)) => match compare_firmware_versions(bv, tv) {
            Ok(Ordering::Greater) => (VersionComparison::Upgrade, true),
            Ok(Ordering::Equal) => {
                if opts.require_version_bump {
                    violations.push(format!(
                        "anti-downgrade violation: target version `{tv}` is equal to baseline version `{bv}` (strict bump v2 > v1 required)"
                    ));
                    (VersionComparison::Equal, false)
                } else {
                    (VersionComparison::Equal, true)
                }
            }
            Ok(Ordering::Less) => {
                violations.push(format!(
                    "anti-downgrade violation: target version `{tv}` is older than baseline version `{bv}`"
                ));
                (VersionComparison::Downgrade, false)
            }
            Err(e) => {
                violations.push(format!("version comparison failed: {e}"));
                (VersionComparison::Missing, false)
            }
        },
        _ => {
            if opts.require_version_bump {
                violations.push(format!(
                    "anti-downgrade violation: cannot verify strict version bump (base_version={:?}, target_version={:?})",
                    base_version, target_version
                ));
                (VersionComparison::Missing, false)
            } else {
                (VersionComparison::Unchecked, true)
            }
        }
    };

    // Also cross-check OFW1 monotonic u32 versions directly if both are present and explicit strings differed.
    if let (Some(b), Some(t)) = (&base_ofw1, &target_ofw1) {
        if t.firmware_version < b.firmware_version {
            violations.push(format!(
                "OFW1 anti-downgrade violation: target firmware_version ({}) < baseline firmware_version ({})",
                t.firmware_version, b.firmware_version
            ));
        } else if opts.require_version_bump && t.firmware_version == b.firmware_version {
            violations.push(format!(
                "OFW1 anti-downgrade violation: target firmware_version ({}) == baseline firmware_version ({}) (strict bump required)",
                t.firmware_version, b.firmware_version
            ));
        }
    }

    let ok = violations.is_empty()
        && bit_for_bit_match
        && crc32c_all_blocks_verified
        && anti_downgrade_passed
        && (!target_manifest_checked || target_manifest_verified);

    Ok(OtaVerifyChainReport {
        format: OTA_VERIFY_CHAIN_FORMAT.into(),
        version: OTA_VERIFY_CHAIN_VERSION,
        verified: ok,
        passed: ok,
        block_size: manifest.block_size,
        base_size_bytes: base_bytes.len() as u64,
        base_sha256,
        base_crc32c,
        target_size_bytes: target_bytes.len() as u64,
        target_sha256,
        target_crc32c,
        reconstructed_sha256,
        reconstructed_crc32c,
        delta_payload_size_bytes: manifest.payload_size_bytes,
        delta_payload_sha256: manifest.payload_sha256,
        delta_payload_crc32c: manifest.payload_crc32c,
        total_blocks: manifest.total_blocks,
        copied_blocks: manifest.copied_blocks,
        written_blocks: manifest.written_blocks,
        crc32c_verified_blocks,
        crc32c_all_blocks_verified,
        savings_bytes: manifest.savings_bytes,
        savings_pct_x10: manifest.savings_pct_x10,
        bit_for_bit_match,
        target_manifest_checked,
        target_manifest_format,
        target_manifest_verified,
        base_version,
        base_version_source,
        target_version,
        target_version_source,
        require_version_bump: opts.require_version_bump,
        version_comparison,
        anti_downgrade_passed,
        base_ofw1_target_id: base_ofw1.as_ref().map(|o| o.target_id.clone()),
        target_ofw1_target_id: target_ofw1.as_ref().map(|o| o.target_id.clone()),
        base_ofw1_version: base_ofw1.map(|o| o.firmware_version),
        target_ofw1_version: target_ofw1.map(|o| o.firmware_version),
        violations,
    })
}

/// Renders a deterministic, PR-ready Markdown summary (`ota-verify-chain.md`)
/// with zero host paths and zero timestamps.
pub fn render_ota_verify_chain_markdown(report: &OtaVerifyChainReport) -> String {
    let mut out = String::with_capacity(1024);
    let badge = if report.verified { "PASS" } else { "FAIL" };
    let _ = writeln!(out, "# Gaia OTA Upgrade Chain Verification — **{badge}**\n");
    let _ = writeln!(
        out,
        "- Block size: `{} B` | Blocks: {} total ({} copied, {} written) | CRC-32C verified: `{}/{}`",
        report.block_size,
        report.total_blocks,
        report.copied_blocks,
        report.written_blocks,
        report.crc32c_verified_blocks,
        report.total_blocks
    );
    let _ = writeln!(
        out,
        "- Delta payload: `{} B` vs target `{} B` (savings: `{:+} B`, `{}.{}%`)",
        report.delta_payload_size_bytes,
        report.target_size_bytes,
        report.savings_bytes,
        report.savings_pct_x10 / 10,
        (report.savings_pct_x10 % 10).abs()
    );
    let _ = writeln!(
        out,
        "- Bit-for-bit SHA-256 match: `{}` (`reconstructed == target`)",
        if report.bit_for_bit_match {
            "yes"
        } else {
            "no"
        }
    );
    let _ = writeln!(
        out,
        "- Anti-downgrade (`v2 > v1`): `{}` (`{}` -> `{}`, status=`{}`)",
        if report.anti_downgrade_passed {
            "PASS"
        } else {
            "FAIL"
        },
        report.base_version.as_deref().unwrap_or("-"),
        report.target_version.as_deref().unwrap_or("-"),
        report.version_comparison.as_str()
    );
    if report.target_manifest_checked {
        let _ = writeln!(
            out,
            "- Target manifest (`{}`): `{}`",
            report.target_manifest_format.as_deref().unwrap_or("-"),
            if report.target_manifest_verified {
                "VERIFIED"
            } else {
                "FAILED"
            }
        );
    }
    let _ = writeln!(out, "\n| Artifact | Size (B) | CRC-32C | SHA-256 |");
    let _ = writeln!(out, "| :--- | ---: | :--- | :--- |");
    let _ = writeln!(
        out,
        "| Baseline (`v1`) | {} | `{}` | `{}` |",
        report.base_size_bytes, report.base_crc32c, report.base_sha256
    );
    let _ = writeln!(
        out,
        "| Delta (`delta.bin`) | {} | `{}` | `{}` |",
        report.delta_payload_size_bytes, report.delta_payload_crc32c, report.delta_payload_sha256
    );
    let _ = writeln!(
        out,
        "| Target (`v2`) | {} | `{}` | `{}` |",
        report.target_size_bytes, report.target_crc32c, report.target_sha256
    );
    let _ = writeln!(
        out,
        "| Reconstructed (`v1 + delta`) | {} | `{}` | `{}` |",
        report.target_size_bytes,
        if report.reconstructed_crc32c.is_empty() {
            "-"
        } else {
            &report.reconstructed_crc32c
        },
        if report.reconstructed_sha256.is_empty() {
            "-"
        } else {
            &report.reconstructed_sha256
        }
    );

    if !report.violations.is_empty() {
        out.push_str("\n## Violations\n\n");
        for v in &report.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn run_ota_verify_chain(
    step_name: &'static str,
    store: &str,
    base_image: Artifact,
    delta: Tree,
    target_image: Artifact,
    target_manifest: Option<&Artifact>,
    base_version: &str,
    target_version: &str,
    require_version_bump: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(step_name))?;
    let fail = |msg: String| StepError::body(step_name, msg);

    let base_obj = base_image
        .object
        .object_ref()
        .ok_or_else(|| fail("`base_image` artifact is not in the store".into()))?;
    let delta_obj = delta
        .object
        .object_ref()
        .ok_or_else(|| fail("`delta` tree is not in the store".into()))?;
    let target_obj = target_image
        .object
        .object_ref()
        .ok_or_else(|| fail("`target_image` artifact is not in the store".into()))?;
    let man_obj = match target_manifest {
        Some(a) => Some(
            a.object
                .object_ref()
                .ok_or_else(|| fail("`target_manifest` artifact is not in the store".into()))?,
        ),
        None => None,
    };

    let bv_trim = base_version.trim();
    let tv_trim = target_version.trim();

    let mut key = KeyBuilder::new(step_name, RECIPE_VERSION)
        .config("base_version", bv_trim)
        .config("target_version", tv_trim)
        .config("require_version_bump", require_version_bump.to_string())
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("base_image", base_obj.digest)
        .input("delta", delta_obj.digest)
        .input("target_image", target_obj.digest);
    if let Some(o) = man_obj {
        key = key.input("target_manifest", o.digest);
    }

    let made = Step::new(&store, cx, step_name, key.finish()).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let base_file = resolve_artifact_file(&store.path(&base_obj)).map_err(fail)?;
            let target_file = resolve_artifact_file(&store.path(&target_obj)).map_err(fail)?;
            let base_bytes = std::fs::read(&base_file)
                .map_err(|e| fail(format!("reading baseline firmware image: {e}")))?;
            let target_bytes = std::fs::read(&target_file)
                .map_err(|e| fail(format!("reading target firmware image: {e}")))?;
            let man_bytes = match man_obj {
                Some(o) => {
                    let f = resolve_artifact_file(&store.path(&o)).map_err(fail)?;
                    Some(
                        std::fs::read(&f)
                            .map_err(|e| fail(format!("reading target_manifest: {e}")))?,
                    )
                }
                None => None,
            };

            let opts = OtaVerifyChainOptions {
                base_version: (!bv_trim.is_empty()).then(|| bv_trim.to_string()),
                target_version: (!tv_trim.is_empty()).then(|| tv_trim.to_string()),
                require_version_bump,
            };
            let report = verify_ota_chain_dir(
                &base_bytes,
                &store.path(&delta_obj),
                &target_bytes,
                man_bytes.as_deref(),
                &opts,
            )
            .map_err(fail)?;

            if fail_on_violation && !report.verified {
                return Err(fail(format!(
                    "OTA upgrade chain verification failed ({} violation(s)):\n  - {}",
                    report.violations.len(),
                    report.violations.join("\n  - ")
                )));
            }

            let mut json = serde_json::to_string_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            json.push('\n');
            let md = render_ota_verify_chain_markdown(&report);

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

/// Verifies an OTA firmware upgrade chain (`v1` + `ota-delta` -> `v2`),
/// validating every block's Castagnoli CRC-32C, proving bit-for-bit SHA-256
/// equality with `target_image`, verifying optional `target_manifest`, and
/// enforcing anti-downgrade (`v2 > v1`).
#[node(
    id = "gaia.firmware.ota-verify-chain",
    inputs(
        store,
        base_image,
        delta,
        target_image,
        target_manifest,
        base_version,
        target_version,
        require_version_bump,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_ota_verify_chain(
    store: &str,
    base_image: Artifact,
    delta: Tree,
    target_image: Artifact,
    target_manifest: Option<&Artifact>,
    base_version: &str,
    target_version: &str,
    require_version_bump: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    run_ota_verify_chain(
        GEN_NAME,
        store,
        base_image,
        delta,
        target_image,
        target_manifest,
        base_version,
        target_version,
        require_version_bump,
        fail_on_violation,
        cx,
    )
}

/// Fail-closed CI gate verifying an OTA upgrade chain (`v1` + `ota-delta` ->
/// `v2`): validates every 4 KiB block's Castagnoli CRC-32C, proves bit-for-bit
/// SHA-256 reconstruction, checks optional `target_manifest`, and enforces
/// anti-downgrade (`v2 > v1`).
#[node(
    id = "gaia.check.ota-verify-chain",
    inputs(
        store,
        base_image,
        delta,
        target_image,
        target_manifest,
        base_version,
        target_version,
        require_version_bump
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_ota_verify_chain(
    store: &str,
    base_image: Artifact,
    delta: Tree,
    target_image: Artifact,
    target_manifest: Option<&Artifact>,
    base_version: &str,
    target_version: &str,
    require_version_bump: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    run_ota_verify_chain(
        CHECK_NAME,
        store,
        base_image,
        delta,
        target_image,
        target_manifest,
        base_version,
        target_version,
        require_version_bump,
        true,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ofw1::{Ofw1Location, stamp_ofw1_image};
    use crate::ota::firmware_ota_bundle;
    use crate::ota_delta::firmware_ota_delta;

    fn make_image(seed: u8, len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| ((i as u32).wrapping_mul(31).wrapping_add(u32::from(seed)) & 0xFF) as u8)
            .collect()
    }

    #[test]
    fn verifies_4k_ota_delta_chain_bit_for_bit_crc32c_and_anti_downgrade_reproducibly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let store_a = Store::open(root.join("store-a")).expect("store a");
        let store_b = Store::open(root.join("store-b")).expect("store b");
        let sa = root.join("store-a").display().to_string();
        let sb = root.join("store-b").display().to_string();

        // Build v1 and v2 OFW1-stamped firmware images (~24 KiB, only 1 of 6 blocks changed).
        let raw_v1 = make_image(11, 24 * 1024 - 40);
        let mut raw_v2 = raw_v1.clone();
        for b in &mut raw_v2[8192..8256] {
            *b ^= 0x5A;
        }
        let (v1_bytes, _) =
            stamp_ofw1_image(&raw_v1, "mcu-rv32", 1, 3, 1, Ofw1Location::Trailer).expect("v1 ofw1");
        let (v2_bytes, _) =
            stamp_ofw1_image(&raw_v2, "mcu-rv32", 1, 3, 2, Ofw1Location::Trailer).expect("v2 ofw1");

        let v1_path = root.join("fw-v1.bin");
        let v2_path = root.join("fw-v2.bin");
        std::fs::write(&v1_path, &v1_bytes).expect("write v1");
        std::fs::write(&v2_path, &v2_bytes).expect("write v2");

        let run_in = |store: &Store, sp: &str| {
            let a_v1 = Artifact {
                kind: ArtifactKind::parse("bin"),
                object: store.put_file(&v1_path).expect("put v1").into(),
            };
            let a_v2 = Artifact {
                kind: ArtifactKind::parse("bin"),
                object: store.put_file(&v2_path).expect("put v2").into(),
            };
            let (delta_tree, _) =
                firmware_ota_delta(sp, a_v1.clone(), a_v2.clone(), 4096, &Ctx::new())
                    .expect("build delta");
            let (_, bundle_manifest) = firmware_ota_bundle(
                sp,
                a_v2.clone(),
                "generic-board",
                "riscv32imac-unknown-none-elf",
                "1.1.0",
                4096,
                &Ctx::new(),
            )
            .expect("build ota bundle");

            check_ota_verify_chain(
                sp,
                a_v1,
                delta_tree,
                a_v2,
                Some(&bundle_manifest),
                "1.0.0",
                "",
                true,
                &Ctx::new(),
            )
            .expect("verify chain")
        };

        let (rep_a, md_a) = run_in(&store_a, &sa);
        let (rep_b, md_b) = run_in(&store_b, &sb);
        assert_eq!(
            rep_a.object, rep_b.object,
            "JSON must reproduce cross-store"
        );
        assert_eq!(
            md_a.object, md_b.object,
            "Markdown must reproduce cross-store"
        );

        let raw_json = std::fs::read_to_string(rep_a.object.path_in(&store_a).expect("rep path"))
            .expect("read rep");
        let report: OtaVerifyChainReport = serde_json::from_str(&raw_json).expect("parse rep");
        assert_eq!(report.format, OTA_VERIFY_CHAIN_FORMAT);
        assert_eq!(report.version, OTA_VERIFY_CHAIN_VERSION);
        assert!(report.verified);
        assert!(report.passed);
        assert_eq!(report.block_size, 4096);
        assert!(report.bit_for_bit_match);
        assert!(report.crc32c_all_blocks_verified);
        assert_eq!(report.crc32c_verified_blocks, report.total_blocks);
        assert!(report.copied_blocks >= 4, "most 4 KiB blocks copied");
        assert!(report.savings_bytes > 0);
        assert!(report.target_manifest_checked);
        assert!(report.target_manifest_verified);
        assert_eq!(
            report.target_manifest_format.as_deref(),
            Some("gaia.ota-bundle")
        );
        assert_eq!(report.base_version.as_deref(), Some("1.0.0"));
        assert_eq!(report.target_version.as_deref(), Some("1.1.0"));
        assert_eq!(report.version_comparison, VersionComparison::Upgrade);
        assert!(report.anti_downgrade_passed);
        assert_eq!(report.base_ofw1_version, Some(1));
        assert_eq!(report.target_ofw1_version, Some(2));
        assert!(report.violations.is_empty());

        let md = std::fs::read_to_string(md_a.object.path_in(&store_a).expect("md path"))
            .expect("read md");
        assert!(md.contains("PASS"));
        assert!(md.contains("1.0.0"));
        assert!(md.contains("1.1.0"));
        assert!(!md.contains(&root.display().to_string()));
    }

    #[test]
    fn fails_closed_on_downgrade_equal_version_crc_tamper_wrong_target_and_cross_board_ofw1() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let store = Store::open(root.join("store")).expect("store");
        let sp = root.join("store").display().to_string();

        let raw_v1 = make_image(3, 12 * 1024 - 40);
        let mut raw_v2 = raw_v1.clone();
        raw_v2[4096] ^= 0xFF;
        let (v1_bytes, _) =
            stamp_ofw1_image(&raw_v1, "board-a", 1, 2, 10, Ofw1Location::Trailer).expect("v1");
        let (v2_bytes, _) =
            stamp_ofw1_image(&raw_v2, "board-a", 1, 2, 11, Ofw1Location::Trailer).expect("v2");
        let (v2_wrong_board, _) =
            stamp_ofw1_image(&raw_v2, "board-b", 1, 2, 11, Ofw1Location::Trailer).expect("v2b");

        let put = |name: &str, data: &[u8]| {
            let p = root.join(name);
            std::fs::write(&p, data).expect("write");
            Artifact {
                kind: ArtifactKind::parse("bin"),
                object: store.put_file(&p).expect("put").into(),
            }
        };

        let a_v1 = put("v1.bin", &v1_bytes);
        let a_v2 = put("v2.bin", &v2_bytes);
        let a_v2b = put("v2b.bin", &v2_wrong_board);

        let (delta_tree, _) =
            firmware_ota_delta(&sp, a_v1.clone(), a_v2.clone(), 4096, &Ctx::new()).expect("delta");

        // 1) Downgrade (1.2.0 -> 1.1.0) must fail closed.
        let err_down = check_ota_verify_chain(
            &sp,
            a_v1.clone(),
            delta_tree.clone(),
            a_v2.clone(),
            None,
            "1.2.0",
            "1.1.0",
            true,
            &Ctx::new(),
        )
        .expect_err("downgrade must fail closed");
        assert!(
            err_down.to_string().contains("older than baseline"),
            "{err_down}"
        );

        // 2) Equal version (1.1.0 -> 1.1.0) with require_version_bump=true must fail closed.
        let err_eq = check_ota_verify_chain(
            &sp,
            a_v1.clone(),
            delta_tree.clone(),
            a_v2.clone(),
            None,
            "1.1.0",
            "1.1.0",
            true,
            &Ctx::new(),
        )
        .expect_err("equal version must fail closed");
        assert!(err_eq.to_string().contains("equal to baseline"), "{err_eq}");

        // 3) SemVer numeric ordering (0.9.0 -> 0.10.0) MUST pass (not lexicographic!).
        check_ota_verify_chain(
            &sp,
            a_v1.clone(),
            delta_tree.clone(),
            a_v2.clone(),
            None,
            "0.9.0",
            "0.10.0",
            true,
            &Ctx::new(),
        )
        .expect("0.10.0 > 0.9.0 must pass");

        // 4) Wrong target_image (does not match reconstructed v2) must fail closed.
        let err_target = check_ota_verify_chain(
            &sp,
            a_v1.clone(),
            delta_tree.clone(),
            a_v2b.clone(),
            None,
            "1.0.0",
            "1.1.0",
            true,
            &Ctx::new(),
        )
        .expect_err("target mismatch must fail closed");
        assert!(
            err_target.to_string().contains("bit-for-bit identical"),
            "{err_target}"
        );

        // 5) Corrupted delta.bin byte (breaks block CRC-32C & SHA-256) must fail closed.
        let delta_src = delta_tree.object.path_in(&store).expect("delta path");
        let tampered_dir = root.join("tampered-delta");
        std::fs::create_dir_all(&tampered_dir).expect("mkdir");
        std::fs::write(
            tampered_dir.join(DELTA_MANIFEST_FILE),
            std::fs::read(delta_src.join(DELTA_MANIFEST_FILE)).expect("read man"),
        )
        .expect("write man");
        let mut bad_pay = std::fs::read(delta_src.join(DELTA_PAYLOAD_FILE)).expect("read pay");
        bad_pay[0] ^= 0x01;
        std::fs::write(tampered_dir.join(DELTA_PAYLOAD_FILE), &bad_pay).expect("write bad pay");
        let bad_tree = Tree {
            object: store.put_tree(&tampered_dir).expect("put bad tree").into(),
            entries: Vec::new(),
        };
        let err_crc = check_ota_verify_chain(
            &sp,
            a_v1.clone(),
            bad_tree,
            a_v2.clone(),
            None,
            "1.0.0",
            "1.1.0",
            true,
            &Ctx::new(),
        )
        .expect_err("tampered delta must fail closed");
        assert!(
            err_crc.to_string().contains("delta apply/CRC-32C"),
            "{err_crc}"
        );

        // 6) Cross-board OFW1 target_id mismatch even with valid delta must fail closed.
        let (cross_delta, _) =
            firmware_ota_delta(&sp, a_v1.clone(), a_v2b.clone(), 4096, &Ctx::new())
                .expect("cross delta");
        let err_cross = check_ota_verify_chain(
            &sp,
            a_v1.clone(),
            cross_delta.clone(),
            a_v2b.clone(),
            None,
            "1.0.0",
            "1.1.0",
            true,
            &Ctx::new(),
        )
        .expect_err("cross-board OFW1 must fail closed");
        assert!(
            err_cross.to_string().contains("OFW1 target_id mismatch"),
            "{err_cross}"
        );

        // 7) Report-only mode (`fail_on_violation = false`) still emits structured failed JSON.
        let (rep_only, _) = firmware_ota_verify_chain(
            &sp,
            a_v1,
            cross_delta,
            a_v2b,
            None,
            "1.0.0",
            "1.1.0",
            true,
            false,
            &Ctx::new(),
        )
        .expect("report-only emits JSON");
        let rep_val: OtaVerifyChainReport = serde_json::from_slice(
            &std::fs::read(rep_only.object.path_in(&store).expect("path")).expect("read"),
        )
        .expect("parse");
        assert!(!rep_val.verified);
        assert!(!rep_val.passed);
        assert!(!rep_val.violations.is_empty());
    }
}
