//! `gaia.firmware.calibration-bundle` & `gaia.check.calibration-bundle`:
//! pure-Rust, zero-unsafe camera intrinsics & distortion fixture bundler and
//! fail-closed offline verifier (schema `gaia.calibration-bundle` v1 /
//! `gaia.calibration-bundle-verify` v1).
//!
//! Compiles a declarative JSON calibration specification (`fx`, `fy`, `cx`,
//! `cy`, Brown-Conrady `k1`..`k3`, `p1`..`p2`, `width`, `height`,
//! `tag_size_mm`, optional `reprojection_error_px`) into a deterministic `Tree`
//! (`calibration-bundle/`):
//! - `calibration.bin` (`0o644`, exact 64-byte little-endian fixed-point
//!   `GCAL` v1 binary with Castagnoli CRC-32C footer, ready for an AT24C
//!   EEPROM page or flash calibration partition)
//! - `calibration.json` (`0o644`, canonical `gaia.calibration-bundle` v1
//!   manifest with exact fixed-point integers, SHA-256, and CRC-32C)
//! - `calibration_const.rs` (`0o644`, zero-alloc `no_std` Rust const module)
//!
//! Zero host paths, zero timestamps, fixed permissions (`0o644`/`0o755`),
//! cross-store byte-reproducible, and fail-closed on any NaN/Inf/out-of-range
//! parameter, single-bit tamper in binary/JSON/const Rust, extra file, or
//! symlink.

use crate::flash_manifest::crc32c;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const MAKE_NAME: &str = "gaia.firmware.calibration-bundle";
const CHECK_NAME: &str = "gaia.check.calibration-bundle";
const RECIPE_VERSION: u32 = 1;
const BUNDLE_DIR: &str = "calibration-bundle";
const BIN_FILE: &str = "calibration.bin";
const MANIFEST_FILE: &str = "calibration.json";
const CONST_RS_FILE: &str = "calibration_const.rs";
const VERIFY_FILE: &str = "calibration-verify.json";

/// Exact byte length of the `GCAL` v1 little-endian binary record (one 64 B AT24C EEPROM page).
pub const CALIBRATION_BIN_BYTES: usize = 64;
/// 4-byte magic prefix of `calibration.bin`.
pub const CALIBRATION_BIN_MAGIC: [u8; 4] = *b"GCAL";
/// Binary wire format version of `calibration.bin`.
pub const CALIBRATION_BIN_VERSION: u16 = 1;
/// Q16.16 fixed-point scale for pixel intrinsics (`fx`, `fy`, `cx`, `cy`).
pub const INTRINSICS_Q16_SCALE: f64 = 65_536.0;
/// Q8.24 fixed-point scale for Brown-Conrady distortion (`k1`, `k2`, `p1`, `p2`, `k3`).
pub const DISTORTION_Q24_SCALE: f64 = 16_777_216.0;

/// Schema identifier of [`CalibrationBundleManifest`].
pub const CALIBRATION_BUNDLE_FORMAT: &str = "gaia.calibration-bundle";
/// Schema version of [`CalibrationBundleManifest`].
pub const CALIBRATION_BUNDLE_VERSION: u32 = 1;

/// Schema identifier of [`CalibrationVerifyReport`].
pub const CALIBRATION_VERIFY_FORMAT: &str = "gaia.calibration-bundle-verify";
/// Schema version of [`CalibrationVerifyReport`].
pub const CALIBRATION_VERIFY_VERSION: u32 = 1;

/// Parsed declarative camera calibration specification.
#[derive(Debug, Clone, PartialEq)]
pub struct CalibrationSpec {
    pub name: String,
    pub width: u16,
    pub height: u16,
    pub fx: f64,
    pub fy: f64,
    pub cx: f64,
    pub cy: f64,
    pub k1: f64,
    pub k2: f64,
    pub p1: f64,
    pub p2: f64,
    pub k3: f64,
    pub tag_size_mm: f64,
    pub reprojection_error_px: f64,
}

/// Exact integer fixed-point representation matching the 64-byte `GCAL` v1 wire layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationFixedPoint {
    pub width: u16,
    pub height: u16,
    pub fx_q16: i32,
    pub fy_q16: i32,
    pub cx_q16: i32,
    pub cy_q16: i32,
    pub k1_q24: i32,
    pub k2_q24: i32,
    pub p1_q24: i32,
    pub p2_q24: i32,
    pub k3_q24: i32,
    pub tag_size_um: u32,
    pub reproj_err_mpx: u32,
}

/// Deterministic camera calibration manifest (`calibration.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationBundleManifest {
    pub format: String,
    pub version: u32,
    pub name: String,
    pub bin_file: String,
    pub bin_size_bytes: u64,
    pub bin_sha256: String,
    pub bin_crc32c: String,
    pub const_rs_file: String,
    pub const_rs_sha256: String,
    pub fixed: CalibrationFixedPoint,
}

/// Deterministic fail-closed offline verification report (`calibration-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub name: String,
    pub width: u16,
    pub height: u16,
    pub tag_size_um: u32,
    pub bin_size_bytes: u64,
    pub bin_sha256: String,
    pub bin_crc32c: String,
    pub const_rs_verified: bool,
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

fn quantize_i32(val: f64, scale: f64, label: &str) -> Result<i32, String> {
    if !val.is_finite() {
        return Err(format!("`{label}` must be a finite number"));
    }
    let scaled = (val * scale).round();
    if scaled < f64::from(i32::MIN) || scaled > f64::from(i32::MAX) {
        return Err(format!(
            "`{label}` ({val}) overflows fixed-point i32 range at scale {scale}"
        ));
    }
    Ok(scaled as i32)
}

fn quantize_u32(val: f64, scale: f64, label: &str) -> Result<u32, String> {
    if !val.is_finite() || val < 0.0 {
        return Err(format!("`{label}` must be a finite non-negative number"));
    }
    let scaled = (val * scale).round();
    if scaled > f64::from(u32::MAX) {
        return Err(format!(
            "`{label}` ({val}) overflows fixed-point u32 range at scale {scale}"
        ));
    }
    Ok(scaled as u32)
}

fn validate_fixed(fixed: &CalibrationFixedPoint) -> Result<(), String> {
    if fixed.width == 0 || fixed.height == 0 {
        return Err(format!(
            "sensor dimensions {}x{} must be non-zero",
            fixed.width, fixed.height
        ));
    }
    if fixed.fx_q16 <= 0 || fixed.fy_q16 <= 0 {
        return Err(format!(
            "focal lengths fx_q16={} fy_q16={} must be strictly positive",
            fixed.fx_q16, fixed.fy_q16
        ));
    }
    let max_cx = i64::from(fixed.width) << 16;
    let max_cy = i64::from(fixed.height) << 16;
    if i64::from(fixed.cx_q16) < 0 || i64::from(fixed.cx_q16) > max_cx {
        return Err(format!(
            "principal point cx_q16={} outside 0..={max_cx}",
            fixed.cx_q16
        ));
    }
    if i64::from(fixed.cy_q16) < 0 || i64::from(fixed.cy_q16) > max_cy {
        return Err(format!(
            "principal point cy_q16={} outside 0..={max_cy}",
            fixed.cy_q16
        ));
    }
    if fixed.tag_size_um == 0 {
        return Err("`tag_size_mm` must be strictly positive (> 0.001 mm)".into());
    }
    Ok(())
}

/// Parses a declarative JSON camera calibration specification.
pub fn parse_calibration_spec(spec_json: &str) -> Result<CalibrationSpec, String> {
    let val: Value = serde_json::from_str(spec_json.trim())
        .map_err(|e| format!("parsing calibration spec JSON: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "calibration spec must be a JSON object".to_string())?;

    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("camera-cal")
        .trim()
        .to_string();
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| (0x21..=0x7E).contains(&b) && b != b'"' && b != b'\\')
    {
        return Err(format!(
            "calibration `name` `{name}` must be non-empty printable ASCII without quotes or backslashes"
        ));
    }

    let req_u16 = |keys: &[&str]| -> Result<u16, String> {
        for &k in keys {
            if let Some(v) = obj.get(k).and_then(Value::as_u64) {
                return u16::try_from(v)
                    .map_err(|_| format!("`{k}` ({v}) exceeds u16 maximum (65535)"));
            }
        }
        Err(format!("missing integer field `{}`", keys[0]))
    };
    let req_f64 = |k: &str| -> Result<f64, String> {
        obj.get(k)
            .and_then(Value::as_f64)
            .ok_or_else(|| format!("missing numeric field `{k}`"))
    };
    let opt_f64 = |k: &str| -> Result<f64, String> {
        match obj.get(k) {
            None | Some(Value::Null) => Ok(0.0),
            Some(v) => v
                .as_f64()
                .ok_or_else(|| format!("field `{k}` must be numeric")),
        }
    };

    let width = req_u16(&["width", "sensor_width"])?;
    let height = req_u16(&["height", "sensor_height"])?;
    let fx = req_f64("fx")?;
    let fy = req_f64("fy")?;
    let cx = req_f64("cx")?;
    let cy = req_f64("cy")?;
    let k1 = opt_f64("k1")?;
    let k2 = opt_f64("k2")?;
    let p1 = opt_f64("p1")?;
    let p2 = opt_f64("p2")?;
    let k3 = opt_f64("k3")?;
    let tag_size_mm = req_f64("tag_size_mm")?;
    let reprojection_error_px = opt_f64("reprojection_error_px")?;

    Ok(CalibrationSpec {
        name,
        width,
        height,
        fx,
        fy,
        cx,
        cy,
        k1,
        k2,
        p1,
        p2,
        k3,
        tag_size_mm,
        reprojection_error_px,
    })
}

/// Quantizes a [`CalibrationSpec`] into validated [`CalibrationFixedPoint`] integers.
pub fn quantize_calibration(spec: &CalibrationSpec) -> Result<CalibrationFixedPoint, String> {
    if spec.width == 0 || spec.height == 0 {
        return Err(format!(
            "sensor dimensions {}x{} must be non-zero",
            spec.width, spec.height
        ));
    }
    if !spec.fx.is_finite() || spec.fx <= 0.0 || !spec.fy.is_finite() || spec.fy <= 0.0 {
        return Err("focal lengths `fx` and `fy` must be finite and > 0".into());
    }
    if !spec.cx.is_finite()
        || spec.cx < 0.0
        || spec.cx > f64::from(spec.width)
        || !spec.cy.is_finite()
        || spec.cy < 0.0
        || spec.cy > f64::from(spec.height)
    {
        return Err(format!(
            "principal point ({}, {}) outside sensor bounds 0..={} x 0..={}",
            spec.cx, spec.cy, spec.width, spec.height
        ));
    }
    if !spec.tag_size_mm.is_finite() || spec.tag_size_mm <= 0.0 {
        return Err("`tag_size_mm` must be finite and > 0".into());
    }
    if !spec.reprojection_error_px.is_finite() || spec.reprojection_error_px < 0.0 {
        return Err("`reprojection_error_px` must be finite and >= 0".into());
    }

    let fixed = CalibrationFixedPoint {
        width: spec.width,
        height: spec.height,
        fx_q16: quantize_i32(spec.fx, INTRINSICS_Q16_SCALE, "fx")?,
        fy_q16: quantize_i32(spec.fy, INTRINSICS_Q16_SCALE, "fy")?,
        cx_q16: quantize_i32(spec.cx, INTRINSICS_Q16_SCALE, "cx")?,
        cy_q16: quantize_i32(spec.cy, INTRINSICS_Q16_SCALE, "cy")?,
        k1_q24: quantize_i32(spec.k1, DISTORTION_Q24_SCALE, "k1")?,
        k2_q24: quantize_i32(spec.k2, DISTORTION_Q24_SCALE, "k2")?,
        p1_q24: quantize_i32(spec.p1, DISTORTION_Q24_SCALE, "p1")?,
        p2_q24: quantize_i32(spec.p2, DISTORTION_Q24_SCALE, "p2")?,
        k3_q24: quantize_i32(spec.k3, DISTORTION_Q24_SCALE, "k3")?,
        tag_size_um: quantize_u32(spec.tag_size_mm, 1000.0, "tag_size_mm")?,
        reproj_err_mpx: quantize_u32(spec.reprojection_error_px, 1000.0, "reprojection_error_px")?,
    };
    validate_fixed(&fixed)?;
    Ok(fixed)
}

/// Encodes validated [`CalibrationFixedPoint`] values into the canonical
/// 64-byte little-endian `GCAL` v1 binary record with trailing Castagnoli CRC-32C.
pub fn encode_calibration_bin(fixed: &CalibrationFixedPoint) -> Result<([u8; 64], u32), String> {
    validate_fixed(fixed)?;
    let mut buf = [0u8; CALIBRATION_BIN_BYTES];
    buf[0..4].copy_from_slice(&CALIBRATION_BIN_MAGIC);
    buf[4..6].copy_from_slice(&CALIBRATION_BIN_VERSION.to_le_bytes());
    buf[6..8].copy_from_slice(&0u16.to_le_bytes());
    buf[8..10].copy_from_slice(&fixed.width.to_le_bytes());
    buf[10..12].copy_from_slice(&fixed.height.to_le_bytes());
    buf[12..16].copy_from_slice(&fixed.fx_q16.to_le_bytes());
    buf[16..20].copy_from_slice(&fixed.fy_q16.to_le_bytes());
    buf[20..24].copy_from_slice(&fixed.cx_q16.to_le_bytes());
    buf[24..28].copy_from_slice(&fixed.cy_q16.to_le_bytes());
    buf[28..32].copy_from_slice(&fixed.k1_q24.to_le_bytes());
    buf[32..36].copy_from_slice(&fixed.k2_q24.to_le_bytes());
    buf[36..40].copy_from_slice(&fixed.p1_q24.to_le_bytes());
    buf[40..44].copy_from_slice(&fixed.p2_q24.to_le_bytes());
    buf[44..48].copy_from_slice(&fixed.k3_q24.to_le_bytes());
    buf[48..52].copy_from_slice(&fixed.tag_size_um.to_le_bytes());
    buf[52..56].copy_from_slice(&fixed.reproj_err_mpx.to_le_bytes());
    buf[56..60].copy_from_slice(&0u32.to_le_bytes());
    let crc = crc32c(&buf[..60]);
    buf[60..64].copy_from_slice(&crc.to_le_bytes());
    Ok((buf, crc))
}

/// Decodes and fail-closed verifies a 64-byte `GCAL` v1 binary calibration record.
pub fn decode_calibration_bin(bytes: &[u8]) -> Result<(CalibrationFixedPoint, u32), String> {
    if bytes.len() != CALIBRATION_BIN_BYTES {
        return Err(format!(
            "`{BIN_FILE}` length ({} B) must be exactly {CALIBRATION_BIN_BYTES} B",
            bytes.len()
        ));
    }
    if bytes[0..4] != CALIBRATION_BIN_MAGIC {
        return Err(format!(
            "`{BIN_FILE}` invalid magic {:?} (expected `GCAL`)",
            &bytes[0..4]
        ));
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != CALIBRATION_BIN_VERSION {
        return Err(format!(
            "`{BIN_FILE}` unsupported version {version} (expected {CALIBRATION_BIN_VERSION})"
        ));
    }
    let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
    if flags != 0 {
        return Err(format!(
            "`{BIN_FILE}` unsupported flags {flags:#06x} (expected 0)"
        ));
    }
    let reserved = u32::from_le_bytes([bytes[56], bytes[57], bytes[58], bytes[59]]);
    if reserved != 0 {
        return Err(format!(
            "`{BIN_FILE}` non-zero reserved field {reserved:#010x}"
        ));
    }
    let stored_crc = u32::from_le_bytes([bytes[60], bytes[61], bytes[62], bytes[63]]);
    let computed_crc = crc32c(&bytes[..60]);
    if stored_crc != computed_crc {
        return Err(format!(
            "`{BIN_FILE}` CRC-32C mismatch (stored {stored_crc:08x}, computed {computed_crc:08x})"
        ));
    }

    let i32_at =
        |o: usize| i32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    let u32_at =
        |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    let fixed = CalibrationFixedPoint {
        width: u16::from_le_bytes([bytes[8], bytes[9]]),
        height: u16::from_le_bytes([bytes[10], bytes[11]]),
        fx_q16: i32_at(12),
        fy_q16: i32_at(16),
        cx_q16: i32_at(20),
        cy_q16: i32_at(24),
        k1_q24: i32_at(28),
        k2_q24: i32_at(32),
        p1_q24: i32_at(36),
        p2_q24: i32_at(40),
        k3_q24: i32_at(44),
        tag_size_um: u32_at(48),
        reproj_err_mpx: u32_at(52),
    };
    validate_fixed(&fixed)?;
    Ok((fixed, stored_crc))
}

/// Generates a deterministic, zero-alloc `no_std` Rust const module
/// (`calibration_const.rs`) embedding the exact `GCAL` v1 binary and typed
/// fixed-point camera intrinsics/distortion constants.
pub fn render_calibration_const_rs(
    name: &str,
    fixed: &CalibrationFixedPoint,
    bin: &[u8; CALIBRATION_BIN_BYTES],
    bin_sha256: &str,
    bin_crc32c: u32,
) -> String {
    let mut out = String::with_capacity(2048);
    out.push_str(
        "// @generated deterministically by gaia.firmware.calibration-bundle — do not edit.\n",
    );
    out.push_str("// Zero-alloc, no_std fixed-point camera calibration constants (GCAL v1).\n\n");
    out.push_str("pub const CALIBRATION_MAGIC: [u8; 4] = *b\"GCAL\";\n");
    let _ = writeln!(
        out,
        "pub const CALIBRATION_FORMAT_VERSION: u16 = {CALIBRATION_BIN_VERSION};"
    );
    let _ = writeln!(
        out,
        "pub const CALIBRATION_BIN_LEN: usize = {CALIBRATION_BIN_BYTES};"
    );
    let _ = writeln!(out, "pub const CALIBRATION_NAME: &str = \"{name}\";");
    let _ = writeln!(
        out,
        "pub const CALIBRATION_SHA256: &str = \"{bin_sha256}\";"
    );
    let _ = writeln!(
        out,
        "pub const CALIBRATION_CRC32C: u32 = 0x{bin_crc32c:08x};\n"
    );

    out.push_str("#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n");
    out.push_str("pub struct CameraCalibrationQ {\n");
    out.push_str("    pub width: u16,\n");
    out.push_str("    pub height: u16,\n");
    out.push_str("    pub fx_q16: i32,\n");
    out.push_str("    pub fy_q16: i32,\n");
    out.push_str("    pub cx_q16: i32,\n");
    out.push_str("    pub cy_q16: i32,\n");
    out.push_str("    pub k1_q24: i32,\n");
    out.push_str("    pub k2_q24: i32,\n");
    out.push_str("    pub p1_q24: i32,\n");
    out.push_str("    pub p2_q24: i32,\n");
    out.push_str("    pub k3_q24: i32,\n");
    out.push_str("    pub tag_size_um: u32,\n");
    out.push_str("    pub reproj_err_mpx: u32,\n");
    out.push_str("    pub crc32c: u32,\n");
    out.push_str("}\n\n");

    out.push_str("impl CameraCalibrationQ {\n");
    out.push_str("    pub const fn fx_f32(&self) -> f32 { (self.fx_q16 as f32) / 65536.0 }\n");
    out.push_str("    pub const fn fy_f32(&self) -> f32 { (self.fy_q16 as f32) / 65536.0 }\n");
    out.push_str("    pub const fn cx_f32(&self) -> f32 { (self.cx_q16 as f32) / 65536.0 }\n");
    out.push_str("    pub const fn cy_f32(&self) -> f32 { (self.cy_q16 as f32) / 65536.0 }\n");
    out.push_str("    pub const fn k1_f32(&self) -> f32 { (self.k1_q24 as f32) / 16777216.0 }\n");
    out.push_str("    pub const fn k2_f32(&self) -> f32 { (self.k2_q24 as f32) / 16777216.0 }\n");
    out.push_str("    pub const fn p1_f32(&self) -> f32 { (self.p1_q24 as f32) / 16777216.0 }\n");
    out.push_str("    pub const fn p2_f32(&self) -> f32 { (self.p2_q24 as f32) / 16777216.0 }\n");
    out.push_str("    pub const fn k3_f32(&self) -> f32 { (self.k3_q24 as f32) / 16777216.0 }\n");
    out.push_str(
        "    pub const fn tag_size_m(&self) -> f32 { (self.tag_size_um as f32) / 1_000_000.0 }\n",
    );
    out.push_str("}\n\n");

    out.push_str("pub const CALIBRATION: CameraCalibrationQ = CameraCalibrationQ {\n");
    let _ = writeln!(out, "    width: {},", fixed.width);
    let _ = writeln!(out, "    height: {},", fixed.height);
    let _ = writeln!(out, "    fx_q16: {},", fixed.fx_q16);
    let _ = writeln!(out, "    fy_q16: {},", fixed.fy_q16);
    let _ = writeln!(out, "    cx_q16: {},", fixed.cx_q16);
    let _ = writeln!(out, "    cy_q16: {},", fixed.cy_q16);
    let _ = writeln!(out, "    k1_q24: {},", fixed.k1_q24);
    let _ = writeln!(out, "    k2_q24: {},", fixed.k2_q24);
    let _ = writeln!(out, "    p1_q24: {},", fixed.p1_q24);
    let _ = writeln!(out, "    p2_q24: {},", fixed.p2_q24);
    let _ = writeln!(out, "    k3_q24: {},", fixed.k3_q24);
    let _ = writeln!(out, "    tag_size_um: {},", fixed.tag_size_um);
    let _ = writeln!(out, "    reproj_err_mpx: {},", fixed.reproj_err_mpx);
    let _ = writeln!(out, "    crc32c: 0x{bin_crc32c:08x},");
    out.push_str("};\n\n");

    out.push_str("pub const CALIBRATION_BIN: [u8; CALIBRATION_BIN_LEN] = [\n");
    for row in bin.chunks(16) {
        out.push_str("    ");
        for (i, b) in row.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let _ = write!(out, "0x{b:02x},");
        }
        out.push('\n');
    }
    out.push_str("];\n");
    out
}

/// Compiles a [`CalibrationSpec`] into `(CalibrationBundleManifest, [u8; 64], String)`.
pub fn build_calibration_bundle(
    spec: &CalibrationSpec,
) -> Result<
    (
        CalibrationBundleManifest,
        [u8; CALIBRATION_BIN_BYTES],
        String,
    ),
    String,
> {
    let fixed = quantize_calibration(spec)?;
    let (bin, crc) = encode_calibration_bin(&fixed)?;
    let bin_sha256 = Digest::of_bytes(&bin).hex();
    let const_rs = render_calibration_const_rs(&spec.name, &fixed, &bin, &bin_sha256, crc);
    let const_rs_sha256 = Digest::of_bytes(const_rs.as_bytes()).hex();
    let manifest = CalibrationBundleManifest {
        format: CALIBRATION_BUNDLE_FORMAT.into(),
        version: CALIBRATION_BUNDLE_VERSION,
        name: spec.name.clone(),
        bin_file: BIN_FILE.into(),
        bin_size_bytes: CALIBRATION_BIN_BYTES as u64,
        bin_sha256,
        bin_crc32c: fmt_crc32c(crc),
        const_rs_file: CONST_RS_FILE.into(),
        const_rs_sha256,
        fixed,
    };
    Ok((manifest, bin, const_rs))
}

/// Fail-closed offline verifier for a produced `calibration-bundle/` directory on disk.
pub fn verify_calibration_bundle_dir(
    bundle_dir: &Path,
    expected_width: u64,
    expected_height: u64,
) -> Result<CalibrationVerifyReport, String> {
    if !bundle_dir.is_dir() {
        return Err("calibration-bundle root is not a directory".into());
    }

    let mut entries: Vec<_> = std::fs::read_dir(bundle_dir)
        .map_err(|e| format!("reading calibration-bundle directory: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating calibration-bundle directory: {e}"))?;
    entries.sort_by_key(|e| e.file_name());

    let mut found = BTreeSet::new();
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("non-UTF-8 filename in calibration-bundle tree".into());
        };
        let meta = std::fs::symlink_metadata(entry.path())
            .map_err(|e| format!("stat `{name_str}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "symlink `{name_str}` is forbidden in calibration-bundle tree"
            ));
        }
        if !meta.is_file() {
            return Err(format!(
                "non-regular file `{name_str}` is forbidden in calibration-bundle tree"
            ));
        }
        found.insert(name_str.to_string());
    }

    let allowed: BTreeSet<String> = [
        BIN_FILE.to_string(),
        MANIFEST_FILE.to_string(),
        CONST_RS_FILE.to_string(),
    ]
    .into_iter()
    .collect();
    if found != allowed {
        return Err(format!(
            "calibration-bundle tree must contain exactly `{BIN_FILE}`, `{MANIFEST_FILE}`, and `{CONST_RS_FILE}`, found {:?}",
            found
        ));
    }

    let man_bytes = std::fs::read(bundle_dir.join(MANIFEST_FILE))
        .map_err(|e| format!("reading `{MANIFEST_FILE}`: {e}"))?;
    let manifest: CalibrationBundleManifest = serde_json::from_slice(&man_bytes)
        .map_err(|e| format!("parsing `{MANIFEST_FILE}`: {e}"))?;
    if manifest.format != CALIBRATION_BUNDLE_FORMAT
        || manifest.version != CALIBRATION_BUNDLE_VERSION
    {
        return Err(format!(
            "`{MANIFEST_FILE}` has format `{}` version {}, expected `{CALIBRATION_BUNDLE_FORMAT}` version {CALIBRATION_BUNDLE_VERSION}",
            manifest.format, manifest.version
        ));
    }

    let bin = std::fs::read(bundle_dir.join(BIN_FILE))
        .map_err(|e| format!("reading `{BIN_FILE}`: {e}"))?;
    let (decoded_fixed, bin_crc) = decode_calibration_bin(&bin)?;
    if decoded_fixed != manifest.fixed {
        return Err(format!(
            "`{BIN_FILE}` decoded parameters do not match `{MANIFEST_FILE}`"
        ));
    }
    if expected_width > 0 && u64::from(decoded_fixed.width) != expected_width {
        return Err(format!(
            "calibration width {} does not match expected_width {expected_width}",
            decoded_fixed.width
        ));
    }
    if expected_height > 0 && u64::from(decoded_fixed.height) != expected_height {
        return Err(format!(
            "calibration height {} does not match expected_height {expected_height}",
            decoded_fixed.height
        ));
    }

    let bin_sha = Digest::of_bytes(&bin).hex();
    if bin_sha != manifest.bin_sha256 {
        return Err(format!(
            "`{BIN_FILE}` SHA-256 mismatch (expected {}, got {bin_sha})",
            manifest.bin_sha256
        ));
    }
    let crc_hex = fmt_crc32c(bin_crc);
    if crc_hex != manifest.bin_crc32c {
        return Err(format!(
            "`{BIN_FILE}` CRC-32C mismatch (expected {}, got {crc_hex})",
            manifest.bin_crc32c
        ));
    }
    if manifest.bin_size_bytes != CALIBRATION_BIN_BYTES as u64 {
        return Err(format!(
            "`{MANIFEST_FILE}` bin_size_bytes={} does not equal {CALIBRATION_BIN_BYTES}",
            manifest.bin_size_bytes
        ));
    }

    let bin_arr: [u8; CALIBRATION_BIN_BYTES] = bin
        .try_into()
        .map_err(|_| format!("`{BIN_FILE}` is not {CALIBRATION_BIN_BYTES} bytes"))?;
    let expected_const_rs =
        render_calibration_const_rs(&manifest.name, &decoded_fixed, &bin_arr, &bin_sha, bin_crc);
    let const_rs_on_disk = std::fs::read_to_string(bundle_dir.join(CONST_RS_FILE))
        .map_err(|e| format!("reading `{CONST_RS_FILE}`: {e}"))?;
    if const_rs_on_disk != expected_const_rs {
        return Err(format!(
            "`{CONST_RS_FILE}` does not match canonical rendering of `{BIN_FILE}`"
        ));
    }
    let const_sha = Digest::of_bytes(const_rs_on_disk.as_bytes()).hex();
    if const_sha != manifest.const_rs_sha256 {
        return Err(format!(
            "`{CONST_RS_FILE}` SHA-256 mismatch (expected {}, got {const_sha})",
            manifest.const_rs_sha256
        ));
    }

    Ok(CalibrationVerifyReport {
        format: CALIBRATION_VERIFY_FORMAT.into(),
        version: CALIBRATION_VERIFY_VERSION,
        verified: true,
        name: manifest.name,
        width: decoded_fixed.width,
        height: decoded_fixed.height,
        tag_size_um: decoded_fixed.tag_size_um,
        bin_size_bytes: CALIBRATION_BIN_BYTES as u64,
        bin_sha256: bin_sha,
        bin_crc32c: crc_hex,
        const_rs_verified: true,
    })
}

/// Compiles a declarative camera intrinsics & distortion JSON specification
/// into a deterministic `Tree` (`calibration.bin`, `calibration.json`,
/// `calibration_const.rs`) plus standalone `bin`, `manifest`, and `const_rs`
/// artifacts.
#[node(
    id = "gaia.firmware.calibration-bundle",
    inputs(store, spec),
    outputs(bundle, bin, manifest, const_rs)
)]
pub fn firmware_calibration_bundle(
    store: &str,
    spec: &str,
    cx: &Ctx,
) -> Result<(Tree, Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);

    let key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("spec", spec)
        .finish();

    let made = Step::new(&store, cx, MAKE_NAME, key).look_up_or_make(
        &[
            ("bundle", Path::new(BUNDLE_DIR)),
            ("bin", Path::new(BIN_FILE)),
            ("manifest", Path::new(MANIFEST_FILE)),
            ("const_rs", Path::new(CONST_RS_FILE)),
        ],
        |work| {
            let parsed = parse_calibration_spec(spec).map_err(fail)?;
            let (manifest, bin, const_rs) = build_calibration_bundle(&parsed).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;

            let root = work.dir().join(BUNDLE_DIR);
            mkdir_0755(&root).map_err(fail)?;
            write_file_0644(&root.join(BIN_FILE), &bin).map_err(fail)?;
            write_file_0644(&root.join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&root.join(CONST_RS_FILE), const_rs.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(BIN_FILE), &bin).map_err(fail)?;
            write_file_0644(&work.dir().join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(CONST_RS_FILE), const_rs.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Tree {
            object: made.outputs["bundle"].into(),
            entries: Vec::new(),
        },
        Artifact {
            kind: ArtifactKind::parse("bin"),
            object: made.outputs["bin"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: made.outputs["manifest"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("rust"),
            object: made.outputs["const_rs"].into(),
        },
    ))
}

/// Fail-closed offline verifier re-parsing `calibration.bin` (`GCAL` v1 +
/// Castagnoli CRC-32C), validating ranges & optional sensor dimensions, and
/// checking `calibration.json` + byte-exact `calibration_const.rs` parity.
#[node(
    id = "gaia.check.calibration-bundle",
    inputs(store, bundle, expected_width, expected_height),
    outputs(report)
)]
pub fn check_calibration_bundle(
    store: &str,
    bundle: Tree,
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

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config("expected_width", expected_width.to_string())
        .config("expected_height", expected_height.to_string())
        .input("bundle", bun_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let report = verify_calibration_bundle_dir(
                &store.path(&bun_obj),
                expected_width,
                expected_height,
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

    const SAMPLE_CAL_JSON: &str = r#"{
      "name": "mono-gs-640x480",
      "width": 640,
      "height": 480,
      "fx": 512.25,
      "fy": 511.75,
      "cx": 320.5,
      "cy": 240.25,
      "k1": -0.125,
      "k2": 0.0625,
      "p1": 0.001,
      "p2": -0.002,
      "k3": -0.015625,
      "tag_size_mm": 165.1,
      "reprojection_error_px": 0.24
    }"#;

    #[test]
    fn builds_verifies_calibration_bundle_and_fails_closed_on_tamper_or_bad_intrinsics() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("a");
        let _store_b = Store::open(&store_b_path).expect("b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let (bun_a, bin_a, man_a, rs_a) =
            firmware_calibration_bundle(&sa, SAMPLE_CAL_JSON, &Ctx::new()).expect("cal a");
        let (bun_b, bin_b, man_b, rs_b) =
            firmware_calibration_bundle(&sb, SAMPLE_CAL_JSON, &Ctx::new()).expect("cal b");
        assert_eq!(bun_a.object, bun_b.object);
        assert_eq!(bin_a.object, bin_b.object);
        assert_eq!(man_a.object, man_b.object);
        assert_eq!(rs_a.object, rs_b.object);

        let ver_a =
            check_calibration_bundle(&sa, bun_a.clone(), 640, 480, &Ctx::new()).expect("ver a");
        let ver_b = check_calibration_bundle(&sb, bun_b, 640, 480, &Ctx::new()).expect("ver b");
        assert_eq!(ver_a.object, ver_b.object);

        let bin_bytes =
            std::fs::read(bin_a.object.path_in(&store_a).expect("bin")).expect("read bin");
        assert_eq!(bin_bytes.len(), CALIBRATION_BIN_BYTES);
        assert_eq!(&bin_bytes[0..4], b"GCAL");
        let (decoded, _) = decode_calibration_bin(&bin_bytes).expect("decode");
        assert_eq!(decoded.width, 640);
        assert_eq!(decoded.height, 480);
        assert_eq!(decoded.fx_q16, (512.25 * 65536.0) as i32);
        assert_eq!(decoded.k1_q24, (-0.125 * 16_777_216.0) as i32);
        assert_eq!(decoded.tag_size_um, 165_100);
        assert_eq!(decoded.reproj_err_mpx, 240);

        let rs_text =
            std::fs::read_to_string(rs_a.object.path_in(&store_a).expect("rs")).expect("read rs");
        assert!(rs_text.contains("pub struct CameraCalibrationQ"));
        assert!(rs_text.contains("pub const CALIBRATION_BIN: [u8; CALIBRATION_BIN_LEN]"));
        assert!(rs_text.contains("pub const fn tag_size_m(&self) -> f32"));
        assert!(!rs_text.contains("std::"));

        let ver: CalibrationVerifyReport = serde_json::from_slice(
            &std::fs::read(ver_a.object.path_in(&store_a).expect("ver")).expect("read ver"),
        )
        .expect("parse ver");
        assert_eq!(ver.format, CALIBRATION_VERIFY_FORMAT);
        assert_eq!(ver.version, CALIBRATION_VERIFY_VERSION);
        assert!(ver.verified);
        assert!(ver.const_rs_verified);
        assert_eq!(ver.tag_size_um, 165_100);

        // Fail-closed: single-bit tamper in calibration.bin caught by CRC-32C!
        let tamper_dir = work.path().join("tamper");
        std::fs::create_dir_all(&tamper_dir).expect("mkdir");
        let bun_dir = bun_a.object.path_in(&store_a).expect("bun dir");
        for f in [BIN_FILE, MANIFEST_FILE, CONST_RS_FILE] {
            gaia_store::copy_file(bun_dir.join(f), tamper_dir.join(f)).expect("cp");
        }
        let mut bad_bin = std::fs::read(tamper_dir.join(BIN_FILE)).expect("r bin");
        bad_bin[14] ^= 0x01;
        std::fs::write(tamper_dir.join(BIN_FILE), bad_bin).expect("w bin");
        let err = verify_calibration_bundle_dir(&tamper_dir, 640, 480)
            .expect_err("tampered calibration.bin must fail");
        assert!(err.contains("CRC-32C mismatch"), "{err}");

        // Fail-closed: wrong expected dimension refused.
        let err = verify_calibration_bundle_dir(&bun_dir, 1280, 720)
            .expect_err("wrong expected_width must fail");
        assert!(err.contains("expected_width"), "{err}");

        // Fail-closed: non-positive focal length or principal point outside sensor refused.
        let bad_spec = r#"{"name":"bad","width":640,"height":480,"fx":0.0,"fy":500.0,"cx":320.0,"cy":240.0,"tag_size_mm":150.0}"#;
        let err = build_calibration_bundle(&parse_calibration_spec(bad_spec).expect("parse"))
            .expect_err("fx=0 must fail");
        assert!(err.contains("focal lengths"), "{err}");

        let bad_cx = r#"{"name":"bad","width":640,"height":480,"fx":500.0,"fy":500.0,"cx":700.0,"cy":240.0,"tag_size_mm":150.0}"#;
        let err = build_calibration_bundle(&parse_calibration_spec(bad_cx).expect("parse"))
            .expect_err("cx > width must fail");
        assert!(err.contains("principal point"), "{err}");
    }
}
