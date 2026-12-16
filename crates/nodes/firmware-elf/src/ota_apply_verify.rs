//! `gaia.firmware.ota-apply-verify` & `gaia.check.ota-apply-verify`: pure-Rust,
//! zero-external-tool, zero-unsafe offline `GSPD` v1 delta patch applier and
//! round-trip verification gate (schemas `gaia.ota-apply-verify` v1 /
//! `gaia.ota-apply-verify-check` v1).
//!
//! Closes the factory OTA safety loop before any delta leaves Gaia: takes a
//! `base_image`, a `GSPD` v1 `delta_patch` (from `gaia.firmware.ota-sector-diff`),
//! an `expected_image`, and an optional `delta_manifest` (`ota-patch.json`),
//! parses and validates the `GSPD` v1 header, per-sector operations
//! (`CopyBase` / `EraseFF` / `WriteData`), per-sector CRC-32C, and whole-image
//! SHA-256, reconstructs the candidate image purely in memory in Rust (working
//! under `PATH=""`), and proves exact byte-for-byte + SHA-256 identity against
//! `expected_image`.
//!
//! Emits deterministic, host-path-free `ota-apply-verify.json` and
//! `ota-apply-verify.md`, reproducible byte-for-byte across fresh stores.
//! `gaia.check.ota-apply-verify` independently re-applies the patch and verifies
//! the receipt matches the recomputed round-trip result fail-closed.

use crate::ota::crc32c;
use crate::ota_sector_diff::{
    OTA_SECTOR_DIFF_FORMAT, OTA_SECTOR_DIFF_VERSION, OtaSectorDiffManifest, apply_ota_sector_patch,
};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const APPLY_NAME: &str = "gaia.firmware.ota-apply-verify";
const CHECK_NAME: &str = "gaia.check.ota-apply-verify";
const RECIPE_VERSION: u32 = 1;

const RECEIPT_FILE: &str = "ota-apply-verify.json";
const SUMMARY_FILE: &str = "ota-apply-verify.md";
const CHECK_FILE: &str = "ota-apply-verify-check.json";

/// Schema identifier of [`OtaApplyVerifyReceipt`].
pub const OTA_APPLY_VERIFY_FORMAT: &str = "gaia.ota-apply-verify";
/// Schema version of [`OtaApplyVerifyReceipt`].
pub const OTA_APPLY_VERIFY_VERSION: u32 = 1;

/// Schema identifier of [`OtaApplyVerifyCheckReport`].
pub const OTA_APPLY_VERIFY_CHECK_FORMAT: &str = "gaia.ota-apply-verify-check";
/// Schema version of [`OtaApplyVerifyCheckReport`].
pub const OTA_APPLY_VERIFY_CHECK_VERSION: u32 = 1;

/// Deterministic round-trip `GSPD` v1 apply-and-verify receipt
/// (`ota-apply-verify.json`, schema `gaia.ota-apply-verify` v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaApplyVerifyReceipt {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub byte_exact: bool,
    pub manifest_cross_checked: bool,
    pub sector_size: u32,
    pub total_sectors: u32,
    /// Sectors reconstructed via `CopyBase` (`Unchanged`).
    pub copied_sectors: u32,
    /// Sectors reconstructed via `EraseFF` (`Erased` all-`0xFF`).
    pub erased_sectors: u32,
    /// Sectors reconstructed via `WriteData` (`Modified` wire payload).
    pub written_sectors: u32,
    pub base_size_bytes: u64,
    pub patch_size_bytes: u64,
    pub reconstructed_size_bytes: u64,
    pub expected_size_bytes: u64,
    pub base_sha256: String,
    pub patch_sha256: String,
    pub patch_crc32c: String,
    pub reconstructed_sha256: String,
    pub expected_sha256: String,
    pub reconstructed_crc32c: String,
    pub expected_crc32c: String,
}

/// Deterministic fail-closed verification report emitted by
/// `gaia.check.ota-apply-verify` (`ota-apply-verify-check.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaApplyVerifyCheckReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub byte_exact: bool,
    pub manifest_cross_checked: bool,
    pub receipt_sha256: String,
    pub sector_size: u32,
    pub total_sectors: u32,
    pub copied_sectors: u32,
    pub erased_sectors: u32,
    pub written_sectors: u32,
    pub reconstructed_size_bytes: u64,
    pub reconstructed_sha256: String,
    pub expected_sha256: String,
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

fn reject_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if lower == "min"
                    || lower == "min_us"
                    || lower == "min_ms"
                    || lower.starts_with("min_")
                    || lower.ends_with("_min_us")
                    || lower.ends_with("_min_ms")
                {
                    let loc = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    return Err(format!("forbidden `min` key `{loc}` in receipt JSON"));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_forbidden_min_keys(v, &child)?;
            }
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                reject_forbidden_min_keys(item, &format!("{path}[{i}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Applies a `GSPD` v1 delta patch onto `base_bytes` purely in memory, checks
/// exact length, SHA-256, CRC-32C, and byte-for-byte identity against
/// `expected_bytes`, optionally cross-checks every field of `delta_manifest`,
/// and returns a deterministic [`OtaApplyVerifyReceipt`].
pub fn apply_and_verify_gspd_v1(
    base_bytes: &[u8],
    patch_bytes: &[u8],
    expected_bytes: &[u8],
    delta_manifest: Option<&OtaSectorDiffManifest>,
) -> Result<OtaApplyVerifyReceipt, String> {
    if expected_bytes.is_empty() {
        return Err("`expected_image` is empty".into());
    }

    let (reconstructed, decoded) = apply_ota_sector_patch(base_bytes, patch_bytes)?;

    let patch_sha256 = Digest::of_bytes(patch_bytes).hex();
    let patch_crc32c = fmt_crc32c(crc32c(patch_bytes));

    let reconstructed_sha256 = Digest::of_bytes(&reconstructed).hex();
    let expected_sha256 = Digest::of_bytes(expected_bytes).hex();
    let reconstructed_crc32c = fmt_crc32c(crc32c(&reconstructed));
    let expected_crc32c = fmt_crc32c(crc32c(expected_bytes));

    if reconstructed.len() != expected_bytes.len() {
        return Err(format!(
            "reconstructed image length ({} B) does not match expected_image length ({} B)",
            reconstructed.len(),
            expected_bytes.len()
        ));
    }
    if reconstructed_sha256 != expected_sha256 {
        return Err(format!(
            "reconstructed image SHA-256 ({reconstructed_sha256}) does not match expected_image SHA-256 ({expected_sha256})"
        ));
    }
    if reconstructed_crc32c != expected_crc32c {
        return Err(format!(
            "reconstructed image CRC-32C ({reconstructed_crc32c}) does not match expected_image CRC-32C ({expected_crc32c})"
        ));
    }
    if reconstructed.as_slice() != expected_bytes {
        return Err("reconstructed image bytes differ from expected_image".into());
    }

    let manifest_cross_checked = if let Some(man) = delta_manifest {
        if man.format != OTA_SECTOR_DIFF_FORMAT || man.version != OTA_SECTOR_DIFF_VERSION {
            return Err(format!(
                "delta_manifest has format `{}` version {}, expected `{OTA_SECTOR_DIFF_FORMAT}` version {OTA_SECTOR_DIFF_VERSION}",
                man.format, man.version
            ));
        }
        if man.sector_size != decoded.sector_size {
            return Err(format!(
                "delta_manifest sector_size ({}) != GSPD header ({})",
                man.sector_size, decoded.sector_size
            ));
        }
        if man.total_sectors != decoded.total_sectors
            || man.unchanged_sectors != decoded.unchanged_sectors
            || man.erased_sectors != decoded.erased_sectors
            || man.modified_sectors != decoded.modified_sectors
        {
            return Err(format!(
                "delta_manifest sector counts (total={}, unchanged={}, erased={}, modified={}) != GSPD decoded ({}, {}, {}, {})",
                man.total_sectors,
                man.unchanged_sectors,
                man.erased_sectors,
                man.modified_sectors,
                decoded.total_sectors,
                decoded.unchanged_sectors,
                decoded.erased_sectors,
                decoded.modified_sectors
            ));
        }
        if man.base_size_bytes != decoded.base_size_bytes
            || man.base_sha256 != decoded.base_sha256
            || man.base_crc32c != decoded.base_crc32c
        {
            return Err("delta_manifest base image digest/size does not match GSPD header".into());
        }
        if man.target_size_bytes != expected_bytes.len() as u64
            || man.target_sha256 != expected_sha256
            || man.target_crc32c != expected_crc32c
        {
            return Err("delta_manifest target digest/size does not match expected_image".into());
        }
        if man.patch_size_bytes != patch_bytes.len() as u64
            || man.patch_sha256 != patch_sha256
            || man.patch_crc32c != patch_crc32c
        {
            return Err("delta_manifest patch digest/size does not match delta_patch bytes".into());
        }
        if man.sectors != decoded.sectors {
            return Err("delta_manifest per-sector table does not match decoded GSPD patch".into());
        }
        true
    } else {
        false
    };

    Ok(OtaApplyVerifyReceipt {
        format: OTA_APPLY_VERIFY_FORMAT.into(),
        version: OTA_APPLY_VERIFY_VERSION,
        pass: true,
        verified: true,
        byte_exact: true,
        manifest_cross_checked,
        sector_size: decoded.sector_size,
        total_sectors: decoded.total_sectors,
        copied_sectors: decoded.unchanged_sectors,
        erased_sectors: decoded.erased_sectors,
        written_sectors: decoded.modified_sectors,
        base_size_bytes: decoded.base_size_bytes,
        patch_size_bytes: patch_bytes.len() as u64,
        reconstructed_size_bytes: reconstructed.len() as u64,
        expected_size_bytes: expected_bytes.len() as u64,
        base_sha256: decoded.base_sha256,
        patch_sha256,
        patch_crc32c,
        reconstructed_sha256,
        expected_sha256,
        reconstructed_crc32c,
        expected_crc32c,
    })
}

/// Renders a deterministic, host-path-free Markdown round-trip verification
/// summary (`ota-apply-verify.md`).
pub fn render_ota_apply_verify_markdown(receipt: &OtaApplyVerifyReceipt) -> String {
    let mut out = String::with_capacity(512);
    out.push_str("# OTA GSPD v1 Round-Trip Apply Verification (`gaia.ota-apply-verify` v1)\n\n");
    let _ = writeln!(
        out,
        "- **Status:** `{}` | **Byte-Exact:** `{}` | **Manifest Cross-Checked:** `{}`",
        if receipt.pass && receipt.verified {
            "PASS"
        } else {
            "FAIL"
        },
        receipt.byte_exact,
        receipt.manifest_cross_checked
    );
    let _ = writeln!(
        out,
        "- **Sectors ({} B each):** {} total (`CopyBase`: {}, `EraseFF`: {}, `WriteData`: {})",
        receipt.sector_size,
        receipt.total_sectors,
        receipt.copied_sectors,
        receipt.erased_sectors,
        receipt.written_sectors
    );
    let _ = writeln!(
        out,
        "- **Base Image:** {} B | SHA-256 `{}`",
        receipt.base_size_bytes, receipt.base_sha256
    );
    let _ = writeln!(
        out,
        "- **Delta Patch (`GSPD` v1):** {} B | SHA-256 `{}` | CRC-32C `{}`",
        receipt.patch_size_bytes, receipt.patch_sha256, receipt.patch_crc32c
    );
    let _ = writeln!(
        out,
        "- **Reconstructed Image:** {} B | SHA-256 `{}` | CRC-32C `{}`",
        receipt.reconstructed_size_bytes,
        receipt.reconstructed_sha256,
        receipt.reconstructed_crc32c
    );
    let _ = writeln!(
        out,
        "- **Expected Image:** {} B | SHA-256 `{}` | CRC-32C `{}`",
        receipt.expected_size_bytes, receipt.expected_sha256, receipt.expected_crc32c
    );
    out
}

/// Fail-closed verifier for a `gaia.ota-apply-verify` v1 JSON receipt against
/// the original `base_image`, `delta_patch`, `expected_image`, and optional
/// `delta_manifest` bytes.
pub fn verify_ota_apply_receipt_bytes(
    receipt_bytes: &[u8],
    base_bytes: &[u8],
    patch_bytes: &[u8],
    expected_bytes: &[u8],
    delta_manifest: Option<&OtaSectorDiffManifest>,
) -> Result<OtaApplyVerifyCheckReport, String> {
    let raw_val: Value = serde_json::from_slice(receipt_bytes)
        .map_err(|e| format!("parsing {RECEIPT_FILE}: {e}"))?;
    reject_forbidden_min_keys(&raw_val, "")?;

    let disk_receipt: OtaApplyVerifyReceipt = serde_json::from_value(raw_val)
        .map_err(|e| format!("decoding OtaApplyVerifyReceipt: {e}"))?;
    if disk_receipt.format != OTA_APPLY_VERIFY_FORMAT
        || disk_receipt.version != OTA_APPLY_VERIFY_VERSION
    {
        return Err(format!(
            "`{RECEIPT_FILE}` has format `{}` version {}, expected `{OTA_APPLY_VERIFY_FORMAT}` version {OTA_APPLY_VERIFY_VERSION}",
            disk_receipt.format, disk_receipt.version
        ));
    }
    if !disk_receipt.pass || !disk_receipt.verified || !disk_receipt.byte_exact {
        return Err(
            "ota-apply-verify receipt does not report pass=true, verified=true, byte_exact=true"
                .into(),
        );
    }

    let recomputed =
        apply_and_verify_gspd_v1(base_bytes, patch_bytes, expected_bytes, delta_manifest)?;
    if disk_receipt != recomputed {
        return Err(
            "ota-apply-verify receipt does not match independently recomputed GSPD v1 apply result"
                .into(),
        );
    }

    Ok(OtaApplyVerifyCheckReport {
        format: OTA_APPLY_VERIFY_CHECK_FORMAT.into(),
        version: OTA_APPLY_VERIFY_CHECK_VERSION,
        pass: true,
        verified: true,
        byte_exact: true,
        manifest_cross_checked: recomputed.manifest_cross_checked,
        receipt_sha256: Digest::of_bytes(receipt_bytes).hex(),
        sector_size: recomputed.sector_size,
        total_sectors: recomputed.total_sectors,
        copied_sectors: recomputed.copied_sectors,
        erased_sectors: recomputed.erased_sectors,
        written_sectors: recomputed.written_sectors,
        reconstructed_size_bytes: recomputed.reconstructed_size_bytes,
        reconstructed_sha256: recomputed.reconstructed_sha256,
        expected_sha256: recomputed.expected_sha256,
    })
}

/// Pure-Rust zero-external-tool offline `GSPD` v1 delta patch applier and
/// round-trip verification node emitting `ota-apply-verify.json` and
/// `ota-apply-verify.md`.
#[node(
    id = "gaia.firmware.ota-apply-verify",
    inputs(store, base_image, delta_patch, expected_image, delta_manifest),
    outputs(report, summary)
)]
pub fn firmware_ota_apply_verify(
    store: &str,
    base_image: Artifact,
    delta_patch: Artifact,
    expected_image: Artifact,
    delta_manifest: Option<&Artifact>,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(APPLY_NAME))?;
    let fail = |msg: String| StepError::body(APPLY_NAME, msg);

    let base_obj = base_image
        .object
        .object_ref()
        .ok_or_else(|| fail("`base_image` artifact is not in the store".into()))?;
    let patch_obj = delta_patch
        .object
        .object_ref()
        .ok_or_else(|| fail("`delta_patch` artifact is not in the store".into()))?;
    let exp_obj = expected_image
        .object
        .object_ref()
        .ok_or_else(|| fail("`expected_image` artifact is not in the store".into()))?;
    let man_obj = match delta_manifest {
        Some(a) => Some(
            a.object
                .object_ref()
                .ok_or_else(|| fail("`delta_manifest` artifact is not in the store".into()))?,
        ),
        None => None,
    };

    let mut key = KeyBuilder::new(APPLY_NAME, RECIPE_VERSION)
        .input("base_image", base_obj.digest)
        .input("delta_patch", patch_obj.digest)
        .input("expected_image", exp_obj.digest);
    if let Some(m) = man_obj {
        key = key.input("delta_manifest", m.digest);
    }

    let made = Step::new(&store, cx, APPLY_NAME, key.finish()).look_up_or_make(
        &[
            ("report", Path::new(RECEIPT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let base_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&base_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading base_image: {e}")))?;
            let patch_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&patch_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading delta_patch: {e}")))?;
            let exp_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&exp_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading expected_image: {e}")))?;
            let man_opt = match man_obj {
                Some(m) => {
                    let raw = std::fs::read(resolve_artifact_file(&store.path(&m)).map_err(fail)?)
                        .map_err(|e| fail(format!("reading delta_manifest: {e}")))?;
                    let parsed: OtaSectorDiffManifest = serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing delta_manifest: {e}")))?;
                    Some(parsed)
                }
                None => None,
            };

            let receipt =
                apply_and_verify_gspd_v1(&base_bytes, &patch_bytes, &exp_bytes, man_opt.as_ref())
                    .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&receipt)
                .map_err(|e| fail(format!("serializing {RECEIPT_FILE}: {e}")))?;
            let md = render_ota_apply_verify_markdown(&receipt);

            write_file_0644(&work.dir().join(RECEIPT_FILE), &json).map_err(fail)?;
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

/// Fail-closed gate node verifying a `gaia.firmware.ota-apply-verify` receipt
/// by independently re-applying `delta_patch` to `base_image` and confirming
/// exact byte-for-byte identity with `expected_image` and the receipt.
#[node(
    id = "gaia.check.ota-apply-verify",
    inputs(
        store,
        receipt,
        base_image,
        delta_patch,
        expected_image,
        delta_manifest
    ),
    outputs(report)
)]
pub fn check_ota_apply_verify(
    store: &str,
    receipt: Artifact,
    base_image: Artifact,
    delta_patch: Artifact,
    expected_image: Artifact,
    delta_manifest: Option<&Artifact>,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let rec_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;
    let base_obj = base_image
        .object
        .object_ref()
        .ok_or_else(|| fail("`base_image` artifact is not in the store".into()))?;
    let patch_obj = delta_patch
        .object
        .object_ref()
        .ok_or_else(|| fail("`delta_patch` artifact is not in the store".into()))?;
    let exp_obj = expected_image
        .object
        .object_ref()
        .ok_or_else(|| fail("`expected_image` artifact is not in the store".into()))?;
    let man_obj = match delta_manifest {
        Some(a) => Some(
            a.object
                .object_ref()
                .ok_or_else(|| fail("`delta_manifest` artifact is not in the store".into()))?,
        ),
        None => None,
    };

    let mut key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("receipt", rec_obj.digest)
        .input("base_image", base_obj.digest)
        .input("delta_patch", patch_obj.digest)
        .input("expected_image", exp_obj.digest);
    if let Some(m) = man_obj {
        key = key.input("delta_manifest", m.digest);
    }

    let made = Step::new(&store, cx, CHECK_NAME, key.finish()).look_up_or_make(
        &[("report", Path::new(CHECK_FILE))],
        |work| {
            let rec_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&rec_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading receipt: {e}")))?;
            let base_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&base_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading base_image: {e}")))?;
            let patch_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&patch_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading delta_patch: {e}")))?;
            let exp_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&exp_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading expected_image: {e}")))?;
            let man_opt = match man_obj {
                Some(m) => {
                    let raw = std::fs::read(resolve_artifact_file(&store.path(&m)).map_err(fail)?)
                        .map_err(|e| fail(format!("reading delta_manifest: {e}")))?;
                    let parsed: OtaSectorDiffManifest = serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing delta_manifest: {e}")))?;
                    Some(parsed)
                }
                None => None,
            };

            let check = verify_ota_apply_receipt_bytes(
                &rec_bytes,
                &base_bytes,
                &patch_bytes,
                &exp_bytes,
                man_opt.as_ref(),
            )
            .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&check)
                .map_err(|e| fail(format!("serializing {CHECK_FILE}: {e}")))?;
            write_file_0644(&work.dir().join(CHECK_FILE), &json).map_err(fail)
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
    use crate::ota_sector_diff::{
        DEFAULT_OTA_SECTOR_SIZE, OTA_SECTOR_PATCH_HEADER_LEN, build_ota_sector_diff,
    };

    fn sample_base_target() -> (Vec<u8>, Vec<u8>) {
        let mut base = vec![0x33u8; 8 * 4096];
        for s in 0..8 {
            base[s * 4096] = s as u8;
        }
        let mut target = base.clone();
        // 1 modified sector, 2 erased 0xFF sectors, 5 unchanged sectors.
        target[2 * 4096..3 * 4096].fill(0xAA);
        target[4 * 4096..5 * 4096].fill(0xFF);
        target[7 * 4096..8 * 4096].fill(0xFF);
        (base, target)
    }

    fn recompute_gspd_crcs(patch: &mut [u8]) {
        let payload_crc = crc32c(&patch[OTA_SECTOR_PATCH_HEADER_LEN..]);
        patch[120..124].copy_from_slice(&payload_crc.to_le_bytes());
        let hdr_crc = crc32c(&patch[0..124]);
        patch[124..128].copy_from_slice(&hdr_crc.to_le_bytes());
    }

    #[test]
    fn gspd_v1_round_trip_reproduces_across_stores_with_zero_min_keys() {
        let (base, target) = sample_base_target();
        let (patch, manifest, _) =
            build_ota_sector_diff(&base, &target, DEFAULT_OTA_SECTOR_SIZE).expect("diff");

        let work = tempfile::tempdir().expect("tempdir");
        let base_p = work.path().join("base.bin");
        let patch_p = work.path().join("ota-patch.bin");
        let target_p = work.path().join("target.bin");
        let man_p = work.path().join("ota-patch.json");
        std::fs::write(&base_p, &base).expect("w base");
        std::fs::write(&patch_p, &patch).expect("w patch");
        std::fs::write(&target_p, &target).expect("w target");
        std::fs::write(&man_p, serde_json::to_vec_pretty(&manifest).expect("man")).expect("w man");

        let sa_p = work.path().join("store-a");
        let sb_p = work.path().join("store-b");
        let store_a = Store::open(&sa_p).expect("store a");
        let store_b = Store::open(&sb_p).expect("store b");
        let sa = sa_p.display().to_string();
        let sb = sb_p.display().to_string();

        let run = |store: &Store, sp: &str| {
            let b_art = Artifact {
                kind: ArtifactKind::parse("bin"),
                object: store.put_file(&base_p).expect("put base").into(),
            };
            let p_art = Artifact {
                kind: ArtifactKind::parse("bin"),
                object: store.put_file(&patch_p).expect("put patch").into(),
            };
            let t_art = Artifact {
                kind: ArtifactKind::parse("bin"),
                object: store.put_file(&target_p).expect("put target").into(),
            };
            let m_art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&man_p).expect("put man").into(),
            };
            let (rec, md) = firmware_ota_apply_verify(
                sp,
                b_art.clone(),
                p_art.clone(),
                t_art.clone(),
                Some(&m_art),
                &Ctx::new(),
            )
            .expect("apply-verify");
            let chk = check_ota_apply_verify(
                sp,
                rec.clone(),
                b_art,
                p_art,
                t_art,
                Some(&m_art),
                &Ctx::new(),
            )
            .expect("check-apply-verify");
            (rec, md, chk)
        };

        let (ra, mda, ca) = run(&store_a, &sa);
        let (rb, mdb, cb) = run(&store_b, &sb);
        assert_eq!(ra.object, rb.object);
        assert_eq!(mda.object, mdb.object);
        assert_eq!(ca.object, cb.object);

        let rec_bytes = std::fs::read(ra.object.path_in(&store_a).expect("ra")).expect("read ra");
        let rec_text = String::from_utf8(rec_bytes.clone()).expect("utf8");
        assert!(!rec_text.to_ascii_lowercase().contains("\"min"));
        let rec: OtaApplyVerifyReceipt = serde_json::from_slice(&rec_bytes).expect("parse rec");
        assert!(rec.pass);
        assert!(rec.verified);
        assert!(rec.byte_exact);
        assert!(rec.manifest_cross_checked);
        assert_eq!(rec.total_sectors, 8);
        assert_eq!(rec.copied_sectors, 5);
        assert_eq!(rec.erased_sectors, 2);
        assert_eq!(rec.written_sectors, 1);
        assert_eq!(rec.reconstructed_sha256, rec.expected_sha256);

        // Also succeeds without optional delta_manifest.
        let rec_no_man = apply_and_verify_gspd_v1(&base, &patch, &target, None).expect("no man");
        assert!(rec_no_man.byte_exact);
        assert!(!rec_no_man.manifest_cross_checked);
    }

    #[test]
    fn fails_closed_on_all_gspd_tampering_and_corruption_modes() {
        let (base, target) = sample_base_target();
        let (patch, manifest, _) =
            build_ota_sector_diff(&base, &target, DEFAULT_OTA_SECTOR_SIZE).expect("diff");

        // 1. Truncated header (< 128 B).
        let err = apply_and_verify_gspd_v1(&base, &patch[..64], &target, Some(&manifest))
            .expect_err("truncated header must fail");
        assert!(err.contains("shorter than 128-byte"), "{err}");

        // 2. Corrupt GSPD magic.
        let mut bad_magic = patch.clone();
        bad_magic[0..4].copy_from_slice(b"BAD!");
        let err = apply_and_verify_gspd_v1(&base, &bad_magic, &target, Some(&manifest))
            .expect_err("bad magic must fail");
        assert!(err.contains("invalid magic"), "{err}");

        // 3. Corrupt header CRC-32C.
        let mut bad_hdr_crc = patch.clone();
        bad_hdr_crc[124] ^= 0x01;
        let err = apply_and_verify_gspd_v1(&base, &bad_hdr_crc, &target, Some(&manifest))
            .expect_err("bad header CRC must fail");
        assert!(err.contains("header CRC-32C mismatch"), "{err}");

        // 4. Corrupt payload CRC-32C.
        let mut bad_pay_crc = patch.clone();
        let last = bad_pay_crc.len() - 1;
        bad_pay_crc[last] ^= 0x80;
        let err = apply_and_verify_gspd_v1(&base, &bad_pay_crc, &target, Some(&manifest))
            .expect_err("bad payload CRC must fail");
        assert!(err.contains("payload CRC-32C mismatch"), "{err}");

        // 5. Bad per-sector CRC-32C (even with recomputed header + payload CRCs!).
        let mut bad_sec_crc = patch.clone();
        // Sector 0 descriptor starts at offset 128: [op(1), res(3), len(4), crc(4)]
        bad_sec_crc[OTA_SECTOR_PATCH_HEADER_LEN + 8] ^= 0xFF;
        recompute_gspd_crcs(&mut bad_sec_crc);
        let err = apply_and_verify_gspd_v1(&base, &bad_sec_crc, &target, None)
            .expect_err("bad per-sector CRC must fail");
        assert!(
            err.contains("sector 0 (`unchanged`) CRC-32C mismatch"),
            "{err}"
        );

        // 6a. Out-of-bounds sector count in header (with recomputed CRCs).
        let mut bad_total = patch.clone();
        bad_total[12..16].copy_from_slice(&99u32.to_le_bytes());
        recompute_gspd_crcs(&mut bad_total);
        let err = apply_and_verify_gspd_v1(&base, &bad_total, &target, None)
            .expect_err("out-of-bounds total_sectors must fail");
        assert!(err.contains("total_sectors=99 does not match"), "{err}");

        // 6b. Out-of-bounds CopyBase sector referencing past base.len()!
        let short_base = vec![0x33u8; 4096];
        let mut bigger_target = vec![0x33u8; 2 * 4096];
        bigger_target[4096..].fill(0xBB);
        let (mut oob_patch, _, _) =
            build_ota_sector_diff(&short_base, &bigger_target, DEFAULT_OTA_SECTOR_SIZE)
                .expect("diff bigger");
        // Sector 0 is Unchanged (12 B descriptor at 128..140); Sector 1 starts at 140
        // and is Modified (12 B descriptor + 4096 B data). Change sector 1 op to Unchanged (0)
        // and strip its 4096 B payload, then update counters + CRCs so we directly hit
        // the base bounds check!
        oob_patch[140] = 0; // OP_UNCHANGED
        oob_patch.truncate(140 + 12);
        oob_patch[104..108].copy_from_slice(&0u32.to_le_bytes()); // modified = 0
        oob_patch[108..112].copy_from_slice(&2u32.to_le_bytes()); // unchanged = 2
        recompute_gspd_crcs(&mut oob_patch);
        let err = apply_and_verify_gspd_v1(&short_base, &oob_patch, &bigger_target, None)
            .expect_err("out-of-bounds CopyBase sector must fail");
        assert!(err.contains("out of base bounds"), "{err}");

        // 7. SHA-256 mismatch vs expected_image (valid patch, 1-bit-flipped expected image).
        let mut wrong_expected = target.clone();
        wrong_expected[123] ^= 0x01;
        let err = apply_and_verify_gspd_v1(&base, &patch, &wrong_expected, None)
            .expect_err("SHA-256 mismatch vs expected_image must fail");
        assert!(
            err.contains("reconstructed image SHA-256")
                && err.contains("does not match expected_image SHA-256"),
            "{err}"
        );

        // 8. Tampered delta_manifest mismatch.
        let mut bad_man = manifest.clone();
        bad_man.modified_sectors += 1;
        let err = apply_and_verify_gspd_v1(&base, &patch, &target, Some(&bad_man))
            .expect_err("tampered delta_manifest must fail");
        assert!(err.contains("delta_manifest sector counts"), "{err}");

        // 9. Tampered receipt rejected by verify_ota_apply_receipt_bytes.
        let mut rec =
            apply_and_verify_gspd_v1(&base, &patch, &target, Some(&manifest)).expect("valid rec");
        rec.written_sectors += 1;
        let bad_rec_bytes = serde_json::to_vec(&rec).expect("ser");
        let err =
            verify_ota_apply_receipt_bytes(&bad_rec_bytes, &base, &patch, &target, Some(&manifest))
                .expect_err("tampered receipt must fail closed");
        assert!(
            err.contains("does not match independently recomputed"),
            "{err}"
        );
    }
}
