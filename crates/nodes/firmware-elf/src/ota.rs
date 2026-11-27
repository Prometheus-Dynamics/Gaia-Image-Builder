//! `gaia.firmware.ota-bundle` & `gaia.check.ota-bundle`: pure-Rust,
//! zero-unsafe deterministic OTA firmware bundle builder and fail-closed
//! offline verifier using Castagnoli CRC-32C (`0x82F63B78`) and SHA-256.
//!
//! Layout of the emitted `Tree`:
//! - `firmware.bin` (`0o644`, the verified packed firmware image)
//! - `ota-manifest.json` (`0o644`, `gaia.ota-bundle` v1 with whole-image
//!   SHA-256 + Castagnoli CRC-32C and per-chunk CRC-32C + SHA-256 array)
//!
//! Zero host paths, zero timestamps, fixed permissions (`0o644`/`0o755`),
//! cross-store byte-reproducible, and fail-closed on any single-bit tamper in
//! payload or manifest, extra/missing files, symlinks, or board/target
//! mismatch.

use crate::ofw1::{Ofw1HeaderInfo, detect_and_verify_ofw1};
use crate::verify::{EspAppDescriptor, verify_esp_bin};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::{Digest, file_digest};
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path};

const MAKE_NAME: &str = "gaia.firmware.ota-bundle";
const CHECK_NAME: &str = "gaia.check.ota-bundle";
const MAKE_RECIPE_VERSION: u32 = 1;
const CHECK_RECIPE_VERSION: u32 = 3;
const BUNDLE_DIR: &str = "ota-bundle";
const IMAGE_FILE: &str = "firmware.bin";
const MANIFEST_FILE: &str = "ota-manifest.json";
const VERIFY_FILE: &str = "ota-verify.json";

/// Default chunk size when `chunk_size == 0` (4 KiB flash erase sector).
pub const DEFAULT_OTA_CHUNK_SIZE: u32 = 4096;
const MIN_OTA_CHUNK_SIZE: u32 = 64;
const MAX_OTA_CHUNK_SIZE: u32 = 16 * 1024 * 1024;

/// Schema identifier of [`OtaManifest`].
pub const OTA_BUNDLE_FORMAT: &str = "gaia.ota-bundle";
/// Schema version of [`OtaManifest`].
pub const OTA_BUNDLE_VERSION: u32 = 1;

/// Schema identifier of [`OtaVerifyReport`].
pub const OTA_VERIFY_FORMAT: &str = "gaia.ota-bundle-verify";
/// Schema version of [`OtaVerifyReport`].
pub const OTA_VERIFY_VERSION: u32 = 1;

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

/// Computes the standard Castagnoli CRC-32C (RFC 3720 / iSCSI, reflected
/// polynomial `0x82F63B78`) over `bytes`.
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

/// One chunk integrity record inside [`OtaManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaChunkEntry {
    pub index: u32,
    pub offset: u64,
    pub size_bytes: u32,
    pub crc32c: String,
    pub sha256: String,
}

/// Deterministic OTA firmware bundle manifest (`ota-manifest.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaManifest {
    pub format: String,
    pub version: u32,
    pub board: String,
    pub target_triple: String,
    pub firmware_version: String,
    pub image_file: String,
    pub total_bytes: u64,
    pub sha256: String,
    pub crc32c: String,
    pub chunk_size: u32,
    pub chunk_count: u32,
    pub chunks: Vec<OtaChunkEntry>,
}

/// Deterministic offline OTA bundle verification report (`ota-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtaVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub board: String,
    pub target_triple: String,
    pub firmware_version: String,
    pub total_bytes: u64,
    pub sha256: String,
    pub crc32c: String,
    pub chunk_size: u32,
    pub chunk_count: u32,
    pub manifest_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esp_image_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esp_chip_id: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esp_hash_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esp_app_desc: Option<EspAppDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ofw1: Option<Ofw1HeaderInfo>,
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

fn normalize_chunk_size(chunk_size: u64) -> Result<u32, String> {
    if chunk_size == 0 {
        return Ok(DEFAULT_OTA_CHUNK_SIZE);
    }
    let cs = u32::try_from(chunk_size).map_err(|_| {
        format!("`chunk_size` ({chunk_size}) exceeds maximum allowed {MAX_OTA_CHUNK_SIZE} bytes")
    })?;
    if !(MIN_OTA_CHUNK_SIZE..=MAX_OTA_CHUNK_SIZE).contains(&cs) {
        return Err(format!(
            "`chunk_size` must be between {MIN_OTA_CHUNK_SIZE} and {MAX_OTA_CHUNK_SIZE} bytes (or 0 for default {DEFAULT_OTA_CHUNK_SIZE}), got {cs}"
        ));
    }
    Ok(cs)
}

/// Builds a deterministic [`OtaManifest`] from raw firmware bytes and metadata.
pub fn build_ota_manifest(
    image_bytes: &[u8],
    board: &str,
    target_triple: &str,
    firmware_version: &str,
    chunk_size: u32,
) -> Result<OtaManifest, String> {
    let board = board.trim();
    let target_triple = target_triple.trim();
    let firmware_version = firmware_version.trim();
    if board.is_empty() {
        return Err("`board` must be non-empty".into());
    }
    if target_triple.is_empty() {
        return Err("`target_triple` must be non-empty".into());
    }
    if firmware_version.is_empty() {
        return Err("`firmware_version` must be non-empty".into());
    }
    if image_bytes.is_empty() {
        return Err("firmware image is empty".into());
    }
    let cs = normalize_chunk_size(u64::from(chunk_size))?;
    let whole_sha = Digest::of_bytes(image_bytes).hex();
    let whole_crc = fmt_crc32c(crc32c(image_bytes));

    let mut chunks = Vec::with_capacity(image_bytes.len().div_ceil(cs as usize));
    for (idx, slice) in image_bytes.chunks(cs as usize).enumerate() {
        let index = u32::try_from(idx).map_err(|_| "chunk count overflows u32".to_string())?;
        let offset = u64::from(index) * u64::from(cs);
        let size_bytes =
            u32::try_from(slice.len()).map_err(|_| "chunk size overflows u32".to_string())?;
        chunks.push(OtaChunkEntry {
            index,
            offset,
            size_bytes,
            crc32c: fmt_crc32c(crc32c(slice)),
            sha256: Digest::of_bytes(slice).hex(),
        });
    }
    let chunk_count =
        u32::try_from(chunks.len()).map_err(|_| "chunk count overflows u32".to_string())?;

    Ok(OtaManifest {
        format: OTA_BUNDLE_FORMAT.into(),
        version: OTA_BUNDLE_VERSION,
        board: board.to_string(),
        target_triple: target_triple.to_string(),
        firmware_version: firmware_version.to_string(),
        image_file: IMAGE_FILE.into(),
        total_bytes: image_bytes.len() as u64,
        sha256: whole_sha,
        crc32c: whole_crc,
        chunk_size: cs,
        chunk_count,
        chunks,
    })
}

fn is_single_filename(name: &str) -> bool {
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(Component::Normal(_)))
        && comps.next().is_none()
        && !name.contains('/')
        && !name.contains('\\')
}

/// Fail-closed offline verifier for an OTA bundle directory containing
/// `firmware.bin` and `ota-manifest.json`.
pub fn verify_ota_bundle_dir(
    root: &Path,
    expected_board: Option<&str>,
    expected_target_triple: Option<&str>,
) -> Result<OtaVerifyReport, String> {
    if !root.is_dir() {
        return Err("OTA bundle root is not a directory".into());
    }

    let mut entries: Vec<_> = std::fs::read_dir(root)
        .map_err(|e| format!("reading OTA bundle directory: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating OTA bundle directory: {e}"))?;
    entries.sort_by_key(|e| e.file_name());

    let mut files = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "non-UTF-8 filename in OTA bundle".to_string())?;
        let meta =
            std::fs::symlink_metadata(entry.path()).map_err(|e| format!("stat `{name}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("symlink `{name}` is forbidden in OTA bundle"));
        }
        if !meta.is_file() {
            return Err(format!(
                "non-regular entry `{name}` is forbidden in OTA bundle"
            ));
        }
        files.push(name);
    }

    let manifest_path = root.join(MANIFEST_FILE);
    if !manifest_path.is_file() {
        return Err(format!("OTA bundle is missing `{MANIFEST_FILE}`"));
    }
    let manifest_bytes =
        std::fs::read(&manifest_path).map_err(|e| format!("reading `{MANIFEST_FILE}`: {e}"))?;
    let manifest_sha = file_digest(&manifest_path)
        .map_err(|e| format!("digesting `{MANIFEST_FILE}`: {e}"))?
        .hex();
    let manifest: OtaManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("parsing `{MANIFEST_FILE}`: {e}"))?;

    if manifest.format != OTA_BUNDLE_FORMAT || manifest.version != OTA_BUNDLE_VERSION {
        return Err(format!(
            "`{MANIFEST_FILE}` has format `{}` version {}, expected `{OTA_BUNDLE_FORMAT}` version {OTA_BUNDLE_VERSION}",
            manifest.format, manifest.version
        ));
    }
    if manifest.board.trim().is_empty()
        || manifest.target_triple.trim().is_empty()
        || manifest.firmware_version.trim().is_empty()
    {
        return Err(format!(
            "`{MANIFEST_FILE}` has empty board, target_triple, or firmware_version"
        ));
    }
    if !is_single_filename(&manifest.image_file) || manifest.image_file == MANIFEST_FILE {
        return Err(format!(
            "`{MANIFEST_FILE}` has invalid image_file `{}`",
            manifest.image_file
        ));
    }
    if let Some(want_board) = expected_board.map(str::trim).filter(|s| !s.is_empty())
        && manifest.board != want_board
    {
        return Err(format!(
            "OTA bundle board mismatch: expected `{want_board}`, got `{}`",
            manifest.board
        ));
    }
    if let Some(want_triple) = expected_target_triple
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && manifest.target_triple != want_triple
    {
        return Err(format!(
            "OTA bundle target_triple mismatch: expected `{want_triple}`, got `{}`",
            manifest.target_triple
        ));
    }

    // Fail-closed: directory must contain ONLY ota-manifest.json and manifest.image_file.
    let expected_files = [manifest.image_file.as_str(), MANIFEST_FILE];
    for f in &files {
        if !expected_files.contains(&f.as_str()) {
            return Err(format!(
                "unexpected file `{f}` in OTA bundle (expected only `{}` and `{MANIFEST_FILE}`)",
                manifest.image_file
            ));
        }
    }
    let image_path = root.join(&manifest.image_file);
    if !image_path.is_file() {
        return Err(format!(
            "OTA bundle is missing image file `{}`",
            manifest.image_file
        ));
    }

    let cs = normalize_chunk_size(u64::from(manifest.chunk_size))?;
    let image_bytes = std::fs::read(&image_path)
        .map_err(|e| format!("reading `{}`: {e}", manifest.image_file))?;
    if image_bytes.is_empty() {
        return Err(format!("OTA image `{}` is empty", manifest.image_file));
    }
    if image_bytes.len() as u64 != manifest.total_bytes {
        return Err(format!(
            "OTA image size mismatch: manifest declares {} bytes, got {} bytes",
            manifest.total_bytes,
            image_bytes.len()
        ));
    }

    let actual_sha = Digest::of_bytes(&image_bytes).hex();
    if actual_sha != manifest.sha256 {
        return Err(format!(
            "OTA whole-image SHA-256 mismatch (expected {}, got {actual_sha})",
            manifest.sha256
        ));
    }
    let actual_crc = fmt_crc32c(crc32c(&image_bytes));
    if actual_crc != manifest.crc32c {
        return Err(format!(
            "OTA whole-image CRC-32C mismatch (expected {}, got {actual_crc})",
            manifest.crc32c
        ));
    }

    let expected_chunks = image_bytes.len().div_ceil(cs as usize);
    if manifest.chunk_count as usize != expected_chunks || manifest.chunks.len() != expected_chunks
    {
        return Err(format!(
            "OTA chunk count mismatch: expected {expected_chunks}, manifest declares chunk_count={} with {} entries",
            manifest.chunk_count,
            manifest.chunks.len()
        ));
    }

    let mut covered = 0u64;
    for (idx, (entry, slice)) in manifest
        .chunks
        .iter()
        .zip(image_bytes.chunks(cs as usize))
        .enumerate()
    {
        let want_idx = idx as u32;
        let want_off = u64::from(want_idx) * u64::from(cs);
        let want_len = slice.len() as u32;
        if entry.index != want_idx || entry.offset != want_off || entry.size_bytes != want_len {
            return Err(format!(
                "OTA chunk[{idx}] metadata mismatch: expected index={want_idx} offset={want_off} size={want_len}, got index={} offset={} size={}",
                entry.index, entry.offset, entry.size_bytes
            ));
        }
        let chunk_crc = fmt_crc32c(crc32c(slice));
        if chunk_crc != entry.crc32c {
            return Err(format!(
                "OTA chunk[{idx}] CRC-32C mismatch (expected {}, got {chunk_crc})",
                entry.crc32c
            ));
        }
        let chunk_sha = Digest::of_bytes(slice).hex();
        if chunk_sha != entry.sha256 {
            return Err(format!(
                "OTA chunk[{idx}] SHA-256 mismatch (expected {}, got {chunk_sha})",
                entry.sha256
            ));
        }
        covered = covered.saturating_add(u64::from(want_len));
    }
    if covered != manifest.total_bytes {
        return Err(format!(
            "OTA chunks cover {covered} bytes, expected {}",
            manifest.total_bytes
        ));
    }

    // Automatically verify any stamped 40-byte `OFW1` anti-downgrade /
    // target-compatibility trailer or prepended header.
    let (ofw1, inner_bytes): (Option<Ofw1HeaderInfo>, &[u8]) =
        match detect_and_verify_ofw1(&image_bytes)
            .map_err(|e| format!("OTA OFW1 header verification failed: {e}"))?
        {
            Some((info, inner)) => (Some(info), inner),
            None => (None, image_bytes.as_slice()),
        };

    // Automatically verify Espressif standalone app (`0xE9` at offset 0) or
    // merged flash (`0xAA 0x50` partition table at `0x8000`) payloads so
    // corrupt headers, segment bounds, XOR checksums, appended SHA-256, or
    // malformed `esp_app_desc_t` fail closed at OTA verification time.
    let is_espressif = inner_bytes.first() == Some(&0xE9)
        || (inner_bytes.len() >= 0x8020 && inner_bytes[0x8000..0x8002] == [0xAA, 0x50]);
    let (esp_image_format, esp_chip_id, esp_hash_verified, esp_app_desc) = if is_espressif {
        let inner_sha = Digest::of_bytes(inner_bytes).hex();
        let esp = verify_esp_bin(inner_bytes, &inner_sha)
            .map_err(|e| format!("OTA Espressif image verification failed: {e}"))?;
        (
            Some(esp.image_format),
            esp.esp_chip_id,
            esp.esp_hash_verified,
            esp.esp_app_desc,
        )
    } else {
        (None, None, None, None)
    };

    Ok(OtaVerifyReport {
        format: OTA_VERIFY_FORMAT.into(),
        version: OTA_VERIFY_VERSION,
        verified: true,
        board: manifest.board,
        target_triple: manifest.target_triple,
        firmware_version: manifest.firmware_version,
        total_bytes: manifest.total_bytes,
        sha256: manifest.sha256,
        crc32c: manifest.crc32c,
        chunk_size: manifest.chunk_size,
        chunk_count: manifest.chunk_count,
        manifest_sha256: manifest_sha,
        esp_image_format,
        esp_chip_id,
        esp_hash_verified,
        esp_app_desc,
        ofw1,
    })
}

/// Packages a verified MCU firmware image `.bin` into a deterministic OTA
/// bundle `Tree` (`firmware.bin` + `ota-manifest.json` with whole-image and
/// per-chunk Castagnoli CRC-32C + SHA-256) plus standalone `manifest`
/// `Artifact`.
#[node(
    id = "gaia.firmware.ota-bundle",
    inputs(store, image, board, target_triple, firmware_version, chunk_size),
    outputs(bundle, manifest)
)]
pub fn firmware_ota_bundle(
    store: &str,
    image: Artifact,
    board: &str,
    target_triple: &str,
    firmware_version: &str,
    chunk_size: u64,
    cx: &Ctx,
) -> Result<(Tree, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);
    let img_obj = image
        .object
        .object_ref()
        .ok_or_else(|| fail("`image` artifact is not in the store".into()))?;
    let board = board.trim();
    let target_triple = target_triple.trim();
    let firmware_version = firmware_version.trim();
    if board.is_empty() || target_triple.is_empty() || firmware_version.is_empty() {
        return Err(fail(
            "`board`, `target_triple`, and `firmware_version` must all be non-empty".into(),
        ));
    }
    let cs = normalize_chunk_size(chunk_size).map_err(fail)?;

    let key = KeyBuilder::new(MAKE_NAME, MAKE_RECIPE_VERSION)
        .config("board", board)
        .config("target_triple", target_triple)
        .config("firmware_version", firmware_version)
        .config("chunk_size", cs.to_string())
        .input("image", img_obj.digest)
        .finish();

    let made = Step::new(&store, cx, MAKE_NAME, key).look_up_or_make(
        &[
            ("bundle", Path::new(BUNDLE_DIR)),
            ("manifest", Path::new(MANIFEST_FILE)),
        ],
        |work| {
            let bytes = std::fs::read(store.path(&img_obj))
                .map_err(|e| fail(format!("reading firmware image: {e}")))?;
            let manifest = build_ota_manifest(&bytes, board, target_triple, firmware_version, cs)
                .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing OTA manifest: {e}")))?;

            let root = work.dir().join(BUNDLE_DIR);
            mkdir_0755(&root).map_err(fail)?;
            write_file_0644(&root.join(IMAGE_FILE), &bytes).map_err(fail)?;
            write_file_0644(&root.join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(MANIFEST_FILE), &json).map_err(fail)
        },
    )?;

    Ok((
        Tree {
            object: made.outputs["bundle"].into(),
            entries: Vec::new(),
        },
        Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: made.outputs["manifest"].into(),
        },
    ))
}

/// Fail-closed offline verifier node for an OTA bundle `Tree`, checking
/// whole-image SHA-256 + Castagnoli CRC-32C, every chunk's CRC-32C + SHA-256,
/// zero extra/missing files or symlinks, and optional `expected_board` /
/// `expected_target_triple`, emitting `ota-verify.json`.
#[node(
    id = "gaia.check.ota-bundle",
    inputs(store, bundle, expected_board, expected_target_triple),
    outputs(report)
)]
pub fn check_ota_bundle(
    store: &str,
    bundle: Tree,
    expected_board: Option<&String>,
    expected_target_triple: Option<&String>,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let bun_obj = bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`bundle` tree is not in the store".into()))?;
    let exp_board = expected_board.map(|s| s.trim()).unwrap_or("");
    let exp_triple = expected_target_triple.map(|s| s.trim()).unwrap_or("");

    let key = KeyBuilder::new(CHECK_NAME, CHECK_RECIPE_VERSION)
        .config("expected_board", exp_board)
        .config("expected_target_triple", exp_triple)
        .input("bundle", bun_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let report = verify_ota_bundle_dir(
                &store.path(&bun_obj),
                (!exp_board.is_empty()).then_some(exp_board),
                (!exp_triple.is_empty()).then_some(exp_triple),
            )
            .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing OTA verify report: {e}")))?;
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
    use gaia_step::{logs_dir, step_records};

    #[test]
    fn crc32c_matches_rfc3720_vectors() {
        assert_eq!(crc32c(b""), 0x0000_0000);
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(&[0u8; 32]), 0x8A91_36AA);
        assert_eq!(crc32c(&[0xFFu8; 32]), 0x62A8_AB43);
        let seq: Vec<u8> = (0u8..32).collect();
        assert_eq!(crc32c(&seq), 0x46DD_794E);
    }

    #[test]
    fn builds_reproducible_ota_bundle_and_fails_closed_on_single_bit_tamper() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        // 10_000 bytes => 3 chunks with 4096 B chunk_size (4096 + 4096 + 1808).
        let payload: Vec<u8> = (0..10_000usize)
            .map(|i| ((i * 37 + 11) & 0xFF) as u8)
            .collect();
        let img_file = work.path().join("firmware.bin");
        std::fs::write(&img_file, &payload).expect("write img");

        let art_a = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store_a.put_file(&img_file).expect("put a").into(),
        };
        let art_b = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store_b.put_file(&img_file).expect("put b").into(),
        };

        let (bun_a1, man_a1) = firmware_ota_bundle(
            &sa,
            art_a.clone(),
            "mcu-alpha",
            "riscv32imac-unknown-none-elf",
            "1.4.2",
            4096,
            &Ctx::new(),
        )
        .expect("bundle a1");
        let (bun_a2, man_a2) = firmware_ota_bundle(
            &sa,
            art_a,
            "mcu-alpha",
            "riscv32imac-unknown-none-elf",
            "1.4.2",
            0, // default == 4096 -> hits exact same step key!
            &Ctx::new(),
        )
        .expect("bundle a2");
        assert_eq!(bun_a1.object, bun_a2.object);
        assert_eq!(man_a1.object, man_a2.object);

        let (bun_b, man_b) = firmware_ota_bundle(
            &sb,
            art_b,
            "mcu-alpha",
            "riscv32imac-unknown-none-elf",
            "1.4.2",
            4096,
            &Ctx::new(),
        )
        .expect("bundle b");
        assert_eq!(bun_a1.object, bun_b.object);
        assert_eq!(man_a1.object, man_b.object);

        let man: OtaManifest = serde_json::from_slice(
            &std::fs::read(man_a1.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(man.format, OTA_BUNDLE_FORMAT);
        assert_eq!(man.version, OTA_BUNDLE_VERSION);
        assert_eq!(man.total_bytes, 10_000);
        assert_eq!(man.chunk_size, 4096);
        assert_eq!(man.chunk_count, 3);
        assert_eq!(man.chunks[0].size_bytes, 4096);
        assert_eq!(man.chunks[1].offset, 4096);
        assert_eq!(man.chunks[2].offset, 8192);
        assert_eq!(man.chunks[2].size_bytes, 1808);

        let want_board = "mcu-alpha".to_string();
        let want_triple = "riscv32imac-unknown-none-elf".to_string();
        let ver_a = check_ota_bundle(
            &sa,
            bun_a1.clone(),
            Some(&want_board),
            Some(&want_triple),
            &Ctx::new(),
        )
        .expect("verify pass");
        let ver_parsed: OtaVerifyReport = serde_json::from_slice(
            &std::fs::read(ver_a.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("verify json");
        assert_eq!(ver_parsed.format, OTA_VERIFY_FORMAT);
        assert_eq!(ver_parsed.version, OTA_VERIFY_VERSION);
        assert!(ver_parsed.verified);
        assert_eq!(ver_parsed.chunk_count, 3);

        // Wrong expected board fails closed.
        let wrong_board = "mcu-beta".to_string();
        assert!(
            check_ota_bundle(&sa, bun_a1.clone(), Some(&wrong_board), None, &Ctx::new()).is_err()
        );

        let copy_bun = |dst: &Path| {
            let src = bun_a1.object.path_in(&store_a).expect("bun in store");
            std::fs::create_dir_all(dst).expect("mkdir");
            gaia_store::copy_file(src.join(IMAGE_FILE), dst.join(IMAGE_FILE)).expect("copy bin");
            gaia_store::copy_file(src.join(MANIFEST_FILE), dst.join(MANIFEST_FILE))
                .expect("copy man");
        };

        // 1) Single-bit flip in chunk 1 payload fails closed.
        let tamper_bin = work.path().join("tamper-bin");
        copy_bun(&tamper_bin);
        let mut raw = std::fs::read(tamper_bin.join(IMAGE_FILE)).expect("read");
        raw[5000] ^= 0x01;
        std::fs::write(tamper_bin.join(IMAGE_FILE), &raw).expect("write");
        let err_bin = verify_ota_bundle_dir(&tamper_bin, None, None).expect_err("tampered payload");
        assert!(err_bin.contains("SHA-256 mismatch"), "{err_bin}");

        // 2) Single-bit tamper in chunk[2] CRC inside ota-manifest.json fails closed even when whole-image hash matches!
        let tamper_man = work.path().join("tamper-man");
        copy_bun(&tamper_man);
        let mut bad_man: OtaManifest =
            serde_json::from_slice(&std::fs::read(tamper_man.join(MANIFEST_FILE)).expect("read"))
                .expect("json");
        bad_man.chunks[2].crc32c = "00000000".into();
        std::fs::write(
            tamper_man.join(MANIFEST_FILE),
            serde_json::to_vec_pretty(&bad_man).expect("json"),
        )
        .expect("write");
        let err_man =
            verify_ota_bundle_dir(&tamper_man, None, None).expect_err("tampered chunk crc");
        assert!(err_man.contains("chunk[2] CRC-32C mismatch"), "{err_man}");

        // 3) Extra unexpected file fails closed.
        let extra_dir = work.path().join("extra-file");
        copy_bun(&extra_dir);
        std::fs::write(extra_dir.join("extra.txt"), b"x").expect("write");
        let err_extra = verify_ota_bundle_dir(&extra_dir, None, None).expect_err("extra file");
        assert!(
            err_extra.contains("unexpected file `extra.txt`"),
            "{err_extra}"
        );

        let records = step_records(&logs_dir(&store_a));
        let make_hits: Vec<bool> = records
            .iter()
            .filter(|r| r.step == MAKE_NAME)
            .map(|r| r.made)
            .collect();
        assert_eq!(make_hits, [true, false]);
    }
}
