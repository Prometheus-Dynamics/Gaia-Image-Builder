//! `gaia.firmware.ota-delta` & `gaia.check.ota-delta`: pure-Rust, zero-unsafe
//! deterministic 4 KiB block-diff OTA firmware patch generator and fail-closed
//! offline apply-and-verify checker (schema `gaia.ota-delta` v1 /
//! `gaia.ota-delta-verify` v1).
//!
//! Layout of the emitted `Tree`:
//! - `delta.bin` (`0o644`, raw concatenated changed-block payloads; empty when
//!   `base == target`)
//! - `delta-manifest.json` (`0o644`, `gaia.ota-delta` v1 recording `block_size`,
//!   `base_sha256`/`base_crc32c`, `target_sha256`/`target_crc32c`,
//!   `payload_sha256`/`payload_crc32c`, `savings_bytes`/`savings_pct_x10`, and
//!   ordered copy/write block operations covering `0..target_size_bytes`)
//!
//! Zero host paths, zero timestamps, fixed permissions (`0o644`/`0o755`),
//! cross-store byte-reproducible, and fail-closed on any single-bit tamper in
//! base, delta payload, or manifest, extra/missing files, symlinks, out-of-bounds
//! offsets, gaps/overlaps, or reconstructed target mismatch.

use crate::ota::crc32c;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const MAKE_NAME: &str = "gaia.firmware.ota-delta";
const CHECK_NAME: &str = "gaia.check.ota-delta";
const RECIPE_VERSION: u32 = 2;
const DELTA_DIR: &str = "ota-delta";
const PAYLOAD_FILE: &str = "delta.bin";
const MANIFEST_FILE: &str = "delta-manifest.json";
const VERIFY_FILE: &str = "ota-delta-verify.json";

/// Default block size when `block_size == 0` (4 KiB NOR flash erase sector).
pub const DEFAULT_DELTA_BLOCK_SIZE: u32 = 4096;
const MIN_DELTA_BLOCK_SIZE: u32 = 64;
const MAX_DELTA_BLOCK_SIZE: u32 = 4 * 1024 * 1024;

/// Schema identifier of [`OtaDeltaManifest`].
pub const OTA_DELTA_FORMAT: &str = "gaia.ota-delta";
/// Schema version of [`OtaDeltaManifest`].
pub const OTA_DELTA_VERSION: u32 = 1;

/// Schema identifier of [`OtaDeltaVerifyReport`].
pub const OTA_DELTA_VERIFY_FORMAT: &str = "gaia.ota-delta-verify";
/// Schema version of [`OtaDeltaVerifyReport`].
pub const OTA_DELTA_VERIFY_VERSION: u32 = 1;

/// One deterministic block operation reconstructing `target` from `base` and
/// `delta.bin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum OtaDeltaOp {
    /// Copy `size_bytes` from `base[base_offset..base_offset + size_bytes]` to
    /// `target[target_offset..target_offset + size_bytes]`.
    Copy {
        target_offset: u64,
        base_offset: u64,
        size_bytes: u32,
        crc32c: String,
    },
    /// Write `size_bytes` from `delta.bin[payload_offset..payload_offset + size_bytes]`
    /// to `target[target_offset..target_offset + size_bytes]`.
    Write {
        target_offset: u64,
        payload_offset: u64,
        size_bytes: u32,
        crc32c: String,
        sha256: String,
    },
}

/// Deterministic block-diff OTA patch manifest (`delta-manifest.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaDeltaManifest {
    pub format: String,
    pub version: u32,
    pub block_size: u32,
    pub base_size_bytes: u64,
    pub base_sha256: String,
    pub base_crc32c: String,
    pub target_size_bytes: u64,
    pub target_sha256: String,
    pub target_crc32c: String,
    pub payload_file: String,
    pub payload_size_bytes: u64,
    pub payload_sha256: String,
    pub payload_crc32c: String,
    pub total_blocks: u32,
    pub copied_blocks: u32,
    pub written_blocks: u32,
    pub savings_bytes: i64,
    /// Savings ratio `(target - payload) / target` scaled by 1000 / 10 = tenths of a percent (`875` = `87.5%`).
    pub savings_pct_x10: i32,
    pub ops: Vec<OtaDeltaOp>,
}

/// Deterministic fail-closed offline verification report (`ota-delta-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaDeltaVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub block_size: u32,
    pub base_sha256: String,
    pub target_sha256: String,
    pub reconstructed_sha256: String,
    pub payload_size_bytes: u64,
    pub target_size_bytes: u64,
    pub total_blocks: u32,
    pub copied_blocks: u32,
    pub written_blocks: u32,
    pub savings_bytes: i64,
    pub savings_pct_x10: i32,
    pub target_bytes_matched: bool,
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

fn resolve_block_size(raw: u64) -> Result<u32, String> {
    if raw == 0 {
        return Ok(DEFAULT_DELTA_BLOCK_SIZE);
    }
    let bs = u32::try_from(raw).map_err(|_| format!("`block_size` ({raw}) exceeds u32 maximum"))?;
    if !(MIN_DELTA_BLOCK_SIZE..=MAX_DELTA_BLOCK_SIZE).contains(&bs) {
        return Err(format!(
            "`block_size` ({bs}) must be in {MIN_DELTA_BLOCK_SIZE}..={MAX_DELTA_BLOCK_SIZE}"
        ));
    }
    Ok(bs)
}

/// Builds a deterministic block-diff OTA patch (`OtaDeltaManifest` + raw
/// `delta.bin` payload bytes) transforming `base` into `target`.
///
/// Unchanged blocks (matching either at the same offset or any content-identical
/// base block offset) emit compact `copy` ops; changed blocks append raw bytes
/// to `delta.bin` with per-block Castagnoli CRC-32C and SHA-256 digests.
pub fn build_ota_delta(
    base: &[u8],
    target: &[u8],
    block_size: u32,
) -> Result<(OtaDeltaManifest, Vec<u8>), String> {
    if !(MIN_DELTA_BLOCK_SIZE..=MAX_DELTA_BLOCK_SIZE).contains(&block_size) {
        return Err(format!(
            "`block_size` ({block_size}) must be in {MIN_DELTA_BLOCK_SIZE}..={MAX_DELTA_BLOCK_SIZE}"
        ));
    }
    if target.is_empty() {
        return Err("target firmware image is empty".into());
    }
    let bs = block_size as usize;

    // Content-addressed index of base blocks -> lowest base_offset for deterministic tie-breaking.
    // Keyed by (len, crc32c, sha256) so hash collisions are impossible and lookups are O(log N).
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

        // 1) Fast path: exact same offset in base.
        let same_start = idx * bs;
        let same_end = same_start + chunk.len();
        if same_end <= base.len() && base[same_start..same_end] == *chunk {
            ops.push(OtaDeltaOp::Copy {
                target_offset,
                base_offset: target_offset,
                size_bytes: size_u32,
                crc32c: fmt_crc32c(chunk_crc),
            });
            copied_blocks = copied_blocks.saturating_add(1);
            continue;
        }

        // 2) Relocated block match: any content-identical base block (lowest offset).
        let digest = Digest::of_bytes(chunk);
        let lookup = (chunk.len(), chunk_crc, *digest.as_bytes());
        if let Some(&base_offset) = base_index.get(&lookup) {
            let b_start = base_offset as usize;
            let b_end = b_start + chunk.len();
            if b_end <= base.len() && base[b_start..b_end] == *chunk {
                ops.push(OtaDeltaOp::Copy {
                    target_offset,
                    base_offset,
                    size_bytes: size_u32,
                    crc32c: fmt_crc32c(chunk_crc),
                });
                copied_blocks = copied_blocks.saturating_add(1);
                continue;
            }
        }

        // 3) Changed block: append raw bytes to delta.bin.
        let payload_offset = payload.len() as u64;
        payload.extend_from_slice(chunk);
        ops.push(OtaDeltaOp::Write {
            target_offset,
            payload_offset,
            size_bytes: size_u32,
            crc32c: fmt_crc32c(chunk_crc),
            sha256: digest.hex(),
        });
        written_blocks = written_blocks.saturating_add(1);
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
            -((-diff * 1000 + i128::from(target_len) / 2) / i128::from(target_len))
        };
        scaled.clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32
    };

    let manifest = OtaDeltaManifest {
        format: OTA_DELTA_FORMAT.into(),
        version: OTA_DELTA_VERSION,
        block_size,
        base_size_bytes: base_len,
        base_sha256: Digest::of_bytes(base).hex(),
        base_crc32c: fmt_crc32c(crc32c(base)),
        target_size_bytes: target_len,
        target_sha256: Digest::of_bytes(target).hex(),
        target_crc32c: fmt_crc32c(crc32c(target)),
        payload_file: PAYLOAD_FILE.into(),
        payload_size_bytes: payload_len,
        payload_sha256: Digest::of_bytes(&payload).hex(),
        payload_crc32c: fmt_crc32c(crc32c(&payload)),
        total_blocks: ops.len() as u32,
        copied_blocks,
        written_blocks,
        savings_bytes,
        savings_pct_x10,
        ops,
    };
    Ok((manifest, payload))
}

/// Applies an [`OtaDeltaManifest`] and raw `delta.bin` payload to `base` and
/// verifies every block CRC-32C/SHA-256 and whole reconstructed target digest.
pub fn apply_ota_delta(
    base: &[u8],
    manifest: &OtaDeltaManifest,
    payload: &[u8],
) -> Result<Vec<u8>, String> {
    if manifest.format != OTA_DELTA_FORMAT || manifest.version != OTA_DELTA_VERSION {
        return Err(format!(
            "delta manifest has format `{}` version {}, expected `{OTA_DELTA_FORMAT}` version {OTA_DELTA_VERSION}",
            manifest.format, manifest.version
        ));
    }
    if !(MIN_DELTA_BLOCK_SIZE..=MAX_DELTA_BLOCK_SIZE).contains(&manifest.block_size) {
        return Err(format!("invalid `block_size` {}", manifest.block_size));
    }
    if manifest.payload_file != PAYLOAD_FILE {
        return Err(format!(
            "unexpected `payload_file` `{}` (expected `{PAYLOAD_FILE}`)",
            manifest.payload_file
        ));
    }
    if manifest.target_size_bytes == 0 {
        return Err("delta manifest declares empty target image".into());
    }

    if base.len() as u64 != manifest.base_size_bytes {
        return Err(format!(
            "base image size mismatch (expected {} B, got {} B)",
            manifest.base_size_bytes,
            base.len()
        ));
    }
    let got_base_sha = Digest::of_bytes(base).hex();
    if got_base_sha != manifest.base_sha256 {
        return Err(format!(
            "base image SHA-256 mismatch (expected {}, got {got_base_sha})",
            manifest.base_sha256
        ));
    }
    let got_base_crc = fmt_crc32c(crc32c(base));
    if got_base_crc != manifest.base_crc32c {
        return Err(format!(
            "base image CRC-32C mismatch (expected {}, got {got_base_crc})",
            manifest.base_crc32c
        ));
    }

    if payload.len() as u64 != manifest.payload_size_bytes {
        return Err(format!(
            "{PAYLOAD_FILE} size mismatch (expected {} B, got {} B)",
            manifest.payload_size_bytes,
            payload.len()
        ));
    }
    let got_pay_sha = Digest::of_bytes(payload).hex();
    if got_pay_sha != manifest.payload_sha256 {
        return Err(format!(
            "{PAYLOAD_FILE} SHA-256 mismatch (expected {}, got {got_pay_sha})",
            manifest.payload_sha256
        ));
    }
    let got_pay_crc = fmt_crc32c(crc32c(payload));
    if got_pay_crc != manifest.payload_crc32c {
        return Err(format!(
            "{PAYLOAD_FILE} CRC-32C mismatch (expected {}, got {got_pay_crc})",
            manifest.payload_crc32c
        ));
    }

    let target_len = usize::try_from(manifest.target_size_bytes)
        .map_err(|_| "target_size_bytes overflows usize".to_string())?;
    let mut reconstructed = Vec::with_capacity(target_len);
    let mut cursor = 0u64;
    let mut copied = 0u32;
    let mut written = 0u32;

    for (idx, op) in manifest.ops.iter().enumerate() {
        match op {
            OtaDeltaOp::Copy {
                target_offset,
                base_offset,
                size_bytes,
                crc32c: want_crc,
            } => {
                if *target_offset != cursor {
                    return Err(format!(
                        "ops[{idx}] copy target_offset={target_offset} is not contiguous (expected {cursor})"
                    ));
                }
                if *size_bytes == 0 || *size_bytes > manifest.block_size {
                    return Err(format!("ops[{idx}] copy invalid size_bytes={size_bytes}"));
                }
                let start = usize::try_from(*base_offset)
                    .map_err(|_| format!("ops[{idx}] base_offset overflow"))?;
                let end = start
                    .checked_add(*size_bytes as usize)
                    .ok_or_else(|| format!("ops[{idx}] base slice overflow"))?;
                if end > base.len() {
                    return Err(format!(
                        "ops[{idx}] copy base slice {start}..{end} out of bounds (base len {})",
                        base.len()
                    ));
                }
                let slice = &base[start..end];
                let got_crc = fmt_crc32c(crc32c(slice));
                if got_crc != *want_crc {
                    return Err(format!(
                        "ops[{idx}] copy CRC-32C mismatch (expected {want_crc}, got {got_crc})"
                    ));
                }
                reconstructed.extend_from_slice(slice);
                cursor = cursor.saturating_add(u64::from(*size_bytes));
                copied = copied.saturating_add(1);
            }
            OtaDeltaOp::Write {
                target_offset,
                payload_offset,
                size_bytes,
                crc32c: want_crc,
                sha256: want_sha,
            } => {
                if *target_offset != cursor {
                    return Err(format!(
                        "ops[{idx}] write target_offset={target_offset} is not contiguous (expected {cursor})"
                    ));
                }
                if *size_bytes == 0 || *size_bytes > manifest.block_size {
                    return Err(format!("ops[{idx}] write invalid size_bytes={size_bytes}"));
                }
                let start = usize::try_from(*payload_offset)
                    .map_err(|_| format!("ops[{idx}] payload_offset overflow"))?;
                let end = start
                    .checked_add(*size_bytes as usize)
                    .ok_or_else(|| format!("ops[{idx}] payload slice overflow"))?;
                if end > payload.len() {
                    return Err(format!(
                        "ops[{idx}] write payload slice {start}..{end} out of bounds (payload len {})",
                        payload.len()
                    ));
                }
                let slice = &payload[start..end];
                let got_crc = fmt_crc32c(crc32c(slice));
                if got_crc != *want_crc {
                    return Err(format!(
                        "ops[{idx}] write CRC-32C mismatch (expected {want_crc}, got {got_crc})"
                    ));
                }
                let got_sha = Digest::of_bytes(slice).hex();
                if got_sha != *want_sha {
                    return Err(format!(
                        "ops[{idx}] write SHA-256 mismatch (expected {want_sha}, got {got_sha})"
                    ));
                }
                reconstructed.extend_from_slice(slice);
                cursor = cursor.saturating_add(u64::from(*size_bytes));
                written = written.saturating_add(1);
            }
        }
    }

    if cursor != manifest.target_size_bytes {
        return Err(format!(
            "delta ops covered {cursor} B, expected target_size_bytes={}",
            manifest.target_size_bytes
        ));
    }
    if copied != manifest.copied_blocks || written != manifest.written_blocks {
        return Err(format!(
            "delta op counts mismatch (counted copy={copied}/write={written}, manifest declares {}/{})",
            manifest.copied_blocks, manifest.written_blocks
        ));
    }
    if manifest.ops.len() as u32 != manifest.total_blocks {
        return Err(format!(
            "delta total_blocks={} does not match ops.len()={}",
            manifest.total_blocks,
            manifest.ops.len()
        ));
    }

    let got_target_sha = Digest::of_bytes(&reconstructed).hex();
    if got_target_sha != manifest.target_sha256 {
        return Err(format!(
            "reconstructed target SHA-256 mismatch (expected {}, got {got_target_sha})",
            manifest.target_sha256
        ));
    }
    let got_target_crc = fmt_crc32c(crc32c(&reconstructed));
    if got_target_crc != manifest.target_crc32c {
        return Err(format!(
            "reconstructed target CRC-32C mismatch (expected {}, got {got_target_crc})",
            manifest.target_crc32c
        ));
    }

    Ok(reconstructed)
}

/// Fail-closed offline verifier for an `ota-delta/` directory on disk, applying
/// `delta.bin` + `delta-manifest.json` onto `base` and proving bit-for-bit
/// reconstruction against `manifest.target_sha256` (and optional `expected_target`).
pub fn apply_and_verify_ota_delta_dir(
    delta_dir: &Path,
    base: &[u8],
    expected_target: Option<&[u8]>,
) -> Result<OtaDeltaVerifyReport, String> {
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

    let allowed: BTreeSet<String> = [MANIFEST_FILE.to_string(), PAYLOAD_FILE.to_string()]
        .into_iter()
        .collect();
    if found != allowed {
        return Err(format!(
            "ota-delta tree must contain exactly `{MANIFEST_FILE}` and `{PAYLOAD_FILE}`, found {:?}",
            found
        ));
    }

    let man_bytes = std::fs::read(delta_dir.join(MANIFEST_FILE))
        .map_err(|e| format!("reading `{MANIFEST_FILE}`: {e}"))?;
    let manifest: OtaDeltaManifest = serde_json::from_slice(&man_bytes)
        .map_err(|e| format!("parsing `{MANIFEST_FILE}`: {e}"))?;
    let payload = std::fs::read(delta_dir.join(PAYLOAD_FILE))
        .map_err(|e| format!("reading `{PAYLOAD_FILE}`: {e}"))?;

    let reconstructed = apply_ota_delta(base, &manifest, &payload)?;
    let reconstructed_sha = Digest::of_bytes(&reconstructed).hex();

    let target_bytes_matched = if let Some(exp) = expected_target {
        if reconstructed != exp {
            return Err(format!(
                "reconstructed image ({} B, sha256={reconstructed_sha}) does not match expected target ({} B, sha256={})",
                reconstructed.len(),
                exp.len(),
                Digest::of_bytes(exp).hex()
            ));
        }
        true
    } else {
        false
    };

    Ok(OtaDeltaVerifyReport {
        format: OTA_DELTA_VERIFY_FORMAT.into(),
        version: OTA_DELTA_VERIFY_VERSION,
        verified: true,
        block_size: manifest.block_size,
        base_sha256: manifest.base_sha256,
        target_sha256: manifest.target_sha256,
        reconstructed_sha256: reconstructed_sha,
        payload_size_bytes: manifest.payload_size_bytes,
        target_size_bytes: manifest.target_size_bytes,
        total_blocks: manifest.total_blocks,
        copied_blocks: manifest.copied_blocks,
        written_blocks: manifest.written_blocks,
        savings_bytes: manifest.savings_bytes,
        savings_pct_x10: manifest.savings_pct_x10,
        target_bytes_matched,
    })
}

fn resolve_artifact_file(path: &Path) -> Result<std::path::PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if !path.is_dir() {
        return Err(format!(
            "artifact path `{}` is not a file or directory",
            path.display()
        ));
    }
    fn walk(dir: &Path, found: &mut Vec<std::path::PathBuf>) -> Result<(), String> {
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

/// Generates a deterministic 4 KiB (configurable) block-diff OTA patch `Tree`
/// (`delta.bin` + `delta-manifest.json`, schema `gaia.ota-delta` v1) plus
/// standalone `manifest` `Artifact`.
#[node(
    id = "gaia.firmware.ota-delta",
    inputs(store, base, target, block_size),
    outputs(delta, manifest)
)]
pub fn firmware_ota_delta(
    store: &str,
    base: Artifact,
    target: Artifact,
    block_size: u64,
    cx: &Ctx,
) -> Result<(Tree, Artifact), StepError> {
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
    let bs = resolve_block_size(block_size).map_err(fail)?;

    let key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("block_size", bs.to_string())
        .input("base", base_obj.digest)
        .input("target", target_obj.digest)
        .finish();

    let made = Step::new(&store, cx, MAKE_NAME, key).look_up_or_make(
        &[
            ("delta", Path::new(DELTA_DIR)),
            ("manifest", Path::new(MANIFEST_FILE)),
        ],
        |work| {
            let base_file = resolve_artifact_file(&store.path(&base_obj)).map_err(fail)?;
            let target_file = resolve_artifact_file(&store.path(&target_obj)).map_err(fail)?;
            let base_bytes =
                std::fs::read(&base_file).map_err(|e| fail(format!("reading base: {e}")))?;
            let target_bytes =
                std::fs::read(&target_file).map_err(|e| fail(format!("reading target: {e}")))?;
            let (manifest, payload) =
                build_ota_delta(&base_bytes, &target_bytes, bs).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;

            let root = work.dir().join(DELTA_DIR);
            mkdir_0755(&root).map_err(fail)?;
            write_file_0644(&root.join(PAYLOAD_FILE), &payload).map_err(fail)?;
            write_file_0644(&root.join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(MANIFEST_FILE), &json).map_err(fail)
        },
    )?;

    Ok((
        Tree {
            object: made.outputs["delta"].into(),
            entries: Vec::new(),
        },
        Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: made.outputs["manifest"].into(),
        },
    ))
}

/// Fail-closed offline apply-and-verify node proving `base + delta`
/// reconstructs `target` bit-for-bit identically, emitting
/// `ota-delta-verify.json` (`gaia.ota-delta-verify` v1).
#[node(
    id = "gaia.check.ota-delta",
    inputs(store, base, delta, expected_target),
    outputs(report)
)]
pub fn check_ota_delta(
    store: &str,
    base: Artifact,
    delta: Tree,
    expected_target: Option<&Artifact>,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let base_obj = base
        .object
        .object_ref()
        .ok_or_else(|| fail("`base` artifact is not in the store".into()))?;
    let delta_obj = delta
        .object
        .object_ref()
        .ok_or_else(|| fail("`delta` tree is not in the store".into()))?;
    let target_obj = match expected_target {
        Some(t) => Some(
            t.object
                .object_ref()
                .ok_or_else(|| fail("`expected_target` artifact is not in the store".into()))?,
        ),
        None => None,
    };

    let mut key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("base", base_obj.digest)
        .input("delta", delta_obj.digest);
    if let Some(o) = target_obj {
        key = key.input("expected_target", o.digest);
    }

    let made = Step::new(&store, cx, CHECK_NAME, key.finish()).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let base_file = resolve_artifact_file(&store.path(&base_obj)).map_err(fail)?;
            let base_bytes =
                std::fs::read(&base_file).map_err(|e| fail(format!("reading base: {e}")))?;
            let exp_bytes = match target_obj {
                Some(o) => {
                    let target_file = resolve_artifact_file(&store.path(&o)).map_err(fail)?;
                    Some(
                        std::fs::read(&target_file)
                            .map_err(|e| fail(format!("reading expected_target: {e}")))?,
                    )
                }
                None => None,
            };
            let report = apply_and_verify_ota_delta_dir(
                &store.path(&delta_obj),
                &base_bytes,
                exp_bytes.as_deref(),
            )
            .map_err(fail)?;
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

    #[test]
    fn builds_reproducible_4k_ota_delta_reconstructs_bit_exact_and_fails_closed_on_tamper() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        // 8 blocks of 4 KiB (32 KiB total): modify only block 2 and relocate block 5 -> block 6!
        let mut base = vec![0u8; 8 * 4096];
        for (blk, chunk) in base.chunks_mut(4096).enumerate() {
            for (i, b) in chunk.iter_mut().enumerate() {
                *b = ((blk * 37 + i * 13 + 5) & 0xFF) as u8;
            }
        }
        let mut target = base.clone();
        // Mutate block 2
        for b in &mut target[2 * 4096..3 * 4096] {
            *b ^= 0x5A;
        }
        // Swap block 5 and block 6 to exercise content-addressed relocated block copy!
        let blk5 = base[5 * 4096..6 * 4096].to_vec();
        let blk6 = base[6 * 4096..7 * 4096].to_vec();
        target[5 * 4096..6 * 4096].copy_from_slice(&blk6);
        target[6 * 4096..7 * 4096].copy_from_slice(&blk5);

        let base_path = work.path().join("base.bin");
        let target_path = work.path().join("target.bin");
        std::fs::write(&base_path, &base).expect("w base");
        std::fs::write(&target_path, &target).expect("w target");

        let run = |store: &Store, sp: &str| {
            let b_art = Artifact {
                kind: ArtifactKind::parse("bin"),
                object: store.put_file(&base_path).expect("put base").into(),
            };
            let t_art = Artifact {
                kind: ArtifactKind::parse("bin"),
                object: store.put_file(&target_path).expect("put target").into(),
            };
            let (delta_tree, man_art) =
                firmware_ota_delta(sp, b_art.clone(), t_art.clone(), 0, &Ctx::new())
                    .expect("build delta");
            let ver_art = check_ota_delta(sp, b_art, delta_tree.clone(), Some(&t_art), &Ctx::new())
                .expect("verify delta");
            (delta_tree, man_art, ver_art)
        };

        let (dt_a, man_a, ver_a) = run(&store_a, &sa);
        let (dt_b, man_b, ver_b) = run(&store_b, &sb);
        assert_eq!(dt_a.object, dt_b.object);
        assert_eq!(man_a.object, man_b.object);
        assert_eq!(ver_a.object, ver_b.object);

        let man: OtaDeltaManifest = serde_json::from_slice(
            &std::fs::read(man_a.object.path_in(&store_a).expect("man")).expect("read man"),
        )
        .expect("parse man");
        assert_eq!(man.format, OTA_DELTA_FORMAT);
        assert_eq!(man.version, OTA_DELTA_VERSION);
        assert_eq!(man.block_size, 4096);
        assert_eq!(man.total_blocks, 8);
        // 7 of 8 blocks copied (including swapped blocks 5 & 6!), only 1 block written -> 87.5% savings!
        assert_eq!(man.copied_blocks, 7);
        assert_eq!(man.written_blocks, 1);
        assert_eq!(man.payload_size_bytes, 4096);
        assert_eq!(man.savings_bytes, 7 * 4096);
        assert_eq!(man.savings_pct_x10, 875);

        let ver: OtaDeltaVerifyReport = serde_json::from_slice(
            &std::fs::read(ver_a.object.path_in(&store_a).expect("ver")).expect("read ver"),
        )
        .expect("parse ver");
        assert_eq!(ver.format, OTA_DELTA_VERIFY_FORMAT);
        assert_eq!(ver.version, OTA_DELTA_VERIFY_VERSION);
        assert!(ver.verified);
        assert!(ver.target_bytes_matched);
        assert_eq!(ver.reconstructed_sha256, man.target_sha256);

        let src_dir = dt_a.object.path_in(&store_a).expect("delta dir");

        // 1) Wrong base image fails closed.
        let mut bad_base = base.clone();
        bad_base[0] ^= 0x01;
        let err_base = apply_and_verify_ota_delta_dir(&src_dir, &bad_base, Some(&target))
            .expect_err("wrong base must fail");
        assert!(
            err_base.contains("base image SHA-256 mismatch"),
            "{err_base}"
        );

        // 2) Single-bit tamper in delta.bin fails closed.
        let tam_dir = work.path().join("tamper-delta");
        std::fs::create_dir_all(&tam_dir).expect("mkdir");
        gaia_store::copy_file(src_dir.join(MANIFEST_FILE), tam_dir.join(MANIFEST_FILE))
            .expect("cp man");
        let mut bad_pay = std::fs::read(src_dir.join(PAYLOAD_FILE)).expect("read pay");
        bad_pay[42] ^= 0x80;
        std::fs::write(tam_dir.join(PAYLOAD_FILE), bad_pay).expect("w bad pay");
        let err_pay = apply_and_verify_ota_delta_dir(&tam_dir, &base, Some(&target))
            .expect_err("tampered payload must fail");
        assert!(err_pay.contains("SHA-256 mismatch"), "{err_pay}");

        // 3) Symlink in ota-delta tree fails closed.
        let sym_dir = work.path().join("sym-delta");
        std::fs::create_dir_all(&sym_dir).expect("mkdir");
        gaia_store::copy_file(src_dir.join(MANIFEST_FILE), sym_dir.join(MANIFEST_FILE))
            .expect("cp man");
        std::os::unix::fs::symlink(src_dir.join(PAYLOAD_FILE), sym_dir.join(PAYLOAD_FILE))
            .expect("symlink");
        let err_sym =
            apply_and_verify_ota_delta_dir(&sym_dir, &base, None).expect_err("symlink must fail");
        assert!(err_sym.contains("symlink"), "{err_sym}");
    }
}
