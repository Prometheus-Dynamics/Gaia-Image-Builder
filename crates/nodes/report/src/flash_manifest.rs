//! `gaia.firmware.flash-manifest` & `gaia.check.flash-manifest`: pure-Rust,
//! zero-unsafe generator and fail-closed verifier for `flash-manifest.json`
//! (`gaia.flash-manifest` v1) — a board-agnostic, schema-versioned manifest
//! describing one or more flashable firmware images for hardware flashers.
//!
//! Each image entry records:
//! - `name`, optional data-driven `chip` and `target_triple`,
//! - `image_format` (`esp-merged`, `esp-app`, `uf2`, `ihex`, `srec`, `raw-bin`),
//! - `flash_offset_hex` (canonical lowercase `0x...`, e.g. `0x0` or `0x10000`),
//! - relative `image_path` (e.g. `images/<name>.<kind>`),
//! - `size_bytes`, `sha256`, and Castagnoli `crc32c` (`0x82F63B78`),
//! - optional `flash_size`, `flash_mode`, `flash_freq`, `baud`, and
//!   `usb_match` (`[{"vid": "0xXXXX", "pid": "0xXXXX"}]`) hints.
//!
//! `gaia.check.flash-manifest` verifies `flash-manifest.json` fail-closed
//! against a release/bundle `Tree`: every referenced image must exist as a
//! regular file with exact `size_bytes`/`sha256`/`crc32c`, valid hex offset,
//! valid format and USB VID/PID pairs, zero symlinks along any path component,
//! and zero path traversal.

use crate::bundle::{BUNDLE_FORMAT, BUNDLE_VERSION, FirmwareBundle};
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::{Digest, file_digest};
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

const MAKE_NAME: &str = "gaia.firmware.flash-manifest";
const CHECK_NAME: &str = "gaia.check.flash-manifest";
const RECIPE_VERSION: u32 = 1;
/// Standard filename inside a release tree.
pub const FLASH_MANIFEST_FILE: &str = "flash-manifest.json";
const VERIFY_FILE: &str = "flash-manifest-verify.json";

/// Schema identifier of [`FlashManifest`].
pub const FLASH_MANIFEST_FORMAT: &str = "gaia.flash-manifest";
/// Schema version of [`FlashManifest`].
pub const FLASH_MANIFEST_VERSION: u32 = 1;

/// Schema identifier of [`FlashManifestVerifyReport`].
pub const FLASH_VERIFY_FORMAT: &str = "gaia.flash-manifest-verify";
/// Schema version of [`FlashManifestVerifyReport`].
pub const FLASH_VERIFY_VERSION: u32 = 1;

/// Allowed canonical values of [`FlashImageEntry::image_format`].
pub const ALLOWED_IMAGE_FORMATS: &[&str] =
    &["esp-merged", "esp-app", "uf2", "ihex", "srec", "raw-bin"];

const CRC32C_POLY_REFLECTED: u32 = 0x82F6_3B78;
const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0usize;
        while bit < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ CRC32C_POLY_REFLECTED;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Castagnoli CRC-32C (RFC 3720 / reflected polynomial `0x82F63B78`).
pub fn crc32c(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32C_TABLE[idx];
    }
    !crc
}

fn fmt_crc32c(val: u32) -> String {
    format!("{val:08x}")
}

/// USB VID/PID match pair for hardware discovery (canonical lowercase `0xXXXX`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UsbMatch {
    pub vid: String,
    pub pid: String,
}

/// Optional per-image (or `"*"` wildcard) hints passed via the `hints` JSON
/// input to `gaia.firmware.flash-manifest`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashImageHint {
    #[serde(default)]
    pub chip: Option<String>,
    #[serde(default)]
    pub target_triple: Option<String>,
    #[serde(default)]
    pub image_format: Option<String>,
    #[serde(default)]
    pub flash_offset_hex: Option<String>,
    #[serde(default)]
    pub image_path: Option<String>,
    #[serde(default)]
    pub flash_size: Option<String>,
    #[serde(default)]
    pub flash_mode: Option<String>,
    #[serde(default)]
    pub flash_freq: Option<String>,
    #[serde(default)]
    pub baud: Option<u32>,
    #[serde(default)]
    pub usb_match: Vec<UsbMatch>,
}

/// One flashable image entry inside [`FlashManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashImageEntry {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_triple: Option<String>,
    pub image_format: String,
    pub flash_offset_hex: String,
    pub image_path: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub crc32c: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_freq: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baud: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usb_match: Vec<UsbMatch>,
}

/// Deterministic hardware-flasher manifest (`flash-manifest.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashManifest {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub image_count: usize,
    pub images: Vec<FlashImageEntry>,
}

/// One verified image summary inside [`FlashManifestVerifyReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedFlashImage {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    pub image_format: String,
    pub flash_offset_hex: String,
    pub image_path: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub crc32c: String,
}

/// Deterministic fail-closed verification report (`flash-manifest-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashManifestVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub manifest_sha256: String,
    pub verified: bool,
    pub image_count: usize,
    pub total_bytes: u64,
    pub images: Vec<VerifiedFlashImage>,
}

fn parse_names(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// Detects the canonical flash image format from raw image bytes.
pub fn detect_flash_image_format(bytes: &[u8]) -> &'static str {
    if bytes.len() >= 512
        && bytes.len().is_multiple_of(512)
        && u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == 0x0A32_4655
        && u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) == 0x9E5D_5157
    {
        return "uf2";
    }
    if bytes.starts_with(b":") {
        return "ihex";
    }
    if bytes.first() == Some(&b'S') && matches!(bytes.get(1), Some(b'0'..=b'9')) {
        return "srec";
    }
    if bytes.len() >= 0x8020 && bytes[0x8000..0x8002] == [0xAA, 0x50] {
        return "esp-merged";
    }
    if bytes.first() == Some(&0xE9) {
        return "esp-app";
    }
    "raw-bin"
}

fn default_offset_for_format(image_format: &str) -> &'static str {
    match image_format {
        "esp-app" => "0x10000",
        _ => "0x0",
    }
}

/// Validates and normalizes an `image_format` string into one of
/// [`ALLOWED_IMAGE_FORMATS`].
pub fn normalize_image_format(raw: &str) -> Result<String, String> {
    let norm = match raw.trim().to_ascii_lowercase().as_str() {
        "hex" | "ihex" => "ihex",
        "srec" | "srecord" | "mot" => "srec",
        "uf2" => "uf2",
        "esp-merged" => "esp-merged",
        "esp-app" => "esp-app",
        "raw-bin" | "bin" | "raw" => "raw-bin",
        other => {
            return Err(format!(
                "unsupported `image_format` `{other}` (expected one of {})",
                ALLOWED_IMAGE_FORMATS.join(", ")
            ));
        }
    };
    Ok(norm.into())
}

/// Validates a hexadecimal flash offset (`0x...`) and returns canonical
/// lowercase `0x...` (for example `"0x0"`, `"0x10000"`).
pub fn normalize_hex_offset(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .ok_or_else(|| {
            format!("invalid `flash_offset_hex` `{raw}` (expected `0x`-prefixed hex)")
        })?;
    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "invalid `flash_offset_hex` `{raw}` (expected `0x`-prefixed hex digits)"
        ));
    }
    let val = u64::from_str_radix(hex, 16)
        .map_err(|_| format!("`flash_offset_hex` `{raw}` overflows u64"))?;
    Ok(format!("{val:#x}"))
}

fn normalize_usb_id(label: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .ok_or_else(|| format!("invalid USB `{label}` `{raw}` (expected `0xXXXX`)"))?;
    if hex.is_empty() || hex.len() > 4 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "invalid USB `{label}` `{raw}` (expected 16-bit `0xXXXX` hex)"
        ));
    }
    let val = u16::from_str_radix(hex, 16)
        .map_err(|_| format!("invalid USB `{label}` `{raw}` (must fit in u16)"))?;
    Ok(format!("{val:#06x}"))
}

fn normalize_usb_matches(matches: &[UsbMatch]) -> Result<Vec<UsbMatch>, String> {
    let mut set = BTreeSet::new();
    for m in matches {
        let vid = normalize_usb_id("vid", &m.vid)?;
        let pid = normalize_usb_id("pid", &m.pid)?;
        set.insert(UsbMatch { vid, pid });
    }
    Ok(set.into_iter().collect())
}

fn validate_safe_rel_path(rel: &str) -> Result<(), String> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains('\0') {
        return Err(format!("unsafe relative `image_path` `{rel}`"));
    }
    let p = Path::new(rel);
    let mut count = 0usize;
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => {
                if seg.is_empty() {
                    return Err(format!("unsafe empty path segment in `{rel}`"));
                }
                count += 1;
            }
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

fn parse_hints_json(raw: &str) -> Result<BTreeMap<String, FlashImageHint>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(BTreeMap::new());
    }
    serde_json::from_str(trimmed).map_err(|e| format!("parsing flash manifest `hints` JSON: {e}"))
}

fn merge_hint(
    default: Option<&FlashImageHint>,
    specific: Option<&FlashImageHint>,
) -> FlashImageHint {
    let mut out = default.cloned().unwrap_or_default();
    if let Some(s) = specific {
        if s.chip.is_some() {
            out.chip = s.chip.clone();
        }
        if s.target_triple.is_some() {
            out.target_triple = s.target_triple.clone();
        }
        if s.image_format.is_some() {
            out.image_format = s.image_format.clone();
        }
        if s.flash_offset_hex.is_some() {
            out.flash_offset_hex = s.flash_offset_hex.clone();
        }
        if s.image_path.is_some() {
            out.image_path = s.image_path.clone();
        }
        if s.flash_size.is_some() {
            out.flash_size = s.flash_size.clone();
        }
        if s.flash_mode.is_some() {
            out.flash_mode = s.flash_mode.clone();
        }
        if s.flash_freq.is_some() {
            out.flash_freq = s.flash_freq.clone();
        }
        if s.baud.is_some() {
            out.baud = s.baud;
        }
        if !s.usb_match.is_empty() {
            out.usb_match = s.usb_match.clone();
        }
    }
    out
}

/// Validates `FlashManifest` internal consistency and verifies every
/// referenced image file inside `root` fail-closed (no symlinks anywhere along
/// the path, no path traversal, exact `size_bytes`, exact `sha256`, exact
/// Castagnoli `crc32c`, valid hex offset, allowed image format, valid USB IDs).
pub fn verify_flash_manifest_in_tree(
    root: &Path,
    manifest_bytes: &[u8],
    manifest_sha256: &str,
) -> Result<FlashManifestVerifyReport, String> {
    if !root.is_dir() {
        return Err("target root is not a directory".into());
    }
    let manifest: FlashManifest = serde_json::from_slice(manifest_bytes)
        .map_err(|e| format!("parsing `{FLASH_MANIFEST_FILE}`: {e}"))?;
    if manifest.format != FLASH_MANIFEST_FORMAT || manifest.version != FLASH_MANIFEST_VERSION {
        return Err(format!(
            "`{FLASH_MANIFEST_FILE}` has format `{}` version {}, expected `{FLASH_MANIFEST_FORMAT}` version {FLASH_MANIFEST_VERSION}",
            manifest.format, manifest.version
        ));
    }
    if manifest.product.trim().is_empty() {
        return Err(format!("`{FLASH_MANIFEST_FILE}` has empty `product`"));
    }
    if manifest.images.is_empty() {
        return Err(format!("`{FLASH_MANIFEST_FILE}` lists zero images"));
    }
    if manifest.image_count != manifest.images.len() {
        return Err(format!(
            "`{FLASH_MANIFEST_FILE}` declares image_count={}, but contains {} image(s)",
            manifest.image_count,
            manifest.images.len()
        ));
    }

    let mut seen_names = BTreeSet::new();
    let mut verified_images = Vec::with_capacity(manifest.images.len());
    let mut total_bytes = 0u64;
    let mut problems = Vec::new();

    for entry in &manifest.images {
        if entry.name.trim().is_empty() {
            problems.push("image entry has empty `name`".into());
            continue;
        }
        if !seen_names.insert(entry.name.as_str()) {
            problems.push(format!("duplicate image name `{}`", entry.name));
            continue;
        }
        if !ALLOWED_IMAGE_FORMATS.contains(&entry.image_format.as_str()) {
            problems.push(format!(
                "image `{}` has unsupported image_format `{}`",
                entry.name, entry.image_format
            ));
        }
        match normalize_hex_offset(&entry.flash_offset_hex) {
            Ok(canon) if canon == entry.flash_offset_hex => {}
            Ok(canon) => problems.push(format!(
                "image `{}` flash_offset_hex `{}` is not canonical (expected `{canon}`)",
                entry.name, entry.flash_offset_hex
            )),
            Err(e) => problems.push(format!("image `{}`: {e}", entry.name)),
        }
        if !is_lower_hex_len(&entry.sha256, 64) {
            problems.push(format!(
                "image `{}` has invalid sha256 `{}`",
                entry.name, entry.sha256
            ));
        }
        if !is_lower_hex_len(&entry.crc32c, 8) {
            problems.push(format!(
                "image `{}` has invalid crc32c `{}`",
                entry.name, entry.crc32c
            ));
        }
        if let Some(baud) = entry.baud
            && baud == 0
        {
            problems.push(format!("image `{}` has baud=0", entry.name));
        }
        if let Err(e) = normalize_usb_matches(&entry.usb_match) {
            problems.push(format!("image `{}` usb_match: {e}", entry.name));
        }
        if let Err(e) = validate_safe_rel_path(&entry.image_path) {
            problems.push(format!("image `{}`: {e}", entry.name));
            continue;
        }

        // Walk every component from `root` to `entry.image_path` with
        // symlink_metadata so symlinks anywhere along the path fail closed.
        let mut cursor = root.to_path_buf();
        let comps: Vec<_> = Path::new(&entry.image_path).components().collect();
        let mut path_ok = true;
        for (idx, comp) in comps.iter().enumerate() {
            cursor.push(comp);
            let meta = match std::fs::symlink_metadata(&cursor) {
                Ok(m) => m,
                Err(_) => {
                    problems.push(format!(
                        "image `{}` missing file `{}`",
                        entry.name, entry.image_path
                    ));
                    path_ok = false;
                    break;
                }
            };
            if meta.file_type().is_symlink() {
                problems.push(format!(
                    "image `{}` path `{}` traverses a forbidden symlink",
                    entry.name, entry.image_path
                ));
                path_ok = false;
                break;
            }
            let is_last = idx + 1 == comps.len();
            if is_last {
                if !meta.is_file() {
                    problems.push(format!(
                        "image `{}` path `{}` is not a regular file",
                        entry.name, entry.image_path
                    ));
                    path_ok = false;
                }
            } else if !meta.is_dir() {
                problems.push(format!(
                    "image `{}` parent component of `{}` is not a directory",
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
        if bytes.len() as u64 != entry.size_bytes {
            problems.push(format!(
                "image `{}` (`{}`) size mismatch: manifest declares {} bytes, got {} bytes",
                entry.name,
                entry.image_path,
                entry.size_bytes,
                bytes.len()
            ));
            continue;
        }
        let actual_sha = Digest::of_bytes(&bytes).hex();
        if actual_sha != entry.sha256 {
            problems.push(format!(
                "image `{}` (`{}`) SHA-256 mismatch (expected {}, got {actual_sha})",
                entry.name, entry.image_path, entry.sha256
            ));
            continue;
        }
        let actual_crc = fmt_crc32c(crc32c(&bytes));
        if actual_crc != entry.crc32c {
            problems.push(format!(
                "image `{}` (`{}`) CRC-32C mismatch (expected {}, got {actual_crc})",
                entry.name, entry.image_path, entry.crc32c
            ));
            continue;
        }

        total_bytes = total_bytes.saturating_add(entry.size_bytes);
        verified_images.push(VerifiedFlashImage {
            name: entry.name.clone(),
            chip: entry.chip.clone(),
            image_format: entry.image_format.clone(),
            flash_offset_hex: entry.flash_offset_hex.clone(),
            image_path: entry.image_path.clone(),
            size_bytes: entry.size_bytes,
            sha256: entry.sha256.clone(),
            crc32c: entry.crc32c.clone(),
        });
    }

    if !problems.is_empty() {
        return Err(format!(
            "flash manifest verification failed ({} problem(s)):\n  - {}",
            problems.len(),
            problems.join("\n  - ")
        ));
    }

    Ok(FlashManifestVerifyReport {
        format: FLASH_VERIFY_FORMAT.into(),
        version: FLASH_VERIFY_VERSION,
        product: manifest.product,
        manifest_sha256: manifest_sha256.into(),
        verified: true,
        image_count: verified_images.len(),
        total_bytes,
        images: verified_images,
    })
}

/// Builds a deterministic [`FlashManifest`] (`flash-manifest.json`,
/// `gaia.flash-manifest` v1) from a `gaia.firmware-bundle` manifest, its
/// corresponding packed firmware image artifacts, and optional JSON `hints`
/// (per-image or `"*"` overrides for `flash_offset_hex`, `baud`, `usb_match`,
/// `image_format`, `image_path`, `chip`, `flash_size`, `flash_mode`, `flash_freq`).
#[node(
    id = "gaia.firmware.flash-manifest",
    inputs(store, bundle, names, images, hints),
    outputs(manifest)
)]
pub fn firmware_flash_manifest(
    store: &str,
    bundle: Artifact,
    names: &str,
    images: FanIn<'_, Artifact>,
    hints: &str,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let list: Vec<Artifact> = images.iter().map(|a| (*a).clone()).collect();
    build_flash_manifest_artifact(store, &bundle, names, &list, hints, cx)
}

/// Slice helper for [`firmware_flash_manifest`].
pub fn build_flash_manifest_artifact(
    store: &str,
    bundle: &Artifact,
    names: &str,
    images: &[Artifact],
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
        .config("hints", &canonical_hints)
        .input("bundle", bundle_obj.digest);
    for (idx, (name, obj)) in image_map.iter().enumerate() {
        key = key
            .config(&format!("image.{idx}.name"), name)
            .input(&format!("image.{idx}"), obj.digest);
    }

    let made = Step::new(&store, cx, MAKE_NAME, key.finish()).look_up_or_make(
        &[("manifest", Path::new(FLASH_MANIFEST_FILE))],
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
                let image_format = match merged.image_format.as_deref() {
                    Some(raw) if !raw.trim().is_empty() => {
                        normalize_image_format(raw).map_err(fail)?
                    }
                    _ => detect_flash_image_format(&img_bytes).to_string(),
                };
                let flash_offset_hex = match merged.flash_offset_hex.as_deref() {
                    Some(raw) if !raw.trim().is_empty() => {
                        normalize_hex_offset(raw).map_err(fail)?
                    }
                    _ => default_offset_for_format(&image_format).to_string(),
                };
                let image_path = match merged.image_path.as_deref() {
                    Some(raw) if !raw.trim().is_empty() => raw.trim().to_string(),
                    _ => format!("images/{}.{}", entry.name, entry.image.kind),
                };
                validate_safe_rel_path(&image_path).map_err(fail)?;
                if let Some(baud) = merged.baud
                    && baud == 0
                {
                    return Err(fail(format!("image `{}` hint has baud=0", entry.name)));
                }
                let usb_match = normalize_usb_matches(&merged.usb_match).map_err(fail)?;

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
                let flash_size = merged
                    .flash_size
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .or_else(|| entry.flash.as_ref().and_then(|f| f.size.clone()));
                let flash_mode = merged
                    .flash_mode
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .or_else(|| entry.flash.as_ref().and_then(|f| f.mode.clone()));
                let flash_freq = merged
                    .flash_freq
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .or_else(|| entry.flash.as_ref().and_then(|f| f.freq.clone()));

                out_entries.push(FlashImageEntry {
                    name: entry.name.clone(),
                    chip,
                    target_triple,
                    image_format,
                    flash_offset_hex,
                    image_path,
                    size_bytes: img_bytes.len() as u64,
                    sha256: actual_sha,
                    crc32c: fmt_crc32c(crc32c(&img_bytes)),
                    flash_size,
                    flash_mode,
                    flash_freq,
                    baud: merged.baud,
                    usb_match,
                });
            }

            let manifest = FlashManifest {
                format: FLASH_MANIFEST_FORMAT.into(),
                version: FLASH_MANIFEST_VERSION,
                product: parsed_bundle.product.clone(),
                image_count: out_entries.len(),
                images: out_entries,
            };
            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {FLASH_MANIFEST_FILE}: {e}")))?;
            std::fs::write(work.dir().join(FLASH_MANIFEST_FILE), json)
                .map_err(|e| fail(format!("writing {FLASH_MANIFEST_FILE}: {e}")))
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("manifest"),
        object: made.outputs["manifest"].into(),
    })
}

/// Fail-closed verifier node checking `flash-manifest.json` against a
/// release/bundle `Tree` (`tree`, plus optional external `manifest` artifact;
/// when omitted, reads `flash-manifest.json` from `tree`).
#[node(
    id = "gaia.check.flash-manifest",
    inputs(store, tree, manifest),
    outputs(report)
)]
pub fn check_flash_manifest(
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
                let p = root.join(FLASH_MANIFEST_FILE);
                let meta = std::fs::symlink_metadata(&p)
                    .map_err(|_| fail(format!("tree is missing `{FLASH_MANIFEST_FILE}`")))?;
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(fail(format!(
                        "`{FLASH_MANIFEST_FILE}` in tree must be a regular file (not a symlink)"
                    )));
                }
                let b = std::fs::read(&p)
                    .map_err(|e| fail(format!("reading `{FLASH_MANIFEST_FILE}`: {e}")))?;
                let sha = file_digest(&p)
                    .map_err(|e| fail(format!("digesting `{FLASH_MANIFEST_FILE}`: {e}")))?
                    .hex();
                (b, sha)
            };

            let report =
                verify_flash_manifest_in_tree(&root, &man_bytes, &man_sha).map_err(fail)?;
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
        ElfManifestEntry, FIRMWARE_FORMAT, FIRMWARE_VERSION, FirmwareManifest, FlashMetadata,
        ImageManifestEntry,
    };
    use gaia_step::{logs_dir, step_records};
    use std::os::unix::fs::symlink;

    fn make_esp_merged_bytes() -> Vec<u8> {
        let mut buf = vec![0xFFu8; 0x8040];
        buf[0x8000] = 0xAA;
        buf[0x8001] = 0x50;
        buf
    }

    fn make_esp_app_bytes() -> Vec<u8> {
        let mut buf = vec![0x42u8; 256];
        buf[0] = 0xE9;
        buf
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
            flash: Some(FlashMetadata {
                size: Some("16mb".into()),
                mode: Some("dio".into()),
                freq: Some("80mhz".into()),
                xtal_freq: None,
            }),
            elf: ElfManifestEntry {
                path: "bin/app".into(),
                sha256: "11".repeat(32),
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
    fn emits_and_verifies_flash_manifest_reproducibly_and_fails_closed_on_tamper_traversal_or_symlink()
     {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let merged = make_esp_merged_bytes();
        let app = make_esp_app_bytes();

        let (img1_a, man1_a) =
            make_image_and_manifest(&store_a, "chip-a", "riscv32imac-unknown-none-elf", &merged);
        let (img2_a, man2_a) =
            make_image_and_manifest(&store_a, "chip-b", "riscv32imafc-unknown-none-elf", &app);
        let (bun_a, _) = bundle_manifests(
            &sa,
            "atlas-fleet",
            "node_a,node_b",
            &[man1_a, man2_a],
            &Ctx::new(),
        )
        .expect("bundle a");

        let (img1_b, man1_b) =
            make_image_and_manifest(&store_b, "chip-a", "riscv32imac-unknown-none-elf", &merged);
        let (img2_b, man2_b) =
            make_image_and_manifest(&store_b, "chip-b", "riscv32imafc-unknown-none-elf", &app);
        let (bun_b, _) = bundle_manifests(
            &sb,
            "atlas-fleet",
            "node_b,node_a",
            &[man2_b, man1_b],
            &Ctx::new(),
        )
        .expect("bundle b");

        let hints = r#"{
            "*": {"baud": 921600},
            "node_a": {"usb_match": [{"vid": "0x303A", "pid": "0x1001"}]},
            "node_b": {"flash_offset_hex": "0x20000", "usb_match": [{"vid": "0x303a", "pid": "0x1002"}]}
        }"#;

        let fm_a1 = build_flash_manifest_artifact(
            &sa,
            &bun_a,
            "node_a,node_b",
            &[img1_a.clone(), img2_a.clone()],
            hints,
            &Ctx::new(),
        )
        .expect("fm a1");
        let fm_a2 = build_flash_manifest_artifact(
            &sa,
            &bun_a,
            "node_b,node_a",
            &[img2_a, img1_a],
            hints,
            &Ctx::new(),
        )
        .expect("fm a2 reversed hits cache");
        assert_eq!(fm_a1.object, fm_a2.object);

        let fm_b = build_flash_manifest_artifact(
            &sb,
            &bun_b,
            "node_a,node_b",
            &[img1_b, img2_b],
            hints,
            &Ctx::new(),
        )
        .expect("fm b");
        assert_eq!(fm_a1.object, fm_b.object);

        let fm_bytes =
            std::fs::read(fm_a1.object.path_in(&store_a).expect("in store")).expect("read");
        let parsed: FlashManifest = serde_json::from_slice(&fm_bytes).expect("json");
        assert_eq!(parsed.format, FLASH_MANIFEST_FORMAT);
        assert_eq!(parsed.version, FLASH_MANIFEST_VERSION);
        assert_eq!(parsed.image_count, 2);
        assert_eq!(parsed.images[0].name, "node_a");
        assert_eq!(parsed.images[0].image_format, "esp-merged");
        assert_eq!(parsed.images[0].flash_offset_hex, "0x0");
        assert_eq!(parsed.images[0].baud, Some(921_600));
        assert_eq!(
            parsed.images[0].usb_match,
            vec![UsbMatch {
                vid: "0x303a".into(),
                pid: "0x1001".into()
            }]
        );
        assert_eq!(parsed.images[1].name, "node_b");
        assert_eq!(parsed.images[1].image_format, "esp-app");
        assert_eq!(parsed.images[1].flash_offset_hex, "0x20000");

        // Assemble a tree with images + flash-manifest.json and verify via node.
        let tree_dir = work.path().join("tree");
        std::fs::create_dir_all(tree_dir.join("images")).expect("mkdir");
        std::fs::write(tree_dir.join("images/node_a.bin"), &merged).expect("write a");
        std::fs::write(tree_dir.join("images/node_b.bin"), &app).expect("write b");
        std::fs::write(tree_dir.join(FLASH_MANIFEST_FILE), &fm_bytes).expect("write fm");
        let tree = Tree {
            object: store_a.put_tree(&tree_dir).expect("put tree").into(),
            entries: Vec::new(),
        };

        let ver = check_flash_manifest(&sa, tree, None, &Ctx::new()).expect("verify ok");
        let ver_rep: FlashManifestVerifyReport = serde_json::from_slice(
            &std::fs::read(ver.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(ver_rep.format, FLASH_VERIFY_FORMAT);
        assert_eq!(ver_rep.version, FLASH_VERIFY_VERSION);
        assert!(ver_rep.verified);
        assert_eq!(ver_rep.image_count, 2);
        assert_eq!(ver_rep.total_bytes, (merged.len() + app.len()) as u64);

        // 1) Single-bit tamper in image payload fails closed.
        let mut bad_app = app.clone();
        bad_app[10] ^= 0x01;
        let bad_dir = work.path().join("tampered");
        std::fs::create_dir_all(bad_dir.join("images")).expect("mkdir");
        std::fs::write(bad_dir.join("images/node_a.bin"), &merged).expect("write a");
        std::fs::write(bad_dir.join("images/node_b.bin"), &bad_app).expect("write b");
        let err_tamper = verify_flash_manifest_in_tree(&bad_dir, &fm_bytes, "00")
            .expect_err("tampered payload must fail");
        assert!(err_tamper.contains("SHA-256 mismatch"), "{err_tamper}");

        // 2) Path traversal fails closed.
        let mut trav = parsed.clone();
        trav.images[0].image_path = "../escape.bin".into();
        let err_trav = verify_flash_manifest_in_tree(
            &tree_dir,
            &serde_json::to_vec(&trav).expect("json"),
            "00",
        )
        .expect_err("path traversal must fail");
        assert!(err_trav.contains("path traversal"), "{err_trav}");

        // 3) Symlink in image path fails closed.
        let sym_dir = work.path().join("sym");
        std::fs::create_dir_all(sym_dir.join("images")).expect("mkdir");
        std::fs::write(sym_dir.join("images/node_a.bin"), &merged).expect("write a");
        symlink(
            tree_dir.join("images/node_b.bin"),
            sym_dir.join("images/node_b.bin"),
        )
        .expect("symlink");
        let err_sym = verify_flash_manifest_in_tree(&sym_dir, &fm_bytes, "00")
            .expect_err("symlink must fail");
        assert!(err_sym.contains("forbidden symlink"), "{err_sym}");

        // 4) Bad hex offset fails closed.
        let mut bad_off = parsed;
        bad_off.images[0].flash_offset_hex = "not-hex".into();
        let err_off = verify_flash_manifest_in_tree(
            &tree_dir,
            &serde_json::to_vec(&bad_off).expect("json"),
            "00",
        )
        .expect_err("bad hex offset must fail");
        assert!(err_off.contains("flash_offset_hex"), "{err_off}");

        let records = step_records(&logs_dir(&store_a));
        let make_hits: Vec<bool> = records
            .iter()
            .filter(|r| r.step == MAKE_NAME)
            .map(|r| r.made)
            .collect();
        assert_eq!(make_hits, [true, false]);
    }
}
