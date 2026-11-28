//! `gaia.firmware.boot-health-pack` & `gaia.check.boot-health-pack`: pure-Rust,
//! zero-external-tool, zero-unsafe factory A/B OTA boot-health blob generator
//! and fail-closed offline verifier (schemas `gaia.boot-health-pack` v1 /
//! `gaia.boot-health-pack-verify` v1).
//!
//! Emits a fixed `64`-byte little-endian `DMBH` v1 binary record (`boot.dmbh.bin`)
//! byte-for-byte wire-compatible with Daedalus's `#![no_std]` `McuBootHealthBlob`:
//! - `0..4`:   magic `b"DMBH"`
//! - `4..6`:   version `1u16` LE
//! - `6..8`:   reserved header flags (`0u16` LE)
//! - `8..12`:  `seq: u32` LE (`0` for factory initial confirmed blob)
//! - `12`:     `active_slot: u8` (`0` = Slot A, `1` = Slot B)
//! - `13`:     `state: u8` (`0` = Confirmed, `1` = PendingVerify, `2` = RolledBack)
//! - `14`:     `boot_attempts: u8` (`0`)
//! - `15`:     `max_boot_attempts: u8` (`>= 1`, default `3`)
//! - `16`:     `last_reset_reason: u8` (`0` = PowerOn .. `5` = OtaSwitch)
//! - `17..20`: zero padding `[0, 0, 0]`
//! - `20..24`: `rollback_count: u32` LE (`0`)
//! - `24..28`: `confirmed_image_crc32c: u32` LE (Castagnoli CRC-32C of candidate app binary)
//! - `28..32`: `pending_image_crc32c: u32` LE (`0`)
//! - `32..36`: `stable_frames_required: u32` LE (`>= 1`, default `150`)
//! - `36..60`: reserved zero tail (`24` bytes)
//! - `60..64`: trailing Castagnoli CRC-32C over bytes `0..60` (LE)
//!
//! Reproduces byte-for-byte across fresh stores under `PATH=""` and embeds
//! directly into `gaia.firmware.nvs-pack` alongside `calib_dmca`.

use crate::ota::crc32c;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const MAKE_NAME: &str = "gaia.firmware.boot-health-pack";
const CHECK_NAME: &str = "gaia.check.boot-health-pack";
const RECIPE_VERSION: u32 = 1;

const BLOB_FILE: &str = "boot.dmbh.bin";
const MANIFEST_FILE: &str = "boot-health-pack.json";
const SUMMARY_FILE: &str = "boot-health-pack.md";
const VERIFY_FILE: &str = "boot-health-pack-verify.json";

/// Schema identifier of [`BootHealthPackManifest`].
pub const BOOT_HEALTH_PACK_FORMAT: &str = "gaia.boot-health-pack";
/// Schema version of [`BootHealthPackManifest`].
pub const BOOT_HEALTH_PACK_VERSION: u32 = 1;

/// Schema identifier of [`BootHealthPackVerifyReport`].
pub const BOOT_HEALTH_PACK_VERIFY_FORMAT: &str = "gaia.boot-health-pack-verify";
/// Schema version of [`BootHealthPackVerifyReport`].
pub const BOOT_HEALTH_PACK_VERIFY_VERSION: u32 = 1;

/// 4-byte magic prefix for `DMBH` v1 boot-health blobs.
pub const DMBH_BLOB_MAGIC: [u8; 4] = *b"DMBH";
/// Wire format version for `DMBH` blobs.
pub const DMBH_BLOB_VERSION: u16 = 1;
/// Payload bytes covered by trailing Castagnoli CRC-32C (`0..60`).
pub const DMBH_BLOB_PAYLOAD_LEN: usize = 60;
/// Fixed total binary record size (`60` payload + `4` CRC-32C = `64` B LE).
pub const DMBH_BLOB_LEN: usize = 64;
/// Default maximum failed boot attempts before automatic rollback.
pub const DMBH_DEFAULT_MAX_BOOT_ATTEMPTS: u8 = 3;
/// Default consecutive fault-free frames required to confirm a pending OTA slot.
pub const DMBH_DEFAULT_STABLE_FRAMES_REQUIRED: u32 = 150;

const RESERVED_TAIL_LEN: usize = 24;

/// A/B firmware partition slot selector matching Daedalus `ConfigSlot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum BootSlot {
    A = 0,
    B = 1,
}

impl BootSlot {
    /// Decodes wire discriminant `0 | 1`.
    pub const fn from_u8(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::A),
            1 => Some(Self::B),
            _ => None,
        }
    }

    /// Parses `"A"` or `"B"` (case-insensitive).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "A" => Ok(Self::A),
            "B" => Ok(Self::B),
            other => Err(format!(
                "invalid `initial_slot` `{other}` (expected `A` or `B`)"
            )),
        }
    }

    /// Canonical single-letter label (`"A"` or `"B"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
        }
    }
}

/// Lifecycle state of the active A/B slot matching Daedalus `BootSlotState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum BootSlotState {
    Confirmed = 0,
    PendingVerify = 1,
    RolledBack = 2,
}

impl BootSlotState {
    /// Decodes wire discriminant `0..=2`.
    pub const fn from_u8(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Confirmed),
            1 => Some(Self::PendingVerify),
            2 => Some(Self::RolledBack),
            _ => None,
        }
    }

    /// Canonical snake_case label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::PendingVerify => "pending_verify",
            Self::RolledBack => "rolled_back",
        }
    }
}

/// Most recent reset cause matching Daedalus `BootResetReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum BootResetReason {
    PowerOn = 0,
    Software = 1,
    Watchdog = 2,
    Panic = 3,
    Brownout = 4,
    OtaSwitch = 5,
}

impl BootResetReason {
    /// Decodes wire discriminant `0..=5`.
    pub const fn from_u8(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::PowerOn),
            1 => Some(Self::Software),
            2 => Some(Self::Watchdog),
            3 => Some(Self::Panic),
            4 => Some(Self::Brownout),
            5 => Some(Self::OtaSwitch),
            _ => None,
        }
    }

    /// Canonical snake_case label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PowerOn => "power_on",
            Self::Software => "software",
            Self::Watchdog => "watchdog",
            Self::Panic => "panic",
            Self::Brownout => "brownout",
            Self::OtaSwitch => "ota_switch",
        }
    }
}

/// In-memory representation of a `64`-byte LE `DMBH` v1 boot-health blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmbhRecord {
    pub seq: u32,
    pub active_slot: BootSlot,
    pub state: BootSlotState,
    pub boot_attempts: u8,
    pub max_boot_attempts: u8,
    pub last_reset_reason: BootResetReason,
    pub rollback_count: u32,
    pub confirmed_image_crc32c: u32,
    pub pending_image_crc32c: u32,
    pub stable_frames_required: u32,
}

/// Deterministic factory boot-health pack receipt (`boot-health-pack.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootHealthPackManifest {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub magic: String,
    pub wire_version: u16,
    pub blob_file: String,
    pub blob_size_bytes: usize,
    pub seq: u32,
    pub active_slot: BootSlot,
    pub state: BootSlotState,
    pub boot_attempts: u8,
    pub max_boot_attempts: u8,
    pub last_reset_reason: BootResetReason,
    pub rollback_count: u32,
    pub stable_frames_required: u32,
    pub app_size_bytes: u64,
    pub app_sha256: String,
    pub confirmed_image_crc32c: String,
    pub pending_image_crc32c: String,
    pub blob_crc32c: String,
    pub blob_sha256: String,
}

/// Deterministic fail-closed offline verification report (`boot-health-pack-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootHealthPackVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub app_crc32c_exact: bool,
    pub active_slot: BootSlot,
    pub state: BootSlotState,
    pub max_boot_attempts: u8,
    pub stable_frames_required: u32,
    pub confirmed_image_crc32c: String,
    pub app_sha256: String,
    pub blob_crc32c: String,
    pub blob_sha256: String,
    pub manifest_sha256: String,
}

fn fmt_crc32(v: u32) -> String {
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
                    return Err(format!(
                        "forbidden `min` latency metric key `{loc}` is prohibited"
                    ));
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

/// Validates and encodes a [`DmbhRecord`] into an exact `64`-byte LE `DMBH` v1
/// blob with trailing Castagnoli CRC-32C.
pub fn encode_dmbh_v1(rec: &DmbhRecord) -> Result<[u8; DMBH_BLOB_LEN], String> {
    if rec.max_boot_attempts == 0 {
        return Err("`max_boot_attempts` must be >= 1".into());
    }
    if rec.stable_frames_required == 0 {
        return Err("`stable_frames_required` must be >= 1".into());
    }

    let mut out = [0u8; DMBH_BLOB_LEN];
    out[0..4].copy_from_slice(&DMBH_BLOB_MAGIC);
    out[4..6].copy_from_slice(&DMBH_BLOB_VERSION.to_le_bytes());
    out[6..8].copy_from_slice(&0u16.to_le_bytes());
    out[8..12].copy_from_slice(&rec.seq.to_le_bytes());
    out[12] = rec.active_slot as u8;
    out[13] = rec.state as u8;
    out[14] = rec.boot_attempts;
    out[15] = rec.max_boot_attempts;
    out[16] = rec.last_reset_reason as u8;
    out[17..20].copy_from_slice(&[0u8; 3]);
    out[20..24].copy_from_slice(&rec.rollback_count.to_le_bytes());
    out[24..28].copy_from_slice(&rec.confirmed_image_crc32c.to_le_bytes());
    out[28..32].copy_from_slice(&rec.pending_image_crc32c.to_le_bytes());
    out[32..36].copy_from_slice(&rec.stable_frames_required.to_le_bytes());
    out[36..36 + RESERVED_TAIL_LEN].fill(0);

    let crc = crc32c(&out[..DMBH_BLOB_PAYLOAD_LEN]);
    out[DMBH_BLOB_PAYLOAD_LEN..DMBH_BLOB_LEN].copy_from_slice(&crc.to_le_bytes());
    Ok(out)
}

/// Decodes, CRC-32C verifies, and strictly validates a `64`-byte LE `DMBH` v1 blob.
pub fn decode_dmbh_v1(frame: &[u8]) -> Result<DmbhRecord, String> {
    if frame.len() != DMBH_BLOB_LEN {
        return Err(format!(
            "`{BLOB_FILE}` length ({} B) must be exactly {DMBH_BLOB_LEN} B",
            frame.len()
        ));
    }
    if frame.iter().all(|&b| b == 0xFF) {
        return Err(format!("`{BLOB_FILE}` contains all 0xFF (erased slot)"));
    }
    let expected_crc = crc32c(&frame[..DMBH_BLOB_PAYLOAD_LEN]);
    let stored_crc = u32::from_le_bytes([frame[60], frame[61], frame[62], frame[63]]);
    if expected_crc != stored_crc {
        return Err(format!(
            "`{BLOB_FILE}` Castagnoli CRC-32C mismatch (stored {stored_crc:08x}, computed {expected_crc:08x})"
        ));
    }
    if frame[0..4] != DMBH_BLOB_MAGIC {
        return Err(format!("`{BLOB_FILE}` magic {:?} != `DMBH`", &frame[0..4]));
    }
    let version = u16::from_le_bytes([frame[4], frame[5]]);
    if version != DMBH_BLOB_VERSION {
        return Err(format!(
            "`{BLOB_FILE}` wire version {version} != {DMBH_BLOB_VERSION}"
        ));
    }
    if frame[6..8] != [0, 0] {
        return Err(format!("`{BLOB_FILE}` reserved header flags must be zero"));
    }
    let seq = u32::from_le_bytes([frame[8], frame[9], frame[10], frame[11]]);
    let active_slot = BootSlot::from_u8(frame[12]).ok_or_else(|| {
        format!(
            "`{BLOB_FILE}` invalid active_slot discriminant {}",
            frame[12]
        )
    })?;
    let state = BootSlotState::from_u8(frame[13])
        .ok_or_else(|| format!("`{BLOB_FILE}` invalid state discriminant {}", frame[13]))?;
    let boot_attempts = frame[14];
    let max_boot_attempts = frame[15];
    let last_reset_reason = BootResetReason::from_u8(frame[16]).ok_or_else(|| {
        format!(
            "`{BLOB_FILE}` invalid last_reset_reason discriminant {}",
            frame[16]
        )
    })?;
    if frame[17..20] != [0, 0, 0] {
        return Err(format!("`{BLOB_FILE}` non-zero padding bytes at 17..20"));
    }
    let rollback_count = u32::from_le_bytes([frame[20], frame[21], frame[22], frame[23]]);
    let confirmed_image_crc32c = u32::from_le_bytes([frame[24], frame[25], frame[26], frame[27]]);
    let pending_image_crc32c = u32::from_le_bytes([frame[28], frame[29], frame[30], frame[31]]);
    let stable_frames_required = u32::from_le_bytes([frame[32], frame[33], frame[34], frame[35]]);
    if frame[36..60].iter().any(|&b| b != 0) {
        return Err(format!("`{BLOB_FILE}` non-zero reserved tail at 36..60"));
    }
    if max_boot_attempts == 0 {
        return Err(format!("`{BLOB_FILE}` max_boot_attempts must be >= 1"));
    }
    if stable_frames_required == 0 {
        return Err(format!("`{BLOB_FILE}` stable_frames_required must be >= 1"));
    }

    Ok(DmbhRecord {
        seq,
        active_slot,
        state,
        boot_attempts,
        max_boot_attempts,
        last_reset_reason,
        rollback_count,
        confirmed_image_crc32c,
        pending_image_crc32c,
        stable_frames_required,
    })
}

/// Pure-Rust builder for a factory initial confirmed `boot.dmbh.bin` (`64 B`),
/// receipt `boot-health-pack.json`, and Markdown summary `boot-health-pack.md`.
pub fn pack_boot_health_blob(
    app_bytes: &[u8],
    initial_slot: BootSlot,
    max_boot_attempts: u8,
    stable_frames_required: u32,
) -> Result<([u8; DMBH_BLOB_LEN], BootHealthPackManifest, String), String> {
    if app_bytes.is_empty() {
        return Err("candidate `app_image` binary must not be empty".into());
    }
    if max_boot_attempts == 0 {
        return Err("`max_boot_attempts` must be >= 1".into());
    }
    if stable_frames_required == 0 {
        return Err("`stable_frames_required` must be >= 1".into());
    }

    let app_crc = crc32c(app_bytes);
    let app_sha256 = Digest::of_bytes(app_bytes).hex();
    let rec = DmbhRecord {
        seq: 0,
        active_slot: initial_slot,
        state: BootSlotState::Confirmed,
        boot_attempts: 0,
        max_boot_attempts,
        last_reset_reason: BootResetReason::PowerOn,
        rollback_count: 0,
        confirmed_image_crc32c: app_crc,
        pending_image_crc32c: 0,
        stable_frames_required,
    };

    let blob = encode_dmbh_v1(&rec)?;
    let decoded = decode_dmbh_v1(&blob)?;
    if decoded != rec {
        return Err("internal DMBH v1 round-trip decode mismatch".into());
    }

    let blob_crc32c = fmt_crc32(crc32c(&blob[..DMBH_BLOB_PAYLOAD_LEN]));
    let blob_sha256 = Digest::of_bytes(&blob).hex();

    let manifest = BootHealthPackManifest {
        format: BOOT_HEALTH_PACK_FORMAT.into(),
        version: BOOT_HEALTH_PACK_VERSION,
        pass: true,
        verified: true,
        magic: "DMBH".into(),
        wire_version: DMBH_BLOB_VERSION,
        blob_file: BLOB_FILE.into(),
        blob_size_bytes: DMBH_BLOB_LEN,
        seq: rec.seq,
        active_slot: rec.active_slot,
        state: rec.state,
        boot_attempts: rec.boot_attempts,
        max_boot_attempts: rec.max_boot_attempts,
        last_reset_reason: rec.last_reset_reason,
        rollback_count: rec.rollback_count,
        stable_frames_required: rec.stable_frames_required,
        app_size_bytes: app_bytes.len() as u64,
        app_sha256,
        confirmed_image_crc32c: fmt_crc32(rec.confirmed_image_crc32c),
        pending_image_crc32c: fmt_crc32(rec.pending_image_crc32c),
        blob_crc32c,
        blob_sha256,
    };
    let md = render_boot_health_pack_markdown(&manifest);
    Ok((blob, manifest, md))
}

/// Renders a deterministic, host-path-free Markdown summary for [`BootHealthPackManifest`].
pub fn render_boot_health_pack_markdown(m: &BootHealthPackManifest) -> String {
    let mut out = String::new();
    let badge = if m.pass && m.verified { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# Factory A/B Boot-Health Blob (`DMBH` v{}) — {badge}\n",
        m.wire_version
    );
    let _ = writeln!(
        out,
        "- **Slot / State:** Slot `{}` / `{}` (seq `{}`)",
        m.active_slot.as_str(),
        m.state.as_str(),
        m.seq
    );
    let _ = writeln!(
        out,
        "- **Rollback Policy:** `max_boot_attempts = {}` | `stable_frames_required = {}` | `last_reset_reason = {}`",
        m.max_boot_attempts,
        m.stable_frames_required,
        m.last_reset_reason.as_str()
    );
    let _ = writeln!(
        out,
        "- **Confirmed App Image:** {} B | CRC-32C `{}` | SHA-256 `{}`",
        m.app_size_bytes, m.confirmed_image_crc32c, m.app_sha256
    );
    let _ = writeln!(
        out,
        "- **DMBH Blob (`{}`):** {} B | CRC-32C `{}` | SHA-256 `{}`",
        m.blob_file, m.blob_size_bytes, m.blob_crc32c, m.blob_sha256
    );
    out
}

/// Pure-Rust fail-closed offline verifier for `boot.dmbh.bin`, `boot-health-pack.json`,
/// and the candidate `app_image` binary.
pub fn verify_boot_health_pack_bytes(
    blob_bytes: &[u8],
    manifest_bytes: &[u8],
    app_bytes: &[u8],
) -> Result<BootHealthPackVerifyReport, String> {
    if app_bytes.is_empty() {
        return Err("candidate `app_image` binary must not be empty".into());
    }
    let val: Value = serde_json::from_slice(manifest_bytes)
        .map_err(|e| format!("parsing {MANIFEST_FILE}: {e}"))?;
    reject_forbidden_min_keys(&val, "boot-health-pack")?;

    let m: BootHealthPackManifest =
        serde_json::from_value(val).map_err(|e| format!("deserializing {MANIFEST_FILE}: {e}"))?;
    if m.format != BOOT_HEALTH_PACK_FORMAT || m.version != BOOT_HEALTH_PACK_VERSION {
        return Err(format!(
            "{MANIFEST_FILE} has format `{}` v{}, expected `{BOOT_HEALTH_PACK_FORMAT}` v{BOOT_HEALTH_PACK_VERSION}",
            m.format, m.version
        ));
    }
    if !m.pass || !m.verified {
        return Err(format!(
            "{MANIFEST_FILE} is not passing (pass={}, verified={})",
            m.pass, m.verified
        ));
    }

    let decoded = decode_dmbh_v1(blob_bytes)?;
    if decoded.state != BootSlotState::Confirmed {
        return Err(format!(
            "factory `{BLOB_FILE}` state `{}` must be `confirmed`",
            decoded.state.as_str()
        ));
    }

    let expected_app_crc = crc32c(app_bytes);
    if decoded.confirmed_image_crc32c != expected_app_crc {
        return Err(format!(
            "`{BLOB_FILE}` confirmed_image_crc32c ({:08x}) != app_image CRC-32C ({expected_app_crc:08x})",
            decoded.confirmed_image_crc32c
        ));
    }
    let expected_app_crc_hex = fmt_crc32(expected_app_crc);
    let expected_app_sha = Digest::of_bytes(app_bytes).hex();
    let expected_blob_crc_hex = fmt_crc32(crc32c(&blob_bytes[..DMBH_BLOB_PAYLOAD_LEN]));
    let expected_blob_sha = Digest::of_bytes(blob_bytes).hex();

    if m.active_slot != decoded.active_slot
        || m.state != decoded.state
        || m.seq != decoded.seq
        || m.boot_attempts != decoded.boot_attempts
        || m.max_boot_attempts != decoded.max_boot_attempts
        || m.last_reset_reason != decoded.last_reset_reason
        || m.rollback_count != decoded.rollback_count
        || m.stable_frames_required != decoded.stable_frames_required
        || m.confirmed_image_crc32c != expected_app_crc_hex
        || m.pending_image_crc32c != fmt_crc32(decoded.pending_image_crc32c)
        || m.app_size_bytes != app_bytes.len() as u64
        || m.app_sha256 != expected_app_sha
        || m.blob_size_bytes != DMBH_BLOB_LEN
        || m.blob_crc32c != expected_blob_crc_hex
        || m.blob_sha256 != expected_blob_sha
    {
        return Err(format!(
            "{MANIFEST_FILE} metadata does not match decoded `{BLOB_FILE}` and candidate `app_image`"
        ));
    }

    Ok(BootHealthPackVerifyReport {
        format: BOOT_HEALTH_PACK_VERIFY_FORMAT.into(),
        version: BOOT_HEALTH_PACK_VERIFY_VERSION,
        pass: true,
        verified: true,
        app_crc32c_exact: true,
        active_slot: decoded.active_slot,
        state: decoded.state,
        max_boot_attempts: decoded.max_boot_attempts,
        stable_frames_required: decoded.stable_frames_required,
        confirmed_image_crc32c: expected_app_crc_hex,
        app_sha256: expected_app_sha,
        blob_crc32c: expected_blob_crc_hex,
        blob_sha256: expected_blob_sha,
        manifest_sha256: Digest::of_bytes(manifest_bytes).hex(),
    })
}

/// Pure-Rust zero-external-tool `64 B` `DMBH` v1 factory A/B boot-health blob packer.
#[node(
    id = "gaia.firmware.boot-health-pack",
    inputs(
        store,
        app_image,
        initial_slot,
        max_boot_attempts,
        stable_frames_required
    ),
    outputs(blob, report, summary)
)]
pub fn firmware_boot_health_pack(
    store: &str,
    app_image: Artifact,
    initial_slot: &str,
    max_boot_attempts: u64,
    stable_frames_required: u64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);

    let slot = BootSlot::parse(initial_slot).map_err(fail)?;
    let max_attempts = u8::try_from(max_boot_attempts).map_err(|_| {
        fail(format!(
            "`max_boot_attempts` ({max_boot_attempts}) must be in 1..=255"
        ))
    })?;
    let stable_frames = u32::try_from(stable_frames_required).map_err(|_| {
        fail(format!(
            "`stable_frames_required` ({stable_frames_required}) must fit in u32 (>= 1)"
        ))
    })?;
    if max_attempts == 0 {
        return Err(fail("`max_boot_attempts` must be >= 1".into()));
    }
    if stable_frames == 0 {
        return Err(fail("`stable_frames_required` must be >= 1".into()));
    }

    let app_obj = app_image
        .object
        .object_ref()
        .ok_or_else(|| fail("`app_image` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("initial_slot", slot.as_str())
        .config("max_boot_attempts", max_attempts.to_string())
        .config("stable_frames_required", stable_frames.to_string())
        .input("app_image", app_obj.digest)
        .finish();

    let made = Step::new(&store, cx, MAKE_NAME, key).look_up_or_make(
        &[
            ("blob", Path::new(BLOB_FILE)),
            ("report", Path::new(MANIFEST_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let app_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&app_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading app_image: {e}")))?;
            let (blob, manifest, md) =
                pack_boot_health_blob(&app_bytes, slot, max_attempts, stable_frames)
                    .map_err(fail)?;
            let mut json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;
            json.push(b'\n');

            write_file_0644(&work.dir().join(BLOB_FILE), &blob).map_err(fail)?;
            write_file_0644(&work.dir().join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), md.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("bin"),
            object: made.outputs["blob"].into(),
        },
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

/// Fail-closed verifier independently parsing `boot.dmbh.bin`, checking magic,
/// version, Castagnoli CRC-32C, enums, bounds, zero `min` keys, and confirming
/// `confirmed_image_crc32c` matches the candidate `app_image` binary.
#[node(
    id = "gaia.check.boot-health-pack",
    inputs(store, blob, manifest, app_image),
    outputs(report)
)]
pub fn check_boot_health_pack(
    store: &str,
    blob: Artifact,
    manifest: Artifact,
    app_image: Artifact,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let blob_obj = blob
        .object
        .object_ref()
        .ok_or_else(|| fail("`blob` artifact is not in the store".into()))?;
    let man_obj = manifest
        .object
        .object_ref()
        .ok_or_else(|| fail("`manifest` artifact is not in the store".into()))?;
    let app_obj = app_image
        .object
        .object_ref()
        .ok_or_else(|| fail("`app_image` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("blob", blob_obj.digest)
        .input("manifest", man_obj.digest)
        .input("app_image", app_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let blob_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&blob_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading blob: {e}")))?;
            let man_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&man_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading manifest: {e}")))?;
            let app_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&app_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading app_image: {e}")))?;

            let ver =
                verify_boot_health_pack_bytes(&blob_bytes, &man_bytes, &app_bytes).map_err(fail)?;
            let mut json = serde_json::to_vec_pretty(&ver)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            json.push(b'\n');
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
    fn encodes_exact_64b_dmbh_v1_wire_layout_and_verifies_against_app_crc32c() {
        let app = b"\xE9\x04\x02\x20factory-mcu-app-binary-image";
        let expected_crc = crc32c(app);

        let (blob, manifest, md) =
            pack_boot_health_blob(app, BootSlot::A, 3, 150).expect("pack ok");
        assert_eq!(blob.len(), 64);
        assert_eq!(&blob[0..4], b"DMBH");
        assert_eq!(u16::from_le_bytes([blob[4], blob[5]]), 1);
        assert_eq!(u16::from_le_bytes([blob[6], blob[7]]), 0);
        assert_eq!(
            u32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]),
            0
        );
        assert_eq!(blob[12], 0); // Slot A
        assert_eq!(blob[13], 0); // Confirmed
        assert_eq!(blob[14], 0); // boot_attempts
        assert_eq!(blob[15], 3); // max_boot_attempts
        assert_eq!(blob[16], 0); // PowerOn
        assert_eq!(&blob[17..20], &[0, 0, 0]);
        assert_eq!(
            u32::from_le_bytes([blob[24], blob[25], blob[26], blob[27]]),
            expected_crc
        );
        assert_eq!(
            u32::from_le_bytes([blob[32], blob[33], blob[34], blob[35]]),
            150
        );
        assert!(blob[36..60].iter().all(|&b| b == 0));
        assert_eq!(
            u32::from_le_bytes([blob[60], blob[61], blob[62], blob[63]]),
            crc32c(&blob[0..60])
        );
        assert!(md.contains("Slot `A` / `confirmed`"));

        let man_bytes = serde_json::to_vec_pretty(&manifest).expect("json");
        let ver = verify_boot_health_pack_bytes(&blob, &man_bytes, app).expect("verify ok");
        assert!(ver.verified && ver.pass && ver.app_crc32c_exact);
        assert_eq!(ver.active_slot, BootSlot::A);
        assert_eq!(ver.confirmed_image_crc32c, format!("{expected_crc:08x}"));
    }

    #[test]
    fn fails_closed_on_bad_crc_magic_version_bounds_app_mismatch_and_min_keys() {
        let app = b"factory-app-bytes";
        let (blob, manifest, _) = pack_boot_health_blob(app, BootSlot::B, 4, 200).expect("pack");
        let man_bytes = serde_json::to_vec_pretty(&manifest).expect("json");

        // 1. Zero bounds rejected.
        assert!(pack_boot_health_blob(app, BootSlot::A, 0, 150).is_err());
        assert!(pack_boot_health_blob(app, BootSlot::A, 3, 0).is_err());
        assert!(BootSlot::parse("C").is_err());

        // 2. 1-bit flip in blob rejected via CRC-32C.
        let mut flipped = blob;
        flipped[12] ^= 0x01;
        let err = verify_boot_health_pack_bytes(&flipped, &man_bytes, app)
            .expect_err("flipped blob must fail");
        assert!(err.contains("CRC-32C mismatch"), "{err}");

        // 3. Mismatched app image rejected.
        let err = verify_boot_health_pack_bytes(&blob, &man_bytes, b"different-app-bytes")
            .expect_err("app mismatch must fail");
        assert!(err.contains("confirmed_image_crc32c"), "{err}");

        // 4. All-0xFF erased slot rejected.
        let err = decode_dmbh_v1(&[0xFFu8; 64]).expect_err("erased must fail");
        assert!(err.contains("erased"), "{err}");

        // 5. Forbidden `min` key in manifest rejected.
        let mut v_min: Value = serde_json::from_slice(&man_bytes).expect("v");
        v_min["min_boot_attempts"] = serde_json::json!(1);
        let err =
            verify_boot_health_pack_bytes(&blob, &serde_json::to_vec(&v_min).expect("s"), app)
                .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");
    }
}
