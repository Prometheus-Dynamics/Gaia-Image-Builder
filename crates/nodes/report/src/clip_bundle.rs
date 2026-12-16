//! `gaia.firmware.clip-bundle` & `gaia.check.clip-bundle`: pure-Rust,
//! zero-unsafe deterministic builder and fail-closed verifier for recorded
//! camera/vision sequence fixture bundles (`gaia.clip-bundle` v1).
//!
//! Layout of the emitted `Tree`:
//! - `frames.bin` (`0o644`, raw concatenated frame payloads — e.g. `R8`,
//!   `BAYER8`/`RGGB`/`BGGR`/`GRBG`/`GBRG`, `BTC4`/`BTC4X4`, `RGB565`, `RGB888`,
//!   `YUYV`/`UYVY`, etc.)
//! - `clip-manifest.json` (`0o644`, `gaia.clip-bundle` v1 recording `name`,
//!   `width`, `height`, `fourcc`, `frame_count`, `fps_x10`, `frame_bytes`,
//!   whole-clip SHA-256 + Castagnoli CRC-32C, and per-frame offset, size,
//!   SHA-256, and Castagnoli CRC-32C)
//!
//! Zero host paths, zero timestamps, fixed permissions (`0o644`/`0o755`),
//! cross-store byte-reproducible, and fail-closed on any single-bit tamper in
//! any frame or manifest field, geometry mismatch, extra/missing files, or
//! symlinks.

use crate::flash_manifest::crc32c;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::{Digest, file_digest};
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path};

const MAKE_NAME: &str = "gaia.firmware.clip-bundle";
const CHECK_NAME: &str = "gaia.check.clip-bundle";
const RECIPE_VERSION: u32 = 1;
const BUNDLE_DIR: &str = "clip-bundle";
const DATA_FILE: &str = "frames.bin";
const MANIFEST_FILE: &str = "clip-manifest.json";
const VERIFY_FILE: &str = "clip-verify.json";

/// Schema identifier of [`ClipManifest`].
pub const CLIP_BUNDLE_FORMAT: &str = "gaia.clip-bundle";
/// Schema version of [`ClipManifest`].
pub const CLIP_BUNDLE_VERSION: u32 = 1;

/// Schema identifier of [`ClipVerifyReport`].
pub const CLIP_VERIFY_FORMAT: &str = "gaia.clip-bundle-verify";
/// Schema version of [`ClipVerifyReport`].
pub const CLIP_VERIFY_VERSION: u32 = 1;

/// Per-frame integrity record inside [`ClipManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipFrameEntry {
    pub index: u32,
    pub offset: u64,
    pub size_bytes: u64,
    pub sha256: String,
    pub crc32c: String,
}

/// Deterministic recorded camera/vision sequence manifest (`clip-manifest.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipManifest {
    pub format: String,
    pub version: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub fourcc: String,
    pub frame_count: u32,
    pub fps_x10: u32,
    pub frame_bytes: u64,
    pub data_file: String,
    pub total_bytes: u64,
    pub sha256: String,
    pub crc32c: String,
    pub frames: Vec<ClipFrameEntry>,
}

/// Deterministic fail-closed clip verification report (`clip-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub fourcc: String,
    pub frame_count: u32,
    pub fps_x10: u32,
    pub frame_bytes: u64,
    pub total_bytes: u64,
    pub sha256: String,
    pub crc32c: String,
    pub manifest_sha256: String,
}

fn fmt_crc32c(val: u32) -> String {
    format!("{val:08x}")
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

fn is_single_filename(name: &str) -> bool {
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(Component::Normal(_)))
        && comps.next().is_none()
        && !name.contains('/')
        && !name.contains('\\')
}

/// Validates and canonicalizes a FourCC/pixel-format identifier (1..=8 ASCII
/// alphanumeric characters, uppercased).
pub fn normalize_fourcc(raw: &str) -> Result<String, String> {
    let norm = raw.trim().to_ascii_uppercase();
    if norm.is_empty() || norm.len() > 8 || !norm.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!(
            "invalid `fourcc` `{raw}` (expected 1..=8 ASCII alphanumeric characters, e.g. R8, BAYER8, RGGB, BTC4X4)"
        ));
    }
    Ok(norm)
}

/// Validates that `frame_bytes` is consistent with `(fourcc, width, height)` for
/// known raw & block-compressed pixel formats.
pub fn validate_frame_geometry(
    fourcc: &str,
    width: u32,
    height: u32,
    frame_bytes: u64,
) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err(format!("clip dimensions must be > 0, got {width}x{height}"));
    }
    if frame_bytes == 0 {
        return Err("`frame_bytes` must be > 0".into());
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| "clip pixel count overflows u64".to_string())?;
    match fourcc {
        "R8" | "Y8" | "GREY" | "GRAY8" | "BAYER8" | "RGGB" | "BGGR" | "GRBG" | "GBRG" => {
            if frame_bytes != pixels {
                return Err(format!(
                    "fourcc `{fourcc}` at {width}x{height} requires {pixels} bytes/frame, got {frame_bytes}"
                ));
            }
        }
        "RGB565" | "YUYV" | "UYVY" | "YUY2" | "R16" | "Y16" => {
            let need = pixels.saturating_mul(2);
            if frame_bytes != need {
                return Err(format!(
                    "fourcc `{fourcc}` at {width}x{height} requires {need} bytes/frame, got {frame_bytes}"
                ));
            }
        }
        "RGB888" | "BGR888" => {
            let need = pixels.saturating_mul(3);
            if frame_bytes != need {
                return Err(format!(
                    "fourcc `{fourcc}` at {width}x{height} requires {need} bytes/frame, got {frame_bytes}"
                ));
            }
        }
        "RGBA" | "BGRA" | "ARGB" | "ABGR" => {
            let need = pixels.saturating_mul(4);
            if frame_bytes != need {
                return Err(format!(
                    "fourcc `{fourcc}` at {width}x{height} requires {need} bytes/frame, got {frame_bytes}"
                ));
            }
        }
        "BTC4" | "BTC4X4" => {
            let bw = u64::from(width).div_ceil(4);
            let bh = u64::from(height).div_ceil(4);
            let blocks = bw.saturating_mul(bh);
            let b4 = blocks.saturating_mul(4);
            let b8 = blocks.saturating_mul(8);
            if frame_bytes != b4 && frame_bytes != b8 {
                return Err(format!(
                    "fourcc `{fourcc}` at {width}x{height} ({blocks} 4x4 blocks) requires {b4} (4 B/block) or {b8} (8 B/block) bytes/frame, got {frame_bytes}"
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Builds a deterministic [`ClipManifest`] from raw concatenated frame bytes.
pub fn build_clip_manifest(
    raw_frames: &[u8],
    name: &str,
    width: u32,
    height: u32,
    fourcc: &str,
    frame_count: u32,
    fps_x10: u32,
) -> Result<ClipManifest, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("`name` must be non-empty".into());
    }
    if frame_count == 0 {
        return Err("`frame_count` must be >= 1".into());
    }
    if fps_x10 == 0 {
        return Err("`fps_x10` must be > 0".into());
    }
    if raw_frames.is_empty() {
        return Err("clip frame data is empty".into());
    }
    let fourcc = normalize_fourcc(fourcc)?;
    let total_bytes = raw_frames.len() as u64;
    if !total_bytes.is_multiple_of(u64::from(frame_count)) {
        return Err(format!(
            "clip byte length ({total_bytes}) is not evenly divisible by frame_count ({frame_count})"
        ));
    }
    let frame_bytes = total_bytes / u64::from(frame_count);
    validate_frame_geometry(&fourcc, width, height, frame_bytes)?;

    let stride =
        usize::try_from(frame_bytes).map_err(|_| "frame_bytes exceeds usize".to_string())?;
    let mut frames = Vec::with_capacity(frame_count as usize);
    for (idx, slice) in raw_frames.chunks_exact(stride).enumerate() {
        let index = u32::try_from(idx).map_err(|_| "frame index overflows u32".to_string())?;
        let offset = u64::from(index) * frame_bytes;
        frames.push(ClipFrameEntry {
            index,
            offset,
            size_bytes: frame_bytes,
            sha256: Digest::of_bytes(slice).hex(),
            crc32c: fmt_crc32c(crc32c(slice)),
        });
    }

    Ok(ClipManifest {
        format: CLIP_BUNDLE_FORMAT.into(),
        version: CLIP_BUNDLE_VERSION,
        name: name.into(),
        width,
        height,
        fourcc,
        frame_count,
        fps_x10,
        frame_bytes,
        data_file: DATA_FILE.into(),
        total_bytes,
        sha256: Digest::of_bytes(raw_frames).hex(),
        crc32c: fmt_crc32c(crc32c(raw_frames)),
        frames,
    })
}

/// Fail-closed offline verifier for a clip bundle directory containing
/// `frames.bin` and `clip-manifest.json`.
pub fn verify_clip_bundle_dir(
    root: &Path,
    expected_name: Option<&str>,
    expected_fourcc: Option<&str>,
    expected_width: Option<u32>,
    expected_height: Option<u32>,
) -> Result<ClipVerifyReport, String> {
    if !root.is_dir() {
        return Err("clip bundle root is not a directory".into());
    }

    let mut entries: Vec<_> = std::fs::read_dir(root)
        .map_err(|e| format!("reading clip bundle directory: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating clip bundle directory: {e}"))?;
    entries.sort_by_key(|e| e.file_name());

    let mut files = Vec::with_capacity(entries.len());
    for entry in entries {
        let fname = entry
            .file_name()
            .into_string()
            .map_err(|_| "non-UTF-8 filename in clip bundle".to_string())?;
        let meta =
            std::fs::symlink_metadata(entry.path()).map_err(|e| format!("stat `{fname}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("symlink `{fname}` is forbidden in clip bundle"));
        }
        if !meta.is_file() {
            return Err(format!(
                "non-regular entry `{fname}` is forbidden in clip bundle"
            ));
        }
        files.push(fname);
    }

    let manifest_path = root.join(MANIFEST_FILE);
    if !manifest_path.is_file() {
        return Err(format!("clip bundle is missing `{MANIFEST_FILE}`"));
    }
    let manifest_bytes =
        std::fs::read(&manifest_path).map_err(|e| format!("reading `{MANIFEST_FILE}`: {e}"))?;
    let manifest_sha = file_digest(&manifest_path)
        .map_err(|e| format!("digesting `{MANIFEST_FILE}`: {e}"))?
        .hex();
    let manifest: ClipManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("parsing `{MANIFEST_FILE}`: {e}"))?;

    if manifest.format != CLIP_BUNDLE_FORMAT || manifest.version != CLIP_BUNDLE_VERSION {
        return Err(format!(
            "`{MANIFEST_FILE}` has format `{}` version {}, expected `{CLIP_BUNDLE_FORMAT}` version {CLIP_BUNDLE_VERSION}",
            manifest.format, manifest.version
        ));
    }
    if manifest.name.trim().is_empty() || manifest.frame_count == 0 || manifest.fps_x10 == 0 {
        return Err(format!(
            "`{MANIFEST_FILE}` has empty name, frame_count=0, or fps_x10=0"
        ));
    }
    let canon_fourcc = normalize_fourcc(&manifest.fourcc)?;
    if canon_fourcc != manifest.fourcc {
        return Err(format!(
            "`{MANIFEST_FILE}` fourcc `{}` is not canonical (expected `{canon_fourcc}`)",
            manifest.fourcc
        ));
    }
    validate_frame_geometry(
        &manifest.fourcc,
        manifest.width,
        manifest.height,
        manifest.frame_bytes,
    )?;
    if !is_single_filename(&manifest.data_file) || manifest.data_file == MANIFEST_FILE {
        return Err(format!(
            "`{MANIFEST_FILE}` has invalid data_file `{}`",
            manifest.data_file
        ));
    }

    if let Some(want_name) = expected_name.map(str::trim).filter(|s| !s.is_empty())
        && manifest.name != want_name
    {
        return Err(format!(
            "clip bundle name mismatch: expected `{want_name}`, got `{}`",
            manifest.name
        ));
    }
    if let Some(want_fc) = expected_fourcc.map(str::trim).filter(|s| !s.is_empty()) {
        let want_norm = normalize_fourcc(want_fc)?;
        if manifest.fourcc != want_norm {
            return Err(format!(
                "clip bundle fourcc mismatch: expected `{want_norm}`, got `{}`",
                manifest.fourcc
            ));
        }
    }
    if let Some(want_w) = expected_width
        && manifest.width != want_w
    {
        return Err(format!(
            "clip bundle width mismatch: expected {want_w}, got {}",
            manifest.width
        ));
    }
    if let Some(want_h) = expected_height
        && manifest.height != want_h
    {
        return Err(format!(
            "clip bundle height mismatch: expected {want_h}, got {}",
            manifest.height
        ));
    }

    let expected_files = [manifest.data_file.as_str(), MANIFEST_FILE];
    for f in &files {
        if !expected_files.contains(&f.as_str()) {
            return Err(format!(
                "unexpected file `{f}` in clip bundle (expected only `{}` and `{MANIFEST_FILE}`)",
                manifest.data_file
            ));
        }
    }
    let data_path = root.join(&manifest.data_file);
    if !data_path.is_file() {
        return Err(format!(
            "clip bundle is missing data file `{}`",
            manifest.data_file
        ));
    }

    let data =
        std::fs::read(&data_path).map_err(|e| format!("reading `{}`: {e}", manifest.data_file))?;
    if data.len() as u64 != manifest.total_bytes {
        return Err(format!(
            "clip total_bytes mismatch: manifest declares {} bytes, got {} bytes",
            manifest.total_bytes,
            data.len()
        ));
    }
    let expected_total = u64::from(manifest.frame_count)
        .checked_mul(manifest.frame_bytes)
        .ok_or_else(|| "clip total_bytes overflow".to_string())?;
    if manifest.total_bytes != expected_total {
        return Err(format!(
            "clip total_bytes ({}) != frame_count ({}) * frame_bytes ({})",
            manifest.total_bytes, manifest.frame_count, manifest.frame_bytes
        ));
    }

    let actual_sha = Digest::of_bytes(&data).hex();
    if actual_sha != manifest.sha256 {
        return Err(format!(
            "clip whole-file SHA-256 mismatch (expected {}, got {actual_sha})",
            manifest.sha256
        ));
    }
    let actual_crc = fmt_crc32c(crc32c(&data));
    if actual_crc != manifest.crc32c {
        return Err(format!(
            "clip whole-file CRC-32C mismatch (expected {}, got {actual_crc})",
            manifest.crc32c
        ));
    }

    if manifest.frames.len() != manifest.frame_count as usize {
        return Err(format!(
            "clip frame entry count mismatch: frame_count={}, entries={}",
            manifest.frame_count,
            manifest.frames.len()
        ));
    }

    let stride = usize::try_from(manifest.frame_bytes)
        .map_err(|_| "frame_bytes exceeds usize".to_string())?;
    for (idx, (entry, slice)) in manifest
        .frames
        .iter()
        .zip(data.chunks_exact(stride))
        .enumerate()
    {
        let want_idx = idx as u32;
        let want_off = u64::from(want_idx) * manifest.frame_bytes;
        if entry.index != want_idx
            || entry.offset != want_off
            || entry.size_bytes != manifest.frame_bytes
        {
            return Err(format!(
                "clip frame[{idx}] metadata mismatch: expected index={want_idx} offset={want_off} size={}, got index={} offset={} size={}",
                manifest.frame_bytes, entry.index, entry.offset, entry.size_bytes
            ));
        }
        let fcrc = fmt_crc32c(crc32c(slice));
        if fcrc != entry.crc32c {
            return Err(format!(
                "clip frame[{idx}] CRC-32C mismatch (expected {}, got {fcrc})",
                entry.crc32c
            ));
        }
        let fsha = Digest::of_bytes(slice).hex();
        if fsha != entry.sha256 {
            return Err(format!(
                "clip frame[{idx}] SHA-256 mismatch (expected {}, got {fsha})",
                entry.sha256
            ));
        }
    }

    Ok(ClipVerifyReport {
        format: CLIP_VERIFY_FORMAT.into(),
        version: CLIP_VERIFY_VERSION,
        verified: true,
        name: manifest.name,
        width: manifest.width,
        height: manifest.height,
        fourcc: manifest.fourcc,
        frame_count: manifest.frame_count,
        fps_x10: manifest.fps_x10,
        frame_bytes: manifest.frame_bytes,
        total_bytes: manifest.total_bytes,
        sha256: manifest.sha256,
        crc32c: manifest.crc32c,
        manifest_sha256: manifest_sha,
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

/// Packages raw recorded camera/vision frames into a deterministic,
/// tamper-checked fixture bundle `Tree` (`frames.bin` + `clip-manifest.json`,
/// `gaia.clip-bundle` v1) plus standalone `manifest` `Artifact`.
#[node(
    id = "gaia.firmware.clip-bundle",
    inputs(store, frames, name, width, height, fourcc, frame_count, fps_x10),
    outputs(bundle, manifest)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_clip_bundle(
    store: &str,
    frames: Artifact,
    name: &str,
    width: u64,
    height: u64,
    fourcc: &str,
    frame_count: u64,
    fps_x10: u64,
    cx: &Ctx,
) -> Result<(Tree, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);
    let data_obj = frames
        .object
        .object_ref()
        .ok_or_else(|| fail("`frames` artifact is not in the store".into()))?;
    let name_trim = name.trim();
    if name_trim.is_empty() {
        return Err(fail("`name` must be non-empty".into()));
    }
    let w = u32::try_from(width).map_err(|_| fail(format!("`width` ({width}) exceeds u32")))?;
    let h = u32::try_from(height).map_err(|_| fail(format!("`height` ({height}) exceeds u32")))?;
    let fc_norm = normalize_fourcc(fourcc).map_err(fail)?;
    let n_frames = u32::try_from(frame_count)
        .map_err(|_| fail(format!("`frame_count` ({frame_count}) exceeds u32")))?;
    let fps =
        u32::try_from(fps_x10).map_err(|_| fail(format!("`fps_x10` ({fps_x10}) exceeds u32")))?;

    let key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("name", name_trim)
        .config("width", w.to_string())
        .config("height", h.to_string())
        .config("fourcc", &fc_norm)
        .config("frame_count", n_frames.to_string())
        .config("fps_x10", fps.to_string())
        .input("frames", data_obj.digest)
        .finish();

    let made = Step::new(&store, cx, MAKE_NAME, key).look_up_or_make(
        &[
            ("bundle", Path::new(BUNDLE_DIR)),
            ("manifest", Path::new(MANIFEST_FILE)),
        ],
        |work| {
            let data_path = resolve_artifact_file(&store.path(&data_obj)).map_err(fail)?;
            let raw = std::fs::read(&data_path)
                .map_err(|e| fail(format!("reading frames artifact: {e}")))?;
            let manifest = build_clip_manifest(&raw, name_trim, w, h, &fc_norm, n_frames, fps)
                .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;

            let root = work.dir().join(BUNDLE_DIR);
            mkdir_0755(&root).map_err(fail)?;
            write_file_0644(&root.join(DATA_FILE), &raw).map_err(fail)?;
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

/// Fail-closed offline verifier node for a recorded camera/vision fixture
/// bundle `Tree`, checking whole-clip and per-frame SHA-256 + Castagnoli
/// CRC-32C, geometry, zero extra/missing files or symlinks, and optional
/// expected name/fourcc/width/height, emitting `clip-verify.json`.
#[node(
    id = "gaia.check.clip-bundle",
    inputs(
        store,
        bundle,
        expected_name,
        expected_fourcc,
        expected_width,
        expected_height
    ),
    outputs(report)
)]
pub fn check_clip_bundle(
    store: &str,
    bundle: Tree,
    expected_name: Option<&String>,
    expected_fourcc: Option<&String>,
    expected_width: u64,
    expected_height: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let bun_obj = bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`bundle` tree is not in the store".into()))?;
    let exp_name = expected_name.map(|s| s.trim()).unwrap_or("");
    let exp_fc = expected_fourcc.map(|s| s.trim()).unwrap_or("");
    let exp_w = if expected_width == 0 {
        None
    } else {
        Some(
            u32::try_from(expected_width)
                .map_err(|_| fail(format!("`expected_width` ({expected_width}) exceeds u32")))?,
        )
    };
    let exp_h = if expected_height == 0 {
        None
    } else {
        Some(
            u32::try_from(expected_height)
                .map_err(|_| fail(format!("`expected_height` ({expected_height}) exceeds u32")))?,
        )
    };

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config("expected_name", exp_name)
        .config("expected_fourcc", exp_fc)
        .config("expected_width", expected_width.to_string())
        .config("expected_height", expected_height.to_string())
        .input("bundle", bun_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let report = verify_clip_bundle_dir(
                &store.path(&bun_obj),
                (!exp_name.is_empty()).then_some(exp_name),
                (!exp_fc.is_empty()).then_some(exp_fc),
                exp_w,
                exp_h,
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
    use gaia_step::{logs_dir, step_records};

    #[test]
    fn builds_reproducible_r8_and_btc4x4_clip_bundles_and_fails_closed_on_tamper() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        // 1) 3 frames of 32x16 R8 (512 B/frame = 1536 B total) at 30.0 fps.
        let r8_raw: Vec<u8> = (0..1536usize)
            .map(|i| ((i * 29 + 7) & 0xFF) as u8)
            .collect();
        let r8_file = work.path().join("r8.bin");
        std::fs::write(&r8_file, &r8_raw).expect("write r8");
        let art_a = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store_a.put_file(&r8_file).expect("put a").into(),
        };
        let art_b = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store_b.put_file(&r8_file).expect("put b").into(),
        };

        let (bun_a1, man_a1) = firmware_clip_bundle(
            &sa,
            art_a.clone(),
            "corridor-r8",
            32,
            16,
            "r8",
            3,
            300,
            &Ctx::new(),
        )
        .expect("bundle a1");
        let (bun_a2, man_a2) = firmware_clip_bundle(
            &sa,
            art_a,
            "corridor-r8",
            32,
            16,
            "R8", // normalized -> cache hit!
            3,
            300,
            &Ctx::new(),
        )
        .expect("bundle a2");
        assert_eq!(bun_a1.object, bun_a2.object);
        assert_eq!(man_a1.object, man_a2.object);

        let (bun_b, man_b) =
            firmware_clip_bundle(&sb, art_b, "corridor-r8", 32, 16, "R8", 3, 300, &Ctx::new())
                .expect("bundle b");
        assert_eq!(bun_a1.object, bun_b.object);
        assert_eq!(man_a1.object, man_b.object);

        let want_name = "corridor-r8".to_string();
        let want_fc = "R8".to_string();
        let ver = check_clip_bundle(
            &sa,
            bun_a1.clone(),
            Some(&want_name),
            Some(&want_fc),
            32,
            16,
            &Ctx::new(),
        )
        .expect("verify r8");
        let rep: ClipVerifyReport = serde_json::from_slice(
            &std::fs::read(ver.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(rep.format, CLIP_VERIFY_FORMAT);
        assert_eq!(rep.version, CLIP_VERIFY_VERSION);
        assert!(rep.verified);
        assert_eq!(rep.frame_count, 3);
        assert_eq!(rep.frame_bytes, 512);
        assert_eq!(rep.fps_x10, 300);

        // 2) BTC4X4 32x16 (8x4 = 32 blocks * 4 B = 128 B/frame, 2 frames = 256 B).
        let btc_raw = vec![0xA5u8; 256];
        let btc_file = work.path().join("btc.bin");
        std::fs::write(&btc_file, &btc_raw).expect("write btc");
        let btc_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store_a.put_file(&btc_file).expect("put btc").into(),
        };
        let (btc_bun, _) = firmware_clip_bundle(
            &sa,
            btc_art,
            "tags-btc",
            32,
            16,
            "btc4x4",
            2,
            600,
            &Ctx::new(),
        )
        .expect("btc bundle");
        let want_btc = "BTC4X4".to_string();
        check_clip_bundle(&sa, btc_bun, None, Some(&want_btc), 32, 16, &Ctx::new())
            .expect("verify btc");

        // 3) Single-bit tamper in frame[1] fails closed!
        let copy_bun = |dst: &Path| {
            let src = bun_a1.object.path_in(&store_a).expect("src");
            std::fs::create_dir_all(dst).expect("mkdir");
            gaia_store::copy_file(src.join(DATA_FILE), dst.join(DATA_FILE)).expect("copy bin");
            gaia_store::copy_file(src.join(MANIFEST_FILE), dst.join(MANIFEST_FILE))
                .expect("copy man");
        };
        let tamper_dir = work.path().join("tamper-frame");
        copy_bun(&tamper_dir);
        let mut raw = std::fs::read(tamper_dir.join(DATA_FILE)).expect("read");
        raw[600] ^= 0x01;
        std::fs::write(tamper_dir.join(DATA_FILE), raw).expect("write");
        let err_f = verify_clip_bundle_dir(&tamper_dir, None, None, None, None)
            .expect_err("tampered frame must fail");
        assert!(err_f.contains("SHA-256 mismatch"), "{err_f}");

        // 4) Tampering frame[2] CRC inside clip-manifest.json fails closed!
        let tamper_man = work.path().join("tamper-man");
        copy_bun(&tamper_man);
        let mut bad_man: ClipManifest =
            serde_json::from_slice(&std::fs::read(tamper_man.join(MANIFEST_FILE)).expect("read"))
                .expect("json");
        bad_man.frames[2].crc32c = "00000000".into();
        std::fs::write(
            tamper_man.join(MANIFEST_FILE),
            serde_json::to_vec_pretty(&bad_man).expect("json"),
        )
        .expect("write");
        let err_m = verify_clip_bundle_dir(&tamper_man, None, None, None, None)
            .expect_err("bad frame crc must fail");
        assert!(err_m.contains("frame[2] CRC-32C mismatch"), "{err_m}");

        // 5) Unexpected extra file fails closed!
        let extra_dir = work.path().join("extra");
        copy_bun(&extra_dir);
        std::fs::write(extra_dir.join("junk.txt"), b"x").expect("write");
        let err_x = verify_clip_bundle_dir(&extra_dir, None, None, None, None)
            .expect_err("extra file must fail");
        assert!(err_x.contains("unexpected file `junk.txt`"), "{err_x}");

        let records = step_records(&logs_dir(&store_a));
        let make_hits: Vec<bool> = records
            .iter()
            .filter(|r| r.step == MAKE_NAME)
            .take(2)
            .map(|r| r.made)
            .collect();
        assert_eq!(make_hits, [true, false]);
    }
}
