//! `gaia.report.release-diff`: pure-Rust, zero-unsafe release-to-release diff
//! comparing two produced `gaia.report.firmware-release` trees (`baseline` vs
//! `current`).
//!
//! Compares:
//! - `SHA256SUMS`: added, removed, changed, and unchanged release tree files
//! - `fleet-manifest.json` (`gaia.firmware-bundle` v1): added, removed,
//!   changed, and unchanged boards plus per-board and fleet-total flash, RAM,
//!   image, and ELF byte deltas
//! - optional `sbom.json` (`gaia.cargo-sbom` v1): embedded SemVer 2.0.0
//!   dependency diff (`added`, `removed`, `upgraded`, `downgraded`,
//!   `source_changed`, `unchanged_count`)
//!
//! Emits deterministic, cross-store reproducible `release-diff.json`
//! (`gaia.release-diff` v1) and PR/release-notes Markdown `release-diff.md`
//! with zero host paths and zero timestamps.

use crate::bundle::{BUNDLE_FORMAT, BUNDLE_VERSION, FirmwareBundle};
use crate::flash_manifest::crc32c;
use crate::fleet_diff::{FleetSizeDiff, diff_bundles};
use crate::release_verify::parse_sha256sums;
use crate::sbom::{CargoSbom, SBOM_FORMAT, SBOM_VERSION};
use crate::sbom_diff::{CargoSbomDiff, diff_sboms};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::{Digest, file_digest};
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const NAME: &str = "gaia.report.release-diff";
const RECIPE_VERSION: u32 = 3;
const DIFF_FILE: &str = "release-diff.json";
const SUMMARY_FILE: &str = "release-diff.md";
const DELTAS_DIR: &str = "deltas";
const OTA_DELTA_BLOCK_SIZE: u32 = 4096;
const OTA_DELTA_FORMAT: &str = "gaia.ota-delta";
const OTA_DELTA_VERSION: u32 = 1;
const OTA_DELTA_PAYLOAD_FILE: &str = "delta.bin";
const OTA_DELTA_MANIFEST_FILE: &str = "delta-manifest.json";

/// Schema identifier of [`ReleaseDiffReport`].
pub const RELEASE_DIFF_FORMAT: &str = "gaia.release-diff";
/// Schema version of [`ReleaseDiffReport`].
pub const RELEASE_DIFF_VERSION: u32 = 1;

/// One file present in both release trees whose SHA-256 digest changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFileChange {
    pub path: String,
    pub baseline_sha256: String,
    pub current_sha256: String,
}

/// Presence transition of optional `sbom.json` across two release trees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SbomPresenceChange {
    Compared,
    Added,
    Removed,
    Absent,
}

impl SbomPresenceChange {
    /// Lowercase label matching JSON serialization and Markdown output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compared => "compared",
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Absent => "absent",
        }
    }
}

/// Per-crate `.text`/`.rodata`/`.data`/`.bss`/`flash`/`ram` delta when both
/// release trees carry `section-map.json` (`gaia.section-map` v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionMapCrateDelta {
    pub name: String,
    pub text_delta: i64,
    pub rodata_delta: i64,
    pub data_delta: i64,
    pub bss_delta: i64,
    pub flash_delta: i64,
    pub ram_delta: i64,
    pub current_flash_bytes: u64,
    pub current_ram_bytes: u64,
}

/// Per-image verified 4 KiB block-diff OTA patch summary emitted when an image
/// exists in both `baseline` and `current` release trees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseOtaDeltaSummary {
    pub name: String,
    pub image_path: String,
    pub block_size: u32,
    pub base_size_bytes: u64,
    pub target_size_bytes: u64,
    pub payload_size_bytes: u64,
    pub payload_sha256: String,
    pub payload_crc32c: String,
    pub total_blocks: u32,
    pub copied_blocks: u32,
    pub written_blocks: u32,
    pub savings_bytes: i64,
    pub savings_pct_x10: i32,
    pub verified: bool,
    pub delta_dir: String,
}

/// Deterministic firmware release diff report (`release-diff.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseDiffReport {
    pub format: String,
    pub version: u32,
    pub baseline_sha256sums_sha256: String,
    pub current_sha256sums_sha256: String,
    pub files_added: Vec<String>,
    pub files_removed: Vec<String>,
    pub files_changed: Vec<ReleaseFileChange>,
    pub files_unchanged_count: usize,
    pub fleet: FleetSizeDiff,
    pub sbom_status: SbomPresenceChange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sbom: Option<CargoSbomDiff>,
    #[serde(default = "default_absent")]
    pub section_map_status: SbomPresenceChange,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section_map_crates: Vec<SectionMapCrateDelta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ota_deltas: Vec<ReleaseOtaDeltaSummary>,
}

fn default_absent() -> SbomPresenceChange {
    SbomPresenceChange::Absent
}

#[derive(Debug, Deserialize)]
struct RawSectionMapCrate {
    name: String,
    text_bytes: u64,
    rodata_bytes: u64,
    data_bytes: u64,
    bss_bytes: u64,
    flash_bytes: u64,
    ram_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct RawSectionMap {
    format: String,
    version: u32,
    crates: Vec<RawSectionMapCrate>,
}

fn read_optional_section_map(root: &Path, label: &str) -> Result<Option<RawSectionMap>, String> {
    let path = root.join("section-map.json");
    if !path.is_file() {
        return Ok(None);
    }
    let raw =
        std::fs::read(&path).map_err(|e| format!("reading `{label}` section-map.json: {e}"))?;
    let parsed: RawSectionMap = serde_json::from_slice(&raw)
        .map_err(|e| format!("parsing `{label}` section-map.json: {e}"))?;
    if parsed.format != "gaia.section-map" || parsed.version != 1 {
        return Err(format!(
            "`{label}` section-map.json has format `{}` version {}, expected `gaia.section-map` version 1",
            parsed.format, parsed.version
        ));
    }
    Ok(Some(parsed))
}

fn signed_delta(a: u64, b: u64) -> i64 {
    let d = i128::from(b) - i128::from(a);
    i64::try_from(d).unwrap_or(if d < 0 { i64::MIN } else { i64::MAX })
}

fn diff_section_maps(base: &RawSectionMap, cur: &RawSectionMap) -> Vec<SectionMapCrateDelta> {
    let mut map: std::collections::BTreeMap<String, ([u64; 6], [u64; 6])> =
        std::collections::BTreeMap::new();
    for c in &base.crates {
        let e = map.entry(c.name.clone()).or_insert(([0; 6], [0; 6]));
        e.0[0] = e.0[0].saturating_add(c.text_bytes);
        e.0[1] = e.0[1].saturating_add(c.rodata_bytes);
        e.0[2] = e.0[2].saturating_add(c.data_bytes);
        e.0[3] = e.0[3].saturating_add(c.bss_bytes);
        e.0[4] = e.0[4].saturating_add(c.flash_bytes);
        e.0[5] = e.0[5].saturating_add(c.ram_bytes);
    }
    for c in &cur.crates {
        let e = map.entry(c.name.clone()).or_insert(([0; 6], [0; 6]));
        e.1[0] = e.1[0].saturating_add(c.text_bytes);
        e.1[1] = e.1[1].saturating_add(c.rodata_bytes);
        e.1[2] = e.1[2].saturating_add(c.data_bytes);
        e.1[3] = e.1[3].saturating_add(c.bss_bytes);
        e.1[4] = e.1[4].saturating_add(c.flash_bytes);
        e.1[5] = e.1[5].saturating_add(c.ram_bytes);
    }
    let mut deltas: Vec<SectionMapCrateDelta> = map
        .into_iter()
        .map(|(name, (b, c))| SectionMapCrateDelta {
            name,
            text_delta: signed_delta(b[0], c[0]),
            rodata_delta: signed_delta(b[1], c[1]),
            data_delta: signed_delta(b[2], c[2]),
            bss_delta: signed_delta(b[3], c[3]),
            flash_delta: signed_delta(b[4], c[4]),
            ram_delta: signed_delta(b[5], c[5]),
            current_flash_bytes: c[4],
            current_ram_bytes: c[5],
        })
        .filter(|d| {
            d.text_delta != 0
                || d.rodata_delta != 0
                || d.data_delta != 0
                || d.bss_delta != 0
                || d.flash_delta != 0
                || d.ram_delta != 0
        })
        .collect();
    deltas.sort_by(|a, b| {
        b.flash_delta
            .unsigned_abs()
            .cmp(&a.flash_delta.unsigned_abs())
            .then_with(|| b.ram_delta.unsigned_abs().cmp(&a.ram_delta.unsigned_abs()))
            .then_with(|| a.name.cmp(&b.name))
    });
    deltas
}

fn read_release_bundle(root: &Path, label: &str) -> Result<(FirmwareBundle, String), String> {
    let path = root.join("fleet-manifest.json");
    let raw =
        std::fs::read(&path).map_err(|e| format!("reading `{label}` fleet-manifest.json: {e}"))?;
    let sha = file_digest(&path)
        .map_err(|e| format!("digesting `{label}` fleet-manifest.json: {e}"))?
        .hex();
    let parsed: FirmwareBundle = serde_json::from_slice(&raw)
        .map_err(|e| format!("parsing `{label}` fleet-manifest.json: {e}"))?;
    if parsed.format != BUNDLE_FORMAT || parsed.version != BUNDLE_VERSION {
        return Err(format!(
            "`{label}` fleet-manifest.json has format `{}` version {}, expected `{BUNDLE_FORMAT}` version {BUNDLE_VERSION}",
            parsed.format, parsed.version
        ));
    }
    Ok((parsed, sha))
}

fn read_optional_sbom(root: &Path, label: &str) -> Result<Option<(CargoSbom, String)>, String> {
    let path = root.join("sbom.json");
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read(&path).map_err(|e| format!("reading `{label}` sbom.json: {e}"))?;
    let sha = file_digest(&path)
        .map_err(|e| format!("digesting `{label}` sbom.json: {e}"))?
        .hex();
    let parsed: CargoSbom =
        serde_json::from_slice(&raw).map_err(|e| format!("parsing `{label}` sbom.json: {e}"))?;
    if parsed.format != SBOM_FORMAT || parsed.version != SBOM_VERSION {
        return Err(format!(
            "`{label}` sbom.json has format `{}` version {}, expected `{SBOM_FORMAT}` version {SBOM_VERSION}",
            parsed.format, parsed.version
        ));
    }
    Ok(Some((parsed, sha)))
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum ReleaseDeltaOp {
    Copy {
        target_offset: u64,
        base_offset: u64,
        size_bytes: u32,
        crc32c: String,
    },
    Write {
        target_offset: u64,
        payload_offset: u64,
        size_bytes: u32,
        crc32c: String,
        sha256: String,
    },
}

#[derive(Debug, Clone, Serialize)]
struct ReleaseDeltaManifest {
    format: String,
    version: u32,
    block_size: u32,
    base_size_bytes: u64,
    base_sha256: String,
    base_crc32c: String,
    target_size_bytes: u64,
    target_sha256: String,
    target_crc32c: String,
    payload_file: String,
    payload_size_bytes: u64,
    payload_sha256: String,
    payload_crc32c: String,
    total_blocks: u32,
    copied_blocks: u32,
    written_blocks: u32,
    savings_bytes: i64,
    savings_pct_x10: i32,
    ops: Vec<ReleaseDeltaOp>,
}

fn fmt_crc32c(v: u32) -> String {
    format!("{v:08x}")
}

fn is_safe_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s.contains('/')
        && !s.contains('\\')
        && !s.contains('\0')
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

fn build_and_verify_ota_delta(
    base: &[u8],
    target: &[u8],
    block_size: u32,
) -> Result<(ReleaseDeltaManifest, Vec<u8>), String> {
    if target.is_empty() {
        return Err("target firmware image is empty".into());
    }
    let bs = block_size as usize;

    let mut base_index: BTreeMap<(usize, u32, [u8; 32]), u64> = BTreeMap::new();
    for (idx, chunk) in base.chunks(bs).enumerate() {
        let off = (idx as u64) * (block_size as u64);
        let key = (
            chunk.len(),
            crc32c(chunk),
            *Digest::of_bytes(chunk).as_bytes(),
        );
        base_index.entry(key).or_insert(off);
    }

    let mut payload = Vec::new();
    let mut ops = Vec::with_capacity(target.len().div_ceil(bs));
    let mut copied_blocks = 0u32;
    let mut written_blocks = 0u32;

    for (idx, chunk) in target.chunks(bs).enumerate() {
        let target_offset = (idx as u64) * (block_size as u64);
        let size_u32 = chunk.len() as u32;
        let chunk_crc = crc32c(chunk);

        let same_start = idx * bs;
        let same_end = same_start + chunk.len();
        if same_end <= base.len() && base[same_start..same_end] == *chunk {
            ops.push(ReleaseDeltaOp::Copy {
                target_offset,
                base_offset: target_offset,
                size_bytes: size_u32,
                crc32c: fmt_crc32c(chunk_crc),
            });
            copied_blocks = copied_blocks.saturating_add(1);
            continue;
        }

        let digest = Digest::of_bytes(chunk);
        let lookup = (chunk.len(), chunk_crc, *digest.as_bytes());
        if let Some(&base_offset) = base_index.get(&lookup) {
            let b_start = base_offset as usize;
            let b_end = b_start + chunk.len();
            if b_end <= base.len() && base[b_start..b_end] == *chunk {
                ops.push(ReleaseDeltaOp::Copy {
                    target_offset,
                    base_offset,
                    size_bytes: size_u32,
                    crc32c: fmt_crc32c(chunk_crc),
                });
                copied_blocks = copied_blocks.saturating_add(1);
                continue;
            }
        }

        let payload_offset = payload.len() as u64;
        payload.extend_from_slice(chunk);
        ops.push(ReleaseDeltaOp::Write {
            target_offset,
            payload_offset,
            size_bytes: size_u32,
            crc32c: fmt_crc32c(chunk_crc),
            sha256: digest.hex(),
        });
        written_blocks = written_blocks.saturating_add(1);
    }

    // Fail-closed self-verification: apply the generated ops onto `base` and
    // verify bit-for-bit equality with `target`.
    let mut reconstructed = Vec::with_capacity(target.len());
    for op in &ops {
        match op {
            ReleaseDeltaOp::Copy {
                target_offset,
                base_offset,
                size_bytes,
                crc32c: expected_crc,
            } => {
                if *target_offset != reconstructed.len() as u64 {
                    return Err("internal delta self-check: copy target offset mismatch".into());
                }
                let start = *base_offset as usize;
                let end = start + (*size_bytes as usize);
                let slice = base
                    .get(start..end)
                    .ok_or_else(|| "internal delta self-check: copy out of bounds".to_string())?;
                if fmt_crc32c(crc32c(slice)) != *expected_crc {
                    return Err("internal delta self-check: copy CRC-32C mismatch".into());
                }
                reconstructed.extend_from_slice(slice);
            }
            ReleaseDeltaOp::Write {
                target_offset,
                payload_offset,
                size_bytes,
                crc32c: expected_crc,
                sha256: expected_sha,
            } => {
                if *target_offset != reconstructed.len() as u64 {
                    return Err("internal delta self-check: write target offset mismatch".into());
                }
                let start = *payload_offset as usize;
                let end = start + (*size_bytes as usize);
                let slice = payload
                    .get(start..end)
                    .ok_or_else(|| "internal delta self-check: write out of bounds".to_string())?;
                if fmt_crc32c(crc32c(slice)) != *expected_crc
                    || Digest::of_bytes(slice).hex() != *expected_sha
                {
                    return Err("internal delta self-check: write digest mismatch".into());
                }
                reconstructed.extend_from_slice(slice);
            }
        }
    }
    if reconstructed != target {
        return Err("internal delta self-check: reconstructed image does not match target".into());
    }

    let base_len = base.len() as u64;
    let target_len = target.len() as u64;
    let payload_len = payload.len() as u64;
    let savings_bytes = (i128::from(target_len) - i128::from(payload_len))
        .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    let savings_pct_x10 = if target_len == 0 {
        0
    } else {
        let diff = i128::from(target_len) - i128::from(payload_len);
        let scaled = if diff >= 0 {
            (diff * 1000 + i128::from(target_len) / 2) / i128::from(target_len)
        } else {
            (diff * 1000 - i128::from(target_len) / 2) / i128::from(target_len)
        };
        scaled.clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32
    };

    let manifest = ReleaseDeltaManifest {
        format: OTA_DELTA_FORMAT.into(),
        version: OTA_DELTA_VERSION,
        block_size,
        base_size_bytes: base_len,
        base_sha256: Digest::of_bytes(base).hex(),
        base_crc32c: fmt_crc32c(crc32c(base)),
        target_size_bytes: target_len,
        target_sha256: Digest::of_bytes(target).hex(),
        target_crc32c: fmt_crc32c(crc32c(target)),
        payload_file: OTA_DELTA_PAYLOAD_FILE.into(),
        payload_size_bytes: payload_len,
        payload_sha256: Digest::of_bytes(&payload).hex(),
        payload_crc32c: fmt_crc32c(crc32c(&payload)),
        total_blocks: copied_blocks.saturating_add(written_blocks),
        copied_blocks,
        written_blocks,
        savings_bytes,
        savings_pct_x10,
        ops,
    };

    Ok((manifest, payload))
}

fn generate_release_ota_deltas(
    baseline: &Path,
    current: &Path,
    base_bundle: &FirmwareBundle,
    cur_bundle: &FirmwareBundle,
    deltas_out: Option<&Path>,
) -> Result<Vec<ReleaseOtaDeltaSummary>, String> {
    if let Some(dir) = deltas_out {
        mkdir_0755(dir)?;
    }

    let base_map: BTreeMap<&str, &str> = base_bundle
        .images
        .iter()
        .map(|i| (i.name.as_str(), i.image.kind.as_str()))
        .collect();
    let cur_map: BTreeMap<&str, &str> = cur_bundle
        .images
        .iter()
        .map(|i| (i.name.as_str(), i.image.kind.as_str()))
        .collect();

    let mut summaries = Vec::new();
    for (name, cur_kind) in cur_map {
        let Some(base_kind) = base_map.get(name) else {
            continue;
        };
        if !is_safe_segment(name) || !is_safe_segment(base_kind) || !is_safe_segment(cur_kind) {
            return Err(format!(
                "unsafe image name or kind `{name}` ({base_kind} -> {cur_kind})"
            ));
        }

        let base_rel = format!("images/{name}.{base_kind}");
        let cur_rel = format!("images/{name}.{cur_kind}");
        let base_path = baseline.join(&base_rel);
        let cur_path = current.join(&cur_rel);
        if !base_path.is_file() || !cur_path.is_file() {
            continue;
        }
        if std::fs::symlink_metadata(&base_path)
            .map_err(|e| format!("stat baseline `{base_rel}`: {e}"))?
            .file_type()
            .is_symlink()
            || std::fs::symlink_metadata(&cur_path)
                .map_err(|e| format!("stat current `{cur_rel}`: {e}"))?
                .file_type()
                .is_symlink()
        {
            return Err(format!(
                "symlink image `{name}` is forbidden in release diff"
            ));
        }

        let base_bytes =
            std::fs::read(&base_path).map_err(|e| format!("reading baseline `{base_rel}`: {e}"))?;
        let cur_bytes =
            std::fs::read(&cur_path).map_err(|e| format!("reading current `{cur_rel}`: {e}"))?;
        if cur_bytes.is_empty() {
            continue;
        }

        let (manifest, payload) =
            build_and_verify_ota_delta(&base_bytes, &cur_bytes, OTA_DELTA_BLOCK_SIZE)
                .map_err(|e| format!("OTA delta for `{name}`: {e}"))?;

        if let Some(root) = deltas_out {
            let img_dir = root.join(name);
            mkdir_0755(&img_dir)?;
            write_file_0644(&img_dir.join(OTA_DELTA_PAYLOAD_FILE), &payload)?;
            let man_json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| format!("serializing delta manifest for `{name}`: {e}"))?;
            write_file_0644(&img_dir.join(OTA_DELTA_MANIFEST_FILE), &man_json)?;
        }

        summaries.push(ReleaseOtaDeltaSummary {
            name: name.to_string(),
            image_path: cur_rel,
            block_size: manifest.block_size,
            base_size_bytes: manifest.base_size_bytes,
            target_size_bytes: manifest.target_size_bytes,
            payload_size_bytes: manifest.payload_size_bytes,
            payload_sha256: manifest.payload_sha256,
            payload_crc32c: manifest.payload_crc32c,
            total_blocks: manifest.total_blocks,
            copied_blocks: manifest.copied_blocks,
            written_blocks: manifest.written_blocks,
            savings_bytes: manifest.savings_bytes,
            savings_pct_x10: manifest.savings_pct_x10,
            verified: true,
            delta_dir: format!("{DELTAS_DIR}/{name}"),
        });
    }

    Ok(summaries)
}

/// Compares two produced `release/` directories on disk (`baseline` vs
/// `current`) into a deterministic [`ReleaseDiffReport`].
pub fn diff_release_dirs(baseline: &Path, current: &Path) -> Result<ReleaseDiffReport, String> {
    diff_release_dirs_with_deltas(baseline, current, None)
}

/// Compares two produced `release/` directories on disk (`baseline` vs
/// `current`), generating and self-verifying 4 KiB block-diff OTA patches for
/// every overlapping firmware image (writing `deltas/<name>/{delta.bin,delta-manifest.json}`
/// when `deltas_out` is `Some`).
pub fn diff_release_dirs_with_deltas(
    baseline: &Path,
    current: &Path,
    deltas_out: Option<&Path>,
) -> Result<ReleaseDiffReport, String> {
    if !baseline.is_dir() {
        return Err("`baseline` release root is not a directory".into());
    }
    if !current.is_dir() {
        return Err("`current` release root is not a directory".into());
    }

    let base_sums_path = baseline.join("SHA256SUMS");
    let cur_sums_path = current.join("SHA256SUMS");
    let base_sums_text = std::fs::read_to_string(&base_sums_path)
        .map_err(|e| format!("reading `baseline` SHA256SUMS: {e}"))?;
    let cur_sums_text = std::fs::read_to_string(&cur_sums_path)
        .map_err(|e| format!("reading `current` SHA256SUMS: {e}"))?;
    let base_sums_sha = file_digest(&base_sums_path)
        .map_err(|e| format!("digesting `baseline` SHA256SUMS: {e}"))?
        .hex();
    let cur_sums_sha = file_digest(&cur_sums_path)
        .map_err(|e| format!("digesting `current` SHA256SUMS: {e}"))?
        .hex();

    let base_files = parse_sha256sums(&base_sums_text)?;
    let cur_files = parse_sha256sums(&cur_sums_text)?;

    let mut all_paths: BTreeSet<&str> = BTreeSet::new();
    all_paths.extend(base_files.keys().map(String::as_str));
    all_paths.extend(cur_files.keys().map(String::as_str));

    let mut files_added = Vec::new();
    let mut files_removed = Vec::new();
    let mut files_changed = Vec::new();
    let mut files_unchanged_count = 0usize;

    for path in all_paths {
        match (base_files.get(path), cur_files.get(path)) {
            (None, Some(_)) => files_added.push(path.to_string()),
            (Some(_), None) => files_removed.push(path.to_string()),
            (Some(b_sha), Some(c_sha)) if b_sha == c_sha => files_unchanged_count += 1,
            (Some(b_sha), Some(c_sha)) => files_changed.push(ReleaseFileChange {
                path: path.to_string(),
                baseline_sha256: b_sha.clone(),
                current_sha256: c_sha.clone(),
            }),
            (None, None) => {}
        }
    }

    let (base_bundle, base_bundle_sha) = read_release_bundle(baseline, "baseline")?;
    let (cur_bundle, cur_bundle_sha) = read_release_bundle(current, "current")?;
    let fleet = diff_bundles(&base_bundle, &base_bundle_sha, &cur_bundle, &cur_bundle_sha);
    let ota_deltas =
        generate_release_ota_deltas(baseline, current, &base_bundle, &cur_bundle, deltas_out)?;

    let base_sbom = read_optional_sbom(baseline, "baseline")?;
    let cur_sbom = read_optional_sbom(current, "current")?;
    let (sbom_status, sbom) = match (base_sbom, cur_sbom) {
        (Some((bs, bsha)), Some((cs, csha))) => (
            SbomPresenceChange::Compared,
            Some(diff_sboms(&bs, &bsha, &cs, &csha)),
        ),
        (None, Some(_)) => (SbomPresenceChange::Added, None),
        (Some(_), None) => (SbomPresenceChange::Removed, None),
        (None, None) => (SbomPresenceChange::Absent, None),
    };

    let base_smap = read_optional_section_map(baseline, "baseline")?;
    let cur_smap = read_optional_section_map(current, "current")?;
    let (section_map_status, section_map_crates) = match (base_smap, cur_smap) {
        (Some(bs), Some(cs)) => (SbomPresenceChange::Compared, diff_section_maps(&bs, &cs)),
        (None, Some(_)) => (SbomPresenceChange::Added, Vec::new()),
        (Some(_), None) => (SbomPresenceChange::Removed, Vec::new()),
        (None, None) => (SbomPresenceChange::Absent, Vec::new()),
    };

    Ok(ReleaseDiffReport {
        format: RELEASE_DIFF_FORMAT.into(),
        version: RELEASE_DIFF_VERSION,
        baseline_sha256sums_sha256: base_sums_sha,
        current_sha256sums_sha256: cur_sums_sha,
        files_added,
        files_removed,
        files_changed,
        files_unchanged_count,
        fleet,
        sbom_status,
        sbom,
        section_map_status,
        section_map_crates,
        ota_deltas,
    })
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

fn fmt_signed(delta: i64) -> String {
    if delta > 0 {
        format!("+{delta}")
    } else {
        delta.to_string()
    }
}

/// Renders a [`ReleaseDiffReport`] as deterministic PR / release-notes Markdown.
pub fn render_release_diff_markdown(diff: &ReleaseDiffReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Firmware Release Diff: {}\n",
        diff.fleet.current_product
    );
    let _ = writeln!(
        out,
        "- Baseline `SHA256SUMS`: `{}`",
        short_sha(&diff.baseline_sha256sums_sha256)
    );
    let _ = writeln!(
        out,
        "- Current `SHA256SUMS`: `{}`",
        short_sha(&diff.current_sha256sums_sha256)
    );
    let _ = writeln!(
        out,
        "- Boards: {} added, {} removed, {} changed, {} unchanged",
        diff.fleet.added.len(),
        diff.fleet.removed.len(),
        diff.fleet.changed.len(),
        diff.fleet.unchanged.len()
    );
    let _ = writeln!(
        out,
        "- Release files: {} added, {} removed, {} changed, {} unchanged",
        diff.files_added.len(),
        diff.files_removed.len(),
        diff.files_changed.len(),
        diff.files_unchanged_count
    );
    let _ = writeln!(out, "- SBOM: {}\n", diff.sbom_status.as_str());

    out.push_str("## Board & Image Deltas\n\n");
    out.push_str(
        "| Image | Status | Flash (B) | Flash Delta | RAM (B) | RAM Delta | Image (B) | Image Delta |\n",
    );
    out.push_str("|---|---|---:|---:|---:|---:|---:|---:|\n");
    for img in &diff.fleet.images {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} | {} |",
            img.name,
            img.status.as_str(),
            img.flash.current,
            fmt_signed(img.flash.delta),
            img.ram.current,
            fmt_signed(img.ram.delta),
            img.image_bytes.current,
            fmt_signed(img.image_bytes.delta),
        );
    }
    let _ = writeln!(
        out,
        "| **Total** | - | **{}** | **{}** | **{}** | **{}** | **{}** | **{}** |\n",
        diff.fleet.total_flash.current,
        fmt_signed(diff.fleet.total_flash.delta),
        diff.fleet.total_ram.current,
        fmt_signed(diff.fleet.total_ram.delta),
        diff.fleet.total_image_bytes.current,
        fmt_signed(diff.fleet.total_image_bytes.delta),
    );

    out.push_str("## Release Tree Files\n\n");
    if diff.files_added.is_empty() && diff.files_removed.is_empty() && diff.files_changed.is_empty()
    {
        out.push_str("_No file changes._\n");
    } else {
        out.push_str("| Status | File | Baseline SHA-256 | Current SHA-256 |\n");
        out.push_str("|---|---|---|---|\n");
        for p in &diff.files_added {
            let _ = writeln!(out, "| added | `{p}` | - | present |");
        }
        for p in &diff.files_removed {
            let _ = writeln!(out, "| removed | `{p}` | present | - |");
        }
        for c in &diff.files_changed {
            let _ = writeln!(
                out,
                "| changed | `{}` | `{}` | `{}` |",
                c.path,
                short_sha(&c.baseline_sha256),
                short_sha(&c.current_sha256)
            );
        }
    }

    if !diff.ota_deltas.is_empty() {
        out.push_str("\n## Verified OTA Delta Patches (4 KiB blocks)\n\n");
        out.push_str(
            "| Image | Base (B) | Target (B) | Delta Payload (B) | Copied/Total Blocks | Savings (B) | Savings (%) | Verified | Dir |\n",
        );
        out.push_str("|---|---:|---:|---:|---:|---:|---:|---|---|\n");
        for d in &diff.ota_deltas {
            let sign = if d.savings_pct_x10 < 0 { "-" } else { "" };
            let abs_x10 = d.savings_pct_x10.unsigned_abs();
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {}/{} | {} | {sign}{}.{}% | {} | `{}` |",
                d.name,
                d.base_size_bytes,
                d.target_size_bytes,
                d.payload_size_bytes,
                d.copied_blocks,
                d.total_blocks,
                d.savings_bytes,
                abs_x10 / 10,
                abs_x10 % 10,
                if d.verified { "PASS" } else { "FAIL" },
                d.delta_dir
            );
        }
    }

    if !diff.section_map_crates.is_empty() {
        out.push_str("\n## Section Map Crate Deltas\n\n");
        out.push_str(
            "| Crate | .text Delta | .rodata Delta | .data Delta | .bss Delta | Flash Delta | RAM Delta |\n",
        );
        out.push_str("|---|---:|---:|---:|---:|---:|---:|\n");
        for c in &diff.section_map_crates {
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {} | {} | {} |",
                c.name,
                fmt_signed(c.text_delta),
                fmt_signed(c.rodata_delta),
                fmt_signed(c.data_delta),
                fmt_signed(c.bss_delta),
                fmt_signed(c.flash_delta),
                fmt_signed(c.ram_delta)
            );
        }
    }

    if let Some(sbom) = &diff.sbom {
        out.push_str("\n## Dependency SBOM Diff\n\n");
        let _ = writeln!(
            out,
            "- Packages: {} -> {} ({} added, {} removed, {} upgraded, {} downgraded, {} source-changed, {} unchanged)\n",
            sbom.baseline_total,
            sbom.current_total,
            sbom.added.len(),
            sbom.removed.len(),
            sbom.upgraded.len(),
            sbom.downgraded.len(),
            sbom.source_changed.len(),
            sbom.unchanged_count
        );
        let any_sbom_changes = !(sbom.added.is_empty()
            && sbom.removed.is_empty()
            && sbom.upgraded.is_empty()
            && sbom.downgraded.is_empty()
            && sbom.source_changed.is_empty());
        if !any_sbom_changes {
            out.push_str("_No dependency changes._\n");
        } else {
            out.push_str("| Status | Package | Baseline | Current | Source |\n");
            out.push_str("|---|---|---|---|---|\n");
            for p in &sbom.added {
                let _ = writeln!(
                    out,
                    "| added | {} | - | {} | {} |",
                    p.name,
                    p.version,
                    p.source_kind.as_str()
                );
            }
            for p in &sbom.removed {
                let _ = writeln!(
                    out,
                    "| removed | {} | {} | - | {} |",
                    p.name,
                    p.version,
                    p.source_kind.as_str()
                );
            }
            for c in &sbom.upgraded {
                let _ = writeln!(
                    out,
                    "| upgraded | {} | {} | {} | {} |",
                    c.name,
                    c.baseline_version,
                    c.current_version,
                    c.current_source_kind.as_str()
                );
            }
            for c in &sbom.downgraded {
                let _ = writeln!(
                    out,
                    "| downgraded | {} | {} | {} | {} |",
                    c.name,
                    c.baseline_version,
                    c.current_version,
                    c.current_source_kind.as_str()
                );
            }
            for c in &sbom.source_changed {
                let _ = writeln!(
                    out,
                    "| source-changed | {} | {} | {} | {} |",
                    c.name,
                    c.baseline_version,
                    c.current_version,
                    c.current_source_kind.as_str()
                );
            }
        }
    }

    out
}

/// Compares two produced `gaia.report.firmware-release` trees (`baseline` vs
/// `current`) and emits deterministic `diff` (`release-diff.json`),
/// `summary` (`release-diff.md`), and `deltas` (`deltas/<name>/{delta.bin,delta-manifest.json}`
/// `Tree` of self-verified 4 KiB block-diff OTA patches).
#[node(
    id = "gaia.report.release-diff",
    inputs(store, baseline, current),
    outputs(diff, summary, deltas)
)]
pub fn report_release_diff(
    store: &str,
    baseline: Tree,
    current: Tree,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Tree), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let base_obj = baseline
        .object
        .object_ref()
        .ok_or_else(|| fail("`baseline` release tree is not in the store".into()))?;
    let cur_obj = current
        .object
        .object_ref()
        .ok_or_else(|| fail("`current` release tree is not in the store".into()))?;

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .input("baseline", base_obj.digest)
        .input("current", cur_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("diff", Path::new(DIFF_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
            ("deltas", Path::new(DELTAS_DIR)),
        ],
        |work| {
            let deltas_root = work.dir().join(DELTAS_DIR);
            let diff = diff_release_dirs_with_deltas(
                &store.path(&base_obj),
                &store.path(&cur_obj),
                Some(&deltas_root),
            )
            .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&diff)
                .map_err(|e| fail(format!("serializing release diff: {e}")))?;
            std::fs::write(work.dir().join(DIFF_FILE), json)
                .map_err(|e| fail(format!("writing {DIFF_FILE}: {e}")))?;
            let md = render_release_diff_markdown(&diff);
            std::fs::write(work.dir().join(SUMMARY_FILE), md)
                .map_err(|e| fail(format!("writing {SUMMARY_FILE}: {e}")))
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["diff"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("markdown"),
            object: made.outputs["summary"].into(),
        },
        Tree {
            object: made.outputs["deltas"].into(),
            entries: Vec::new(),
        },
    ))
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
    use gaia_step::{logs_dir, step_records};

    fn make_img_man(
        store: &Store,
        work: &Path,
        tag: &str,
        flash: u64,
        ram: u64,
        img_bytes: &[u8],
    ) -> (Artifact, Artifact) {
        let img_file = work.join(format!("{tag}.bin"));
        std::fs::write(&img_file, img_bytes).expect("write img");
        let sha = file_digest(&img_file).expect("digest").hex();
        let img_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&img_file).expect("put img").into(),
        };
        let man = FirmwareManifest {
            format: FIRMWARE_FORMAT.into(),
            version: FIRMWARE_VERSION,
            target_triple: Some("riscv32imac-unknown-none-elf".into()),
            chip: Some("mcu-a".into()),
            flash: None,
            elf: ElfManifestEntry {
                path: format!("bin/{tag}"),
                size_bytes: flash + 256,
                sha256: sha.clone(),
                text_bytes: flash,
                rodata_bytes: 0,
                data_bytes: 0,
                bss_bytes: ram,
                flash_bytes: flash,
                ram_bytes: ram,
            },
            image: ImageManifestEntry {
                kind: "bin".into(),
                size_bytes: img_bytes.len() as u64,
                sha256: sha,
            },
        };
        let man_file = work.join(format!("{tag}.json"));
        std::fs::write(&man_file, serde_json::to_vec_pretty(&man).expect("json")).expect("write");
        let man_art = Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: store.put_file(&man_file).expect("put man").into(),
        };
        (img_art, man_art)
    }

    #[test]
    fn diffs_two_firmware_release_trees_with_sbom_reproducibly_across_stores() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let build_pair = |store: &Store, sp: &str, prefix: &str| {
            let sub = work.path().join(prefix);
            std::fs::create_dir_all(&sub).expect("mkdir");
            let mut alpha_v1 = vec![0x41u8; 4096 * 4];
            for (i, b) in alpha_v1.iter_mut().enumerate() {
                *b = ((i * 17 + 3) & 0xFF) as u8;
            }
            let mut alpha_v2 = alpha_v1.clone();
            alpha_v2[4096..4112].fill(0xFE); // Only 1 of 4 blocks changed -> 75.0% savings!

            let (ia1, ma1) = make_img_man(store, &sub, "a1", 10_000, 2_000, &alpha_v1);
            let (ib1, mb1) = make_img_man(store, &sub, "b1", 15_000, 3_000, b"BETA-V1");

            let (ia2, ma2) = make_img_man(store, &sub, "a2", 11_200, 2_128, &alpha_v2);
            let (ic2, mc2) = make_img_man(store, &sub, "c2", 8_000, 1_000, b"GAMMA-V2");

            let lock1_dir = sub.join("lock1");
            let lock2_dir = sub.join("lock2");
            std::fs::create_dir_all(&lock1_dir).expect("mkdir l1");
            std::fs::create_dir_all(&lock2_dir).expect("mkdir l2");
            std::fs::write(
                lock1_dir.join("Cargo.lock"),
                "version = 4\n[[package]]\nname = \"hal\"\nversion = \"1.9.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"1111111111111111111111111111111111111111111111111111111111111111\"\n",
            )
            .expect("l1");
            std::fs::write(
                lock2_dir.join("Cargo.lock"),
                "version = 4\n[[package]]\nname = \"hal\"\nversion = \"1.10.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"2222222222222222222222222222222222222222222222222222222222222222\"\n[[package]]\nname = \"new-drv\"\nversion = \"0.2.0\"\n",
            )
            .expect("l2");
            let sbom1 = report_cargo_sbom(
                sp,
                Tree {
                    object: store.put_tree(&lock1_dir).expect("t1").into(),
                    entries: Vec::new(),
                },
                "",
                &Ctx::new(),
            )
            .expect("sbom1")
            .0;
            let sbom2 = report_cargo_sbom(
                sp,
                Tree {
                    object: store.put_tree(&lock2_dir).expect("t2").into(),
                    entries: Vec::new(),
                },
                "",
                &Ctx::new(),
            )
            .expect("sbom2")
            .0;

            let (b1, s1) = bundle_manifests(sp, "rel-demo", "alpha,beta", &[ma1, mb1], &Ctx::new())
                .expect("b1");
            let v1 = verify_firmware_bundle(
                sp,
                &b1,
                "alpha,beta",
                &[ia1.clone(), ib1.clone()],
                0,
                0,
                &Ctx::new(),
            )
            .expect("v1");
            let (rel1, _) = build_firmware_release(
                sp,
                &b1,
                &s1,
                &v1,
                "alpha,beta",
                &[ia1, ib1],
                Some(&sbom1),
                &Ctx::new(),
            )
            .expect("rel1");

            let (b2, s2) =
                bundle_manifests(sp, "rel-demo", "alpha,gamma", &[ma2, mc2], &Ctx::new())
                    .expect("b2");
            let v2 = verify_firmware_bundle(
                sp,
                &b2,
                "alpha,gamma",
                &[ia2.clone(), ic2.clone()],
                0,
                0,
                &Ctx::new(),
            )
            .expect("v2");
            let (rel2, _) = build_firmware_release(
                sp,
                &b2,
                &s2,
                &v2,
                "alpha,gamma",
                &[ia2, ic2],
                Some(&sbom2),
                &Ctx::new(),
            )
            .expect("rel2");
            (rel1, rel2)
        };

        let (r1_a, r2_a) = build_pair(&store_a, &sa, "a");
        let (r1_b, r2_b) = build_pair(&store_b, &sb, "b");

        let (diff_a1, md_a1, deltas_a1) =
            report_release_diff(&sa, r1_a.clone(), r2_a.clone(), &Ctx::new()).expect("diff a1");
        let (diff_a2, md_a2, deltas_a2) =
            report_release_diff(&sa, r1_a, r2_a, &Ctx::new()).expect("diff a2");
        assert_eq!(diff_a1.object, diff_a2.object);
        assert_eq!(md_a1.object, md_a2.object);
        assert_eq!(deltas_a1.object, deltas_a2.object);

        let (diff_b, md_b, deltas_b) =
            report_release_diff(&sb, r1_b, r2_b, &Ctx::new()).expect("diff b");
        assert_eq!(diff_a1.object, diff_b.object);
        assert_eq!(md_a1.object, md_b.object);
        assert_eq!(deltas_a1.object, deltas_b.object);

        let parsed: ReleaseDiffReport = serde_json::from_slice(
            &std::fs::read(diff_a1.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, RELEASE_DIFF_FORMAT);
        assert_eq!(parsed.version, RELEASE_DIFF_VERSION);
        assert_eq!(parsed.fleet.added, vec!["gamma"]);
        assert_eq!(parsed.fleet.removed, vec!["beta"]);
        assert_eq!(parsed.fleet.changed, vec!["alpha"]);
        assert_eq!(parsed.files_added, vec!["images/gamma.bin"]);
        assert_eq!(parsed.files_removed, vec!["images/beta.bin"]);
        assert!(
            parsed
                .files_changed
                .iter()
                .any(|c| c.path == "images/alpha.bin")
        );
        assert!(parsed.files_changed.iter().any(|c| c.path == "sbom.json"));
        assert_eq!(parsed.sbom_status, SbomPresenceChange::Compared);
        assert_eq!(parsed.ota_deltas.len(), 1);
        let d = &parsed.ota_deltas[0];
        assert_eq!(d.name, "alpha");
        assert_eq!(d.block_size, 4096);
        assert_eq!(d.total_blocks, 4);
        assert_eq!(d.copied_blocks, 3);
        assert_eq!(d.written_blocks, 1);
        assert_eq!(d.payload_size_bytes, 4096);
        assert_eq!(d.savings_bytes, 12_288);
        assert_eq!(d.savings_pct_x10, 750);
        assert!(d.verified);
        assert_eq!(d.delta_dir, "deltas/alpha");
        let deltas_path = deltas_a1.object.path_in(&store_a).expect("deltas in store");
        assert!(deltas_path.join("alpha/delta.bin").is_file());
        assert!(deltas_path.join("alpha/delta-manifest.json").is_file());
        assert_eq!(
            std::fs::read(deltas_path.join("alpha/delta.bin"))
                .expect("read delta")
                .len(),
            4096
        );
        let sbom = parsed.sbom.as_ref().expect("sbom diff");
        assert_eq!(sbom.upgraded.len(), 1);
        assert_eq!(sbom.upgraded[0].name, "hal");
        assert_eq!(sbom.upgraded[0].current_version, "1.10.0");
        assert_eq!(sbom.added.len(), 1);
        assert_eq!(sbom.added[0].name, "new-drv");

        let md = std::fs::read_to_string(md_a1.object.path_in(&store_a).expect("in store"))
            .expect("read md");
        assert!(md.contains("# Firmware Release Diff: rel-demo"), "{md}");
        assert!(md.contains("## Board & Image Deltas"), "{md}");
        assert!(md.contains("## Release Tree Files"), "{md}");
        assert!(
            md.contains("## Verified OTA Delta Patches (4 KiB blocks)"),
            "{md}"
        );
        assert!(
            md.contains(
                "| `alpha` | 16384 | 16384 | 4096 | 3/4 | 12288 | 75.0% | PASS | `deltas/alpha` |"
            ),
            "{md}"
        );
        assert!(md.contains("## Dependency SBOM Diff"), "{md}");
        assert!(
            md.contains("| upgraded | hal | 1.9.0 | 1.10.0 | registry |"),
            "{md}"
        );
        assert!(!md.contains(&work.path().display().to_string()));

        let records = step_records(&logs_dir(&store_a));
        let made: Vec<bool> = records
            .iter()
            .filter(|r| r.step == NAME)
            .map(|r| r.made)
            .collect();
        assert_eq!(made, [true, false]);
    }
}
