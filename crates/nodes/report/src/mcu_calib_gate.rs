//! `gaia.report.mcu-calib-gate` & `gaia.check.mcu-calib-gate`: pure-Rust,
//! zero-external-tool, zero-unsafe factory camera calibration validator and
//! deterministic `128 B` `DMCA` v1 NVS blob generator (schemas
//! `gaia.mcu-calib-gate` v1 / `gaia.mcu-calib-gate-verify` v1).
//!
//! Validates pinhole intrinsics (`width, height, fx, fy, cx, cy`), optional
//! Brown-Conrady distortion (`k1, k2, p1, p2, k3`), optional camera-to-robot
//! extrinsics (`tx_mm, ty_mm, tz_mm` + Q15 unit quaternion `qx, qy, qz, qw`),
//! reprojection error (`reproj_err_milli_px`), and configurable factory bounds
//! (`max_reproj_err_milli_px`, `max_fov_deg`, `max_focal_ratio_x100`), while
//! rejecting any forbidden `min` keys fail-closed.
//!
//! Emits:
//! - `calib-gate.json` (`gaia.mcu-calib-gate` v1 receipt, zero `min` keys)
//! - `calib-gate.md` (deterministic host-path-free Markdown summary)
//! - `calib.dmca.bin` (exact `128 B` LE binary record with magic `b"DMCA"`,
//!   version `1`, IEEE-754 `f32` intrinsics/distortion, extrinsics, and
//!   trailing Castagnoli CRC-32C)

use crate::mcu_latency_gate::reject_forbidden_min_keys;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const REPORT_NAME: &str = "gaia.report.mcu-calib-gate";
const CHECK_NAME: &str = "gaia.check.mcu-calib-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "calib-gate.json";
const SUMMARY_FILE: &str = "calib-gate.md";
const BLOB_FILE: &str = "calib.dmca.bin";
const VERIFY_FILE: &str = "calib-gate-verify.json";

/// Schema identifier of [`McuCalibGateReport`].
pub const MCU_CALIB_GATE_FORMAT: &str = "gaia.mcu-calib-gate";
/// Schema version of [`McuCalibGateReport`].
pub const MCU_CALIB_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuCalibGateVerifyReport`].
pub const MCU_CALIB_GATE_VERIFY_FORMAT: &str = "gaia.mcu-calib-gate-verify";
/// Schema version of [`McuCalibGateVerifyReport`].
pub const MCU_CALIB_GATE_VERIFY_VERSION: u32 = 1;

/// 4-byte magic prefix for `DMCA` v1 calibration blobs.
pub const DMCA_BLOB_MAGIC: [u8; 4] = *b"DMCA";
/// Wire version of `DMCA` calibration blobs.
pub const DMCA_BLOB_VERSION: u16 = 1;
/// Payload length covered by trailing Castagnoli CRC-32C (`0..124`).
pub const DMCA_BLOB_PAYLOAD_LEN: usize = 124;
/// Fixed binary record size in bytes (`124` payload + `4` CRC-32C = `128` B LE).
pub const DMCA_BLOB_LEN: usize = 128;

const DMCA_RESERVED_TAIL_LEN: usize = 44;
/// Flag bit: camera-to-robot extrinsics are populated.
pub const DMCA_FLAG_HAS_EXTRINSICS: u8 = 1 << 0;
/// Flag bit: non-zero Brown-Conrady distortion model is active.
pub const DMCA_FLAG_HAS_DISTORTION: u8 = 1 << 1;

/// Lower Q15 unit quaternion squared norm bound (`≈ 0.98^2 * 32768^2`).
pub const QUAT_Q15_NORM_SQ_LOW: u32 = 1_031_158_416;
/// Upper Q15 unit quaternion squared norm bound (`≈ 1.02^2 * 32768^2`).
pub const QUAT_Q15_NORM_SQ_HIGH: u32 = 1_117_120_993;

const CRC32C_POLY_REFLECTED: u32 = 0x82F6_3B78;

/// Standard Castagnoli CRC-32C checksum (RFC 3720 check value `0xE306_9283` for `b"123456789"`).
pub const fn dmca_crc32c(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    let mut i = 0;
    while i < bytes.len() {
        crc ^= bytes[i] as u32;
        let mut bit = 0;
        while bit < 8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (CRC32C_POLY_REFLECTED & mask);
            bit += 1;
        }
        i += 1;
    }
    !crc
}

/// Provenance code stored in byte 6 of a `128 B` `DMCA` v1 blob.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum DmcaCalibrationSource {
    #[default]
    Factory = 0,
    ManualPut = 1,
    AutoSquare = 2,
    FleetSync = 3,
}

impl DmcaCalibrationSource {
    /// Decodes wire byte `0..=3`.
    pub const fn from_u8(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Factory),
            1 => Some(Self::ManualPut),
            2 => Some(Self::AutoSquare),
            3 => Some(Self::FleetSync),
            _ => None,
        }
    }

    /// Parses lowercase string provenance label.
    pub fn from_str_label(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "factory" => Ok(Self::Factory),
            "manual_put" => Ok(Self::ManualPut),
            "auto_square" => Ok(Self::AutoSquare),
            "fleet_sync" => Ok(Self::FleetSync),
            other => Err(format!(
                "invalid calibration `source` `{other}` (expected factory, manual_put, auto_square, or fleet_sync)"
            )),
        }
    }

    /// Canonical snake_case label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Factory => "factory",
            Self::ManualPut => "manual_put",
            Self::AutoSquare => "auto_square",
            Self::FleetSync => "fleet_sync",
        }
    }
}

/// Camera-to-robot rigid transform stored inside a `128 B` `DMCA` v1 blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DmcaCameraExtrinsics {
    pub tx_mm: i32,
    pub ty_mm: i32,
    pub tz_mm: i32,
    pub qx: i16,
    pub qy: i16,
    pub qz: i16,
    pub qw: i16,
}

impl DmcaCameraExtrinsics {
    /// Identity transform (zero translation, Q15 identity quaternion `(0, 0, 0, 32767)`).
    pub const IDENTITY: Self = Self {
        tx_mm: 0,
        ty_mm: 0,
        tz_mm: 0,
        qx: 0,
        qy: 0,
        qz: 0,
        qw: i16::MAX,
    };

    /// Pure 32-bit saturating squared norm of `(qx, qy, qz, qw)`.
    pub const fn quat_norm_sq(&self) -> u32 {
        let x = self.qx as i32;
        let y = self.qy as i32;
        let z = self.qz as i32;
        let w = self.qw as i32;
        ((x * x) as u32)
            .saturating_add((y * y) as u32)
            .saturating_add((z * z) as u32)
            .saturating_add((w * w) as u32)
    }
}

impl Default for DmcaCameraExtrinsics {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// In-memory representation of a `128 B` LE `DMCA` v1 camera calibration blob.
#[derive(Debug, Clone, Copy)]
pub struct DmcaCalibrationRecord {
    pub seq: u32,
    pub camera_id: u16,
    pub source: DmcaCalibrationSource,
    pub flags: u8,
    pub width: u16,
    pub height: u16,
    pub fx: f32,
    pub fy: f32,
    pub cx: f32,
    pub cy: f32,
    pub k1: f32,
    pub k2: f32,
    pub p1: f32,
    pub p2: f32,
    pub k3: f32,
    pub reproj_err_milli_px: u32,
    pub extrinsics: DmcaCameraExtrinsics,
}

impl PartialEq for DmcaCalibrationRecord {
    fn eq(&self, other: &Self) -> bool {
        self.seq == other.seq
            && self.camera_id == other.camera_id
            && self.source == other.source
            && self.flags == other.flags
            && self.width == other.width
            && self.height == other.height
            && self.fx.to_bits() == other.fx.to_bits()
            && self.fy.to_bits() == other.fy.to_bits()
            && self.cx.to_bits() == other.cx.to_bits()
            && self.cy.to_bits() == other.cy.to_bits()
            && self.k1.to_bits() == other.k1.to_bits()
            && self.k2.to_bits() == other.k2.to_bits()
            && self.p1.to_bits() == other.p1.to_bits()
            && self.p2.to_bits() == other.p2.to_bits()
            && self.k3.to_bits() == other.k3.to_bits()
            && self.reproj_err_milli_px == other.reproj_err_milli_px
            && self.extrinsics == other.extrinsics
    }
}

impl Eq for DmcaCalibrationRecord {}

/// Configurable factory quality ceilings (`0` disables an individual ceiling).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCalibThresholds {
    pub max_reproj_err_milli_px: u32,
    pub max_fov_deg: u32,
    /// Upper ceiling on `round(max(fx/fy, fy/fx) * 100)` (`110` = `1.10x`, `0` disables).
    pub max_focal_ratio_x100: u32,
}

/// Deterministic factory camera calibration gate receipt (`calib-gate.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McuCalibGateReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub camera_id: u16,
    pub seq: u32,
    pub source: DmcaCalibrationSource,
    pub flags: u8,
    pub has_distortion: bool,
    pub has_extrinsics: bool,
    pub width: u16,
    pub height: u16,
    pub fx: f32,
    pub fy: f32,
    pub cx: f32,
    pub cy: f32,
    pub k1: f32,
    pub k2: f32,
    pub p1: f32,
    pub p2: f32,
    pub k3: f32,
    pub reproj_err_milli_px: u32,
    pub extrinsics: DmcaCameraExtrinsics,
    pub quat_norm_sq: u32,
    pub hfov_deg: f64,
    pub vfov_deg: f64,
    pub hfov_deg_x100: u32,
    pub vfov_deg_x100: u32,
    pub focal_ratio: f64,
    pub focal_ratio_x1000: u32,
    pub thresholds: McuCalibThresholds,
    pub blob_file: String,
    pub blob_size_bytes: usize,
    pub blob_crc32c: String,
    pub blob_sha256: String,
}

/// Deterministic fail-closed offline verification report (`calib-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuCalibGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub camera_id: u16,
    pub seq: u32,
    pub source: DmcaCalibrationSource,
    pub width: u16,
    pub height: u16,
    pub reproj_err_milli_px: u32,
    pub hfov_deg_x100: u32,
    pub vfov_deg_x100: u32,
    pub focal_ratio_x1000: u32,
    pub blob_size_bytes: usize,
    pub blob_crc32c: String,
    pub blob_sha256: String,
    pub receipt_sha256: String,
    pub thresholds: McuCalibThresholds,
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

/// Validates a [`DmcaCalibrationRecord`] fail-closed against physical & wire invariants.
pub fn validate_dmca_record(rec: &DmcaCalibrationRecord) -> Result<(), String> {
    if rec.width == 0 || rec.height == 0 {
        return Err(format!(
            "invalid image dimensions {}x{} (both width and height must be > 0)",
            rec.width, rec.height
        ));
    }
    for (name, val) in [
        ("fx", rec.fx),
        ("fy", rec.fy),
        ("cx", rec.cx),
        ("cy", rec.cy),
        ("k1", rec.k1),
        ("k2", rec.k2),
        ("p1", rec.p1),
        ("p2", rec.p2),
        ("k3", rec.k3),
    ] {
        if !val.is_finite() {
            return Err(format!("calibration field `{name}` is non-finite ({val})"));
        }
    }
    for (name, f) in [("fx", rec.fx), ("fy", rec.fy)] {
        if f <= 0.0 || f > 1_000_000.0 {
            return Err(format!(
                "invalid focal length `{name}` = {f} (must be in (0, 1000000])"
            ));
        }
    }
    if rec.cx < 0.0 || rec.cx > f32::from(rec.width) {
        return Err(format!(
            "principal point `cx` = {} outside [0, {}]",
            rec.cx, rec.width
        ));
    }
    if rec.cy < 0.0 || rec.cy > f32::from(rec.height) {
        return Err(format!(
            "principal point `cy` = {} outside [0, {}]",
            rec.cy, rec.height
        ));
    }
    for (name, d) in [
        ("k1", rec.k1),
        ("k2", rec.k2),
        ("p1", rec.p1),
        ("p2", rec.p2),
        ("k3", rec.k3),
    ] {
        if d.abs() > 100.0 {
            return Err(format!(
                "distortion coefficient `{name}` = {d} exceeds magnitude bound 100.0"
            ));
        }
    }
    let norm_sq = rec.extrinsics.quat_norm_sq();
    if !(QUAT_Q15_NORM_SQ_LOW..=QUAT_Q15_NORM_SQ_HIGH).contains(&norm_sq) {
        return Err(format!(
            "Q15 quaternion ({}, {}, {}, {}) norm-squared {norm_sq} outside unit tolerance [{QUAT_Q15_NORM_SQ_LOW}, {QUAT_Q15_NORM_SQ_HIGH}]",
            rec.extrinsics.qx, rec.extrinsics.qy, rec.extrinsics.qz, rec.extrinsics.qw
        ));
    }
    Ok(())
}

/// Encodes a validated [`DmcaCalibrationRecord`] into an exact `128 B` LE
/// `DMCA` v1 binary blob with trailing Castagnoli CRC-32C.
pub fn encode_dmca_v1_blob(rec: &DmcaCalibrationRecord) -> Result<[u8; DMCA_BLOB_LEN], String> {
    validate_dmca_record(rec)?;
    let mut out = [0u8; DMCA_BLOB_LEN];
    out[0..4].copy_from_slice(&DMCA_BLOB_MAGIC);
    out[4..6].copy_from_slice(&DMCA_BLOB_VERSION.to_le_bytes());
    out[6] = rec.source as u8;
    out[7] = rec.flags;
    out[8..12].copy_from_slice(&rec.seq.to_le_bytes());
    out[12..14].copy_from_slice(&rec.width.to_le_bytes());
    out[14..16].copy_from_slice(&rec.height.to_le_bytes());
    out[16..20].copy_from_slice(&rec.fx.to_bits().to_le_bytes());
    out[20..24].copy_from_slice(&rec.fy.to_bits().to_le_bytes());
    out[24..28].copy_from_slice(&rec.cx.to_bits().to_le_bytes());
    out[28..32].copy_from_slice(&rec.cy.to_bits().to_le_bytes());
    out[32..36].copy_from_slice(&rec.k1.to_bits().to_le_bytes());
    out[36..40].copy_from_slice(&rec.k2.to_bits().to_le_bytes());
    out[40..44].copy_from_slice(&rec.p1.to_bits().to_le_bytes());
    out[44..48].copy_from_slice(&rec.p2.to_bits().to_le_bytes());
    out[48..52].copy_from_slice(&rec.k3.to_bits().to_le_bytes());
    out[52..56].copy_from_slice(&rec.reproj_err_milli_px.to_le_bytes());
    out[56..60].copy_from_slice(&(rec.extrinsics.tx_mm as u32).to_le_bytes());
    out[60..64].copy_from_slice(&(rec.extrinsics.ty_mm as u32).to_le_bytes());
    out[64..68].copy_from_slice(&(rec.extrinsics.tz_mm as u32).to_le_bytes());
    out[68..70].copy_from_slice(&(rec.extrinsics.qx as u16).to_le_bytes());
    out[70..72].copy_from_slice(&(rec.extrinsics.qy as u16).to_le_bytes());
    out[72..74].copy_from_slice(&(rec.extrinsics.qz as u16).to_le_bytes());
    out[74..76].copy_from_slice(&(rec.extrinsics.qw as u16).to_le_bytes());
    out[76..78].copy_from_slice(&rec.camera_id.to_le_bytes());
    // 78..80 reserved0 = 0, 80..124 reserved tail = 0 (44 B)
    debug_assert_eq!(80 + DMCA_RESERVED_TAIL_LEN, DMCA_BLOB_PAYLOAD_LEN);
    let crc = dmca_crc32c(&out[..DMCA_BLOB_PAYLOAD_LEN]);
    out[DMCA_BLOB_PAYLOAD_LEN..DMCA_BLOB_LEN].copy_from_slice(&crc.to_le_bytes());
    Ok(out)
}

/// Decodes, CRC-32C checks, and validates a `128 B` LE `DMCA` v1 binary blob fail-closed.
pub fn decode_dmca_v1_blob(frame: &[u8]) -> Result<DmcaCalibrationRecord, String> {
    if frame.len() != DMCA_BLOB_LEN {
        return Err(format!(
            "`{BLOB_FILE}` length ({} B) != required {DMCA_BLOB_LEN} B",
            frame.len()
        ));
    }
    if frame.iter().all(|&b| b == 0xFF) {
        return Err(format!("`{BLOB_FILE}` is an erased 0xFF flash slot"));
    }
    let calc_crc = dmca_crc32c(&frame[..DMCA_BLOB_PAYLOAD_LEN]);
    let stored_crc = u32::from_le_bytes([frame[124], frame[125], frame[126], frame[127]]);
    if calc_crc != stored_crc {
        return Err(format!(
            "`{BLOB_FILE}` CRC-32C mismatch (stored {stored_crc:08x}, computed {calc_crc:08x})"
        ));
    }
    if frame[0..4] != DMCA_BLOB_MAGIC {
        return Err(format!(
            "`{BLOB_FILE}` invalid magic {:?}, expected {:?}",
            &frame[0..4],
            DMCA_BLOB_MAGIC
        ));
    }
    let version = u16::from_le_bytes([frame[4], frame[5]]);
    if version != DMCA_BLOB_VERSION {
        return Err(format!(
            "`{BLOB_FILE}` unsupported version {version} (expected {DMCA_BLOB_VERSION})"
        ));
    }
    let source = DmcaCalibrationSource::from_u8(frame[6])
        .ok_or_else(|| format!("`{BLOB_FILE}` invalid source code {}", frame[6]))?;
    let flags = frame[7];
    let rd_u16 = |o: usize| u16::from_le_bytes([frame[o], frame[o + 1]]);
    let rd_u32 =
        |o: usize| u32::from_le_bytes([frame[o], frame[o + 1], frame[o + 2], frame[o + 3]]);

    let reserved0 = rd_u16(78);
    if reserved0 != 0 || frame[80..DMCA_BLOB_PAYLOAD_LEN].iter().any(|&b| b != 0) {
        return Err(format!("`{BLOB_FILE}` has non-zero reserved tail bytes"));
    }

    let rec = DmcaCalibrationRecord {
        seq: rd_u32(8),
        camera_id: rd_u16(76),
        source,
        flags,
        width: rd_u16(12),
        height: rd_u16(14),
        fx: f32::from_bits(rd_u32(16)),
        fy: f32::from_bits(rd_u32(20)),
        cx: f32::from_bits(rd_u32(24)),
        cy: f32::from_bits(rd_u32(28)),
        k1: f32::from_bits(rd_u32(32)),
        k2: f32::from_bits(rd_u32(36)),
        p1: f32::from_bits(rd_u32(40)),
        p2: f32::from_bits(rd_u32(44)),
        k3: f32::from_bits(rd_u32(48)),
        reproj_err_milli_px: rd_u32(52),
        extrinsics: DmcaCameraExtrinsics {
            tx_mm: rd_u32(56) as i32,
            ty_mm: rd_u32(60) as i32,
            tz_mm: rd_u32(64) as i32,
            qx: rd_u16(68) as i16,
            qy: rd_u16(70) as i16,
            qz: rd_u16(72) as i16,
            qw: rd_u16(74) as i16,
        },
    };
    validate_dmca_record(&rec)?;
    Ok(rec)
}

fn json_req_f32(obj: &serde_json::Map<String, Value>, key: &str) -> Result<f32, String> {
    let v = obj
        .get(key)
        .ok_or_else(|| format!("calibration JSON missing required `{key}` field"))?;
    let n = v
        .as_f64()
        .ok_or_else(|| format!("calibration field `{key}` must be a finite number"))?;
    if !n.is_finite() {
        return Err(format!("calibration field `{key}` is non-finite"));
    }
    let f = n as f32;
    if !f.is_finite() {
        return Err(format!("calibration field `{key}` overflows f32"));
    }
    Ok(f)
}

fn json_opt_f32(
    obj: &serde_json::Map<String, Value>,
    nested: Option<&serde_json::Map<String, Value>>,
    key: &str,
) -> Result<Option<f32>, String> {
    let raw = obj.get(key).or_else(|| nested.and_then(|m| m.get(key)));
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_f64()
                .ok_or_else(|| format!("calibration field `{key}` must be a finite number"))?;
            let f = n as f32;
            if !n.is_finite() || !f.is_finite() {
                return Err(format!("calibration field `{key}` is non-finite"));
            }
            Ok(Some(f))
        }
    }
}

fn json_req_u16(obj: &serde_json::Map<String, Value>, key: &str) -> Result<u16, String> {
    let v = obj
        .get(key)
        .ok_or_else(|| format!("calibration JSON missing required `{key}` field"))?;
    let n = v
        .as_u64()
        .ok_or_else(|| format!("calibration field `{key}` must be a non-negative integer"))?;
    u16::try_from(n).map_err(|_| format!("calibration field `{key}` ({n}) exceeds u16"))
}

fn json_opt_u16(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    default: u16,
) -> Result<u16, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| {
                format!("calibration field `{key}` must be a non-negative integer")
            })?;
            u16::try_from(n).map_err(|_| format!("calibration field `{key}` ({n}) exceeds u16"))
        }
    }
}

fn json_opt_u32(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    default: u32,
) -> Result<u32, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| {
                format!("calibration field `{key}` must be a non-negative integer")
            })?;
            u32::try_from(n).map_err(|_| format!("calibration field `{key}` ({n}) exceeds u32"))
        }
    }
}

fn json_opt_i32(
    obj: &serde_json::Map<String, Value>,
    nested: Option<&serde_json::Map<String, Value>>,
    key: &str,
) -> Result<Option<i32>, String> {
    let raw = obj.get(key).or_else(|| nested.and_then(|m| m.get(key)));
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| format!("calibration field `{key}` must be an integer"))?;
            i32::try_from(n)
                .map(Some)
                .map_err(|_| format!("calibration field `{key}` ({n}) out of i32 range"))
        }
    }
}

fn json_opt_i16(
    obj: &serde_json::Map<String, Value>,
    nested: Option<&serde_json::Map<String, Value>>,
    key: &str,
) -> Result<Option<i16>, String> {
    let raw = obj.get(key).or_else(|| nested.and_then(|m| m.get(key)));
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| format!("calibration field `{key}` must be an integer"))?;
            i16::try_from(n)
                .map(Some)
                .map_err(|_| format!("calibration field `{key}` ({n}) out of i16 range"))
        }
    }
}

/// Parses a calibration JSON payload into a validated [`DmcaCalibrationRecord`],
/// rejecting any forbidden `min` keys fail-closed.
pub fn parse_dmca_calibration_json(raw: &[u8]) -> Result<DmcaCalibrationRecord, String> {
    let val: Value =
        serde_json::from_slice(raw).map_err(|e| format!("parsing calibration JSON: {e}"))?;
    reject_forbidden_min_keys(&val, "")?;

    let obj = val
        .as_object()
        .ok_or_else(|| "calibration JSON root must be an object".to_string())?;
    let dist_obj = obj.get("distortion").and_then(Value::as_object);
    let ext_obj = obj.get("extrinsics").and_then(Value::as_object);

    let camera_id = json_opt_u16(obj, "camera_id", 0)?;
    let seq = json_opt_u32(obj, "seq", 0)?;
    let source = match obj.get("source") {
        None | Some(Value::Null) => DmcaCalibrationSource::Factory,
        Some(Value::String(s)) => DmcaCalibrationSource::from_str_label(s)?,
        Some(Value::Number(n)) => {
            let code = n
                .as_u64()
                .and_then(|u| u8::try_from(u).ok())
                .ok_or_else(|| format!("invalid numeric calibration `source` `{n}`"))?;
            DmcaCalibrationSource::from_u8(code)
                .ok_or_else(|| format!("invalid calibration `source` code {code}"))?
        }
        Some(_) => return Err("calibration `source` must be a string or integer 0..=3".into()),
    };

    let width = json_req_u16(obj, "width")?;
    let height = json_req_u16(obj, "height")?;
    let fx = json_req_f32(obj, "fx")?;
    let fy = json_req_f32(obj, "fy")?;
    let cx = json_req_f32(obj, "cx")?;
    let cy = json_req_f32(obj, "cy")?;

    let k1_opt = json_opt_f32(obj, dist_obj, "k1")?;
    let k2_opt = json_opt_f32(obj, dist_obj, "k2")?;
    let p1_opt = json_opt_f32(obj, dist_obj, "p1")?;
    let p2_opt = json_opt_f32(obj, dist_obj, "p2")?;
    let k3_opt = json_opt_f32(obj, dist_obj, "k3")?;
    let k1 = k1_opt.unwrap_or(0.0);
    let k2 = k2_opt.unwrap_or(0.0);
    let p1 = p1_opt.unwrap_or(0.0);
    let p2 = p2_opt.unwrap_or(0.0);
    let k3 = k3_opt.unwrap_or(0.0);

    let reproj_err_milli_px = json_opt_u32(obj, "reproj_err_milli_px", 0)?;

    let tx_opt = json_opt_i32(obj, ext_obj, "tx_mm")?;
    let ty_opt = json_opt_i32(obj, ext_obj, "ty_mm")?;
    let tz_opt = json_opt_i32(obj, ext_obj, "tz_mm")?;
    let qx_opt = json_opt_i16(obj, ext_obj, "qx")?;
    let qy_opt = json_opt_i16(obj, ext_obj, "qy")?;
    let qz_opt = json_opt_i16(obj, ext_obj, "qz")?;
    let qw_opt = json_opt_i16(obj, ext_obj, "qw")?;

    let has_extrinsics = ext_obj.is_some()
        || tx_opt.is_some()
        || ty_opt.is_some()
        || tz_opt.is_some()
        || qx_opt.is_some()
        || qy_opt.is_some()
        || qz_opt.is_some()
        || qw_opt.is_some();

    let extrinsics = DmcaCameraExtrinsics {
        tx_mm: tx_opt.unwrap_or(0),
        ty_mm: ty_opt.unwrap_or(0),
        tz_mm: tz_opt.unwrap_or(0),
        qx: qx_opt.unwrap_or(0),
        qy: qy_opt.unwrap_or(0),
        qz: qz_opt.unwrap_or(0),
        qw: qw_opt.unwrap_or(i16::MAX),
    };

    let has_distortion = k1 != 0.0 || k2 != 0.0 || p1 != 0.0 || p2 != 0.0 || k3 != 0.0;
    let mut flags = 0u8;
    if has_extrinsics {
        flags |= DMCA_FLAG_HAS_EXTRINSICS;
    }
    if has_distortion {
        flags |= DMCA_FLAG_HAS_DISTORTION;
    }

    let rec = DmcaCalibrationRecord {
        seq,
        camera_id,
        source,
        flags,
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
        reproj_err_milli_px,
        extrinsics,
    };
    validate_dmca_record(&rec)?;
    Ok(rec)
}

/// Evaluates optical metrics, enforces [`McuCalibThresholds`], encodes the
/// `128 B` `DMCA` v1 blob, and returns `(McuCalibGateReport, [u8; 128], String)`.
pub fn evaluate_dmca_calibration_record(
    rec: &DmcaCalibrationRecord,
    thresholds: McuCalibThresholds,
) -> Result<(McuCalibGateReport, [u8; DMCA_BLOB_LEN], String), String> {
    validate_dmca_record(rec)?;

    let hfov_raw = 2.0
        * (f64::from(rec.width) / (2.0 * f64::from(rec.fx)))
            .atan()
            .to_degrees();
    let vfov_raw = 2.0
        * (f64::from(rec.height) / (2.0 * f64::from(rec.fy)))
            .atan()
            .to_degrees();
    let hfov_deg_x100 = (hfov_raw * 100.0).round() as u32;
    let vfov_deg_x100 = (vfov_raw * 100.0).round() as u32;
    let hfov_deg = f64::from(hfov_deg_x100) / 100.0;
    let vfov_deg = f64::from(vfov_deg_x100) / 100.0;

    let ratio_raw = f64::from(rec.fx) / f64::from(rec.fy);
    let focal_ratio_x1000 = (ratio_raw * 1000.0).round() as u32;
    let focal_ratio = f64::from(focal_ratio_x1000) / 1000.0;
    let max_aspect = ratio_raw.max(1.0 / ratio_raw);
    let aspect_x100 = (max_aspect * 100.0).round() as u32;

    let mut violations = Vec::new();
    if thresholds.max_reproj_err_milli_px > 0
        && rec.reproj_err_milli_px > thresholds.max_reproj_err_milli_px
    {
        violations.push(format!(
            "reproj_err_milli_px ({}) exceeds max_reproj_err_milli_px ({})",
            rec.reproj_err_milli_px, thresholds.max_reproj_err_milli_px
        ));
    }
    if thresholds.max_fov_deg > 0 {
        let cap_x100 = thresholds.max_fov_deg.saturating_mul(100);
        if hfov_deg_x100 > cap_x100 {
            violations.push(format!(
                "horizontal FoV ({hfov_deg:.2} deg) exceeds max_fov_deg ({} deg)",
                thresholds.max_fov_deg
            ));
        }
        if vfov_deg_x100 > cap_x100 {
            violations.push(format!(
                "vertical FoV ({vfov_deg:.2} deg) exceeds max_fov_deg ({} deg)",
                thresholds.max_fov_deg
            ));
        }
    }
    if thresholds.max_focal_ratio_x100 > 0 && aspect_x100 > thresholds.max_focal_ratio_x100 {
        violations.push(format!(
            "focal aspect ratio ({max_aspect:.3}x) exceeds max_focal_ratio ({}.{:02}x)",
            thresholds.max_focal_ratio_x100 / 100,
            thresholds.max_focal_ratio_x100 % 100
        ));
    }
    if !violations.is_empty() {
        return Err(format!("mcu-calib-gate failed: {}", violations.join("; ")));
    }

    let blob = encode_dmca_v1_blob(rec)?;
    let blob_crc32c = fmt_crc32c(dmca_crc32c(&blob[..DMCA_BLOB_PAYLOAD_LEN]));
    let blob_sha256 = Digest::of_bytes(&blob).hex();

    let report = McuCalibGateReport {
        format: MCU_CALIB_GATE_FORMAT.into(),
        version: MCU_CALIB_GATE_VERSION,
        pass: true,
        verified: true,
        camera_id: rec.camera_id,
        seq: rec.seq,
        source: rec.source,
        flags: rec.flags,
        has_distortion: (rec.flags & DMCA_FLAG_HAS_DISTORTION) != 0,
        has_extrinsics: (rec.flags & DMCA_FLAG_HAS_EXTRINSICS) != 0,
        width: rec.width,
        height: rec.height,
        fx: rec.fx,
        fy: rec.fy,
        cx: rec.cx,
        cy: rec.cy,
        k1: rec.k1,
        k2: rec.k2,
        p1: rec.p1,
        p2: rec.p2,
        k3: rec.k3,
        reproj_err_milli_px: rec.reproj_err_milli_px,
        extrinsics: rec.extrinsics,
        quat_norm_sq: rec.extrinsics.quat_norm_sq(),
        hfov_deg,
        vfov_deg,
        hfov_deg_x100,
        vfov_deg_x100,
        focal_ratio,
        focal_ratio_x1000,
        thresholds,
        blob_file: BLOB_FILE.into(),
        blob_size_bytes: DMCA_BLOB_LEN,
        blob_crc32c,
        blob_sha256,
    };
    let summary = render_mcu_calib_gate_markdown(&report);
    Ok((report, blob, summary))
}

/// Evaluates raw calibration JSON bytes against [`McuCalibThresholds`].
pub fn evaluate_mcu_calib_gate_json(
    json_bytes: &[u8],
    thresholds: McuCalibThresholds,
) -> Result<(McuCalibGateReport, [u8; DMCA_BLOB_LEN], String), String> {
    let rec = parse_dmca_calibration_json(json_bytes)?;
    evaluate_dmca_calibration_record(&rec, thresholds)
}

/// Renders a deterministic, host-path-free Markdown summary (`calib-gate.md`).
pub fn render_mcu_calib_gate_markdown(report: &McuCalibGateReport) -> String {
    let mut out = String::with_capacity(768);
    out.push_str(
        "# Factory Camera Calibration Gate & `DMCA` v1 Blob (`gaia.mcu-calib-gate` v1)\n\n",
    );
    let _ = writeln!(
        out,
        "- **Status:** `{}` | **Camera ID:** `{}` | **Seq:** `{}` | **Source:** `{}`",
        if report.pass && report.verified {
            "PASS"
        } else {
            "FAIL"
        },
        report.camera_id,
        report.seq,
        report.source.as_str()
    );
    let _ = writeln!(
        out,
        "- **Intrinsics:** `{}x{}` | `fx={:.3}`, `fy={:.3}`, `cx={:.3}`, `cy={:.3}` | **FoV:** `{:.2} x {:.2} deg` | **fx/fy:** `{:.3}`",
        report.width,
        report.height,
        report.fx,
        report.fy,
        report.cx,
        report.cy,
        report.hfov_deg,
        report.vfov_deg,
        report.focal_ratio
    );
    let _ = writeln!(
        out,
        "- **Reprojection Error:** `{} milli-px` (ceiling: `{}`) | **Distortion:** `{}` | **Extrinsics:** `{}` (Q15 norm^2: `{}`)",
        report.reproj_err_milli_px,
        report.thresholds.max_reproj_err_milli_px,
        report.has_distortion,
        report.has_extrinsics,
        report.quat_norm_sq
    );
    let _ = writeln!(
        out,
        "- **`DMCA` v1 NVS Blob (`{}`):** `{} B` | **CRC-32C:** `{}` | **SHA-256:** `{}`",
        report.blob_file, report.blob_size_bytes, report.blob_crc32c, report.blob_sha256
    );
    out
}

/// Fail-closed verifier for `calib-gate.json` + `calib.dmca.bin`.
pub fn verify_mcu_calib_gate_bytes(
    receipt_bytes: &[u8],
    blob_bytes: &[u8],
    thresholds: McuCalibThresholds,
) -> Result<McuCalibGateVerifyReport, String> {
    let raw_val: Value =
        serde_json::from_slice(receipt_bytes).map_err(|e| format!("parsing {REPORT_FILE}: {e}"))?;
    reject_forbidden_min_keys(&raw_val, "")?;

    let disk_report: McuCalibGateReport =
        serde_json::from_value(raw_val).map_err(|e| format!("decoding McuCalibGateReport: {e}"))?;
    if disk_report.format != MCU_CALIB_GATE_FORMAT || disk_report.version != MCU_CALIB_GATE_VERSION
    {
        return Err(format!(
            "`{REPORT_FILE}` has format `{}` version {}, expected `{MCU_CALIB_GATE_FORMAT}` version {MCU_CALIB_GATE_VERSION}",
            disk_report.format, disk_report.version
        ));
    }
    if !disk_report.pass || !disk_report.verified {
        return Err("calib-gate receipt does not report pass=true and verified=true".into());
    }

    let decoded = decode_dmca_v1_blob(blob_bytes)?;
    let (recomputed, reencoded, _) = evaluate_dmca_calibration_record(&decoded, thresholds)?;
    if reencoded.as_slice() != blob_bytes {
        return Err("calib.dmca.bin is not canonical (re-encoded bytes differ)".into());
    }
    if disk_report.camera_id != recomputed.camera_id
        || disk_report.seq != recomputed.seq
        || disk_report.source != recomputed.source
        || disk_report.flags != recomputed.flags
        || disk_report.width != recomputed.width
        || disk_report.height != recomputed.height
        || disk_report.fx.to_bits() != recomputed.fx.to_bits()
        || disk_report.fy.to_bits() != recomputed.fy.to_bits()
        || disk_report.cx.to_bits() != recomputed.cx.to_bits()
        || disk_report.cy.to_bits() != recomputed.cy.to_bits()
        || disk_report.k1.to_bits() != recomputed.k1.to_bits()
        || disk_report.k2.to_bits() != recomputed.k2.to_bits()
        || disk_report.p1.to_bits() != recomputed.p1.to_bits()
        || disk_report.p2.to_bits() != recomputed.p2.to_bits()
        || disk_report.k3.to_bits() != recomputed.k3.to_bits()
        || disk_report.reproj_err_milli_px != recomputed.reproj_err_milli_px
        || disk_report.extrinsics != recomputed.extrinsics
        || disk_report.hfov_deg_x100 != recomputed.hfov_deg_x100
        || disk_report.vfov_deg_x100 != recomputed.vfov_deg_x100
        || disk_report.focal_ratio_x1000 != recomputed.focal_ratio_x1000
        || disk_report.blob_crc32c != recomputed.blob_crc32c
        || disk_report.blob_sha256 != recomputed.blob_sha256
    {
        return Err("calib-gate receipt does not match decoded calib.dmca.bin".into());
    }

    Ok(McuCalibGateVerifyReport {
        format: MCU_CALIB_GATE_VERIFY_FORMAT.into(),
        version: MCU_CALIB_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        camera_id: recomputed.camera_id,
        seq: recomputed.seq,
        source: recomputed.source,
        width: recomputed.width,
        height: recomputed.height,
        reproj_err_milli_px: recomputed.reproj_err_milli_px,
        hfov_deg_x100: recomputed.hfov_deg_x100,
        vfov_deg_x100: recomputed.vfov_deg_x100,
        focal_ratio_x1000: recomputed.focal_ratio_x1000,
        blob_size_bytes: DMCA_BLOB_LEN,
        blob_crc32c: recomputed.blob_crc32c,
        blob_sha256: recomputed.blob_sha256,
        receipt_sha256: Digest::of_bytes(receipt_bytes).hex(),
        thresholds,
    })
}

fn to_u32_bound(label: &str, raw: u64) -> Result<u32, String> {
    u32::try_from(raw).map_err(|_| format!("`{label}` ({raw}) exceeds u32"))
}

/// Pure-Rust zero-external-tool factory camera calibration validator and `128 B`
/// `DMCA` v1 NVS blob generator.
#[node(
    id = "gaia.report.mcu-calib-gate",
    inputs(
        store,
        calibration_json,
        max_reproj_err_milli_px,
        max_fov_deg,
        max_focal_ratio_x100
    ),
    outputs(report, summary, blob)
)]
pub fn report_mcu_calib_gate(
    store: &str,
    calibration_json: Artifact,
    max_reproj_err_milli_px: u64,
    max_fov_deg: u64,
    max_focal_ratio_x100: u64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);
    let in_obj = calibration_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`calibration_json` artifact is not in the store".into()))?;

    let thresholds = McuCalibThresholds {
        max_reproj_err_milli_px: to_u32_bound("max_reproj_err_milli_px", max_reproj_err_milli_px)
            .map_err(fail)?,
        max_fov_deg: to_u32_bound("max_fov_deg", max_fov_deg).map_err(fail)?,
        max_focal_ratio_x100: to_u32_bound("max_focal_ratio_x100", max_focal_ratio_x100)
            .map_err(fail)?,
    };

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config(
            "max_reproj_err_milli_px",
            thresholds.max_reproj_err_milli_px.to_string(),
        )
        .config("max_fov_deg", thresholds.max_fov_deg.to_string())
        .config(
            "max_focal_ratio_x100",
            thresholds.max_focal_ratio_x100.to_string(),
        )
        .input("calibration_json", in_obj.digest)
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
            ("blob", Path::new(BLOB_FILE)),
        ],
        |work| {
            let raw = std::fs::read(resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?)
                .map_err(|e| fail(format!("reading calibration_json: {e}")))?;
            let (report, blob, md) =
                evaluate_mcu_calib_gate_json(&raw, thresholds).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            write_file_0644(&work.dir().join(REPORT_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), md.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(BLOB_FILE), &blob).map_err(fail)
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
        Artifact {
            kind: ArtifactKind::parse("bin"),
            object: made.outputs["blob"].into(),
        },
    ))
}

/// Fail-closed verifier node validating `calib-gate.json` and `calib.dmca.bin`
/// (magic, version, Castagnoli CRC-32C, bounds, thresholds, and zero `min` keys).
#[node(
    id = "gaia.check.mcu-calib-gate",
    inputs(
        store,
        receipt,
        blob,
        max_reproj_err_milli_px,
        max_fov_deg,
        max_focal_ratio_x100
    ),
    outputs(report)
)]
pub fn check_mcu_calib_gate(
    store: &str,
    receipt: Artifact,
    blob: Artifact,
    max_reproj_err_milli_px: u64,
    max_fov_deg: u64,
    max_focal_ratio_x100: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let rec_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;
    let blob_obj = blob
        .object
        .object_ref()
        .ok_or_else(|| fail("`blob` artifact is not in the store".into()))?;

    let thresholds = McuCalibThresholds {
        max_reproj_err_milli_px: to_u32_bound("max_reproj_err_milli_px", max_reproj_err_milli_px)
            .map_err(fail)?,
        max_fov_deg: to_u32_bound("max_fov_deg", max_fov_deg).map_err(fail)?,
        max_focal_ratio_x100: to_u32_bound("max_focal_ratio_x100", max_focal_ratio_x100)
            .map_err(fail)?,
    };

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config(
            "max_reproj_err_milli_px",
            thresholds.max_reproj_err_milli_px.to_string(),
        )
        .config("max_fov_deg", thresholds.max_fov_deg.to_string())
        .config(
            "max_focal_ratio_x100",
            thresholds.max_focal_ratio_x100.to_string(),
        )
        .input("receipt", rec_obj.digest)
        .input("blob", blob_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let rec_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&rec_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading receipt: {e}")))?;
            let blob_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&blob_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading blob: {e}")))?;
            let ver =
                verify_mcu_calib_gate_bytes(&rec_bytes, &blob_bytes, thresholds).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&ver)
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
    use serde_json::json;

    #[test]
    fn dmca_crc32c_matches_rfc3720_check_value_and_blob_layout_round_trips() {
        assert_eq!(dmca_crc32c(b"123456789"), 0xE306_9283);

        let cal_json = serde_json::to_vec_pretty(&json!({
            "camera_id": 2,
            "seq": 7,
            "source": "factory",
            "width": 640,
            "height": 480,
            "fx": 620.0,
            "fy": 618.5,
            "cx": 321.25,
            "cy": 239.5,
            "k1": -0.125,
            "k2": 0.025,
            "p1": 0.001,
            "p2": -0.002,
            "k3": 0.0,
            "reproj_err_milli_px": 240,
            "tx_mm": 120,
            "ty_mm": -35,
            "tz_mm": 410,
            "qx": 0,
            "qy": 0,
            "qz": 0,
            "qw": 32767
        }))
        .expect("ser");

        let work = tempfile::tempdir().expect("tempdir");
        let in_p = work.path().join("calib.json");
        std::fs::write(&in_p, &cal_json).expect("w calib");

        let sa_p = work.path().join("store-a");
        let sb_p = work.path().join("store-b");
        let store_a = Store::open(&sa_p).expect("store a");
        let store_b = Store::open(&sb_p).expect("store b");
        let sa = sa_p.display().to_string();
        let sb = sb_p.display().to_string();

        let run = |store: &Store, sp: &str| {
            let art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&in_p).expect("put").into(),
            };
            let (rep, md, blob) =
                report_mcu_calib_gate(sp, art, 500, 160, 110, &Ctx::new()).expect("calib gate");
            let ver =
                check_mcu_calib_gate(sp, rep.clone(), blob.clone(), 500, 160, 110, &Ctx::new())
                    .expect("verify");
            (rep, md, blob, ver)
        };

        let (ra, mda, ba, va) = run(&store_a, &sa);
        let (rb, mdb, bb, vb) = run(&store_b, &sb);
        assert_eq!(ra.object, rb.object);
        assert_eq!(mda.object, mdb.object);
        assert_eq!(ba.object, bb.object);
        assert_eq!(va.object, vb.object);

        let blob_bytes = std::fs::read(ba.object.path_in(&store_a).expect("ba")).expect("read ba");
        assert_eq!(blob_bytes.len(), 128);
        assert_eq!(&blob_bytes[0..4], b"DMCA");
        assert_eq!(u16::from_le_bytes([blob_bytes[4], blob_bytes[5]]), 1);
        assert_eq!(blob_bytes[6], 0); // factory
        assert_eq!(
            blob_bytes[7],
            DMCA_FLAG_HAS_EXTRINSICS | DMCA_FLAG_HAS_DISTORTION
        );
        assert_eq!(
            u32::from_le_bytes(blob_bytes[8..12].try_into().expect("seq")),
            7
        );
        assert_eq!(u16::from_le_bytes([blob_bytes[12], blob_bytes[13]]), 640);
        assert_eq!(u16::from_le_bytes([blob_bytes[14], blob_bytes[15]]), 480);
        assert_eq!(u16::from_le_bytes([blob_bytes[76], blob_bytes[77]]), 2);
        assert!(blob_bytes[78..124].iter().all(|&b| b == 0));

        let decoded = decode_dmca_v1_blob(&blob_bytes).expect("decode");
        assert_eq!(decoded.camera_id, 2);
        assert_eq!(decoded.reproj_err_milli_px, 240);

        let rep_text =
            std::fs::read_to_string(ra.object.path_in(&store_a).expect("ra")).expect("read ra");
        assert!(!rep_text.to_ascii_lowercase().contains("\"min"));
        let rep: McuCalibGateReport = serde_json::from_str(&rep_text).expect("parse rep");
        assert!(rep.pass && rep.verified);
        assert_eq!(rep.blob_size_bytes, 128);
        assert!(rep.hfov_deg > 50.0 && rep.hfov_deg < 60.0);
        assert!(rep.vfov_deg > 40.0 && rep.vfov_deg < 50.0);
    }

    #[test]
    fn fails_closed_on_invalid_intrinsics_quat_thresholds_crc_and_min_keys() {
        let caps = McuCalibThresholds {
            max_reproj_err_milli_px: 500,
            max_fov_deg: 160,
            max_focal_ratio_x100: 110,
        };

        // 1. Forbidden min key.
        let bad_min = serde_json::to_vec(&json!({
            "width": 640, "height": 480, "fx": 620.0, "fy": 620.0, "cx": 320.0, "cy": 240.0,
            "min_reproj_px": 0.1
        }))
        .expect("ser");
        let err = evaluate_mcu_calib_gate_json(&bad_min, caps).expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 2. Zero dimension.
        let bad_dim = serde_json::to_vec(&json!({
            "width": 0, "height": 480, "fx": 620.0, "fy": 620.0, "cx": 0.0, "cy": 240.0
        }))
        .expect("ser");
        let err = evaluate_mcu_calib_gate_json(&bad_dim, caps).expect_err("zero width must fail");
        assert!(err.contains("invalid image dimensions"), "{err}");

        // 3. Non-positive focal length.
        let bad_f = serde_json::to_vec(&json!({
            "width": 640, "height": 480, "fx": -10.0, "fy": 620.0, "cx": 320.0, "cy": 240.0
        }))
        .expect("ser");
        let err = evaluate_mcu_calib_gate_json(&bad_f, caps).expect_err("fx<=0 must fail");
        assert!(err.contains("invalid focal length"), "{err}");

        // 4. Principal point out of bounds.
        let bad_pp = serde_json::to_vec(&json!({
            "width": 640, "height": 480, "fx": 620.0, "fy": 620.0, "cx": 700.0, "cy": 240.0
        }))
        .expect("ser");
        let err = evaluate_mcu_calib_gate_json(&bad_pp, caps).expect_err("cx>width must fail");
        assert!(err.contains("principal point `cx`"), "{err}");

        // 5. Non-unit Q15 quaternion.
        let bad_q = serde_json::to_vec(&json!({
            "width": 640, "height": 480, "fx": 620.0, "fy": 620.0, "cx": 320.0, "cy": 240.0,
            "qx": 1000, "qy": 0, "qz": 0, "qw": 1000
        }))
        .expect("ser");
        let err = evaluate_mcu_calib_gate_json(&bad_q, caps).expect_err("non-unit quat must fail");
        assert!(err.contains("norm-squared"), "{err}");

        // 6. Reprojection error ceiling exceeded.
        let bad_err = serde_json::to_vec(&json!({
            "width": 640, "height": 480, "fx": 620.0, "fy": 620.0, "cx": 320.0, "cy": 240.0,
            "reproj_err_milli_px": 750
        }))
        .expect("ser");
        let err = evaluate_mcu_calib_gate_json(&bad_err, caps).expect_err("reproj err must fail");
        assert!(err.contains("exceeds max_reproj_err_milli_px"), "{err}");

        // 7. NaN/Inf in binary DMCA record rejected by validator & decoder.
        let nan_rec = DmcaCalibrationRecord {
            seq: 1,
            camera_id: 0,
            source: DmcaCalibrationSource::Factory,
            flags: 0,
            width: 640,
            height: 480,
            fx: f32::NAN,
            fy: 620.0,
            cx: 320.0,
            cy: 240.0,
            k1: 0.0,
            k2: 0.0,
            p1: 0.0,
            p2: 0.0,
            k3: 0.0,
            reproj_err_milli_px: 0,
            extrinsics: DmcaCameraExtrinsics::IDENTITY,
        };
        let err = encode_dmca_v1_blob(&nan_rec).expect_err("NaN must fail");
        assert!(err.contains("non-finite"), "{err}");

        // 8. Corrupt CRC-32C in calib.dmca.bin rejected by verifier.
        let ok_json = serde_json::to_vec(&json!({
            "width": 640, "height": 480, "fx": 620.0, "fy": 620.0, "cx": 320.0, "cy": 240.0,
            "reproj_err_milli_px": 150
        }))
        .expect("ser");
        let (rep, mut blob, _) = evaluate_mcu_calib_gate_json(&ok_json, caps).expect("ok");
        let rep_bytes = serde_json::to_vec(&rep).expect("ser rep");
        blob[16] ^= 0x01;
        let err = verify_mcu_calib_gate_bytes(&rep_bytes, &blob, caps)
            .expect_err("corrupt CRC must fail");
        assert!(err.contains("CRC-32C mismatch"), "{err}");
    }
}
