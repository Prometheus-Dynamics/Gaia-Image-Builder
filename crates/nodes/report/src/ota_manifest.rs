//! `gaia.firmware.ota-manifest` & `gaia.check.ota-manifest`: pure-Rust,
//! zero-unsafe generator and fail-closed verifier for `ota-manifest.json`
//! (`gaia.ota-manifest` v1) — a board-agnostic fleet OTA catalog referencing
//! OFW1-guarded and/or chunked OTA firmware images.
//!
//! Each catalog entry records:
//! - `name`, optional data-driven `chip` and `target_triple`,
//! - `version` (release version string), `rollback_epoch` (monotonic u32
//!   anti-downgrade floor), and `min_bootloader_rev` (minimum compatible
//!   bootloader revision),
//! - safe relative `image_path` (e.g. `images/<name>.<kind>`),
//! - `size_bytes`, `sha256`, Castagnoli `crc32c`, `chunk_size`, `chunk_count`,
//! - optional `ofw1` metadata (automatically extracted and CRC-32C verified
//!   from any stamped 40-byte `OFW1` trailer or prepended header).
//!
//! `gaia.check.ota-manifest` validates `ota-manifest.json` fail-closed against
//! a release/bundle `Tree`: every referenced image must exist as a regular
//! file with exact `size_bytes`/`sha256`/`crc32c`, matching `chunk_count`,
//! valid `OFW1` block when declared or present on disk, zero symlinks along
//! any path component, and zero path traversal.

use crate::bundle::{BUNDLE_FORMAT, BUNDLE_VERSION, FirmwareBundle};
use crate::flash_manifest::crc32c;
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::{Digest, file_digest};
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

const MAKE_NAME: &str = "gaia.firmware.ota-manifest";
const CHECK_NAME: &str = "gaia.check.ota-manifest";
const RECIPE_VERSION: u32 = 1;
/// Standard filename inside a release tree.
pub const OTA_CATALOG_FILE: &str = "ota-manifest.json";
const VERIFY_FILE: &str = "ota-manifest-verify.json";

/// Schema identifier of [`OtaCatalog`].
pub const OTA_CATALOG_FORMAT: &str = "gaia.ota-manifest";
/// Schema version of [`OtaCatalog`].
pub const OTA_CATALOG_VERSION: u32 = 1;

/// Schema identifier of [`OtaCatalogVerifyReport`].
pub const OTA_CATALOG_VERIFY_FORMAT: &str = "gaia.ota-manifest-verify";
/// Schema version of [`OtaCatalogVerifyReport`].
pub const OTA_CATALOG_VERIFY_VERSION: u32 = 1;

const DEFAULT_CHUNK_SIZE: u32 = 4096;
const MIN_CHUNK_SIZE: u32 = 64;
const MAX_CHUNK_SIZE: u32 = 16 * 1024 * 1024;

const OFW1_MAGIC: [u8; 4] = *b"OFW1";
const OFW1_LEN: usize = 40;
const OFW1_VERSION: u16 = 1;

/// Verified 40-byte `OFW1` trailer/header metadata inside [`OtaCatalogEntry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaCatalogOfw1 {
    pub location: String,
    pub target_id: String,
    pub hw_rev_min: u16,
    pub hw_rev_max: u16,
    pub firmware_version: u32,
    pub payload_len: u32,
    pub header_crc32c: String,
}

/// Optional per-entry (or `"*"` wildcard) hints passed via JSON `hints` to
/// `gaia.firmware.ota-manifest`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaCatalogHint {
    #[serde(default)]
    pub chip: Option<String>,
    #[serde(default)]
    pub target_triple: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub rollback_epoch: Option<u32>,
    #[serde(default)]
    pub min_bootloader_rev: Option<u32>,
    #[serde(default)]
    pub chunk_size: Option<u32>,
    #[serde(default)]
    pub image_path: Option<String>,
    #[serde(default)]
    pub require_ofw1: Option<bool>,
}

/// One OTA-deliverable image entry inside [`OtaCatalog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaCatalogEntry {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_triple: Option<String>,
    pub version: String,
    pub rollback_epoch: u32,
    pub min_bootloader_rev: u32,
    pub image_path: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub crc32c: String,
    pub chunk_size: u32,
    pub chunk_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ofw1: Option<OtaCatalogOfw1>,
}

/// Deterministic board-agnostic fleet OTA catalog (`ota-manifest.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaCatalog {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub entry_count: usize,
    pub entries: Vec<OtaCatalogEntry>,
}

/// One verified catalog entry inside [`OtaCatalogVerifyReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedOtaCatalogEntry {
    pub name: String,
    pub version: String,
    pub rollback_epoch: u32,
    pub image_path: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub crc32c: String,
    pub ofw1_verified: bool,
}

/// Deterministic fail-closed OTA catalog verification report (`ota-manifest-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaCatalogVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub manifest_sha256: String,
    pub verified: bool,
    pub entry_count: usize,
    pub total_bytes: u64,
    pub ofw1_count: usize,
    pub entries: Vec<VerifiedOtaCatalogEntry>,
}

fn fmt_crc32c(val: u32) -> String {
    format!("{val:08x}")
}

fn parse_names(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn normalize_chunk_size(raw: u64) -> Result<u32, String> {
    if raw == 0 {
        return Ok(DEFAULT_CHUNK_SIZE);
    }
    let cs = u32::try_from(raw)
        .map_err(|_| format!("`chunk_size` ({raw}) exceeds maximum {MAX_CHUNK_SIZE} bytes"))?;
    if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&cs) {
        return Err(format!(
            "`chunk_size` must be between {MIN_CHUNK_SIZE} and {MAX_CHUNK_SIZE} bytes (or 0 for default {DEFAULT_CHUNK_SIZE}), got {cs}"
        ));
    }
    Ok(cs)
}

fn validate_safe_rel_path(rel: &str) -> Result<(), String> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains('\0') {
        return Err(format!("unsafe relative `image_path` `{rel}`"));
    }
    let mut count = 0usize;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) if !seg.is_empty() => count += 1,
            _ => {
                return Err(format!(
                    "path traversal or non-relative component forbidden in `image_path` `{rel}`"
                ));
            }
        }
    }
    if count == 0 {
        return Err(format!("empty `image_path` `{rel}`"));
    }
    Ok(())
}

fn is_lower_hex_len(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn detect_and_verify_ofw1_bytes(bytes: &[u8]) -> Result<Option<OtaCatalogOfw1>, String> {
    if bytes.len() < OFW1_LEN {
        return Ok(None);
    }
    let len = bytes.len();
    let has_trailer = &bytes[len - OFW1_LEN..len - OFW1_LEN + 4] == OFW1_MAGIC.as_slice();
    let has_prepend = &bytes[0..4] == OFW1_MAGIC.as_slice();

    let (location, block) = if has_trailer {
        ("trailer", &bytes[len - OFW1_LEN..])
    } else if has_prepend {
        ("prepend", &bytes[..OFW1_LEN])
    } else {
        return Ok(None);
    };

    let stored_crc = u32::from_le_bytes([block[36], block[37], block[38], block[39]]);
    let computed_crc = crc32c(&block[..36]);
    if stored_crc != computed_crc {
        return Err(format!(
            "OFW1 {location} CRC-32C mismatch (stored {stored_crc:08x}, computed {computed_crc:08x})"
        ));
    }
    let hdr_ver = u16::from_le_bytes([block[4], block[5]]);
    let flags = u16::from_le_bytes([block[6], block[7]]);
    if hdr_ver != OFW1_VERSION || flags != 0 {
        return Err(format!(
            "OFW1 {location} invalid header_version={hdr_ver} flags={flags:#06x}"
        ));
    }
    let firmware_version = u32::from_le_bytes([block[8], block[9], block[10], block[11]]);
    let hw_rev_min = u16::from_le_bytes([block[12], block[13]]);
    let hw_rev_max = u16::from_le_bytes([block[14], block[15]]);
    if hw_rev_min > hw_rev_max {
        return Err(format!(
            "OFW1 {location} invalid hw_rev range ({hw_rev_min} > {hw_rev_max})"
        ));
    }
    let target_raw = &block[16..32];
    let nul = target_raw.iter().position(|&b| b == 0).unwrap_or(16);
    if nul == 0 || !target_raw[nul..].iter().all(|&b| b == 0) {
        return Err(format!("OFW1 {location} malformed target_id"));
    }
    let target_id = std::str::from_utf8(&target_raw[..nul])
        .map_err(|_| format!("OFW1 {location} target_id is not valid UTF-8"))?
        .to_string();
    let payload_len = u32::from_le_bytes([block[32], block[33], block[34], block[35]]);
    if payload_len as usize != len {
        return Err(format!(
            "OFW1 {location} payload_len mismatch: header declares {payload_len} bytes, actual image is {len} bytes"
        ));
    }

    Ok(Some(OtaCatalogOfw1 {
        location: location.into(),
        target_id,
        hw_rev_min,
        hw_rev_max,
        firmware_version,
        payload_len,
        header_crc32c: fmt_crc32c(stored_crc),
    }))
}

fn parse_hints_json(raw: &str) -> Result<BTreeMap<String, OtaCatalogHint>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(BTreeMap::new());
    }
    serde_json::from_str(trimmed).map_err(|e| format!("parsing ota-manifest `hints` JSON: {e}"))
}

fn merge_hint(
    default: Option<&OtaCatalogHint>,
    specific: Option<&OtaCatalogHint>,
) -> OtaCatalogHint {
    let mut out = default.cloned().unwrap_or_default();
    if let Some(s) = specific {
        if s.chip.is_some() {
            out.chip = s.chip.clone();
        }
        if s.target_triple.is_some() {
            out.target_triple = s.target_triple.clone();
        }
        if s.version.is_some() {
            out.version = s.version.clone();
        }
        if s.rollback_epoch.is_some() {
            out.rollback_epoch = s.rollback_epoch;
        }
        if s.min_bootloader_rev.is_some() {
            out.min_bootloader_rev = s.min_bootloader_rev;
        }
        if s.chunk_size.is_some() {
            out.chunk_size = s.chunk_size;
        }
        if s.image_path.is_some() {
            out.image_path = s.image_path.clone();
        }
        if s.require_ofw1.is_some() {
            out.require_ofw1 = s.require_ofw1;
        }
    }
    out
}

/// Fail-closed verifier checking `ota-manifest.json` (`gaia.ota-manifest` v1)
/// against a release/bundle directory on disk:
/// - schema identifier/version, non-empty product/entries, exact `entry_count`,
///   zero duplicate names, valid `chunk_size` & `chunk_count`,
/// - zero path traversal and zero symlinks along every `image_path` component,
/// - exact `size_bytes`, `sha256`, and Castagnoli `crc32c` for every image,
/// - strict 40-byte `OFW1` verification whenever `ofw1` is declared or present
///   on disk (must match field-for-field).
pub fn verify_ota_manifest_in_tree(
    root: &Path,
    manifest_bytes: &[u8],
    manifest_sha256: &str,
) -> Result<OtaCatalogVerifyReport, String> {
    if !root.is_dir() {
        return Err("target root is not a directory".into());
    }
    let catalog: OtaCatalog = serde_json::from_slice(manifest_bytes)
        .map_err(|e| format!("parsing `{OTA_CATALOG_FILE}`: {e}"))?;
    if catalog.format != OTA_CATALOG_FORMAT || catalog.version != OTA_CATALOG_VERSION {
        return Err(format!(
            "`{OTA_CATALOG_FILE}` has format `{}` version {}, expected `{OTA_CATALOG_FORMAT}` version {OTA_CATALOG_VERSION}",
            catalog.format, catalog.version
        ));
    }
    if catalog.product.trim().is_empty() {
        return Err(format!("`{OTA_CATALOG_FILE}` has empty `product`"));
    }
    if catalog.entries.is_empty() {
        return Err(format!("`{OTA_CATALOG_FILE}` lists zero entries"));
    }
    if catalog.entry_count != catalog.entries.len() {
        return Err(format!(
            "`{OTA_CATALOG_FILE}` declares entry_count={}, but contains {} entry(s)",
            catalog.entry_count,
            catalog.entries.len()
        ));
    }

    let mut seen_names = BTreeSet::new();
    let mut verified_entries = Vec::with_capacity(catalog.entries.len());
    let mut total_bytes = 0u64;
    let mut ofw1_count = 0usize;
    let mut problems = Vec::new();

    for entry in &catalog.entries {
        if entry.name.trim().is_empty() {
            problems.push("OTA catalog entry has empty `name`".into());
            continue;
        }
        if !seen_names.insert(entry.name.as_str()) {
            problems.push(format!("duplicate OTA entry name `{}`", entry.name));
            continue;
        }
        if entry.version.trim().is_empty() {
            problems.push(format!("OTA entry `{}` has empty `version`", entry.name));
        }
        let cs = match normalize_chunk_size(u64::from(entry.chunk_size)) {
            Ok(v) if entry.chunk_size != 0 => v,
            Ok(_) => {
                problems.push(format!("OTA entry `{}` has chunk_size=0", entry.name));
                DEFAULT_CHUNK_SIZE
            }
            Err(e) => {
                problems.push(format!("OTA entry `{}`: {e}", entry.name));
                DEFAULT_CHUNK_SIZE
            }
        };
        if !is_lower_hex_len(&entry.sha256, 64) {
            problems.push(format!(
                "OTA entry `{}` has invalid sha256 `{}`",
                entry.name, entry.sha256
            ));
        }
        if !is_lower_hex_len(&entry.crc32c, 8) {
            problems.push(format!(
                "OTA entry `{}` has invalid crc32c `{}`",
                entry.name, entry.crc32c
            ));
        }
        if let Err(e) = validate_safe_rel_path(&entry.image_path) {
            problems.push(format!("OTA entry `{}`: {e}", entry.name));
            continue;
        }

        // Walk every path component with symlink_metadata so symlinks fail closed.
        let mut cursor = root.to_path_buf();
        let comps: Vec<_> = Path::new(&entry.image_path).components().collect();
        let mut path_ok = true;
        for (idx, comp) in comps.iter().enumerate() {
            cursor.push(comp);
            let meta = match std::fs::symlink_metadata(&cursor) {
                Ok(m) => m,
                Err(_) => {
                    problems.push(format!(
                        "OTA entry `{}` missing file `{}`",
                        entry.name, entry.image_path
                    ));
                    path_ok = false;
                    break;
                }
            };
            if meta.file_type().is_symlink() {
                problems.push(format!(
                    "OTA entry `{}` path `{}` traverses a forbidden symlink",
                    entry.name, entry.image_path
                ));
                path_ok = false;
                break;
            }
            let is_last = idx + 1 == comps.len();
            if is_last {
                if !meta.is_file() {
                    problems.push(format!(
                        "OTA entry `{}` path `{}` is not a regular file",
                        entry.name, entry.image_path
                    ));
                    path_ok = false;
                }
            } else if !meta.is_dir() {
                problems.push(format!(
                    "OTA entry `{}` parent component of `{}` is not a directory",
                    entry.name, entry.image_path
                ));
                path_ok = false;
                break;
            }
        }
        if !path_ok {
            continue;
        }

        let bytes =
            std::fs::read(&cursor).map_err(|e| format!("reading `{}`: {e}", entry.image_path))?;
        if bytes.is_empty() {
            problems.push(format!(
                "OTA entry `{}` (`{}`) is empty",
                entry.name, entry.image_path
            ));
            continue;
        }
        if bytes.len() as u64 != entry.size_bytes {
            problems.push(format!(
                "OTA entry `{}` (`{}`) size mismatch: manifest declares {} bytes, got {} bytes",
                entry.name,
                entry.image_path,
                entry.size_bytes,
                bytes.len()
            ));
            continue;
        }
        let expected_chunks = bytes.len().div_ceil(cs as usize);
        if entry.chunk_count as usize != expected_chunks {
            problems.push(format!(
                "OTA entry `{}` chunk_count mismatch: expected {expected_chunks} for chunk_size={cs}, got {}",
                entry.name, entry.chunk_count
            ));
        }
        let actual_sha = Digest::of_bytes(&bytes).hex();
        if actual_sha != entry.sha256 {
            problems.push(format!(
                "OTA entry `{}` (`{}`) SHA-256 mismatch (expected {}, got {actual_sha})",
                entry.name, entry.image_path, entry.sha256
            ));
            continue;
        }
        let actual_crc = fmt_crc32c(crc32c(&bytes));
        if actual_crc != entry.crc32c {
            problems.push(format!(
                "OTA entry `{}` (`{}`) CRC-32C mismatch (expected {}, got {actual_crc})",
                entry.name, entry.image_path, entry.crc32c
            ));
            continue;
        }

        let actual_ofw1 = match detect_and_verify_ofw1_bytes(&bytes) {
            Ok(v) => v,
            Err(e) => {
                problems.push(format!("OTA entry `{}`: {e}", entry.name));
                continue;
            }
        };
        let ofw1_verified = match (&entry.ofw1, &actual_ofw1) {
            (Some(want), Some(got)) => {
                if want != got {
                    problems.push(format!(
                        "OTA entry `{}` OFW1 metadata mismatch (manifest {:?}, image {:?})",
                        entry.name, want, got
                    ));
                    false
                } else {
                    ofw1_count += 1;
                    true
                }
            }
            (Some(_), None) => {
                problems.push(format!(
                    "OTA entry `{}` declares OFW1 header, but `{}` carries no OFW1 block",
                    entry.name, entry.image_path
                ));
                false
            }
            (None, Some(_)) => {
                problems.push(format!(
                    "OTA entry `{}` omits OFW1 metadata, but `{}` carries a stamped OFW1 block",
                    entry.name, entry.image_path
                ));
                false
            }
            (None, None) => false,
        };

        total_bytes = total_bytes.saturating_add(entry.size_bytes);
        verified_entries.push(VerifiedOtaCatalogEntry {
            name: entry.name.clone(),
            version: entry.version.clone(),
            rollback_epoch: entry.rollback_epoch,
            image_path: entry.image_path.clone(),
            size_bytes: entry.size_bytes,
            sha256: entry.sha256.clone(),
            crc32c: entry.crc32c.clone(),
            ofw1_verified,
        });
    }

    if !problems.is_empty() {
        return Err(format!(
            "OTA manifest verification failed ({} problem(s)):\n  - {}",
            problems.len(),
            problems.join("\n  - ")
        ));
    }

    Ok(OtaCatalogVerifyReport {
        format: OTA_CATALOG_VERIFY_FORMAT.into(),
        version: OTA_CATALOG_VERIFY_VERSION,
        product: catalog.product,
        manifest_sha256: manifest_sha256.into(),
        verified: true,
        entry_count: verified_entries.len(),
        total_bytes,
        ofw1_count,
        entries: verified_entries,
    })
}

/// Builds a deterministic board-agnostic fleet OTA catalog (`ota-manifest.json`,
/// `gaia.ota-manifest` v1) from a `gaia.firmware-bundle` manifest, its packed
/// firmware images, release version, default chunk size, and optional per-entry
/// JSON `hints` (`rollback_epoch`, `min_bootloader_rev`, `chunk_size`,
/// `version`, `image_path`, `require_ofw1`).
#[node(
    id = "gaia.firmware.ota-manifest",
    inputs(
        store,
        bundle,
        names,
        images,
        default_version,
        default_chunk_size,
        hints
    ),
    outputs(manifest)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_ota_manifest(
    store: &str,
    bundle: Artifact,
    names: &str,
    images: FanIn<'_, Artifact>,
    default_version: &str,
    default_chunk_size: u64,
    hints: &str,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let list: Vec<Artifact> = images.iter().map(|a| (*a).clone()).collect();
    build_ota_manifest_artifact(
        store,
        &bundle,
        names,
        &list,
        default_version,
        default_chunk_size,
        hints,
        cx,
    )
}

/// Slice helper for [`firmware_ota_manifest`].
#[allow(clippy::too_many_arguments)]
pub fn build_ota_manifest_artifact(
    store: &str,
    bundle: &Artifact,
    names: &str,
    images: &[Artifact],
    default_version: &str,
    default_chunk_size: u64,
    hints: &str,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);
    let bundle_obj = bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`bundle` artifact is not in the store".into()))?;
    let bundle_raw =
        std::fs::read(store.path(&bundle_obj)).map_err(|e| fail(format!("reading bundle: {e}")))?;
    let parsed_bundle: FirmwareBundle =
        serde_json::from_slice(&bundle_raw).map_err(|e| fail(format!("parsing bundle: {e}")))?;
    if parsed_bundle.format != BUNDLE_FORMAT || parsed_bundle.version != BUNDLE_VERSION {
        return Err(fail(format!(
            "bundle has format `{}` version {}, expected `{BUNDLE_FORMAT}` version {BUNDLE_VERSION}",
            parsed_bundle.format, parsed_bundle.version
        )));
    }
    if parsed_bundle.images.is_empty() {
        return Err(fail("bundle contains no images".into()));
    }
    let default_cs = normalize_chunk_size(default_chunk_size).map_err(fail)?;
    let def_ver = default_version.trim();

    let given_names = parse_names(names);
    if !given_names.is_empty() && given_names.len() != images.len() {
        return Err(fail(format!(
            "`names` lists {} image name(s), but {} image artifact(s) were given",
            given_names.len(),
            images.len()
        )));
    }
    if given_names.is_empty() && images.len() != parsed_bundle.images.len() {
        return Err(fail(format!(
            "bundle lists {} image(s), but {} image artifact(s) were given (pass `names` to map explicitly)",
            parsed_bundle.images.len(),
            images.len()
        )));
    }

    let mut image_map: BTreeMap<String, gaia_store::ObjectRef> = BTreeMap::new();
    for (idx, art) in images.iter().enumerate() {
        let obj = art
            .object
            .object_ref()
            .ok_or_else(|| fail(format!("images[{idx}] is not in the store")))?;
        let name = if let Some(n) = given_names.get(idx) {
            n.clone()
        } else {
            parsed_bundle.images[idx].name.clone()
        };
        if image_map.insert(name.clone(), obj).is_some() {
            return Err(fail(format!(
                "duplicate image name `{name}` in `names` input"
            )));
        }
    }

    let hint_map = parse_hints_json(hints).map_err(fail)?;
    let canonical_hints =
        serde_json::to_string(&hint_map).map_err(|e| fail(format!("canonicalizing hints: {e}")))?;

    let mut key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("default_version", def_ver)
        .config("default_chunk_size", default_cs.to_string())
        .config("hints", &canonical_hints)
        .input("bundle", bundle_obj.digest);
    for (idx, (name, obj)) in image_map.iter().enumerate() {
        key = key
            .config(&format!("image.{idx}.name"), name)
            .input(&format!("image.{idx}"), obj.digest);
    }

    let made = Step::new(&store, cx, MAKE_NAME, key.finish()).look_up_or_make(
        &[("manifest", Path::new(OTA_CATALOG_FILE))],
        |work| {
            let mut sorted_entries: Vec<&_> = parsed_bundle.images.iter().collect();
            sorted_entries.sort_by(|a, b| a.name.cmp(&b.name));
            let wildcard_hint = hint_map.get("*");

            let mut out_entries = Vec::with_capacity(sorted_entries.len());
            for entry in sorted_entries {
                let Some(obj) = image_map.get(&entry.name) else {
                    return Err(fail(format!(
                        "missing image artifact for `{}` listed in bundle",
                        entry.name
                    )));
                };
                let src = store.path(obj);
                let img_bytes = std::fs::read(&src)
                    .map_err(|e| fail(format!("reading `{}`: {e}", entry.name)))?;
                if img_bytes.is_empty() {
                    return Err(fail(format!("image `{}` is empty", entry.name)));
                }
                let actual_sha = file_digest(&src)
                    .map_err(|e| fail(format!("digesting `{}`: {e}", entry.name)))?
                    .hex();
                if img_bytes.len() as u64 != entry.image.size_bytes
                    || actual_sha != entry.image.sha256
                {
                    return Err(fail(format!(
                        "`{}` does not match bundle entry (expected {} bytes {}, got {} bytes {})",
                        entry.name,
                        entry.image.size_bytes,
                        entry.image.sha256,
                        img_bytes.len(),
                        actual_sha
                    )));
                }

                let merged = merge_hint(wildcard_hint, hint_map.get(&entry.name));
                let version = merged
                    .version
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(def_ver)
                    .to_string();
                if version.is_empty() {
                    return Err(fail(format!(
                        "OTA entry `{}` has no version (set `default_version` or hint `version`)",
                        entry.name
                    )));
                }
                let chunk_size = match merged.chunk_size {
                    Some(cs) => normalize_chunk_size(u64::from(cs)).map_err(fail)?,
                    None => default_cs,
                };
                let chunk_count = u32::try_from(img_bytes.len().div_ceil(chunk_size as usize))
                    .map_err(|_| fail("chunk count overflows u32".into()))?;
                let image_path = match merged.image_path.as_deref() {
                    Some(raw) if !raw.trim().is_empty() => raw.trim().to_string(),
                    _ => format!("images/{}.{}", entry.name, entry.image.kind),
                };
                validate_safe_rel_path(&image_path).map_err(fail)?;

                let ofw1 = detect_and_verify_ofw1_bytes(&img_bytes)
                    .map_err(|e| fail(format!("image `{}`: {e}", entry.name)))?;
                if merged.require_ofw1 == Some(true) && ofw1.is_none() {
                    return Err(fail(format!(
                        "OTA entry `{}` requires an OFW1 header/trailer, but none was found",
                        entry.name
                    )));
                }
                let rollback_epoch = merged
                    .rollback_epoch
                    .or_else(|| ofw1.as_ref().map(|o| o.firmware_version))
                    .unwrap_or(0);
                let min_bootloader_rev = merged.min_bootloader_rev.unwrap_or(0);

                let chip = merged
                    .chip
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .or_else(|| entry.chip.clone());
                let target_triple = merged
                    .target_triple
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .or_else(|| entry.target_triple.clone());

                out_entries.push(OtaCatalogEntry {
                    name: entry.name.clone(),
                    chip,
                    target_triple,
                    version,
                    rollback_epoch,
                    min_bootloader_rev,
                    image_path,
                    size_bytes: img_bytes.len() as u64,
                    sha256: actual_sha,
                    crc32c: fmt_crc32c(crc32c(&img_bytes)),
                    chunk_size,
                    chunk_count,
                    ofw1,
                });
            }

            let catalog = OtaCatalog {
                format: OTA_CATALOG_FORMAT.into(),
                version: OTA_CATALOG_VERSION,
                product: parsed_bundle.product.clone(),
                entry_count: out_entries.len(),
                entries: out_entries,
            };
            let json = serde_json::to_vec_pretty(&catalog)
                .map_err(|e| fail(format!("serializing {OTA_CATALOG_FILE}: {e}")))?;
            std::fs::write(work.dir().join(OTA_CATALOG_FILE), json)
                .map_err(|e| fail(format!("writing {OTA_CATALOG_FILE}: {e}")))
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("manifest"),
        object: made.outputs["manifest"].into(),
    })
}

/// Fail-closed verifier node checking `ota-manifest.json` (`gaia.ota-manifest`
/// v1) against a release/bundle `Tree` (`tree`, plus optional external
/// `manifest` artifact; when omitted, reads `ota-manifest.json` from `tree`).
#[node(
    id = "gaia.check.ota-manifest",
    inputs(store, tree, manifest),
    outputs(report)
)]
pub fn check_ota_manifest(
    store: &str,
    tree: Tree,
    manifest: Option<&Artifact>,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let tree_obj = tree
        .object
        .object_ref()
        .ok_or_else(|| fail("`tree` is not in the store".into()))?;
    let man_obj = match manifest {
        Some(art) => Some(
            art.object
                .object_ref()
                .ok_or_else(|| fail("`manifest` artifact is not in the store".into()))?,
        ),
        None => None,
    };

    let mut key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION).input("tree", tree_obj.digest);
    if let Some(m) = man_obj {
        key = key.input("manifest", m.digest);
    }

    let made = Step::new(&store, cx, CHECK_NAME, key.finish()).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let root = store.path(&tree_obj);
            let (man_bytes, man_sha) = if let Some(m) = man_obj {
                let p = store.path(&m);
                let b = std::fs::read(&p)
                    .map_err(|e| fail(format!("reading manifest artifact: {e}")))?;
                (b, m.digest.hex())
            } else {
                let p = root.join(OTA_CATALOG_FILE);
                let meta = std::fs::symlink_metadata(&p)
                    .map_err(|_| fail(format!("tree is missing `{OTA_CATALOG_FILE}`")))?;
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(fail(format!(
                        "`{OTA_CATALOG_FILE}` in tree must be a regular file (not a symlink)"
                    )));
                }
                let b = std::fs::read(&p)
                    .map_err(|e| fail(format!("reading `{OTA_CATALOG_FILE}`: {e}")))?;
                let sha = file_digest(&p)
                    .map_err(|e| fail(format!("digesting `{OTA_CATALOG_FILE}`: {e}")))?
                    .hex();
                (b, sha)
            };

            let report = verify_ota_manifest_in_tree(&root, &man_bytes, &man_sha).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            std::fs::write(work.dir().join(VERIFY_FILE), json)
                .map_err(|e| fail(format!("writing {VERIFY_FILE}: {e}")))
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
    use crate::firmware::{
        ElfManifestEntry, FIRMWARE_FORMAT, FIRMWARE_VERSION, FirmwareManifest, ImageManifestEntry,
    };
    use gaia_step::{logs_dir, step_records};
    use std::os::unix::fs::symlink;

    fn stamp_ofw1_trailer(
        payload: &[u8],
        target: &str,
        rev_min: u16,
        rev_max: u16,
        ver: u32,
    ) -> Vec<u8> {
        let total = (payload.len() + OFW1_LEN) as u32;
        let mut hdr = [0u8; OFW1_LEN];
        hdr[0..4].copy_from_slice(&OFW1_MAGIC);
        hdr[4..6].copy_from_slice(&OFW1_VERSION.to_le_bytes());
        hdr[6..8].copy_from_slice(&0u16.to_le_bytes());
        hdr[8..12].copy_from_slice(&ver.to_le_bytes());
        hdr[12..14].copy_from_slice(&rev_min.to_le_bytes());
        hdr[14..16].copy_from_slice(&rev_max.to_le_bytes());
        let tb = target.as_bytes();
        hdr[16..16 + tb.len()].copy_from_slice(tb);
        hdr[32..36].copy_from_slice(&total.to_le_bytes());
        let crc = crc32c(&hdr[..36]);
        hdr[36..40].copy_from_slice(&crc.to_le_bytes());
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(payload);
        out.extend_from_slice(&hdr);
        out
    }

    fn make_image_and_manifest(
        store: &Store,
        chip: &str,
        triple: &str,
        img_bytes: &[u8],
    ) -> (Artifact, Artifact) {
        let dir = tempfile::tempdir().expect("tempdir");
        let img_path = dir.path().join("fw.bin");
        std::fs::write(&img_path, img_bytes).expect("write");
        let sha = file_digest(&img_path).expect("digest").hex();
        let img_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&img_path).expect("put img").into(),
        };
        let man = FirmwareManifest {
            format: FIRMWARE_FORMAT.into(),
            version: FIRMWARE_VERSION,
            target_triple: Some(triple.into()),
            chip: Some(chip.into()),
            flash: None,
            elf: ElfManifestEntry {
                path: "bin/app".into(),
                sha256: "22".repeat(32),
                size_bytes: 1024,
                text_bytes: 512,
                rodata_bytes: 128,
                data_bytes: 64,
                bss_bytes: 64,
                flash_bytes: 704,
                ram_bytes: 128,
            },
            image: ImageManifestEntry {
                kind: "bin".into(),
                sha256: sha,
                size_bytes: img_bytes.len() as u64,
            },
        };
        let man_path = dir.path().join("manifest.json");
        std::fs::write(&man_path, serde_json::to_vec_pretty(&man).expect("json")).expect("write");
        let man_art = Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: store.put_file(&man_path).expect("put man").into(),
        };
        (img_art, man_art)
    }

    #[test]
    fn builds_and_verifies_ota_catalog_with_ofw1_reproducibly_and_fails_closed_on_tamper() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let ofw_img = stamp_ofw1_trailer(&vec![0x5Au8; 600], "node-ofw1", 1, 5, 42);
        let raw_img = vec![0x33u8; 512];

        let (img1_a, man1_a) =
            make_image_and_manifest(&store_a, "chip-a", "riscv32imac-unknown-none-elf", &ofw_img);
        let (img2_a, man2_a) =
            make_image_and_manifest(&store_a, "chip-b", "thumbv7em-none-eabihf", &raw_img);
        let (bun_a, _) = bundle_manifests(
            &sa,
            "ota-fleet",
            "alpha,beta",
            &[man1_a, man2_a],
            &Ctx::new(),
        )
        .expect("bundle a");

        let (img1_b, man1_b) =
            make_image_and_manifest(&store_b, "chip-a", "riscv32imac-unknown-none-elf", &ofw_img);
        let (img2_b, man2_b) =
            make_image_and_manifest(&store_b, "chip-b", "thumbv7em-none-eabihf", &raw_img);
        let (bun_b, _) = bundle_manifests(
            &sb,
            "ota-fleet",
            "beta,alpha",
            &[man2_b, man1_b],
            &Ctx::new(),
        )
        .expect("bundle b");

        let hints = r#"{
            "alpha": {"min_bootloader_rev": 2, "require_ofw1": true},
            "beta": {"rollback_epoch": 7, "min_bootloader_rev": 1, "chunk_size": 256}
        }"#;

        let cat_a1 = build_ota_manifest_artifact(
            &sa,
            &bun_a,
            "alpha,beta",
            &[img1_a.clone(), img2_a.clone()],
            "2.4.0",
            512,
            hints,
            &Ctx::new(),
        )
        .expect("cat a1");
        let cat_a2 = build_ota_manifest_artifact(
            &sa,
            &bun_a,
            "beta,alpha",
            &[img2_a, img1_a],
            "2.4.0",
            512,
            hints,
            &Ctx::new(),
        )
        .expect("cat a2 reversed hits cache");
        assert_eq!(cat_a1.object, cat_a2.object);

        let cat_b = build_ota_manifest_artifact(
            &sb,
            &bun_b,
            "alpha,beta",
            &[img1_b, img2_b],
            "2.4.0",
            512,
            hints,
            &Ctx::new(),
        )
        .expect("cat b");
        assert_eq!(cat_a1.object, cat_b.object);

        let cat_bytes =
            std::fs::read(cat_a1.object.path_in(&store_a).expect("in store")).expect("read");
        let parsed: OtaCatalog = serde_json::from_slice(&cat_bytes).expect("json");
        assert_eq!(parsed.format, OTA_CATALOG_FORMAT);
        assert_eq!(parsed.version, OTA_CATALOG_VERSION);
        assert_eq!(parsed.entry_count, 2);
        // alpha auto-extracted OFW1 firmware_version=42 as default rollback_epoch!
        assert_eq!(parsed.entries[0].name, "alpha");
        assert_eq!(parsed.entries[0].rollback_epoch, 42);
        assert_eq!(parsed.entries[0].min_bootloader_rev, 2);
        assert_eq!(
            parsed.entries[0]
                .ofw1
                .as_ref()
                .map(|o| o.target_id.as_str()),
            Some("node-ofw1")
        );
        assert_eq!(parsed.entries[1].name, "beta");
        assert_eq!(parsed.entries[1].rollback_epoch, 7);
        assert_eq!(parsed.entries[1].chunk_size, 256);
        assert_eq!(parsed.entries[1].chunk_count, 2);
        assert!(parsed.entries[1].ofw1.is_none());

        let tree_dir = work.path().join("tree");
        std::fs::create_dir_all(tree_dir.join("images")).expect("mkdir");
        std::fs::write(tree_dir.join("images/alpha.bin"), &ofw_img).expect("write alpha");
        std::fs::write(tree_dir.join("images/beta.bin"), &raw_img).expect("write beta");
        std::fs::write(tree_dir.join(OTA_CATALOG_FILE), &cat_bytes).expect("write cat");
        let tree = Tree {
            object: store_a.put_tree(&tree_dir).expect("put tree").into(),
            entries: Vec::new(),
        };

        let ver = check_ota_manifest(&sa, tree, None, &Ctx::new()).expect("verify pass");
        let ver_rep: OtaCatalogVerifyReport = serde_json::from_slice(
            &std::fs::read(ver.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(ver_rep.format, OTA_CATALOG_VERIFY_FORMAT);
        assert_eq!(ver_rep.version, OTA_CATALOG_VERIFY_VERSION);
        assert!(ver_rep.verified);
        assert_eq!(ver_rep.entry_count, 2);
        assert_eq!(ver_rep.ofw1_count, 1);

        // 1) Tampering OFW1 firmware_version inside ota-manifest.json fails closed!
        let mut bad_ofw_meta = parsed.clone();
        bad_ofw_meta.entries[0]
            .ofw1
            .as_mut()
            .expect("ofw1")
            .firmware_version = 999;
        let err_meta = verify_ota_manifest_in_tree(
            &tree_dir,
            &serde_json::to_vec(&bad_ofw_meta).expect("json"),
            "00",
        )
        .expect_err("OFW1 metadata mismatch must fail");
        assert!(err_meta.contains("OFW1 metadata mismatch"), "{err_meta}");

        // 2) Symlink in image_path fails closed!
        let sym_dir = work.path().join("sym");
        std::fs::create_dir_all(sym_dir.join("images")).expect("mkdir");
        std::fs::write(sym_dir.join("images/alpha.bin"), &ofw_img).expect("write alpha");
        symlink(
            tree_dir.join("images/beta.bin"),
            sym_dir.join("images/beta.bin"),
        )
        .expect("symlink");
        let err_sym =
            verify_ota_manifest_in_tree(&sym_dir, &cat_bytes, "00").expect_err("symlink must fail");
        assert!(err_sym.contains("forbidden symlink"), "{err_sym}");

        // 3) Path traversal fails closed!
        let mut trav = parsed;
        trav.entries[0].image_path = "../outside.bin".into();
        let err_trav =
            verify_ota_manifest_in_tree(&tree_dir, &serde_json::to_vec(&trav).expect("json"), "00")
                .expect_err("path traversal must fail");
        assert!(err_trav.contains("path traversal"), "{err_trav}");

        let records = step_records(&logs_dir(&store_a));
        let make_hits: Vec<bool> = records
            .iter()
            .filter(|r| r.step == MAKE_NAME)
            .map(|r| r.made)
            .collect();
        assert_eq!(make_hits, [true, false]);
    }
}
