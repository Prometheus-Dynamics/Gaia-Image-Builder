//! `gaia.firmware.flash-image-compose` & `gaia.check.flash-image-compose`:
//! pure-Rust, zero-external-tool, zero-unsafe factory flash image composer and
//! fail-closed offline verifier (schemas `gaia.flash-image-compose` v1 /
//! `gaia.flash-image-compose-verify` v1).
//!
//! Assembles a single deterministic merged factory `flash-image.bin` from:
//! - a 2nd-stage bootloader payload at `bootloader_offset` (`0x0`, `0x1000`,
//!   or `0x2000`)
//! - a verified 3,072-byte (`0xC00`) `partitions.bin` (from
//!   `gaia.firmware.partition-table`) at `table_offset` (default `0x8000`)
//! - an app payload placed at its declared `app`/OTA partition offset
//!   (`app_partition` label, or first `app` partition when empty)
//! - zero or more named data payloads (`data_names` + `data_payloads`, e.g.
//!   `web_ui` = `assets.bin` from `gaia.firmware.web-bundle`) placed at their
//!   declared partition offsets
//!
//! Enforces exact slot bounds and zero overlaps, fills all unallocated gaps
//! with erased flash `0xFF`, and emits a deterministic `Tree` (`flash-image/`):
//! - `flash-image.bin` (`0o644`)
//! - `flash-image.json` (`0o644`, `gaia.flash-image-compose` v1)
//! - `flash-image.md` (`0o644`, deterministic Markdown flash map)
//!
//! `gaia.check.flash-image-compose` re-verifies every segment slice (SHA-256 +
//! CRC-32C), the embedded `partitions.bin` MD5 footer and OTA invariants, every
//! `0xFF` erased gap byte, whole-image SHA-256 + CRC-32C, and `flash-image.md`
//! byte-for-byte fail-closed.

use crate::ota::crc32c;
use crate::partition_plan::{DEFAULT_PARTITION_TABLE_OFFSET, PARTITION_TABLE_BIN_BYTES};
use crate::partition_table::verify_partition_table_bin;
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const MAKE_NAME: &str = "gaia.firmware.flash-image-compose";
const CHECK_NAME: &str = "gaia.check.flash-image-compose";
const RECIPE_VERSION: u32 = 1;

const BUNDLE_DIR: &str = "flash-image";
const IMAGE_FILE: &str = "flash-image.bin";
const MANIFEST_FILE: &str = "flash-image.json";
const SUMMARY_FILE: &str = "flash-image.md";
const VERIFY_FILE: &str = "flash-image-compose-verify.json";

const ERASED_FLASH_BYTE: u8 = 0xFF;
const VALID_BOOTLOADER_OFFSETS: [u64; 3] = [0x0000, 0x1000, 0x2000];

/// Schema identifier of [`FlashImageComposeManifest`].
pub const FLASH_IMAGE_COMPOSE_FORMAT: &str = "gaia.flash-image-compose";
/// Schema version of [`FlashImageComposeManifest`].
pub const FLASH_IMAGE_COMPOSE_VERSION: u32 = 1;

/// Schema identifier of [`FlashImageVerifyReport`].
pub const FLASH_IMAGE_VERIFY_FORMAT: &str = "gaia.flash-image-compose-verify";
/// Schema version of [`FlashImageVerifyReport`].
pub const FLASH_IMAGE_VERIFY_VERSION: u32 = 1;

/// One placed segment inside [`FlashImageComposeManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashImageSegment {
    pub role: String,
    pub label: String,
    pub offset: u64,
    pub offset_hex: String,
    pub partition_size_bytes: u64,
    pub payload_size_bytes: u64,
    pub headroom_bytes: u64,
    pub sha256: String,
    pub crc32c: String,
}

/// Deterministic factory flash image manifest (`flash-image.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashImageComposeManifest {
    pub format: String,
    pub version: u32,
    pub profile: String,
    pub image_file: String,
    pub summary_file: String,
    pub bootloader_offset: u64,
    pub bootloader_offset_hex: String,
    pub table_offset: u64,
    pub table_offset_hex: String,
    pub table_md5: String,
    pub flash_size_bytes: u64,
    pub pad_to_flash_size: bool,
    pub pad_byte: u8,
    pub image_size_bytes: u64,
    pub payload_total_bytes: u64,
    pub erased_gap_bytes: u64,
    pub image_sha256: String,
    pub image_crc32c: String,
    pub ota_slot_count: usize,
    pub has_otadata: bool,
    pub ab_ota_enabled: bool,
    pub segment_count: usize,
    pub segments: Vec<FlashImageSegment>,
}

/// Deterministic fail-closed offline verification report (`flash-image-compose-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashImageVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub profile: String,
    pub flash_size_bytes: u64,
    pub image_size_bytes: u64,
    pub payload_total_bytes: u64,
    pub erased_gap_bytes: u64,
    pub segment_count: usize,
    pub partition_table_md5_verified: bool,
    pub gap_bytes_verified: bool,
    pub summary_md_verified: bool,
    pub ab_ota_enabled: bool,
    pub image_sha256: String,
    pub image_crc32c: String,
    pub table_md5: String,
}

/// Pure-Rust inputs for [`compose_flash_image`].
#[derive(Debug, Clone)]
pub struct FlashImageComposeInputs<'a> {
    pub profile: &'a str,
    pub bootloader: &'a [u8],
    pub bootloader_offset: u64,
    pub partition_table: &'a [u8],
    pub table_offset: u64,
    pub app: &'a [u8],
    pub app_partition: &'a str,
    pub data_payloads: BTreeMap<String, &'a [u8]>,
    pub flash_size_bytes: u64,
    pub pad_to_flash_size: bool,
}

fn fmt_crc32c(v: u32) -> String {
    format!("{v:08x}")
}

fn parse_names(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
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

/// Renders a deterministic, host-path-free Markdown flash map (`flash-image.md`)
/// from a [`FlashImageComposeManifest`].
pub fn render_flash_image_markdown(manifest: &FlashImageComposeManifest) -> String {
    let mut out = String::with_capacity(1280 + manifest.segments.len() * 140);
    let _ = writeln!(out, "# Factory Flash Image (`{}`)", manifest.profile);
    let _ = writeln!(
        out,
        "\n- **Image File:** `{}` ({} B) | **Flash Size:** {} B ({} KiB) | **Pad to Flash:** `{}` (`{:#04x}`)",
        manifest.image_file,
        manifest.image_size_bytes,
        manifest.flash_size_bytes,
        manifest.flash_size_bytes / 1024,
        manifest.pad_to_flash_size,
        manifest.pad_byte
    );
    let _ = writeln!(
        out,
        "- **Payload Bytes:** {} B | **Erased Gap Bytes (`0xFF`):** {} B | **Segments:** {}",
        manifest.payload_total_bytes, manifest.erased_gap_bytes, manifest.segment_count
    );
    let _ = writeln!(
        out,
        "- **Bootloader Offset:** `{}` | **Partition Table Offset:** `{}` | **Table MD5:** `{}`",
        manifest.bootloader_offset_hex, manifest.table_offset_hex, manifest.table_md5
    );
    let _ = writeln!(
        out,
        "- **OTA:** {} slot(s) | **otadata:** `{}` | **A/B OTA:** `{}`",
        manifest.ota_slot_count,
        if manifest.has_otadata {
            "present"
        } else {
            "absent"
        },
        if manifest.ab_ota_enabled {
            "enabled"
        } else {
            "disabled"
        }
    );
    let _ = writeln!(
        out,
        "- **Image SHA-256:** `{}` | **Image CRC-32C:** `{}`",
        manifest.image_sha256, manifest.image_crc32c
    );

    out.push_str("\n## Placed Segments\n\n");
    out.push_str(
        "| Role | Label | Offset | Payload (B) | Slot (B) | Headroom (B) | CRC-32C | SHA-256 |\n",
    );
    out.push_str("| --- | --- | --- | ---: | ---: | ---: | --- | --- |\n");
    for s in &manifest.segments {
        let short_sha = s.sha256.get(..16).unwrap_or(&s.sha256);
        let _ = writeln!(
            out,
            "| `{}` | `{}` | `{}` | {} | {} | {} | `{}` | `{short_sha}` |",
            s.role,
            s.label,
            s.offset_hex,
            s.payload_size_bytes,
            s.partition_size_bytes,
            s.headroom_bytes,
            s.crc32c
        );
    }
    out
}

/// Composes a deterministic merged factory `flash-image.bin` filled with `0xFF`
/// in all unallocated gaps, enforcing partition bounds, zero overlaps, and
/// verified `partitions.bin` MD5 & OTA invariants.
pub fn compose_flash_image(
    inputs: &FlashImageComposeInputs<'_>,
) -> Result<(Vec<u8>, FlashImageComposeManifest, String), String> {
    let profile = inputs.profile.trim();
    if profile.is_empty() {
        return Err("`profile` must not be empty".into());
    }
    if !VALID_BOOTLOADER_OFFSETS.contains(&inputs.bootloader_offset) {
        return Err(format!(
            "unsupported `bootloader_offset` {:#x} (expected 0x0, 0x1000, or 0x2000)",
            inputs.bootloader_offset
        ));
    }
    if inputs.bootloader.is_empty() {
        return Err("bootloader payload is empty".into());
    }
    if inputs.app.is_empty() {
        return Err("app payload is empty".into());
    }
    if inputs.flash_size_bytes == 0 {
        return Err("`flash_size_bytes` must be > 0".into());
    }

    let table_offset = if inputs.table_offset == 0 {
        DEFAULT_PARTITION_TABLE_OFFSET
    } else {
        inputs.table_offset
    };

    let boot_end = inputs
        .bootloader_offset
        .checked_add(inputs.bootloader.len() as u64)
        .ok_or_else(|| "bootloader end offset overflow".to_string())?;
    if boot_end > table_offset {
        return Err(format!(
            "bootloader ({:#x}..{boot_end:#x}, {} B) overlaps partition table at {table_offset:#x}",
            inputs.bootloader_offset,
            inputs.bootloader.len()
        ));
    }

    // Fail-closed verify `partitions.bin` (3072 B, MD5 footer, alignments, overlaps, fit, otadata).
    let (partitions, table_md5) = verify_partition_table_bin(
        inputs.partition_table,
        inputs.flash_size_bytes,
        table_offset,
        false,
    )?;

    let ota_slot_count = partitions
        .iter()
        .filter(|e| e.kind_id == 0x00 && (0x10..=0x1F).contains(&e.subtype_id))
        .count();
    let has_otadata = partitions
        .iter()
        .any(|e| e.kind_id == 0x01 && e.subtype_id == 0x00);
    let ab_ota_enabled = ota_slot_count >= 2 && has_otadata;

    // Resolve target app partition.
    let app_label = inputs.app_partition.trim();
    let app_part = if app_label.is_empty() {
        partitions
            .iter()
            .find(|p| p.kind_id == 0x00)
            .ok_or_else(|| "partition table contains no `app` partition".to_string())?
    } else {
        partitions
            .iter()
            .find(|p| p.name == app_label && p.kind_id == 0x00)
            .ok_or_else(|| {
                format!("app_partition `{app_label}` is not an `app` entry in `partitions.bin`")
            })?
    };
    if (inputs.app.len() as u64) > app_part.size_bytes {
        return Err(format!(
            "app payload ({} B) exceeds partition `{}` size ({} B)",
            inputs.app.len(),
            app_part.name,
            app_part.size_bytes
        ));
    }

    struct Placement<'a> {
        role: &'static str,
        label: String,
        offset: u64,
        slot_size: u64,
        bytes: &'a [u8],
    }

    let mut placements: Vec<Placement<'_>> = Vec::with_capacity(3 + inputs.data_payloads.len());
    placements.push(Placement {
        role: "bootloader",
        label: "bootloader".into(),
        offset: inputs.bootloader_offset,
        slot_size: table_offset - inputs.bootloader_offset,
        bytes: inputs.bootloader,
    });
    placements.push(Placement {
        role: "partition_table",
        label: "partition_table".into(),
        offset: table_offset,
        slot_size: PARTITION_TABLE_BIN_BYTES as u64,
        bytes: inputs.partition_table,
    });
    placements.push(Placement {
        role: "app",
        label: app_part.name.clone(),
        offset: app_part.offset,
        slot_size: app_part.size_bytes,
        bytes: inputs.app,
    });

    for (name, payload) in &inputs.data_payloads {
        if payload.is_empty() {
            return Err(format!("data payload for partition `{name}` is empty"));
        }
        let part = partitions
            .iter()
            .find(|p| p.name == *name)
            .ok_or_else(|| format!("data partition `{name}` does not exist in `partitions.bin`"))?;
        if part.kind_id == 0x00 {
            return Err(format!(
                "data payload `{name}` targets `app` partition `{}` (pass via `app` instead)",
                part.name
            ));
        }
        if (payload.len() as u64) > part.size_bytes {
            return Err(format!(
                "data payload `{name}` ({} B) exceeds partition `{}` size ({} B)",
                payload.len(),
                part.name,
                part.size_bytes
            ));
        }
        placements.push(Placement {
            role: "data",
            label: part.name.clone(),
            offset: part.offset,
            slot_size: part.size_bytes,
            bytes: payload,
        });
    }

    placements.sort_by(|a, b| a.offset.cmp(&b.offset).then_with(|| a.label.cmp(&b.label)));
    for pair in placements.windows(2) {
        let a_end = pair[0].offset + pair[0].bytes.len() as u64;
        if a_end > pair[1].offset {
            return Err(format!(
                "segment `{}` ({:#x}..{a_end:#x}) overlaps `{}` at {:#x}",
                pair[0].label, pair[0].offset, pair[1].label, pair[1].offset
            ));
        }
    }

    let highest_end = placements
        .iter()
        .map(|p| p.offset + p.bytes.len() as u64)
        .max()
        .unwrap_or(0);
    if highest_end > inputs.flash_size_bytes {
        return Err(format!(
            "composed flash image end ({highest_end:#x}) exceeds flash_size_bytes ({:#x})",
            inputs.flash_size_bytes
        ));
    }

    let out_len_u64 = if inputs.pad_to_flash_size {
        inputs.flash_size_bytes
    } else {
        highest_end
    };
    let out_len = usize::try_from(out_len_u64)
        .map_err(|_| format!("composed image size {out_len_u64} exceeds usize"))?;

    let mut image = vec![ERASED_FLASH_BYTE; out_len];
    let mut segments = Vec::with_capacity(placements.len());
    let mut payload_total_bytes = 0u64;

    for p in placements {
        let start = usize::try_from(p.offset).map_err(|_| "segment offset overflow".to_string())?;
        let end = start
            .checked_add(p.bytes.len())
            .ok_or_else(|| "segment end overflow".to_string())?;
        image[start..end].copy_from_slice(p.bytes);
        let payload_len = p.bytes.len() as u64;
        payload_total_bytes = payload_total_bytes.saturating_add(payload_len);
        segments.push(FlashImageSegment {
            role: p.role.into(),
            label: p.label,
            offset: p.offset,
            offset_hex: format!("{:#x}", p.offset),
            partition_size_bytes: p.slot_size,
            payload_size_bytes: payload_len,
            headroom_bytes: p.slot_size.saturating_sub(payload_len),
            sha256: Digest::of_bytes(p.bytes).hex(),
            crc32c: fmt_crc32c(crc32c(p.bytes)),
        });
    }

    let erased_gap_bytes = out_len_u64.saturating_sub(payload_total_bytes);
    let image_sha256 = Digest::of_bytes(&image).hex();
    let image_crc32c = fmt_crc32c(crc32c(&image));

    let manifest = FlashImageComposeManifest {
        format: FLASH_IMAGE_COMPOSE_FORMAT.into(),
        version: FLASH_IMAGE_COMPOSE_VERSION,
        profile: profile.to_string(),
        image_file: IMAGE_FILE.into(),
        summary_file: SUMMARY_FILE.into(),
        bootloader_offset: inputs.bootloader_offset,
        bootloader_offset_hex: format!("{:#x}", inputs.bootloader_offset),
        table_offset,
        table_offset_hex: format!("{table_offset:#x}"),
        table_md5,
        flash_size_bytes: inputs.flash_size_bytes,
        pad_to_flash_size: inputs.pad_to_flash_size,
        pad_byte: ERASED_FLASH_BYTE,
        image_size_bytes: out_len_u64,
        payload_total_bytes,
        erased_gap_bytes,
        image_sha256,
        image_crc32c,
        ota_slot_count,
        has_otadata,
        ab_ota_enabled,
        segment_count: segments.len(),
        segments,
    };
    let summary_md = render_flash_image_markdown(&manifest);
    Ok((image, manifest, summary_md))
}

/// Fail-closed offline verifier for a produced `flash-image/` directory on disk.
pub fn verify_flash_image_compose_dir(
    bundle_dir: &Path,
    expected_flash_size_bytes: u64,
    require_ab_ota: bool,
) -> Result<FlashImageVerifyReport, String> {
    if !bundle_dir.is_dir() {
        return Err("flash-image root is not a directory".into());
    }

    let mut entries: Vec<_> = std::fs::read_dir(bundle_dir)
        .map_err(|e| format!("reading flash-image directory: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating flash-image directory: {e}"))?;
    entries.sort_by_key(|e| e.file_name());

    let mut found = BTreeSet::new();
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("non-UTF-8 filename in flash-image tree".into());
        };
        let meta = std::fs::symlink_metadata(entry.path())
            .map_err(|e| format!("stat `{name_str}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "symlink `{name_str}` is forbidden in flash-image tree"
            ));
        }
        if !meta.is_file() {
            return Err(format!(
                "non-regular file `{name_str}` is forbidden in flash-image tree"
            ));
        }
        found.insert(name_str.to_string());
    }

    let allowed: BTreeSet<String> = [IMAGE_FILE, MANIFEST_FILE, SUMMARY_FILE]
        .into_iter()
        .map(String::from)
        .collect();
    if found != allowed {
        return Err(format!(
            "flash-image tree must contain exact files {:?}, found {:?}",
            allowed, found
        ));
    }

    let man_bytes = std::fs::read(bundle_dir.join(MANIFEST_FILE))
        .map_err(|e| format!("reading `{MANIFEST_FILE}`: {e}"))?;
    let manifest: FlashImageComposeManifest = serde_json::from_slice(&man_bytes)
        .map_err(|e| format!("parsing `{MANIFEST_FILE}`: {e}"))?;
    if manifest.format != FLASH_IMAGE_COMPOSE_FORMAT
        || manifest.version != FLASH_IMAGE_COMPOSE_VERSION
    {
        return Err(format!(
            "`{MANIFEST_FILE}` has format `{}` version {}, expected `{FLASH_IMAGE_COMPOSE_FORMAT}` version {FLASH_IMAGE_COMPOSE_VERSION}",
            manifest.format, manifest.version
        ));
    }
    if manifest.image_file != IMAGE_FILE || manifest.summary_file != SUMMARY_FILE {
        return Err(format!(
            "`{MANIFEST_FILE}` references unexpected filenames (`{}`, `{}`)",
            manifest.image_file, manifest.summary_file
        ));
    }
    if manifest.pad_byte != ERASED_FLASH_BYTE {
        return Err(format!(
            "`{MANIFEST_FILE}` pad_byte={:#04x}, expected erased flash 0xff",
            manifest.pad_byte
        ));
    }
    if expected_flash_size_bytes > 0 && manifest.flash_size_bytes != expected_flash_size_bytes {
        return Err(format!(
            "`{MANIFEST_FILE}` flash_size_bytes={} does not match expected {expected_flash_size_bytes}",
            manifest.flash_size_bytes
        ));
    }
    if manifest.segments.len() != manifest.segment_count || manifest.segments.is_empty() {
        return Err(format!(
            "`{MANIFEST_FILE}` segment_count={} does not match {} listed segment(s)",
            manifest.segment_count,
            manifest.segments.len()
        ));
    }

    let image = std::fs::read(bundle_dir.join(IMAGE_FILE))
        .map_err(|e| format!("reading `{IMAGE_FILE}`: {e}"))?;
    if image.len() as u64 != manifest.image_size_bytes {
        return Err(format!(
            "`{IMAGE_FILE}` size {} B does not match manifest image_size_bytes={}",
            image.len(),
            manifest.image_size_bytes
        ));
    }
    if manifest.image_size_bytes > manifest.flash_size_bytes {
        return Err(format!(
            "`{IMAGE_FILE}` size {} B exceeds flash_size_bytes={}",
            manifest.image_size_bytes, manifest.flash_size_bytes
        ));
    }
    if manifest.pad_to_flash_size && manifest.image_size_bytes != manifest.flash_size_bytes {
        return Err(format!(
            "`{IMAGE_FILE}` pad_to_flash_size=true requires size {} B, got {} B",
            manifest.flash_size_bytes, manifest.image_size_bytes
        ));
    }

    let got_img_sha = Digest::of_bytes(&image).hex();
    if got_img_sha != manifest.image_sha256 {
        return Err(format!(
            "`{IMAGE_FILE}` SHA-256 mismatch (expected {}, got {got_img_sha})",
            manifest.image_sha256
        ));
    }
    let got_img_crc = fmt_crc32c(crc32c(&image));
    if got_img_crc != manifest.image_crc32c {
        return Err(format!(
            "`{IMAGE_FILE}` CRC-32C mismatch (expected {}, got {got_img_crc})",
            manifest.image_crc32c
        ));
    }

    // Extract & fail-closed verify embedded 3072-byte `partitions.bin` slice at `table_offset`.
    let tbl_start = usize::try_from(manifest.table_offset)
        .map_err(|_| "table_offset exceeds usize".to_string())?;
    let tbl_end = tbl_start
        .checked_add(PARTITION_TABLE_BIN_BYTES)
        .ok_or_else(|| "table end offset overflow".to_string())?;
    let tbl_slice = image.get(tbl_start..tbl_end).ok_or_else(|| {
        format!(
            "`{IMAGE_FILE}` is too short for embedded partition table at {:#x}..{:#x}",
            tbl_start, tbl_end
        )
    })?;
    let (partitions, decoded_md5) = verify_partition_table_bin(
        tbl_slice,
        manifest.flash_size_bytes,
        manifest.table_offset,
        require_ab_ota,
    )?;
    if decoded_md5 != manifest.table_md5 {
        return Err(format!(
            "embedded partition table MD5 `{decoded_md5}` does not match manifest `{}`",
            manifest.table_md5
        ));
    }

    let ota_slot_count = partitions
        .iter()
        .filter(|e| e.kind_id == 0x00 && (0x10..=0x1F).contains(&e.subtype_id))
        .count();
    let has_otadata = partitions
        .iter()
        .any(|e| e.kind_id == 0x01 && e.subtype_id == 0x00);
    let ab_ota_enabled = ota_slot_count >= 2 && has_otadata;
    if ota_slot_count != manifest.ota_slot_count
        || has_otadata != manifest.has_otadata
        || ab_ota_enabled != manifest.ab_ota_enabled
    {
        return Err(format!(
            "`{MANIFEST_FILE}` OTA summary does not match embedded partition table"
        ));
    }

    // Verify every segment slice, slot bounds, SHA-256, CRC-32C, AND every `0xFF` erased gap!
    let mut cursor = 0usize;
    let mut payload_total = 0u64;
    let mut gap_total = 0u64;
    let mut saw_boot = false;
    let mut saw_table = false;
    let mut saw_app = false;

    for (idx, seg) in manifest.segments.iter().enumerate() {
        let start = usize::try_from(seg.offset)
            .map_err(|_| format!("segments[{idx}] offset exceeds usize"))?;
        let len = usize::try_from(seg.payload_size_bytes)
            .map_err(|_| format!("segments[{idx}] payload_size_bytes exceeds usize"))?;
        if start < cursor {
            return Err(format!(
                "segments[{idx}] (`{}`) offset {start:#x} overlaps previous end {cursor:#x}",
                seg.label
            ));
        }
        // Check all erased gap bytes between `cursor..start` are strictly 0xFF!
        let gap = &image[cursor..start];
        if let Some(rel_bad) = gap.iter().position(|&b| b != ERASED_FLASH_BYTE) {
            let bad_off = cursor + rel_bad;
            return Err(format!(
                "`{IMAGE_FILE}` erased gap byte at {bad_off:#x} is {:#04x}, expected 0xff",
                image[bad_off]
            ));
        }
        gap_total = gap_total.saturating_add(gap.len() as u64);

        let end = start
            .checked_add(len)
            .ok_or_else(|| format!("segments[{idx}] end overflow"))?;
        if end > image.len() {
            return Err(format!(
                "segments[{idx}] (`{}`) slice {start:#x}..{end:#x} exceeds image length ({} B)",
                seg.label,
                image.len()
            ));
        }
        if seg.payload_size_bytes > seg.partition_size_bytes {
            return Err(format!(
                "segments[{idx}] (`{}`) payload ({} B) exceeds slot ({} B)",
                seg.label, seg.payload_size_bytes, seg.partition_size_bytes
            ));
        }
        if seg.headroom_bytes != seg.partition_size_bytes - seg.payload_size_bytes {
            return Err(format!(
                "segments[{idx}] (`{}`) headroom_bytes mismatch",
                seg.label
            ));
        }

        // Cross-check role and offset against bootloader/table/partition table.
        match seg.role.as_str() {
            "bootloader" => {
                saw_boot = true;
                if seg.offset != manifest.bootloader_offset {
                    return Err(format!(
                        "bootloader segment offset {:#x} != manifest bootloader_offset {:#x}",
                        seg.offset, manifest.bootloader_offset
                    ));
                }
            }
            "partition_table" => {
                saw_table = true;
                if seg.offset != manifest.table_offset
                    || seg.payload_size_bytes != PARTITION_TABLE_BIN_BYTES as u64
                {
                    return Err("partition_table segment offset/size mismatch".into());
                }
            }
            "app" => {
                saw_app = true;
                let part = partitions
                    .iter()
                    .find(|p| p.name == seg.label && p.kind_id == 0x00)
                    .ok_or_else(|| {
                        format!(
                            "app segment `{}` not found as `app` entry in embedded partition table",
                            seg.label
                        )
                    })?;
                if seg.offset != part.offset || seg.partition_size_bytes != part.size_bytes {
                    return Err(format!(
                        "app segment `{}` offset/slot size does not match embedded partition table",
                        seg.label
                    ));
                }
            }
            "data" => {
                let part = partitions
                    .iter()
                    .find(|p| p.name == seg.label && p.kind_id != 0x00)
                    .ok_or_else(|| {
                        format!(
                            "data segment `{}` not found in embedded partition table",
                            seg.label
                        )
                    })?;
                if seg.offset != part.offset || seg.partition_size_bytes != part.size_bytes {
                    return Err(format!(
                        "data segment `{}` offset/slot size does not match embedded partition table",
                        seg.label
                    ));
                }
            }
            other => {
                return Err(format!(
                    "segments[{idx}] (`{}`) has unsupported role `{other}`",
                    seg.label
                ));
            }
        }

        let slice = &image[start..end];
        let seg_sha = Digest::of_bytes(slice).hex();
        if seg_sha != seg.sha256 {
            return Err(format!(
                "segments[{idx}] (`{}`) SHA-256 mismatch (expected {}, got {seg_sha})",
                seg.label, seg.sha256
            ));
        }
        let seg_crc = fmt_crc32c(crc32c(slice));
        if seg_crc != seg.crc32c {
            return Err(format!(
                "segments[{idx}] (`{}`) CRC-32C mismatch (expected {}, got {seg_crc})",
                seg.label, seg.crc32c
            ));
        }

        payload_total = payload_total.saturating_add(seg.payload_size_bytes);
        cursor = end;
    }

    if !saw_boot || !saw_table || !saw_app {
        return Err(format!(
            "`{MANIFEST_FILE}` is missing required segment(s) (bootloader={saw_boot}, partition_table={saw_table}, app={saw_app})"
        ));
    }

    // Check trailing erased gap bytes after the last segment are strictly 0xFF!
    let tail_gap = &image[cursor..];
    if let Some(rel_bad) = tail_gap.iter().position(|&b| b != ERASED_FLASH_BYTE) {
        let bad_off = cursor + rel_bad;
        return Err(format!(
            "`{IMAGE_FILE}` trailing erased gap byte at {bad_off:#x} is {:#04x}, expected 0xff",
            image[bad_off]
        ));
    }
    gap_total = gap_total.saturating_add(tail_gap.len() as u64);

    if payload_total != manifest.payload_total_bytes || gap_total != manifest.erased_gap_bytes {
        return Err(format!(
            "`{MANIFEST_FILE}` byte totals mismatch (payload={payload_total} vs {}, gap={gap_total} vs {})",
            manifest.payload_total_bytes, manifest.erased_gap_bytes
        ));
    }

    let disk_md = std::fs::read_to_string(bundle_dir.join(SUMMARY_FILE))
        .map_err(|e| format!("reading `{SUMMARY_FILE}`: {e}"))?;
    let expected_md = render_flash_image_markdown(&manifest);
    if disk_md != expected_md {
        return Err(format!(
            "`{SUMMARY_FILE}` does not match canonical Markdown summary for `{MANIFEST_FILE}`"
        ));
    }

    Ok(FlashImageVerifyReport {
        format: FLASH_IMAGE_VERIFY_FORMAT.into(),
        version: FLASH_IMAGE_VERIFY_VERSION,
        verified: true,
        profile: manifest.profile,
        flash_size_bytes: manifest.flash_size_bytes,
        image_size_bytes: manifest.image_size_bytes,
        payload_total_bytes: manifest.payload_total_bytes,
        erased_gap_bytes: manifest.erased_gap_bytes,
        segment_count: manifest.segment_count,
        partition_table_md5_verified: true,
        gap_bytes_verified: true,
        summary_md_verified: true,
        ab_ota_enabled: manifest.ab_ota_enabled,
        image_sha256: manifest.image_sha256,
        image_crc32c: manifest.image_crc32c,
        table_md5: manifest.table_md5,
    })
}

/// Pure-Rust zero-external-tool factory flash image composer emitting
/// `flash-image/` `Tree` (`flash-image.bin`, `flash-image.json`,
/// `flash-image.md`) plus standalone `image`, `manifest`, and `summary`
/// `Artifact`s.
#[node(
    id = "gaia.firmware.flash-image-compose",
    inputs(
        store,
        profile,
        bootloader,
        bootloader_offset,
        partition_table,
        table_offset,
        app,
        app_partition,
        data_names,
        data_payloads,
        flash_size_bytes,
        pad_to_flash_size
    ),
    outputs(bundle, image, manifest, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_flash_image_compose(
    store: &str,
    profile: &str,
    bootloader: Artifact,
    bootloader_offset: u64,
    partition_table: Artifact,
    table_offset: u64,
    app: Artifact,
    app_partition: &str,
    data_names: &str,
    data_payloads: FanIn<'_, Artifact>,
    flash_size_bytes: u64,
    pad_to_flash_size: bool,
    cx: &Ctx,
) -> Result<(Tree, Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);
    let clean_profile = profile.trim();
    if clean_profile.is_empty() {
        return Err(fail("`profile` must not be empty".into()));
    }
    let resolved_table_offset = if table_offset == 0 {
        DEFAULT_PARTITION_TABLE_OFFSET
    } else {
        table_offset
    };

    let boot_obj = bootloader
        .object
        .object_ref()
        .ok_or_else(|| fail("`bootloader` artifact is not in the store".into()))?;
    let pt_obj = partition_table
        .object
        .object_ref()
        .ok_or_else(|| fail("`partition_table` artifact is not in the store".into()))?;
    let app_obj = app
        .object
        .object_ref()
        .ok_or_else(|| fail("`app` artifact is not in the store".into()))?;

    let names = parse_names(data_names);
    if names.len() != data_payloads.len() {
        return Err(fail(format!(
            "`data_names` lists {} name(s), but `data_payloads` has {} artifact(s)",
            names.len(),
            data_payloads.len()
        )));
    }
    let mut data_objs = BTreeMap::new();
    for (name, art) in names.into_iter().zip(data_payloads.iter()) {
        let obj = art
            .object
            .object_ref()
            .ok_or_else(|| fail(format!("data payload `{name}` is not in the store")))?;
        if data_objs.insert(name.clone(), obj).is_some() {
            return Err(fail(format!("duplicate data partition name `{name}`")));
        }
    }

    let mut key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("profile", clean_profile)
        .config("bootloader_offset", bootloader_offset.to_string())
        .config("table_offset", resolved_table_offset.to_string())
        .config("app_partition", app_partition.trim())
        .config("flash_size_bytes", flash_size_bytes.to_string())
        .config("pad_to_flash_size", pad_to_flash_size.to_string())
        .input("bootloader", boot_obj.digest)
        .input("partition_table", pt_obj.digest)
        .input("app", app_obj.digest);
    for (name, obj) in &data_objs {
        key = key.input(&format!("data:{name}"), obj.digest);
    }

    let made = Step::new(&store, cx, MAKE_NAME, key.finish()).look_up_or_make(
        &[
            ("bundle", Path::new(BUNDLE_DIR)),
            ("image", Path::new(IMAGE_FILE)),
            ("manifest", Path::new(MANIFEST_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let boot_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&boot_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading bootloader: {e}")))?;
            let pt_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&pt_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading partition_table: {e}")))?;
            let app_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&app_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading app: {e}")))?;

            let mut owned_data: BTreeMap<String, Vec<u8>> = BTreeMap::new();
            for (name, obj) in &data_objs {
                let p = resolve_artifact_file(&store.path(obj)).map_err(fail)?;
                let b = std::fs::read(&p)
                    .map_err(|e| fail(format!("reading data payload `{name}`: {e}")))?;
                owned_data.insert(name.clone(), b);
            }
            let borrowed_data: BTreeMap<String, &[u8]> = owned_data
                .iter()
                .map(|(k, v)| (k.clone(), v.as_slice()))
                .collect();

            let (image_bytes, manifest, summary_md) =
                compose_flash_image(&FlashImageComposeInputs {
                    profile: clean_profile,
                    bootloader: &boot_bytes,
                    bootloader_offset,
                    partition_table: &pt_bytes,
                    table_offset: resolved_table_offset,
                    app: &app_bytes,
                    app_partition,
                    data_payloads: borrowed_data,
                    flash_size_bytes,
                    pad_to_flash_size,
                })
                .map_err(fail)?;

            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;

            let root = work.dir().join(BUNDLE_DIR);
            mkdir_0755(&root).map_err(fail)?;
            write_file_0644(&root.join(IMAGE_FILE), &image_bytes).map_err(fail)?;
            write_file_0644(&root.join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&root.join(SUMMARY_FILE), summary_md.as_bytes()).map_err(fail)?;

            write_file_0644(&work.dir().join(IMAGE_FILE), &image_bytes).map_err(fail)?;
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
            kind: ArtifactKind::parse("bin"),
            object: made.outputs["image"].into(),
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

/// Fail-closed offline verifier node for a `gaia.firmware.flash-image-compose`
/// `Tree`, verifying every segment slice, embedded `partitions.bin` MD5 & OTA
/// invariants, every `0xFF` erased gap byte, whole-image SHA-256 + CRC-32C, and
/// `flash-image.md` byte-for-byte.
#[node(
    id = "gaia.check.flash-image-compose",
    inputs(store, bundle, expected_flash_size_bytes, require_ab_ota),
    outputs(report)
)]
pub fn check_flash_image_compose(
    store: &str,
    bundle: Tree,
    expected_flash_size_bytes: u64,
    require_ab_ota: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let bun_obj = bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`bundle` tree is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config(
            "expected_flash_size_bytes",
            expected_flash_size_bytes.to_string(),
        )
        .config("require_ab_ota", require_ab_ota.to_string())
        .input("bundle", bun_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let report = verify_flash_image_compose_dir(
                &store.path(&bun_obj),
                expected_flash_size_bytes,
                require_ab_ota,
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
    use crate::partition_plan::parse_partition_specs;
    use crate::partition_table::compile_partition_table;

    #[test]
    fn composes_verifies_factory_flash_image_and_rejects_segment_or_gap_tamper() {
        let work = tempfile::tempdir().expect("tempdir");
        let flash_4m = 4 * 1024 * 1024u64;
        let spec = r#"[
          {"name":"nvs",     "type":"data", "subtype":"nvs",   "offset":"0x9000", "size":"24K"},
          {"name":"otadata", "type":"data", "subtype":"ota",   "size":"8K"},
          {"name":"ota_0",   "type":"app",  "subtype":"ota_0", "size":"1536K"},
          {"name":"ota_1",   "type":"app",  "subtype":"ota_1", "size":"1536K"},
          {"name":"web_ui",  "type":"data", "subtype":"0x40",  "size":"768K", "flags":["readonly"]}
        ]"#;
        let specs = parse_partition_specs(spec).expect("parse spec");
        let (pt_man, pt_bin, _, _) =
            compile_partition_table("flash-4m-core", &specs, flash_4m, 0).expect("compile pt");

        let boot = vec![0xB0u8; 4096];
        let app = vec![0xA5u8; 32768];
        let web = vec![0x5Au8; 16384];
        let mut data = BTreeMap::new();
        data.insert("web_ui".to_string(), web.as_slice());

        let (img, man, md) = compose_flash_image(&FlashImageComposeInputs {
            profile: "flash-4m-core",
            bootloader: &boot,
            bootloader_offset: 0x0,
            partition_table: &pt_bin,
            table_offset: 0x8000,
            app: &app,
            app_partition: "ota_0",
            data_payloads: data,
            flash_size_bytes: flash_4m,
            pad_to_flash_size: false,
        })
        .expect("compose");

        assert_eq!(man.format, FLASH_IMAGE_COMPOSE_FORMAT);
        assert_eq!(man.segment_count, 4);
        assert_eq!(man.table_md5, pt_man.table_md5);
        assert!(man.ab_ota_enabled);
        assert_eq!(
            man.payload_total_bytes,
            (boot.len() + pt_bin.len() + app.len() + web.len()) as u64
        );
        assert_eq!(
            man.payload_total_bytes + man.erased_gap_bytes,
            img.len() as u64
        );

        let bun_dir = work.path().join("flash-image");
        std::fs::create_dir_all(&bun_dir).expect("mkdir");
        std::fs::write(bun_dir.join(IMAGE_FILE), &img).expect("w img");
        std::fs::write(
            bun_dir.join(MANIFEST_FILE),
            serde_json::to_vec_pretty(&man).expect("json"),
        )
        .expect("w man");
        std::fs::write(bun_dir.join(SUMMARY_FILE), md.as_bytes()).expect("w md");

        let ver = verify_flash_image_compose_dir(&bun_dir, flash_4m, true).expect("verify");
        assert_eq!(ver.format, FLASH_IMAGE_VERIFY_FORMAT);
        assert!(ver.verified);
        assert!(ver.partition_table_md5_verified);
        assert!(ver.gap_bytes_verified);
        assert!(ver.summary_md_verified);

        // Tamper 1: flip 1 bit inside app payload -> fails closed!
        let tam_seg = work.path().join("tamper-seg");
        std::fs::create_dir_all(&tam_seg).expect("mkdir");
        for f in [MANIFEST_FILE, SUMMARY_FILE] {
            gaia_store::copy_file(bun_dir.join(f), tam_seg.join(f)).expect("cp");
        }
        let mut bad_img = img.clone();
        let app_off = man
            .segments
            .iter()
            .find(|s| s.role == "app")
            .expect("app seg")
            .offset as usize;
        bad_img[app_off + 16] ^= 0x01;
        std::fs::write(tam_seg.join(IMAGE_FILE), &bad_img).expect("w bad img");
        let err_s = verify_flash_image_compose_dir(&tam_seg, flash_4m, true)
            .expect_err("tampered segment must fail");
        assert!(err_s.contains("SHA-256 mismatch"), "{err_s}");

        // Tamper 2: flip 1 bit inside an erased 0xFF gap (between bootloader end 0x1000 and table 0x8000)
        // AND even if manifest whole-image hash were recomputed, gap verifier MUST reject non-0xFF!
        let tam_gap = work.path().join("tamper-gap");
        std::fs::create_dir_all(&tam_gap).expect("mkdir");
        let mut gap_img = img.clone();
        gap_img[0x2000] = 0xFE;
        let mut forged_man = man.clone();
        forged_man.image_sha256 = Digest::of_bytes(&gap_img).hex();
        forged_man.image_crc32c = fmt_crc32c(crc32c(&gap_img));
        let forged_md = render_flash_image_markdown(&forged_man);
        std::fs::write(tam_gap.join(IMAGE_FILE), &gap_img).expect("w gap img");
        std::fs::write(
            tam_gap.join(MANIFEST_FILE),
            serde_json::to_vec_pretty(&forged_man).expect("json"),
        )
        .expect("w man");
        std::fs::write(tam_gap.join(SUMMARY_FILE), forged_md.as_bytes()).expect("w md");
        let err_g = verify_flash_image_compose_dir(&tam_gap, flash_4m, true)
            .expect_err("non-0xFF erased gap byte must fail");
        assert!(
            err_g.contains("erased gap byte at 0x2000 is 0xfe, expected 0xff"),
            "{err_g}"
        );

        // Overflow: data payload larger than `web_ui` slot (768 KiB) fails closed.
        let huge_web = vec![0x11u8; 800 * 1024];
        let mut huge_data = BTreeMap::new();
        huge_data.insert("web_ui".to_string(), huge_web.as_slice());
        let err_ov = compose_flash_image(&FlashImageComposeInputs {
            profile: "flash-4m-core",
            bootloader: &boot,
            bootloader_offset: 0x0,
            partition_table: &pt_bin,
            table_offset: 0x8000,
            app: &app,
            app_partition: "ota_0",
            data_payloads: huge_data,
            flash_size_bytes: flash_4m,
            pad_to_flash_size: false,
        })
        .expect_err("overflowing web_ui slot must fail");
        assert!(
            err_ov.contains("exceeds partition `web_ui` size"),
            "{err_ov}"
        );
    }
}
