//! `gaia.firmware.ota-sector-diff` & `gaia.check.ota-sector-diff`: pure-Rust,
//! zero-external-tool, zero-unsafe 4 KiB flash-sector-aligned OTA delta patch
//! generator and fail-closed in-memory apply-and-verify gate (schemas
//! `gaia.ota-sector-diff` v1 / `gaia.ota-sector-diff-verify` v1).
//!
//! Compares a `base` firmware/web image against a `target` image in fixed NOR
//! flash erase sectors (default `4096` B / 4 KiB), classifying each sector as:
//! - `unchanged`: identical to `base` at the same offset (0 wire bytes, 0 erases)
//! - `erased`: differs from `base` and is all `0xFF` (0 wire bytes, erase-only)
//! - `modified`: differs from `base` (carries exact sector bytes + Castagnoli CRC-32C)
//!
//! Emits a deterministic `Tree` (`ota-sector-diff/`):
//! - `ota-patch.bin` (`0o644`, self-describing `GSPD` v1 binary patch with
//!   header CRC-32C, payload CRC-32C, base/target SHA-256 + CRC-32C, and
//!   per-sector CRC-32C records)
//! - `ota-patch.json` (`0o644`, `gaia.ota-sector-diff` v1 manifest with wire
//!   savings and full per-sector table)
//! - `ota-patch.md` (`0o644`, deterministic Markdown OTA delta summary)
//!
//! `gaia.check.ota-sector-diff` applies `ota-patch.bin` in-memory to `base`,
//! asserts byte-for-byte identity with `target`, verifies every sector CRC-32C
//! and whole-image SHA-256/CRC-32C, and fails closed on wrong base image or any
//! single-bit corruption.

use crate::ota::crc32c;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const MAKE_NAME: &str = "gaia.firmware.ota-sector-diff";
const CHECK_NAME: &str = "gaia.check.ota-sector-diff";
const RECIPE_VERSION: u32 = 1;

const BUNDLE_DIR: &str = "ota-sector-diff";
const PATCH_FILE: &str = "ota-patch.bin";
const MANIFEST_FILE: &str = "ota-patch.json";
const SUMMARY_FILE: &str = "ota-patch.md";
const VERIFY_FILE: &str = "ota-sector-diff-verify.json";

/// Default NOR flash erase sector granularity (4 KiB).
pub const DEFAULT_OTA_SECTOR_SIZE: u32 = 4096;
/// Fixed binary header magic for `ota-patch.bin` (`GSPD` = Gaia Sector Patch Delta).
pub const OTA_SECTOR_PATCH_MAGIC: [u8; 4] = *b"GSPD";
/// Binary wire version of `ota-patch.bin`.
pub const OTA_SECTOR_PATCH_BIN_VERSION: u32 = 1;
/// Fixed size of the `GSPD` binary header in bytes.
pub const OTA_SECTOR_PATCH_HEADER_LEN: usize = 128;

const ERASED_BYTE: u8 = 0xFF;
const OP_UNCHANGED: u8 = 0;
const OP_ERASED: u8 = 1;
const OP_MODIFIED: u8 = 2;

/// Schema identifier of [`OtaSectorDiffManifest`].
pub const OTA_SECTOR_DIFF_FORMAT: &str = "gaia.ota-sector-diff";
/// Schema version of [`OtaSectorDiffManifest`].
pub const OTA_SECTOR_DIFF_VERSION: u32 = 1;

/// Schema identifier of [`OtaSectorDiffVerifyReport`].
pub const OTA_SECTOR_DIFF_VERIFY_FORMAT: &str = "gaia.ota-sector-diff-verify";
/// Schema version of [`OtaSectorDiffVerifyReport`].
pub const OTA_SECTOR_DIFF_VERIFY_VERSION: u32 = 1;

/// Per-sector delta operation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OtaSectorOp {
    Unchanged,
    Erased,
    Modified,
}

impl OtaSectorOp {
    fn code(self) -> u8 {
        match self {
            Self::Unchanged => OP_UNCHANGED,
            Self::Erased => OP_ERASED,
            Self::Modified => OP_MODIFIED,
        }
    }

    fn from_code(code: u8) -> Result<Self, String> {
        match code {
            OP_UNCHANGED => Ok(Self::Unchanged),
            OP_ERASED => Ok(Self::Erased),
            OP_MODIFIED => Ok(Self::Modified),
            other => Err(format!("unknown sector patch op code {other}")),
        }
    }
}

/// One 4 KiB flash-sector record inside [`OtaSectorDiffManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaSectorRecord {
    pub sector_index: u32,
    pub offset: u64,
    pub offset_hex: String,
    pub length: u32,
    pub op: OtaSectorOp,
    pub crc32c: String,
    pub wire_bytes: u32,
}

/// Deterministic 4 KiB sector-aligned OTA delta manifest (`ota-patch.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaSectorDiffManifest {
    pub format: String,
    pub version: u32,
    pub patch_file: String,
    pub summary_file: String,
    pub sector_size: u32,
    pub base_size_bytes: u64,
    pub base_sha256: String,
    pub base_crc32c: String,
    pub target_size_bytes: u64,
    pub target_sha256: String,
    pub target_crc32c: String,
    pub patch_size_bytes: u64,
    pub patch_sha256: String,
    pub patch_crc32c: String,
    pub total_sectors: u32,
    pub unchanged_sectors: u32,
    pub modified_sectors: u32,
    pub erased_sectors: u32,
    pub wire_bytes_saved: i64,
    pub wire_savings_pct_x10: i32,
    pub sectors: Vec<OtaSectorRecord>,
}

/// Deterministic fail-closed offline verification report (`ota-sector-diff-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaSectorDiffVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub sector_size: u32,
    pub total_sectors: u32,
    pub unchanged_sectors: u32,
    pub modified_sectors: u32,
    pub erased_sectors: u32,
    pub base_size_bytes: u64,
    pub target_size_bytes: u64,
    pub patch_size_bytes: u64,
    pub wire_bytes_saved: i64,
    pub wire_savings_pct_x10: i32,
    pub base_sha256: String,
    pub target_sha256: String,
    pub target_crc32c: String,
    pub patch_sha256: String,
    pub patch_crc32c: String,
    pub applied_exact_match: bool,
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

fn validate_sector_size(raw: u64) -> Result<u32, String> {
    let sz = if raw == 0 {
        DEFAULT_OTA_SECTOR_SIZE
    } else {
        u32::try_from(raw).map_err(|_| format!("`sector_size` {raw} exceeds u32"))?
    };
    if !(256..=65536).contains(&sz) || !sz.is_power_of_two() {
        return Err(format!(
            "`sector_size` ({sz}) must be a power of two in 256..=65536 (typically 4096)"
        ));
    }
    Ok(sz)
}

fn decode_hex_32(hex: &str) -> Result<[u8; 32], String> {
    if hex.len() != 64 {
        return Err(format!(
            "expected 64-char hex SHA-256, got len {}",
            hex.len()
        ));
    }
    let mut out = [0u8; 32];
    let bytes = hex.as_bytes();
    let hex_val = |b: u8| -> Result<u8, String> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(format!("invalid hex byte `{}`", b as char)),
        }
    };
    for i in 0..32 {
        let hi = hex_val(bytes[2 * i])?;
        let lo = hex_val(bytes[2 * i + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn encode_hex_32(raw: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in raw {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn compute_savings_pct_x10(target_len: u64, patch_len: u64) -> (i64, i32) {
    let saved_i128 = i128::from(target_len) - i128::from(patch_len);
    let saved_i64 =
        i64::try_from(saved_i128).unwrap_or(if saved_i128 < 0 { i64::MIN } else { i64::MAX });
    if target_len == 0 {
        return (saved_i64, 0);
    }
    let denom = i128::from(target_len);
    let num = saved_i128 * 1000;
    let rounded = if num >= 0 {
        (num + denom / 2) / denom
    } else {
        (num - denom / 2) / denom
    };
    let pct_x10 = i32::try_from(rounded).unwrap_or(if rounded < 0 { i32::MIN } else { i32::MAX });
    (saved_i64, pct_x10)
}

fn fmt_signed_pct_x10(v: i32) -> String {
    if v < 0 {
        let abs = v.unsigned_abs();
        format!("-{}.{}%", abs / 10, abs % 10)
    } else {
        format!("{}.{}%", v / 10, v % 10)
    }
}

/// Renders a deterministic, host-path-free Markdown summary (`ota-patch.md`)
/// from an [`OtaSectorDiffManifest`].
pub fn render_ota_sector_diff_markdown(manifest: &OtaSectorDiffManifest) -> String {
    let mut out = String::with_capacity(1024 + manifest.sectors.len() * 64);
    out.push_str("# OTA Sector Delta Patch (`gaia.ota-sector-diff` v1)\n\n");
    let _ = writeln!(
        out,
        "- **Sector Size:** {} B | **Total Sectors:** {} (unchanged: {}, modified: {}, erased `0xFF`: {})",
        manifest.sector_size,
        manifest.total_sectors,
        manifest.unchanged_sectors,
        manifest.modified_sectors,
        manifest.erased_sectors
    );
    let _ = writeln!(
        out,
        "- **Base Image:** {} B | SHA-256 `{}` | CRC-32C `{}`",
        manifest.base_size_bytes, manifest.base_sha256, manifest.base_crc32c
    );
    let _ = writeln!(
        out,
        "- **Target Image:** {} B | SHA-256 `{}` | CRC-32C `{}`",
        manifest.target_size_bytes, manifest.target_sha256, manifest.target_crc32c
    );
    let _ = writeln!(
        out,
        "- **Patch (`{}`):** {} B | **Wire Savings:** {} B ({}) | SHA-256 `{}` | CRC-32C `{}`",
        manifest.patch_file,
        manifest.patch_size_bytes,
        manifest.wire_bytes_saved,
        fmt_signed_pct_x10(manifest.wire_savings_pct_x10),
        manifest.patch_sha256,
        manifest.patch_crc32c
    );

    out.push_str("\n## Sector Operations\n\n");
    out.push_str("| Sector | Offset | Len (B) | Op | Wire (B) | Target CRC-32C |\n");
    out.push_str("| ---: | --- | ---: | --- | ---: | --- |\n");
    for s in &manifest.sectors {
        let op = match s.op {
            OtaSectorOp::Unchanged => "unchanged",
            OtaSectorOp::Erased => "erased",
            OtaSectorOp::Modified => "modified",
        };
        let _ = writeln!(
            out,
            "| {} | `{}` | {} | `{op}` | {} | `{}` |",
            s.sector_index, s.offset_hex, s.length, s.wire_bytes, s.crc32c
        );
    }
    out
}

/// Computes a deterministic 4 KiB flash-sector-aligned OTA delta patch
/// (`ota-patch.bin`, `OtaSectorDiffManifest`, `ota-patch.md`) from `base` to
/// `target`.
pub fn build_ota_sector_diff(
    base: &[u8],
    target: &[u8],
    sector_size: u32,
) -> Result<(Vec<u8>, OtaSectorDiffManifest, String), String> {
    let sector_size = validate_sector_size(u64::from(sector_size))?;
    if target.is_empty() {
        return Err("`target` image is empty".into());
    }

    let sec_sz_usize = sector_size as usize;
    let total_sectors_usize = target.len().div_ceil(sec_sz_usize);
    let total_sectors = u32::try_from(total_sectors_usize)
        .map_err(|_| "target sector count exceeds u32".to_string())?;

    let base_sha_hex = Digest::of_bytes(base).hex();
    let base_sha_raw = decode_hex_32(&base_sha_hex)?;
    let base_crc = crc32c(base);

    let target_sha_hex = Digest::of_bytes(target).hex();
    let target_sha_raw = decode_hex_32(&target_sha_hex)?;
    let target_crc = crc32c(target);

    let mut payload = Vec::new();
    let mut sectors = Vec::with_capacity(total_sectors_usize);
    let mut unchanged_sectors = 0u32;
    let mut modified_sectors = 0u32;
    let mut erased_sectors = 0u32;

    for idx in 0..total_sectors {
        let start = (idx as usize) * sec_sz_usize;
        let end = (start + sec_sz_usize).min(target.len());
        let tgt_slice = &target[start..end];
        let write_len = tgt_slice.len() as u32;
        let sec_crc = crc32c(tgt_slice);

        let op = if base.get(start..end) == Some(tgt_slice) {
            unchanged_sectors += 1;
            OtaSectorOp::Unchanged
        } else if tgt_slice.iter().all(|&b| b == ERASED_BYTE) {
            erased_sectors += 1;
            OtaSectorOp::Erased
        } else {
            modified_sectors += 1;
            OtaSectorOp::Modified
        };

        // Record descriptor: op (1) + reserved (3) + write_len (4) + sector_crc32c (4) = 12 B
        payload.push(op.code());
        payload.extend_from_slice(&[0u8; 3]);
        payload.extend_from_slice(&write_len.to_le_bytes());
        payload.extend_from_slice(&sec_crc.to_le_bytes());

        let wire_bytes = if op == OtaSectorOp::Modified {
            payload.extend_from_slice(tgt_slice);
            12 + write_len
        } else {
            12
        };

        let offset = start as u64;
        sectors.push(OtaSectorRecord {
            sector_index: idx,
            offset,
            offset_hex: format!("{offset:#x}"),
            length: write_len,
            op,
            crc32c: fmt_crc32c(sec_crc),
            wire_bytes,
        });
    }

    let payload_crc = crc32c(&payload);

    let mut patch = Vec::with_capacity(OTA_SECTOR_PATCH_HEADER_LEN + payload.len());
    patch.extend_from_slice(&OTA_SECTOR_PATCH_MAGIC);
    patch.extend_from_slice(&OTA_SECTOR_PATCH_BIN_VERSION.to_le_bytes());
    patch.extend_from_slice(&sector_size.to_le_bytes());
    patch.extend_from_slice(&total_sectors.to_le_bytes());
    patch.extend_from_slice(&(base.len() as u64).to_le_bytes());
    patch.extend_from_slice(&(target.len() as u64).to_le_bytes());
    patch.extend_from_slice(&base_sha_raw);
    patch.extend_from_slice(&target_sha_raw);
    patch.extend_from_slice(&base_crc.to_le_bytes());
    patch.extend_from_slice(&target_crc.to_le_bytes());
    patch.extend_from_slice(&modified_sectors.to_le_bytes());
    patch.extend_from_slice(&unchanged_sectors.to_le_bytes());
    patch.extend_from_slice(&erased_sectors.to_le_bytes());
    patch.extend_from_slice(&0u32.to_le_bytes());
    patch.extend_from_slice(&payload_crc.to_le_bytes());
    let header_crc = crc32c(&patch);
    patch.extend_from_slice(&header_crc.to_le_bytes());
    debug_assert_eq!(patch.len(), OTA_SECTOR_PATCH_HEADER_LEN);
    patch.extend_from_slice(&payload);

    let patch_size_bytes = patch.len() as u64;
    let patch_sha256 = Digest::of_bytes(&patch).hex();
    let patch_crc32c = fmt_crc32c(crc32c(&patch));
    let (wire_bytes_saved, wire_savings_pct_x10) =
        compute_savings_pct_x10(target.len() as u64, patch_size_bytes);

    let manifest = OtaSectorDiffManifest {
        format: OTA_SECTOR_DIFF_FORMAT.into(),
        version: OTA_SECTOR_DIFF_VERSION,
        patch_file: PATCH_FILE.into(),
        summary_file: SUMMARY_FILE.into(),
        sector_size,
        base_size_bytes: base.len() as u64,
        base_sha256: base_sha_hex,
        base_crc32c: fmt_crc32c(base_crc),
        target_size_bytes: target.len() as u64,
        target_sha256: target_sha_hex,
        target_crc32c: fmt_crc32c(target_crc),
        patch_size_bytes,
        patch_sha256,
        patch_crc32c,
        total_sectors,
        unchanged_sectors,
        modified_sectors,
        erased_sectors,
        wire_bytes_saved,
        wire_savings_pct_x10,
        sectors,
    };
    let summary_md = render_ota_sector_diff_markdown(&manifest);
    Ok((patch, manifest, summary_md))
}

/// Decoded patch header metadata returned alongside reconstructed bytes by
/// [`apply_ota_sector_patch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedOtaSectorPatch {
    pub sector_size: u32,
    pub total_sectors: u32,
    pub unchanged_sectors: u32,
    pub modified_sectors: u32,
    pub erased_sectors: u32,
    pub base_size_bytes: u64,
    pub target_size_bytes: u64,
    pub base_sha256: String,
    pub target_sha256: String,
    pub base_crc32c: String,
    pub target_crc32c: String,
    pub sectors: Vec<OtaSectorRecord>,
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, String> {
    let s = buf
        .get(off..off + 4)
        .ok_or_else(|| format!("patch truncated reading u32 at {off:#x}"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64_le(buf: &[u8], off: usize) -> Result<u64, String> {
    let s = buf
        .get(off..off + 8)
        .ok_or_else(|| format!("patch truncated reading u64 at {off:#x}"))?;
    Ok(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

/// Fail-closed in-memory applier for a `GSPD` v1 `ota-patch.bin`, verifying
/// header CRC-32C, payload CRC-32C, `base` SHA-256 & CRC-32C, every sector's
/// CRC-32C, and the final reconstructed image's SHA-256 & CRC-32C.
pub fn apply_ota_sector_patch(
    base: &[u8],
    patch: &[u8],
) -> Result<(Vec<u8>, DecodedOtaSectorPatch), String> {
    if patch.len() < OTA_SECTOR_PATCH_HEADER_LEN {
        return Err(format!(
            "`{PATCH_FILE}` length ({} B) is shorter than {OTA_SECTOR_PATCH_HEADER_LEN}-byte GSPD header",
            patch.len()
        ));
    }
    if patch[0..4] != OTA_SECTOR_PATCH_MAGIC {
        return Err(format!(
            "`{PATCH_FILE}` invalid magic {:?}, expected {:?}",
            &patch[0..4],
            OTA_SECTOR_PATCH_MAGIC
        ));
    }
    let stored_hdr_crc = read_u32_le(patch, 124)?;
    let calc_hdr_crc = crc32c(&patch[0..124]);
    if stored_hdr_crc != calc_hdr_crc {
        return Err(format!(
            "`{PATCH_FILE}` header CRC-32C mismatch (stored {stored_hdr_crc:08x}, computed {calc_hdr_crc:08x})"
        ));
    }

    let version = read_u32_le(patch, 4)?;
    if version != OTA_SECTOR_PATCH_BIN_VERSION {
        return Err(format!(
            "`{PATCH_FILE}` unsupported binary version {version} (expected {OTA_SECTOR_PATCH_BIN_VERSION})"
        ));
    }
    let sector_size = validate_sector_size(u64::from(read_u32_le(patch, 8)?))?;
    let total_sectors = read_u32_le(patch, 12)?;
    let base_len = read_u64_le(patch, 16)?;
    let target_len = read_u64_le(patch, 24)?;
    if target_len == 0 {
        return Err("`ota-patch.bin` declares target_len=0".into());
    }
    let base_sha_raw: [u8; 32] = patch[32..64]
        .try_into()
        .map_err(|_| "base_sha256 slice".to_string())?;
    let target_sha_raw: [u8; 32] = patch[64..96]
        .try_into()
        .map_err(|_| "target_sha256 slice".to_string())?;
    let expected_base_sha = encode_hex_32(&base_sha_raw);
    let expected_target_sha = encode_hex_32(&target_sha_raw);
    let expected_base_crc = read_u32_le(patch, 96)?;
    let expected_target_crc = read_u32_le(patch, 100)?;
    let hdr_mod = read_u32_le(patch, 104)?;
    let hdr_unch = read_u32_le(patch, 108)?;
    let hdr_erased = read_u32_le(patch, 112)?;
    let reserved = read_u32_le(patch, 116)?;
    if reserved != 0 {
        return Err(format!(
            "`{PATCH_FILE}` non-zero reserved header field {reserved:#x}"
        ));
    }
    let stored_payload_crc = read_u32_le(patch, 120)?;

    let payload = &patch[OTA_SECTOR_PATCH_HEADER_LEN..];
    let calc_payload_crc = crc32c(payload);
    if stored_payload_crc != calc_payload_crc {
        return Err(format!(
            "`{PATCH_FILE}` payload CRC-32C mismatch (stored {stored_payload_crc:08x}, computed {calc_payload_crc:08x})"
        ));
    }

    // Fail-closed base image verification (wrong base refused immediately).
    if base.len() as u64 != base_len {
        return Err(format!(
            "wrong base image length: expected {base_len} B, got {} B",
            base.len()
        ));
    }
    let got_base_sha = Digest::of_bytes(base).hex();
    if got_base_sha != expected_base_sha {
        return Err(format!(
            "wrong base image SHA-256: expected {expected_base_sha}, got {got_base_sha}"
        ));
    }
    let got_base_crc = crc32c(base);
    if got_base_crc != expected_base_crc {
        return Err(format!(
            "wrong base image CRC-32C: expected {expected_base_crc:08x}, got {got_base_crc:08x}"
        ));
    }

    let target_len_usize =
        usize::try_from(target_len).map_err(|_| "target_len exceeds usize".to_string())?;
    let sec_sz_usize = sector_size as usize;
    let expected_sectors = target_len_usize.div_ceil(sec_sz_usize);
    if total_sectors as usize != expected_sectors {
        return Err(format!(
            "`{PATCH_FILE}` total_sectors={total_sectors} does not match target_len={target_len} / sector_size={sector_size} (expected {expected_sectors})"
        ));
    }

    let mut out = Vec::with_capacity(target_len_usize);
    let mut sectors = Vec::with_capacity(expected_sectors);
    let mut pos = 0usize;
    let mut unchanged_sectors = 0u32;
    let mut modified_sectors = 0u32;
    let mut erased_sectors = 0u32;

    for idx in 0..total_sectors {
        let desc = payload.get(pos..pos + 12).ok_or_else(|| {
            format!("`{PATCH_FILE}` truncated at sector {idx} descriptor (offset {pos:#x})")
        })?;
        let op = OtaSectorOp::from_code(desc[0])?;
        if desc[1..4] != [0, 0, 0] {
            return Err(format!(
                "`{PATCH_FILE}` sector {idx} has non-zero reserved descriptor bytes"
            ));
        }
        let write_len = u32::from_le_bytes([desc[4], desc[5], desc[6], desc[7]]);
        let expected_sec_crc = u32::from_le_bytes([desc[8], desc[9], desc[10], desc[11]]);
        pos += 12;

        let start = (idx as usize) * sec_sz_usize;
        let expected_len = (target_len_usize - start).min(sec_sz_usize) as u32;
        if write_len != expected_len {
            return Err(format!(
                "`{PATCH_FILE}` sector {idx} length {write_len} != expected {expected_len}"
            ));
        }
        let wlen = write_len as usize;

        let wire_bytes = match op {
            OtaSectorOp::Unchanged => {
                unchanged_sectors += 1;
                let slice = base.get(start..start + wlen).ok_or_else(|| {
                    format!(
                        "`{PATCH_FILE}` sector {idx} (`unchanged`) out of base bounds ({start:#x}..{:#x} > {})",
                        start + wlen,
                        base.len()
                    )
                })?;
                let got_crc = crc32c(slice);
                if got_crc != expected_sec_crc {
                    return Err(format!(
                        "`{PATCH_FILE}` sector {idx} (`unchanged`) CRC-32C mismatch (expected {expected_sec_crc:08x}, got {got_crc:08x})"
                    ));
                }
                out.extend_from_slice(slice);
                12
            }
            OtaSectorOp::Erased => {
                erased_sectors += 1;
                let start_out = out.len();
                out.resize(start_out + wlen, ERASED_BYTE);
                let got_crc = crc32c(&out[start_out..]);
                if got_crc != expected_sec_crc {
                    return Err(format!(
                        "`{PATCH_FILE}` sector {idx} (`erased`) CRC-32C mismatch (expected {expected_sec_crc:08x}, got {got_crc:08x})"
                    ));
                }
                12
            }
            OtaSectorOp::Modified => {
                modified_sectors += 1;
                let data = payload.get(pos..pos + wlen).ok_or_else(|| {
                    format!(
                        "`{PATCH_FILE}` truncated reading {wlen} B payload for modified sector {idx}"
                    )
                })?;
                pos += wlen;
                let got_crc = crc32c(data);
                if got_crc != expected_sec_crc {
                    return Err(format!(
                        "`{PATCH_FILE}` sector {idx} (`modified`) CRC-32C mismatch (expected {expected_sec_crc:08x}, got {got_crc:08x})"
                    ));
                }
                out.extend_from_slice(data);
                12 + write_len
            }
        };

        let offset = start as u64;
        sectors.push(OtaSectorRecord {
            sector_index: idx,
            offset,
            offset_hex: format!("{offset:#x}"),
            length: write_len,
            op,
            crc32c: fmt_crc32c(expected_sec_crc),
            wire_bytes,
        });
    }

    if pos != payload.len() {
        return Err(format!(
            "`{PATCH_FILE}` has {} trailing unparsed byte(s)",
            payload.len() - pos
        ));
    }
    if unchanged_sectors != hdr_unch || modified_sectors != hdr_mod || erased_sectors != hdr_erased
    {
        return Err(format!(
            "`{PATCH_FILE}` sector counters mismatch header (unchanged {unchanged_sectors}/{hdr_unch}, modified {modified_sectors}/{hdr_mod}, erased {erased_sectors}/{hdr_erased})"
        ));
    }

    let got_target_sha = Digest::of_bytes(&out).hex();
    if got_target_sha != expected_target_sha {
        return Err(format!(
            "reconstructed target SHA-256 mismatch (expected {expected_target_sha}, got {got_target_sha})"
        ));
    }
    let got_target_crc = crc32c(&out);
    if got_target_crc != expected_target_crc {
        return Err(format!(
            "reconstructed target CRC-32C mismatch (expected {expected_target_crc:08x}, got {got_target_crc:08x})"
        ));
    }

    Ok((
        out,
        DecodedOtaSectorPatch {
            sector_size,
            total_sectors,
            unchanged_sectors,
            modified_sectors,
            erased_sectors,
            base_size_bytes: base_len,
            target_size_bytes: target_len,
            base_sha256: expected_base_sha,
            target_sha256: expected_target_sha,
            base_crc32c: fmt_crc32c(expected_base_crc),
            target_crc32c: fmt_crc32c(expected_target_crc),
            sectors,
        },
    ))
}

/// Fail-closed offline verifier for an `ota-sector-diff/` bundle directory
/// against `base` and `target` image bytes.
pub fn verify_ota_sector_diff_dir(
    bundle_dir: &Path,
    base: &[u8],
    target: &[u8],
) -> Result<OtaSectorDiffVerifyReport, String> {
    if !bundle_dir.is_dir() {
        return Err("ota-sector-diff root is not a directory".into());
    }

    let mut entries: Vec<_> = std::fs::read_dir(bundle_dir)
        .map_err(|e| format!("reading ota-sector-diff directory: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating ota-sector-diff directory: {e}"))?;
    entries.sort_by_key(|e| e.file_name());

    let mut found = BTreeSet::new();
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("non-UTF-8 filename in ota-sector-diff tree".into());
        };
        let meta = std::fs::symlink_metadata(entry.path())
            .map_err(|e| format!("stat `{name_str}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "symlink `{name_str}` is forbidden in ota-sector-diff tree"
            ));
        }
        if !meta.is_file() {
            return Err(format!(
                "non-regular file `{name_str}` is forbidden in ota-sector-diff tree"
            ));
        }
        found.insert(name_str.to_string());
    }

    let allowed: BTreeSet<String> = [PATCH_FILE, MANIFEST_FILE, SUMMARY_FILE]
        .into_iter()
        .map(String::from)
        .collect();
    if found != allowed {
        return Err(format!(
            "ota-sector-diff tree must contain exact files {:?}, found {:?}",
            allowed, found
        ));
    }

    let man_bytes = std::fs::read(bundle_dir.join(MANIFEST_FILE))
        .map_err(|e| format!("reading `{MANIFEST_FILE}`: {e}"))?;
    let manifest: OtaSectorDiffManifest = serde_json::from_slice(&man_bytes)
        .map_err(|e| format!("parsing `{MANIFEST_FILE}`: {e}"))?;
    if manifest.format != OTA_SECTOR_DIFF_FORMAT || manifest.version != OTA_SECTOR_DIFF_VERSION {
        return Err(format!(
            "`{MANIFEST_FILE}` has format `{}` version {}, expected `{OTA_SECTOR_DIFF_FORMAT}` version {OTA_SECTOR_DIFF_VERSION}",
            manifest.format, manifest.version
        ));
    }
    if manifest.patch_file != PATCH_FILE || manifest.summary_file != SUMMARY_FILE {
        return Err(format!(
            "`{MANIFEST_FILE}` references unexpected filenames (`{}`, `{}`)",
            manifest.patch_file, manifest.summary_file
        ));
    }

    let patch_bytes = std::fs::read(bundle_dir.join(PATCH_FILE))
        .map_err(|e| format!("reading `{PATCH_FILE}`: {e}"))?;
    if patch_bytes.len() as u64 != manifest.patch_size_bytes {
        return Err(format!(
            "`{PATCH_FILE}` size {} B does not match manifest patch_size_bytes={}",
            patch_bytes.len(),
            manifest.patch_size_bytes
        ));
    }
    let got_patch_sha = Digest::of_bytes(&patch_bytes).hex();
    if got_patch_sha != manifest.patch_sha256 {
        return Err(format!(
            "`{PATCH_FILE}` SHA-256 mismatch (expected {}, got {got_patch_sha})",
            manifest.patch_sha256
        ));
    }
    let got_patch_crc = fmt_crc32c(crc32c(&patch_bytes));
    if got_patch_crc != manifest.patch_crc32c {
        return Err(format!(
            "`{PATCH_FILE}` CRC-32C mismatch (expected {}, got {got_patch_crc})",
            manifest.patch_crc32c
        ));
    }

    // Apply patch in-memory onto `base` and assert exact byte-for-byte match with `target`.
    let (reconstructed, decoded) = apply_ota_sector_patch(base, &patch_bytes)?;
    if reconstructed != target {
        return Err(format!(
            "in-memory patched output ({} B) does not match target image ({} B) byte-for-byte",
            reconstructed.len(),
            target.len()
        ));
    }

    // Verify manifest fields match decoded patch header & sector table verbatim.
    let (expected_saved, expected_pct_x10) =
        compute_savings_pct_x10(decoded.target_size_bytes, patch_bytes.len() as u64);
    if manifest.sector_size != decoded.sector_size
        || manifest.total_sectors != decoded.total_sectors
        || manifest.unchanged_sectors != decoded.unchanged_sectors
        || manifest.modified_sectors != decoded.modified_sectors
        || manifest.erased_sectors != decoded.erased_sectors
        || manifest.base_size_bytes != decoded.base_size_bytes
        || manifest.target_size_bytes != decoded.target_size_bytes
        || manifest.base_sha256 != decoded.base_sha256
        || manifest.target_sha256 != decoded.target_sha256
        || manifest.base_crc32c != decoded.base_crc32c
        || manifest.target_crc32c != decoded.target_crc32c
        || manifest.wire_bytes_saved != expected_saved
        || manifest.wire_savings_pct_x10 != expected_pct_x10
        || manifest.sectors != decoded.sectors
    {
        return Err(format!(
            "`{MANIFEST_FILE}` metadata/sectors do not match decoded `{PATCH_FILE}`"
        ));
    }

    let disk_md = std::fs::read_to_string(bundle_dir.join(SUMMARY_FILE))
        .map_err(|e| format!("reading `{SUMMARY_FILE}`: {e}"))?;
    let expected_md = render_ota_sector_diff_markdown(&manifest);
    if disk_md != expected_md {
        return Err(format!(
            "`{SUMMARY_FILE}` does not match canonical Markdown summary for `{MANIFEST_FILE}`"
        ));
    }

    Ok(OtaSectorDiffVerifyReport {
        format: OTA_SECTOR_DIFF_VERIFY_FORMAT.into(),
        version: OTA_SECTOR_DIFF_VERIFY_VERSION,
        verified: true,
        sector_size: manifest.sector_size,
        total_sectors: manifest.total_sectors,
        unchanged_sectors: manifest.unchanged_sectors,
        modified_sectors: manifest.modified_sectors,
        erased_sectors: manifest.erased_sectors,
        base_size_bytes: manifest.base_size_bytes,
        target_size_bytes: manifest.target_size_bytes,
        patch_size_bytes: manifest.patch_size_bytes,
        wire_bytes_saved: manifest.wire_bytes_saved,
        wire_savings_pct_x10: manifest.wire_savings_pct_x10,
        base_sha256: manifest.base_sha256,
        target_sha256: manifest.target_sha256,
        target_crc32c: manifest.target_crc32c,
        patch_sha256: manifest.patch_sha256,
        patch_crc32c: manifest.patch_crc32c,
        applied_exact_match: true,
        summary_md_verified: true,
    })
}

/// Pure-Rust zero-external-tool 4 KiB flash-sector-aligned OTA delta patch
/// generator emitting `ota-sector-diff/` `Tree` (`ota-patch.bin`,
/// `ota-patch.json`, `ota-patch.md`) plus standalone `patch`, `manifest`, and
/// `summary` `Artifact`s.
#[node(
    id = "gaia.firmware.ota-sector-diff",
    inputs(store, base, target, sector_size),
    outputs(bundle, patch, manifest, summary)
)]
pub fn firmware_ota_sector_diff(
    store: &str,
    base: Artifact,
    target: Artifact,
    sector_size: u64,
    cx: &Ctx,
) -> Result<(Tree, Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);
    let base_obj = base
        .object
        .object_ref()
        .ok_or_else(|| fail("`base` artifact is not in the store".into()))?;
    let target_obj = target
        .object
        .object_ref()
        .ok_or_else(|| fail("`target` artifact is not in the store".into()))?;
    let sec_sz = validate_sector_size(sector_size).map_err(fail)?;

    let key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("sector_size", sec_sz.to_string())
        .input("base", base_obj.digest)
        .input("target", target_obj.digest)
        .finish();

    let made = Step::new(&store, cx, MAKE_NAME, key).look_up_or_make(
        &[
            ("bundle", Path::new(BUNDLE_DIR)),
            ("patch", Path::new(PATCH_FILE)),
            ("manifest", Path::new(MANIFEST_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let base_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&base_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading base image: {e}")))?;
            let target_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&target_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading target image: {e}")))?;

            let (patch_bytes, manifest, summary_md) =
                build_ota_sector_diff(&base_bytes, &target_bytes, sec_sz).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;

            let root = work.dir().join(BUNDLE_DIR);
            mkdir_0755(&root).map_err(fail)?;
            write_file_0644(&root.join(PATCH_FILE), &patch_bytes).map_err(fail)?;
            write_file_0644(&root.join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&root.join(SUMMARY_FILE), summary_md.as_bytes()).map_err(fail)?;

            write_file_0644(&work.dir().join(PATCH_FILE), &patch_bytes).map_err(fail)?;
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
            object: made.outputs["patch"].into(),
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

/// Fail-closed offline verifier node for a `gaia.firmware.ota-sector-diff`
/// `Tree`, applying `ota-patch.bin` in-memory to `base` and verifying
/// byte-for-byte identity against `target`, per-sector CRC-32C, whole-image
/// SHA-256/CRC-32C, and `ota-patch.md`.
#[node(
    id = "gaia.check.ota-sector-diff",
    inputs(store, bundle, base, target),
    outputs(report)
)]
pub fn check_ota_sector_diff(
    store: &str,
    bundle: Tree,
    base: Artifact,
    target: Artifact,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let bun_obj = bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`bundle` tree is not in the store".into()))?;
    let base_obj = base
        .object
        .object_ref()
        .ok_or_else(|| fail("`base` artifact is not in the store".into()))?;
    let target_obj = target
        .object
        .object_ref()
        .ok_or_else(|| fail("`target` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("bundle", bun_obj.digest)
        .input("base", base_obj.digest)
        .input("target", target_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let base_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&base_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading base image: {e}")))?;
            let target_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&target_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading target image: {e}")))?;

            let report =
                verify_ota_sector_diff_dir(&store.path(&bun_obj), &base_bytes, &target_bytes)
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

    #[test]
    fn computes_applies_verifies_4k_sector_diff_and_rejects_wrong_base_or_corrupt_crc() {
        let work = tempfile::tempdir().expect("tempdir");

        // 16 sectors (64 KiB + 777-byte partial tail):
        // - 12 sectors unchanged
        // - 2 sectors modified (sectors 2 and 16 partial tail)
        // - 2 sectors erased to 0xFF (sectors 5 and 9)
        let mut base = vec![0x33u8; 16 * 4096 + 777];
        for s in 0..16 {
            base[s * 4096] = s as u8;
        }
        let mut target = base.clone();
        // Modify sector 2
        target[2 * 4096..3 * 4096].fill(0xA5);
        // Erase sectors 5 and 9 to 0xFF
        target[5 * 4096..6 * 4096].fill(0xFF);
        target[9 * 4096..10 * 4096].fill(0xFF);
        // Modify partial tail sector 16
        target[16 * 4096..].fill(0x7E);

        let base_p = work.path().join("base.bin");
        let target_p = work.path().join("target.bin");
        std::fs::write(&base_p, &base).expect("w base");
        std::fs::write(&target_p, &target).expect("w target");

        let sa_path = work.path().join("store-a");
        let sb_path = work.path().join("store-b");
        let store_a = Store::open(&sa_path).expect("store a");
        let store_b = Store::open(&sb_path).expect("store b");
        let sa = sa_path.display().to_string();
        let sb = sb_path.display().to_string();

        let run = |store: &Store, sp: &str| {
            let b_art = Artifact {
                kind: ArtifactKind::parse("bin"),
                object: store.put_file(&base_p).expect("put base").into(),
            };
            let t_art = Artifact {
                kind: ArtifactKind::parse("bin"),
                object: store.put_file(&target_p).expect("put target").into(),
            };
            let (bun, pat, man, md) =
                firmware_ota_sector_diff(sp, b_art.clone(), t_art.clone(), 0, &Ctx::new())
                    .expect("diff");
            let ver =
                check_ota_sector_diff(sp, bun.clone(), b_art, t_art, &Ctx::new()).expect("verify");
            (bun, pat, man, md, ver)
        };

        let (ba, pa, ma, mda, va) = run(&store_a, &sa);
        let (bb, pb, mb, mdb, vb) = run(&store_b, &sb);
        assert_eq!(ba.object, bb.object);
        assert_eq!(pa.object, pb.object);
        assert_eq!(ma.object, mb.object);
        assert_eq!(mda.object, mdb.object);
        assert_eq!(va.object, vb.object);

        let man: OtaSectorDiffManifest = serde_json::from_slice(
            &std::fs::read(ma.object.path_in(&store_a).expect("ma")).expect("read ma"),
        )
        .expect("parse ma");
        assert_eq!(man.format, OTA_SECTOR_DIFF_FORMAT);
        assert_eq!(man.sector_size, 4096);
        assert_eq!(man.total_sectors, 17);
        assert_eq!(man.unchanged_sectors, 13);
        assert_eq!(man.modified_sectors, 2);
        assert_eq!(man.erased_sectors, 2);
        assert!(man.wire_bytes_saved > 55_000, "expected huge wire savings");
        assert!(man.wire_savings_pct_x10 > 850, "expected >85% wire savings");

        let ver: OtaSectorDiffVerifyReport = serde_json::from_slice(
            &std::fs::read(va.object.path_in(&store_a).expect("va")).expect("read va"),
        )
        .expect("parse va");
        assert_eq!(ver.format, OTA_SECTOR_DIFF_VERIFY_FORMAT);
        assert!(ver.verified);
        assert!(ver.applied_exact_match);
        assert!(ver.summary_md_verified);

        let patch_bytes =
            std::fs::read(pa.object.path_in(&store_a).expect("pa")).expect("read patch");

        // 1) Wrong base image fails closed immediately.
        let mut wrong_base = base.clone();
        wrong_base[42] ^= 0x01;
        let err_base = apply_ota_sector_patch(&wrong_base, &patch_bytes)
            .expect_err("wrong base image must fail closed");
        assert!(err_base.contains("wrong base image SHA-256"), "{err_base}");

        // 2) Corrupting a byte inside a modified sector payload fails payload CRC-32C.
        let mut bad_payload = patch_bytes.clone();
        let last = bad_payload.len() - 10;
        bad_payload[last] ^= 0x01;
        let err_pay = apply_ota_sector_patch(&base, &bad_payload)
            .expect_err("corrupt payload byte must fail closed");
        assert!(err_pay.contains("payload CRC-32C mismatch"), "{err_pay}");

        // 3) Even if payload_crc32c AND header_crc32c were recomputed after corrupting a sector's
        //    stored sector_crc32c, per-sector CRC-32C verification MUST still fail closed!
        let mut forged_sec_crc = patch_bytes.clone();
        // Sector 0 descriptor is at header (128) + 0..12; sector_crc32c is bytes 128+8..128+12
        forged_sec_crc[128 + 8] ^= 0xFF;
        let new_pay_crc = crc32c(&forged_sec_crc[128..]);
        forged_sec_crc[120..124].copy_from_slice(&new_pay_crc.to_le_bytes());
        let new_hdr_crc = crc32c(&forged_sec_crc[0..124]);
        forged_sec_crc[124..128].copy_from_slice(&new_hdr_crc.to_le_bytes());
        let err_sec = apply_ota_sector_patch(&base, &forged_sec_crc)
            .expect_err("corrupt per-sector CRC-32C must fail closed");
        assert!(
            err_sec.contains("sector 0 (`unchanged`) CRC-32C mismatch"),
            "{err_sec}"
        );
    }
}
