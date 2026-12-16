//! `gaia.check.release-verify`: pure-Rust, zero-unsafe, fail-closed offline
//! verifier for a produced `release/` tree (`gaia.report.firmware-release`).
//!
//! Verifies:
//! 1. `SHA256SUMS` is present, well-formed, and every listed relative file
//!    matches its actual on-disk SHA-256 digest.
//! 2. Zero missing files, zero unexpected extra files, and zero symlinks inside
//!    the release tree.
//! 3. When a minisign signature (`signature` input or embedded
//!    `SHA256SUMS.minisig`) OR `trusted` public keys are provided, verifies the
//!    minisign signature over `SHA256SUMS` (fail-closed if one is given without
//!    the other, or if the signature does not match a trusted key).
//! 4. When `sbom.json` is present, validates it as a well-formed
//!    `gaia.cargo-sbom` v1 artifact (`counts.total == packages.len()`).
//! 5. When `fleet-manifest.json` is present, validates it as a well-formed
//!    `gaia.firmware-bundle` v1 artifact.

use crate::bundle::{BUNDLE_FORMAT, BUNDLE_VERSION, FirmwareBundle};
use crate::clip_bundle::{
    CLIP_BUNDLE_FORMAT, CLIP_BUNDLE_VERSION, ClipManifest, validate_frame_geometry,
};
use crate::firmware_sbom::{
    FIRMWARE_SBOM_RELEASE_FILE, FirmwareSbom, SbomVerifyPolicy, validate_firmware_sbom,
};
use crate::flash_manifest::{FLASH_MANIFEST_FILE, verify_flash_manifest_in_tree};
use crate::ota_manifest::{OTA_CATALOG_FILE, verify_ota_manifest_in_tree};
use crate::release::{
    BLOAT_DIFF_RELEASE_FILE, BLOAT_DIFF_SVG_RELEASE_FILE, CLIP_MANIFEST_RELEASE_FILE,
    ELF_REPRO_RELEASE_FILE, ELF_STRINGS_AUDIT_RELEASE_FILE, IMAGE_INSPECT_RELEASE_FILE,
    IMAGE_INSPECT_SVG_RELEASE_FILE, MEMORY_BUDGET_RELEASE_FILE, MEMORY_BUDGET_SVG_RELEASE_FILE,
    STACK_BUDGET_RELEASE_FILE, STACK_BUDGET_SVG_RELEASE_FILE, SYMBOL_AUDIT_RELEASE_FILE,
    WEB_BUNDLE_MANIFEST_RELEASE_FILE,
};
use crate::release_html::sanitize_inline_svg;
use crate::sbom::{CargoSbom, SBOM_FORMAT, SBOM_VERSION};
use crate::web_bundle::{WebBundleManifest, validate_web_bundle_manifest};
use daedalus::prelude::*;
use gaia_sign::minisign::{self, PublicKey};
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

const NAME: &str = "gaia.check.release-verify";
const RECIPE_VERSION: u32 = 12;
const REPORT_FILE: &str = "release-verify.json";
const SUMS_NAME: &str = "SHA256SUMS";
const EMBEDDED_SIG_NAME: &str = "SHA256SUMS.minisig";

/// Schema identifier of [`ReleaseVerifyReport`].
pub const RELEASE_VERIFY_FORMAT: &str = "gaia.release-verify";
/// Schema version of [`ReleaseVerifyReport`].
pub const RELEASE_VERIFY_VERSION: u32 = 1;

/// One verified file inside a release tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedReleaseFile {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Deterministic offline release verification report (`release-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub sha256sums_sha256: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub signature_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_key_id: Option<String>,
    pub sbom_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sbom_package_count: Option<usize>,
    #[serde(default)]
    pub flash_manifest_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_manifest_image_count: Option<usize>,
    #[serde(default)]
    pub ota_manifest_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ota_manifest_entry_count: Option<usize>,
    #[serde(default)]
    pub section_map_verified: bool,
    #[serde(default)]
    pub clip_manifest_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_manifest_frame_count: Option<u32>,
    #[serde(default)]
    pub elf_repro_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elf_repro_reproducible: Option<bool>,
    #[serde(default)]
    pub web_bundle_manifest_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_bundle_asset_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_bundle_total_bytes: Option<u64>,
    #[serde(default)]
    pub image_inspect_verified: bool,
    #[serde(default)]
    pub image_inspect_svg_verified: bool,
    #[serde(default)]
    pub bloat_diff_verified: bool,
    #[serde(default)]
    pub bloat_diff_svg_verified: bool,
    #[serde(default)]
    pub symbol_audit_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_audit_offending_count: Option<usize>,
    #[serde(default)]
    pub firmware_sbom_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware_sbom_component_count: Option<usize>,
    #[serde(default)]
    pub memory_budget_verified: bool,
    #[serde(default)]
    pub memory_budget_svg_verified: bool,
    #[serde(default)]
    pub stack_budget_verified: bool,
    #[serde(default)]
    pub stack_budget_svg_verified: bool,
    #[serde(default)]
    pub elf_strings_audit_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elf_strings_audit_offending_count: Option<usize>,
    pub files: Vec<VerifiedReleaseFile>,
}

fn parse_trusted_keys(text: &str) -> Result<Vec<PublicKey>, String> {
    let lines: Vec<String> = text
        .lines()
        .flat_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("untrusted comment:") {
                Vec::new()
            } else {
                trimmed
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            }
        })
        .collect();
    if lines.is_empty() {
        return Err("no trusted public key given in `trusted`".into());
    }
    lines
        .iter()
        .map(|k| PublicKey::parse(k))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("invalid trusted public key: {e}"))
}

fn is_plain_relpath(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains('\\')
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

fn is_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn parse_sha256sums(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut entries = BTreeMap::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if raw_line.is_empty() {
            return Err(format!("SHA256SUMS line {line_no}: empty line"));
        }
        let Some((digest, rel)) = raw_line.split_once("  ") else {
            return Err(format!(
                "SHA256SUMS line {line_no}: expected `<sha256>  <relpath>`"
            ));
        };
        if !is_hex_sha256(digest) {
            return Err(format!(
                "SHA256SUMS line {line_no}: invalid SHA-256 digest `{digest}`"
            ));
        }
        if !is_plain_relpath(rel) {
            return Err(format!(
                "SHA256SUMS line {line_no}: unsafe relative path `{rel}`"
            ));
        }
        if rel == SUMS_NAME || rel == EMBEDDED_SIG_NAME {
            return Err(format!(
                "SHA256SUMS line {line_no}: `{rel}` must not be listed inside SHA256SUMS"
            ));
        }
        if entries
            .insert(rel.to_string(), digest.to_string())
            .is_some()
        {
            return Err(format!(
                "SHA256SUMS line {line_no}: duplicate entry `{rel}`"
            ));
        }
    }
    if entries.is_empty() {
        return Err("SHA256SUMS contains no entries".into());
    }
    Ok(entries)
}

fn collect_tree_files(
    root: &Path,
    rel_prefix: &str,
    out: &mut BTreeSet<String>,
) -> Result<(), String> {
    let dir = if rel_prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel_prefix)
    };
    let mut children: Vec<_> = std::fs::read_dir(&dir)
        .map_err(|e| format!("reading release directory `{rel_prefix}`: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating release directory `{rel_prefix}`: {e}"))?;
    children.sort_by_key(|e| e.file_name());

    for entry in children {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("non-UTF-8 filename in release tree".into());
        };
        let rel = if rel_prefix.is_empty() {
            name_str.to_string()
        } else {
            format!("{rel_prefix}/{name_str}")
        };
        let meta =
            std::fs::symlink_metadata(entry.path()).map_err(|e| format!("stat `{rel}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("symlink `{rel}` is forbidden in release tree"));
        }
        if meta.is_dir() {
            collect_tree_files(root, &rel, out)?;
        } else if meta.is_file() {
            out.insert(rel);
        } else {
            return Err(format!(
                "non-regular file `{rel}` is forbidden in release tree"
            ));
        }
    }
    Ok(())
}

/// Offline fail-closed verifier for a `release/` directory on disk.
///
/// - `signature_text`: optional external minisign signature over `SHA256SUMS`
///   (if `None`, an embedded `SHA256SUMS.minisig` inside `root` is used when present).
/// - `trusted`: optional trusted minisign public key(s) (single key, key file,
///   or comma/newline-separated base64 key lines). Fail-closed if a signature
///   is present without `trusted` or if `trusted` is given without a signature.
pub fn verify_release_dir(
    root: &Path,
    signature_text: Option<&str>,
    trusted: Option<&str>,
) -> Result<ReleaseVerifyReport, String> {
    if !root.is_dir() {
        return Err("release root is not a directory".into());
    }

    let mut disk_files = BTreeSet::new();
    collect_tree_files(root, "", &mut disk_files)?;

    if !disk_files.remove(SUMS_NAME) {
        return Err(format!("release tree is missing `{SUMS_NAME}`"));
    }

    let sums_path = root.join(SUMS_NAME);
    let sums_bytes =
        std::fs::read(&sums_path).map_err(|e| format!("reading `{SUMS_NAME}`: {e}"))?;
    let sums_text = std::str::from_utf8(&sums_bytes)
        .map_err(|_| format!("`{SUMS_NAME}` is not valid UTF-8"))?;
    let sums_sha = file_digest(&sums_path)
        .map_err(|e| format!("digesting `{SUMS_NAME}`: {e}"))?
        .hex();
    let expected = parse_sha256sums(sums_text)?;

    let has_embedded_sig = disk_files.contains(EMBEDDED_SIG_NAME);
    let trusted_trimmed = trusted.map(str::trim).filter(|s| !s.is_empty());

    let (signature_verified, signing_key_id) = match (
        signature_text,
        has_embedded_sig,
        trusted_trimmed,
    ) {
        (Some(sig), _, Some(keys_text)) => {
            if has_embedded_sig {
                disk_files.remove(EMBEDDED_SIG_NAME);
            }
            let keys = parse_trusted_keys(keys_text)?;
            let (key, _) = minisign::verify(&sums_bytes, sig, &keys)
                .map_err(|e| format!("SHA256SUMS signature verification failed: {e}"))?;
            (true, Some(key.id_hex()))
        }
        (None, true, Some(keys_text)) => {
            disk_files.remove(EMBEDDED_SIG_NAME);
            let sig = std::fs::read_to_string(root.join(EMBEDDED_SIG_NAME))
                .map_err(|e| format!("reading `{EMBEDDED_SIG_NAME}`: {e}"))?;
            let keys = parse_trusted_keys(keys_text)?;
            let (key, _) = minisign::verify(&sums_bytes, &sig, &keys)
                .map_err(|e| format!("SHA256SUMS.minisig verification failed: {e}"))?;
            (true, Some(key.id_hex()))
        }
        (None, false, Some(_)) => {
            return Err(
                "`trusted` public key(s) were given, but no signature artifact or embedded `SHA256SUMS.minisig` is present"
                    .into(),
            );
        }
        (Some(_), _, None) => {
            return Err("a `signature` artifact was given without `trusted` public key(s)".into());
        }
        (None, true, None) => {
            return Err(
                "release tree contains `SHA256SUMS.minisig`, but no `trusted` public key(s) were provided to verify it"
                    .into(),
            );
        }
        (None, false, None) => (false, None),
    };

    let mut problems = Vec::new();
    let mut verified_files = Vec::with_capacity(expected.len());
    let mut total_bytes = 0u64;

    for (rel, want_sha) in &expected {
        if !disk_files.remove(rel) {
            problems.push(format!("missing file `{rel}` listed in {SUMS_NAME}"));
            continue;
        }
        let full = root.join(rel);
        let size = std::fs::metadata(&full)
            .map_err(|e| format!("stat `{rel}`: {e}"))?
            .len();
        let actual_sha = file_digest(&full)
            .map_err(|e| format!("digesting `{rel}`: {e}"))?
            .hex();
        if actual_sha != *want_sha {
            problems.push(format!(
                "SHA-256 mismatch for `{rel}` (expected {want_sha}, got {actual_sha})"
            ));
            continue;
        }
        total_bytes = total_bytes.saturating_add(size);
        verified_files.push(VerifiedReleaseFile {
            path: rel.clone(),
            size_bytes: size,
            sha256: actual_sha,
        });
    }

    for extra in disk_files {
        problems.push(format!(
            "unexpected file `{extra}` in release tree (not listed in {SUMS_NAME})"
        ));
    }

    if !problems.is_empty() {
        return Err(format!(
            "release verification failed ({} problem(s)):\n  - {}",
            problems.len(),
            problems.join("\n  - ")
        ));
    }

    if expected.contains_key("fleet-manifest.json") {
        let raw = std::fs::read(root.join("fleet-manifest.json"))
            .map_err(|e| format!("reading `fleet-manifest.json`: {e}"))?;
        let bundle: FirmwareBundle = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid `fleet-manifest.json`: {e}"))?;
        if bundle.format != BUNDLE_FORMAT || bundle.version != BUNDLE_VERSION {
            return Err(format!(
                "`fleet-manifest.json` has format `{}` version {}, expected `{BUNDLE_FORMAT}` version {BUNDLE_VERSION}",
                bundle.format, bundle.version
            ));
        }
    }

    let (sbom_verified, sbom_package_count) = if expected.contains_key("sbom.json") {
        let raw = std::fs::read(root.join("sbom.json"))
            .map_err(|e| format!("reading `sbom.json`: {e}"))?;
        let sbom: CargoSbom =
            serde_json::from_slice(&raw).map_err(|e| format!("invalid `sbom.json`: {e}"))?;
        if sbom.format != SBOM_FORMAT || sbom.version != SBOM_VERSION {
            return Err(format!(
                "`sbom.json` has format `{}` version {}, expected `{SBOM_FORMAT}` version {SBOM_VERSION}",
                sbom.format, sbom.version
            ));
        }
        if sbom.counts.total != sbom.packages.len() {
            return Err(format!(
                "`sbom.json` declares counts.total={}, but contains {} package(s)",
                sbom.counts.total,
                sbom.packages.len()
            ));
        }
        (true, Some(sbom.counts.total))
    } else {
        (false, None)
    };

    let (flash_manifest_verified, flash_manifest_image_count) =
        if let Some(fm_sha) = expected.get(FLASH_MANIFEST_FILE) {
            let raw = std::fs::read(root.join(FLASH_MANIFEST_FILE))
                .map_err(|e| format!("reading `{FLASH_MANIFEST_FILE}`: {e}"))?;
            let rep = verify_flash_manifest_in_tree(root, &raw, fm_sha)?;
            (true, Some(rep.image_count))
        } else {
            (false, None)
        };

    let (ota_manifest_verified, ota_manifest_entry_count) =
        if let Some(ota_sha) = expected.get(OTA_CATALOG_FILE) {
            let raw = std::fs::read(root.join(OTA_CATALOG_FILE))
                .map_err(|e| format!("reading `{OTA_CATALOG_FILE}`: {e}"))?;
            let rep = verify_ota_manifest_in_tree(root, &raw, ota_sha)?;
            (true, Some(rep.entry_count))
        } else {
            (false, None)
        };

    let section_map_verified = if expected.contains_key("section-map.json") {
        let raw = std::fs::read(root.join("section-map.json"))
            .map_err(|e| format!("reading `section-map.json`: {e}"))?;
        let val: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|e| format!("invalid `section-map.json`: {e}"))?;
        if val.get("format").and_then(serde_json::Value::as_str) != Some("gaia.section-map")
            || val.get("version").and_then(serde_json::Value::as_u64) != Some(1)
        {
            return Err(
                "`section-map.json` has invalid format/version (expected `gaia.section-map` v1)"
                    .into(),
            );
        }
        true
    } else {
        false
    };

    let (clip_manifest_verified, clip_manifest_frame_count) = if expected
        .contains_key(CLIP_MANIFEST_RELEASE_FILE)
    {
        let raw = std::fs::read(root.join(CLIP_MANIFEST_RELEASE_FILE))
            .map_err(|e| format!("reading `{CLIP_MANIFEST_RELEASE_FILE}`: {e}"))?;
        let clip: ClipManifest = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid `{CLIP_MANIFEST_RELEASE_FILE}`: {e}"))?;
        if clip.format != CLIP_BUNDLE_FORMAT || clip.version != CLIP_BUNDLE_VERSION {
            return Err(format!(
                "`{CLIP_MANIFEST_RELEASE_FILE}` has format `{}` version {}, expected `{CLIP_BUNDLE_FORMAT}` version {CLIP_BUNDLE_VERSION}",
                clip.format, clip.version
            ));
        }
        if clip.frame_count == 0 || clip.frames.len() != clip.frame_count as usize {
            return Err(format!(
                "`{CLIP_MANIFEST_RELEASE_FILE}` declares {} frame(s), but contains {}",
                clip.frame_count,
                clip.frames.len()
            ));
        }
        validate_frame_geometry(&clip.fourcc, clip.width, clip.height, clip.frame_bytes)
            .map_err(|e| format!("`{CLIP_MANIFEST_RELEASE_FILE}` geometry invalid: {e}"))?;
        let expected_total = clip.frame_bytes.saturating_mul(u64::from(clip.frame_count));
        if clip.total_bytes != expected_total {
            return Err(format!(
                "`{CLIP_MANIFEST_RELEASE_FILE}` total_bytes={} does not match frame_bytes * frame_count ({expected_total})",
                clip.total_bytes
            ));
        }
        (true, Some(clip.frame_count))
    } else {
        (false, None)
    };

    let (elf_repro_verified, elf_repro_reproducible) = if expected
        .contains_key(ELF_REPRO_RELEASE_FILE)
    {
        let raw = std::fs::read(root.join(ELF_REPRO_RELEASE_FILE))
            .map_err(|e| format!("reading `{ELF_REPRO_RELEASE_FILE}`: {e}"))?;
        let val: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid `{ELF_REPRO_RELEASE_FILE}`: {e}"))?;
        if val.get("format").and_then(serde_json::Value::as_str) != Some("gaia.elf-repro")
            || val.get("version").and_then(serde_json::Value::as_u64) != Some(1)
        {
            return Err(format!(
                "`{ELF_REPRO_RELEASE_FILE}` has invalid format/version (expected `gaia.elf-repro` v1)"
            ));
        }
        let reproducible = val
            .get("reproducible")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| {
                format!("`{ELF_REPRO_RELEASE_FILE}` is missing boolean `reproducible` field")
            })?;
        if !reproducible {
            return Err(format!(
                "`{ELF_REPRO_RELEASE_FILE}` is not reproducible (`reproducible: false`)"
            ));
        }
        (true, Some(true))
    } else {
        (false, None)
    };

    let (web_bundle_manifest_verified, web_bundle_asset_count, web_bundle_total_bytes) =
        if expected.contains_key(WEB_BUNDLE_MANIFEST_RELEASE_FILE) {
            let raw = std::fs::read(root.join(WEB_BUNDLE_MANIFEST_RELEASE_FILE))
                .map_err(|e| format!("reading `{WEB_BUNDLE_MANIFEST_RELEASE_FILE}`: {e}"))?;
            let web: WebBundleManifest = serde_json::from_slice(&raw)
                .map_err(|e| format!("invalid `{WEB_BUNDLE_MANIFEST_RELEASE_FILE}`: {e}"))?;
            validate_web_bundle_manifest(&web)
                .map_err(|e| format!("`{WEB_BUNDLE_MANIFEST_RELEASE_FILE}` invalid: {e}"))?;
            (true, Some(web.asset_count), Some(web.total_bytes))
        } else {
            (false, None, None)
        };

    let image_inspect_verified = if expected.contains_key(IMAGE_INSPECT_RELEASE_FILE) {
        let raw = std::fs::read(root.join(IMAGE_INSPECT_RELEASE_FILE))
            .map_err(|e| format!("reading `{IMAGE_INSPECT_RELEASE_FILE}`: {e}"))?;
        let val: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid `{IMAGE_INSPECT_RELEASE_FILE}`: {e}"))?;
        if val.get("format").and_then(serde_json::Value::as_str) != Some("gaia.image-inspect")
            || val.get("version").and_then(serde_json::Value::as_u64) != Some(1)
        {
            return Err(format!(
                "`{IMAGE_INSPECT_RELEASE_FILE}` has invalid format/version (expected `gaia.image-inspect` v1)"
            ));
        }
        if val.get("verified").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(format!(
                "`{IMAGE_INSPECT_RELEASE_FILE}` is not marked `verified: true`"
            ));
        }
        true
    } else {
        false
    };

    let image_inspect_svg_verified = if expected.contains_key(IMAGE_INSPECT_SVG_RELEASE_FILE) {
        let raw = std::fs::read_to_string(root.join(IMAGE_INSPECT_SVG_RELEASE_FILE))
            .map_err(|e| format!("reading `{IMAGE_INSPECT_SVG_RELEASE_FILE}`: {e}"))?;
        sanitize_inline_svg(&raw)
            .map_err(|e| format!("invalid `{IMAGE_INSPECT_SVG_RELEASE_FILE}`: {e}"))?;
        true
    } else {
        false
    };

    let bloat_diff_verified = if expected.contains_key(BLOAT_DIFF_RELEASE_FILE) {
        let raw = std::fs::read(root.join(BLOAT_DIFF_RELEASE_FILE))
            .map_err(|e| format!("reading `{BLOAT_DIFF_RELEASE_FILE}`: {e}"))?;
        let val: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid `{BLOAT_DIFF_RELEASE_FILE}`: {e}"))?;
        if val.get("format").and_then(serde_json::Value::as_str) != Some("gaia.bloat-diff")
            || val.get("version").and_then(serde_json::Value::as_u64) != Some(1)
        {
            return Err(format!(
                "`{BLOAT_DIFF_RELEASE_FILE}` has invalid format/version (expected `gaia.bloat-diff` v1)"
            ));
        }
        if val.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(format!(
                "`{BLOAT_DIFF_RELEASE_FILE}` is not marked `passed: true`"
            ));
        }
        true
    } else {
        false
    };

    let bloat_diff_svg_verified = if expected.contains_key(BLOAT_DIFF_SVG_RELEASE_FILE) {
        let raw = std::fs::read_to_string(root.join(BLOAT_DIFF_SVG_RELEASE_FILE))
            .map_err(|e| format!("reading `{BLOAT_DIFF_SVG_RELEASE_FILE}`: {e}"))?;
        sanitize_inline_svg(&raw)
            .map_err(|e| format!("invalid `{BLOAT_DIFF_SVG_RELEASE_FILE}`: {e}"))?;
        true
    } else {
        false
    };

    let (symbol_audit_verified, symbol_audit_offending_count) = if expected
        .contains_key(SYMBOL_AUDIT_RELEASE_FILE)
    {
        let raw = std::fs::read(root.join(SYMBOL_AUDIT_RELEASE_FILE))
            .map_err(|e| format!("reading `{SYMBOL_AUDIT_RELEASE_FILE}`: {e}"))?;
        let val: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid `{SYMBOL_AUDIT_RELEASE_FILE}`: {e}"))?;
        if val.get("format").and_then(serde_json::Value::as_str) != Some("gaia.symbol-audit")
            || val.get("version").and_then(serde_json::Value::as_u64) != Some(1)
        {
            return Err(format!(
                "`{SYMBOL_AUDIT_RELEASE_FILE}` has invalid format/version (expected `gaia.symbol-audit` v1)"
            ));
        }
        if val.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(format!(
                "`{SYMBOL_AUDIT_RELEASE_FILE}` is not marked `passed: true`"
            ));
        }
        let off = val
            .get("offending_count")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as usize;
        if off != 0 {
            return Err(format!(
                "`{SYMBOL_AUDIT_RELEASE_FILE}` passed=true but reports {off} offending symbol(s)"
            ));
        }
        (true, Some(off))
    } else {
        (false, None)
    };

    let (firmware_sbom_verified, firmware_sbom_component_count) =
        if expected.contains_key(FIRMWARE_SBOM_RELEASE_FILE) {
            let raw = std::fs::read(root.join(FIRMWARE_SBOM_RELEASE_FILE))
                .map_err(|e| format!("reading `{FIRMWARE_SBOM_RELEASE_FILE}`: {e}"))?;
            let parsed: FirmwareSbom = serde_json::from_slice(&raw)
                .map_err(|e| format!("invalid `{FIRMWARE_SBOM_RELEASE_FILE}`: {e}"))?;
            validate_firmware_sbom(&parsed, None, None, &SbomVerifyPolicy::default())
                .map_err(|e| format!("`{FIRMWARE_SBOM_RELEASE_FILE}` invalid: {e}"))?;
            (true, Some(parsed.components.len()))
        } else {
            (false, None)
        };

    let memory_budget_verified = if expected.contains_key(MEMORY_BUDGET_RELEASE_FILE) {
        let raw = std::fs::read(root.join(MEMORY_BUDGET_RELEASE_FILE))
            .map_err(|e| format!("reading `{MEMORY_BUDGET_RELEASE_FILE}`: {e}"))?;
        let val: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid `{MEMORY_BUDGET_RELEASE_FILE}`: {e}"))?;
        if val.get("format").and_then(serde_json::Value::as_str) != Some("gaia.memory-budget")
            || val.get("version").and_then(serde_json::Value::as_u64) != Some(1)
        {
            return Err(format!(
                "`{MEMORY_BUDGET_RELEASE_FILE}` has invalid format/version (expected `gaia.memory-budget` v1)"
            ));
        }
        if val.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(format!(
                "`{MEMORY_BUDGET_RELEASE_FILE}` is not marked `passed: true`"
            ));
        }
        true
    } else {
        false
    };

    let memory_budget_svg_verified = if expected.contains_key(MEMORY_BUDGET_SVG_RELEASE_FILE) {
        let raw = std::fs::read_to_string(root.join(MEMORY_BUDGET_SVG_RELEASE_FILE))
            .map_err(|e| format!("reading `{MEMORY_BUDGET_SVG_RELEASE_FILE}`: {e}"))?;
        sanitize_inline_svg(&raw)
            .map_err(|e| format!("invalid `{MEMORY_BUDGET_SVG_RELEASE_FILE}`: {e}"))?;
        true
    } else {
        false
    };

    let stack_budget_verified = if expected.contains_key(STACK_BUDGET_RELEASE_FILE) {
        let raw = std::fs::read(root.join(STACK_BUDGET_RELEASE_FILE))
            .map_err(|e| format!("reading `{STACK_BUDGET_RELEASE_FILE}`: {e}"))?;
        let val: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid `{STACK_BUDGET_RELEASE_FILE}`: {e}"))?;
        if val.get("format").and_then(serde_json::Value::as_str) != Some("gaia.stack-budget")
            || val.get("version").and_then(serde_json::Value::as_u64) != Some(1)
        {
            return Err(format!(
                "`{STACK_BUDGET_RELEASE_FILE}` has invalid format/version (expected `gaia.stack-budget` v1)"
            ));
        }
        if val.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(format!(
                "`{STACK_BUDGET_RELEASE_FILE}` is not marked `passed: true`"
            ));
        }
        true
    } else {
        false
    };

    let stack_budget_svg_verified = if expected.contains_key(STACK_BUDGET_SVG_RELEASE_FILE) {
        let raw = std::fs::read_to_string(root.join(STACK_BUDGET_SVG_RELEASE_FILE))
            .map_err(|e| format!("reading `{STACK_BUDGET_SVG_RELEASE_FILE}`: {e}"))?;
        sanitize_inline_svg(&raw)
            .map_err(|e| format!("invalid `{STACK_BUDGET_SVG_RELEASE_FILE}`: {e}"))?;
        true
    } else {
        false
    };

    let (elf_strings_audit_verified, elf_strings_audit_offending_count) = if expected
        .contains_key(ELF_STRINGS_AUDIT_RELEASE_FILE)
    {
        let raw = std::fs::read(root.join(ELF_STRINGS_AUDIT_RELEASE_FILE))
            .map_err(|e| format!("reading `{ELF_STRINGS_AUDIT_RELEASE_FILE}`: {e}"))?;
        let val: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid `{ELF_STRINGS_AUDIT_RELEASE_FILE}`: {e}"))?;
        if val.get("format").and_then(serde_json::Value::as_str) != Some("gaia.elf-strings-audit")
            || val.get("version").and_then(serde_json::Value::as_u64) != Some(1)
        {
            return Err(format!(
                "`{ELF_STRINGS_AUDIT_RELEASE_FILE}` has invalid format/version (expected `gaia.elf-strings-audit` v1)"
            ));
        }
        if val.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(format!(
                "`{ELF_STRINGS_AUDIT_RELEASE_FILE}` is not marked `passed: true`"
            ));
        }
        let off = val
            .get("offending_count")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as usize;
        if off != 0 {
            return Err(format!(
                "`{ELF_STRINGS_AUDIT_RELEASE_FILE}` passed=true but reports {off} offending string(s)"
            ));
        }
        (true, Some(off))
    } else {
        (false, None)
    };

    Ok(ReleaseVerifyReport {
        format: RELEASE_VERIFY_FORMAT.into(),
        version: RELEASE_VERIFY_VERSION,
        verified: true,
        sha256sums_sha256: sums_sha,
        file_count: verified_files.len(),
        total_bytes,
        signature_verified,
        signing_key_id,
        sbom_verified,
        sbom_package_count,
        flash_manifest_verified,
        flash_manifest_image_count,
        ota_manifest_verified,
        ota_manifest_entry_count,
        section_map_verified,
        clip_manifest_verified,
        clip_manifest_frame_count,
        elf_repro_verified,
        elf_repro_reproducible,
        web_bundle_manifest_verified,
        web_bundle_asset_count,
        web_bundle_total_bytes,
        image_inspect_verified,
        image_inspect_svg_verified,
        bloat_diff_verified,
        bloat_diff_svg_verified,
        symbol_audit_verified,
        symbol_audit_offending_count,
        firmware_sbom_verified,
        firmware_sbom_component_count,
        memory_budget_verified,
        memory_budget_svg_verified,
        stack_budget_verified,
        stack_budget_svg_verified,
        elf_strings_audit_verified,
        elf_strings_audit_offending_count,
        files: verified_files,
    })
}

/// Offline fail-closed verifier node for a `release/` `Tree`, checking every
/// `SHA256SUMS` digest, zero extra/missing files, optional minisign signature,
/// and `sbom.json` / `fleet-manifest.json` integrity, emitting
/// `release-verify.json`.
#[node(
    id = "gaia.check.release-verify",
    inputs(store, release, signature, trusted),
    outputs(report)
)]
pub fn check_release_verify(
    store: &str,
    release: Tree,
    signature: Option<&Artifact>,
    trusted: Option<&String>,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let rel_obj = release
        .object
        .object_ref()
        .ok_or_else(|| fail("`release` tree is not in the store".into()))?;
    let sig_obj = match signature {
        Some(sig) => Some(
            sig.object
                .object_ref()
                .ok_or_else(|| fail("`signature` artifact is not in the store".into()))?,
        ),
        None => None,
    };
    let trusted_str = trusted.map(|s| s.trim()).unwrap_or("");

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("trusted", trusted_str)
        .input("release", rel_obj.digest)
        .libs(gaia_sign::LIBS);
    if let Some(s) = sig_obj {
        key = key.input("signature", s.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[("report", Path::new(REPORT_FILE))],
        |work| {
            let sig_text = match sig_obj {
                Some(s) => Some(
                    std::fs::read_to_string(store.path(&s))
                        .map_err(|e| fail(format!("reading signature: {e}")))?,
                ),
                None => None,
            };
            let report = verify_release_dir(
                &store.path(&rel_obj),
                sig_text.as_deref(),
                (!trusted_str.is_empty()).then_some(trusted_str),
            )
            .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing release verify report: {e}")))?;
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))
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
    use crate::bundle::bundle_manifests;
    use crate::bundle_check::verify_firmware_bundle;
    use crate::firmware::{
        ElfManifestEntry, FIRMWARE_FORMAT, FIRMWARE_VERSION, FirmwareManifest, ImageManifestEntry,
    };
    use crate::release::build_firmware_release;
    use crate::sbom::report_cargo_sbom;
    use gaia_sign::minisign::SecretKey;
    use gaia_step::{logs_dir, step_records};

    fn build_sample_release(
        store: &Store,
        sp: &str,
        work: &Path,
        with_sbom: bool,
    ) -> (Tree, Artifact) {
        let img_file = work.join("fw.bin");
        std::fs::write(&img_file, b"FIRMWARE-PAYLOAD").expect("write img");
        let img_sha = file_digest(&img_file).expect("digest").hex();
        let img_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&img_file).expect("put img").into(),
        };
        let manifest = FirmwareManifest {
            format: FIRMWARE_FORMAT.into(),
            version: FIRMWARE_VERSION,
            target_triple: Some("riscv32imac-unknown-none-elf".into()),
            chip: Some("mcu-a".into()),
            flash: None,
            elf: ElfManifestEntry {
                path: "bin/fw".into(),
                size_bytes: 1024,
                sha256: "a".repeat(64),
                text_bytes: 512,
                rodata_bytes: 0,
                data_bytes: 0,
                bss_bytes: 128,
                flash_bytes: 512,
                ram_bytes: 128,
            },
            image: ImageManifestEntry {
                kind: "bin".into(),
                size_bytes: 16,
                sha256: img_sha,
            },
        };
        let man_file = work.join("manifest.json");
        std::fs::write(
            &man_file,
            serde_json::to_vec_pretty(&manifest).expect("json"),
        )
        .expect("write man");
        let man_art = Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: store.put_file(&man_file).expect("put man").into(),
        };
        let (bun, sum) =
            bundle_manifests(sp, "rel-check", "node_a", &[man_art], &Ctx::new()).expect("bundle");
        let ver = verify_firmware_bundle(
            sp,
            &bun,
            "node_a",
            std::slice::from_ref(&img_art),
            0,
            0,
            &Ctx::new(),
        )
        .expect("verify");
        let sbom_art = if with_sbom {
            let lock_dir = work.join("lock-src");
            std::fs::create_dir_all(&lock_dir).expect("mkdir");
            std::fs::write(
                lock_dir.join("Cargo.lock"),
                "version = 4\n[[package]]\nname = \"fw\"\nversion = \"0.1.0\"\n",
            )
            .expect("write lock");
            let lock_tree = Tree {
                object: store.put_tree(&lock_dir).expect("put tree").into(),
                entries: Vec::new(),
            };
            Some(
                report_cargo_sbom(sp, lock_tree, "", &Ctx::new())
                    .expect("sbom")
                    .0,
            )
        } else {
            None
        };
        build_firmware_release(
            sp,
            &bun,
            &sum,
            &ver,
            "node_a",
            &[img_art],
            sbom_art.as_ref(),
            &Ctx::new(),
        )
        .expect("release")
    }

    #[test]
    fn verifies_signed_release_tree_with_sbom_and_fails_closed_on_tamper_extra_missing_or_bad_sig()
    {
        let work = tempfile::tempdir().expect("tempdir");
        let store_path = work.path().join("store");
        let store = Store::open(&store_path).expect("store");
        let sp = store_path.display().to_string();

        let (rel, sums) = build_sample_release(&store, &sp, work.path(), true);
        let secret = SecretKey::from_seed(&[91; 32], [1, 3, 5, 7, 9, 2, 4, 6]);
        let other = SecretKey::from_seed(&[92; 32], [6, 4, 2, 9, 7, 5, 3, 1]);
        let sums_bytes =
            std::fs::read(sums.object.path_in(&store).expect("sums in store")).expect("read sums");
        let sig_text = secret.sign(&sums_bytes, "checksums offline");
        let sig_file = work.path().join("SHA256SUMS.minisig");
        std::fs::write(&sig_file, &sig_text).expect("write sig");
        let sig_art = Artifact {
            kind: ArtifactKind::parse("signature"),
            object: store.put_file(&sig_file).expect("put sig").into(),
        };
        let pub_line = secret.public().to_line();
        let other_line = other.public().to_line();

        // 1) Verified with external signature + trusted key + embedded sbom.json; caches in store.
        let rep1 = check_release_verify(
            &sp,
            rel.clone(),
            Some(&sig_art),
            Some(&pub_line),
            &Ctx::new(),
        )
        .expect("verify pass 1");
        let rep2 = check_release_verify(
            &sp,
            rel.clone(),
            Some(&sig_art),
            Some(&pub_line),
            &Ctx::new(),
        )
        .expect("verify pass 2");
        assert_eq!(rep1.object, rep2.object);

        let parsed: ReleaseVerifyReport = serde_json::from_slice(
            &std::fs::read(rep1.object.path_in(&store).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, RELEASE_VERIFY_FORMAT);
        assert_eq!(parsed.version, RELEASE_VERIFY_VERSION);
        assert!(parsed.verified);
        assert!(parsed.signature_verified);
        assert_eq!(
            parsed.signing_key_id.as_deref(),
            Some(secret.public().id_hex().as_str())
        );
        assert!(parsed.sbom_verified);
        assert_eq!(parsed.sbom_package_count, Some(1));
        assert_eq!(parsed.file_count, 5);

        let records = step_records(&logs_dir(&store));
        let made: Vec<bool> = records
            .iter()
            .filter(|r| r.step == NAME)
            .map(|r| r.made)
            .collect();
        assert_eq!(made, [true, false]);

        // 2) Fail-closed on untrusted key, signature without trusted, and trusted without signature.
        assert!(
            check_release_verify(
                &sp,
                rel.clone(),
                Some(&sig_art),
                Some(&other_line),
                &Ctx::new()
            )
            .is_err()
        );
        assert!(check_release_verify(&sp, rel.clone(), Some(&sig_art), None, &Ctx::new()).is_err());
        assert!(
            check_release_verify(&sp, rel.clone(), None, Some(&pub_line), &Ctx::new()).is_err()
        );

        // Copy release tree to mutable temp dir to test embedded SHA256SUMS.minisig, tamper, extra, missing.
        let copy_rel = |dst: &Path| {
            let src = rel.object.path_in(&store).expect("rel in store");
            std::fs::create_dir_all(dst.join("images")).expect("mkdir");
            for f in [
                "SHA256SUMS",
                "bundle-verify.json",
                "fleet-manifest.json",
                "fleet-summary.md",
                "sbom.json",
                "images/node_a.bin",
            ] {
                gaia_store::copy_file(src.join(f), dst.join(f)).expect("copy");
            }
        };

        // 3) Embedded SHA256SUMS.minisig passes with trusted key, fails without trusted key.
        let embedded_dir = work.path().join("rel-embedded");
        copy_rel(&embedded_dir);
        std::fs::write(embedded_dir.join("SHA256SUMS.minisig"), &sig_text).expect("write embedded");
        let emb_rep = verify_release_dir(&embedded_dir, None, Some(&pub_line))
            .expect("embedded sig must verify");
        assert!(emb_rep.signature_verified);
        assert!(
            verify_release_dir(&embedded_dir, None, None).is_err(),
            "embedded sig without trusted key must fail closed"
        );

        // 4) Extra unexpected file fails closed.
        let extra_dir = work.path().join("rel-extra");
        copy_rel(&extra_dir);
        std::fs::write(extra_dir.join("sneaky.txt"), b"unexpected").expect("write extra");
        let err_extra = verify_release_dir(&extra_dir, None, None).expect_err("extra file");
        assert!(
            err_extra.contains("unexpected file `sneaky.txt`"),
            "{err_extra}"
        );

        // 5) Missing file fails closed.
        let missing_dir = work.path().join("rel-missing");
        copy_rel(&missing_dir);
        std::fs::remove_file(missing_dir.join("images/node_a.bin")).expect("rm");
        let err_missing = verify_release_dir(&missing_dir, None, None).expect_err("missing file");
        assert!(
            err_missing.contains("missing file `images/node_a.bin`"),
            "{err_missing}"
        );

        // 6) 1-byte tampered image fails closed.
        let tamper_dir = work.path().join("rel-tamper");
        copy_rel(&tamper_dir);
        let mut bytes = std::fs::read(tamper_dir.join("images/node_a.bin")).expect("read");
        bytes[0] ^= 1;
        std::fs::write(tamper_dir.join("images/node_a.bin"), &bytes).expect("write");
        let err_tamper = verify_release_dir(&tamper_dir, None, None).expect_err("tampered file");
        assert!(
            err_tamper.contains("SHA-256 mismatch for `images/node_a.bin`"),
            "{err_tamper}"
        );
    }
}
