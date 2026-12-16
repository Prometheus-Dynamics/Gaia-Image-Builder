//! `gaia.firmware.nvs-pack` & `gaia.check.nvs-pack`: pure-Rust,
//! zero-external-tool, zero-unsafe ESP-IDF NVS v2 partition image packer and
//! fail-closed verifier (schemas `gaia.nvs-pack` v1 / `gaia.nvs-pack-verify` v1).
//!
//! Packs a verified `128 B` `DMCA` v1 camera calibration blob (`calib.dmca.bin`)
//! plus declarative factory device-identity/config key-value entries into a
//! spec-compliant **ESP-IDF NVS v2** binary partition (`nvs.bin`, default
//! `24 KiB` = 6 × `4,096 B` pages, with at least 1 trailing erased spare page)
//! ready to be stitched directly into `gaia.firmware.flash-image-compose` under
//! `PATH=""`.
//!
//! Wire format follows the ESP-IDF NVS v2 specification:
//! - Page (`4,096 B`): `32 B` header (`state`, `seq_no`, `version = 0xFE`,
//!   19 × `0xFF`, `crc32`), `32 B` entry-state bitmap (2 bits per entry:
//!   `0b11` empty, `0b10` written, `0b00` erased), `126 × 32 B` entry slots.
//! - Entry (`32 B`): `ns_index (u8)`, `type (u8)`, `span (u8)`,
//!   `chunk_index (u8)`, `crc32 (u32 LE)`, `key ([u8; 16])`, `data ([u8; 8])`.
//! - Variable-length `STR` (`0x21`) and `BLOB_DATA` (`0x42`) span `1 + ceil(len/32)`
//!   slots with payload CRC-32; NVS v2 blobs also write a 1-slot `BLOB_IDX`
//!   (`0x48`) entry recording `total_size`, `chunk_count`, and `chunk_start`.
//! - CRC-32 uses `esp_rom_crc32_le(0xFFFF_FFFF, buf, len)` (IEEE 802.3 reflected
//!   `0xEDB8_8320`, check value `0xD202_D277` for `b"123456789"`).

use crate::ota::crc32c;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const PACK_NAME: &str = "gaia.firmware.nvs-pack";
const CHECK_NAME: &str = "gaia.check.nvs-pack";
const RECIPE_VERSION: u32 = 1;

const BIN_FILE: &str = "nvs.bin";
const MANIFEST_FILE: &str = "nvs-pack.json";
const SUMMARY_FILE: &str = "nvs-pack.md";
const VERIFY_FILE: &str = "nvs-pack-verify.json";

/// Schema identifier of [`NvsPackManifest`].
pub const NVS_PACK_FORMAT: &str = "gaia.nvs-pack";
/// Schema version of [`NvsPackManifest`].
pub const NVS_PACK_VERSION: u32 = 1;

/// Schema identifier of [`NvsPackVerifyReport`].
pub const NVS_PACK_VERIFY_FORMAT: &str = "gaia.nvs-pack-verify";
/// Schema version of [`NvsPackVerifyReport`].
pub const NVS_PACK_VERIFY_VERSION: u32 = 1;

/// ESP-IDF NVS flash page size in bytes (`4 KiB`).
pub const NVS_PAGE_SIZE: usize = 4096;
/// NVS page header size in bytes.
pub const NVS_HEADER_LEN: usize = 32;
/// NVS page entry-state bitmap size in bytes.
pub const NVS_BITMAP_LEN: usize = 32;
/// Single NVS entry slot size in bytes.
pub const NVS_ENTRY_SIZE: usize = 32;
/// Entry slots per 4 KiB NVS page (`(4096 - 64) / 32 = 126`).
pub const NVS_ENTRIES_PER_PAGE: usize = 126;
/// Minimum valid ESP-IDF NVS partition size (`3` pages = `12 KiB`).
pub const NVS_MIN_PARTITION_PAGES: usize = 3;
/// Default factory NVS partition size (`6` pages = `24 KiB`).
pub const NVS_DEFAULT_PARTITION_SIZE: usize = 6 * NVS_PAGE_SIZE;

/// ESP-IDF NVS v2 format version byte.
pub const NVS_VERSION_V2: u8 = 0xFE;
/// Page state: uninitialized/erased (all `0xFF`).
pub const NVS_PAGE_STATE_UNINITIALIZED: u32 = 0xFFFF_FFFF;
/// Page state: active writable page.
pub const NVS_PAGE_STATE_ACTIVE: u32 = 0xFFFF_FFFE;
/// Page state: full page (spilled to subsequent page).
pub const NVS_PAGE_STATE_FULL: u32 = 0xFFFF_FFFC;

/// Entry datatype codes per ESP-IDF NVS v2 specification.
pub const NVS_TYPE_U8: u8 = 0x01;
pub const NVS_TYPE_I8: u8 = 0x11;
pub const NVS_TYPE_U16: u8 = 0x02;
pub const NVS_TYPE_I16: u8 = 0x12;
pub const NVS_TYPE_U32: u8 = 0x04;
pub const NVS_TYPE_I32: u8 = 0x14;
pub const NVS_TYPE_U64: u8 = 0x08;
pub const NVS_TYPE_I64: u8 = 0x18;
pub const NVS_TYPE_STR: u8 = 0x21;
pub const NVS_TYPE_BLOB_DATA: u8 = 0x42;
pub const NVS_TYPE_BLOB_IDX: u8 = 0x48;

const DMCA_MAGIC: [u8; 4] = *b"DMCA";
const DMCA_LEN: usize = 128;
const NVS_CRC32_POLY_REFLECTED: u32 = 0xEDB8_8320;
const CHUNK_ANY: u8 = 0xFF;

/// Computes the exact ESP-IDF NVS CRC-32 (`esp_rom_crc32_le(0xFFFF_FFFF, buf, len)`
/// == Python `zlib.crc32(buf, 0xFFFFFFFF) & 0xFFFFFFFF`).
/// Check value for `b"123456789"` is `0xD202_D277`.
pub const fn nvs_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0u32; // ~0xFFFF_FFFF
    let mut i = 0;
    while i < bytes.len() {
        crc ^= bytes[i] as u32;
        let mut bit = 0;
        while bit < 8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (NVS_CRC32_POLY_REFLECTED & mask);
            bit += 1;
        }
        i += 1;
    }
    !crc
}

/// Typed value stored in an ESP-IDF NVS v2 namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NvsValue {
    U8(u8),
    I8(i8),
    U16(u16),
    I16(i16),
    U32(u32),
    I32(i32),
    U64(u64),
    I64(i64),
    Str(String),
    Blob(Vec<u8>),
}

impl NvsValue {
    fn type_label(&self) -> &'static str {
        match self {
            Self::U8(_) => "u8",
            Self::I8(_) => "i8",
            Self::U16(_) => "u16",
            Self::I16(_) => "i16",
            Self::U32(_) => "u32",
            Self::I32(_) => "i32",
            Self::U64(_) => "u64",
            Self::I64(_) => "i64",
            Self::Str(_) => "str",
            Self::Blob(_) => "blob",
        }
    }

    fn payload_len(&self) -> usize {
        match self {
            Self::U8(_) | Self::I8(_) => 1,
            Self::U16(_) | Self::I16(_) => 2,
            Self::U32(_) | Self::I32(_) => 4,
            Self::U64(_) | Self::I64(_) => 8,
            Self::Str(s) => s.len() + 1,
            Self::Blob(b) => b.len(),
        }
    }
}

/// One parsed/packed NVS entry recorded in [`NvsPackManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvsPackedEntrySummary {
    pub namespace: String,
    pub key: String,
    pub value_type: String,
    pub size_bytes: usize,
    pub sha256: String,
}

/// Deterministic ESP-IDF NVS v2 partition manifest (`nvs-pack.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvsPackManifest {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub nvs_format_version: u8,
    pub namespace: String,
    pub calib_key: String,
    pub bin_file: String,
    pub partition_size_bytes: usize,
    pub page_size_bytes: usize,
    pub page_count: usize,
    pub active_pages: usize,
    pub full_pages: usize,
    pub empty_spare_pages: usize,
    pub entry_count: usize,
    pub calib_dmca_size_bytes: usize,
    pub calib_dmca_crc32c: String,
    pub calib_dmca_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_dmbh_size_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_dmbh_crc32c: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_dmbh_sha256: Option<String>,
    pub nvs_sha256: String,
    pub nvs_crc32c: String,
    pub entries: Vec<NvsPackedEntrySummary>,
}

/// Deterministic fail-closed offline verification report (`nvs-pack-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvsPackVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub calib_roundtrip_exact: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_roundtrip_exact: Option<bool>,
    pub namespace: String,
    pub calib_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_key: Option<String>,
    pub partition_size_bytes: usize,
    pub page_count: usize,
    pub active_pages: usize,
    pub full_pages: usize,
    pub empty_spare_pages: usize,
    pub entry_count: usize,
    pub calib_dmca_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_dmbh_sha256: Option<String>,
    pub nvs_sha256: String,
    pub nvs_crc32c: String,
    pub manifest_sha256: String,
}

/// Decoded contents of an ESP-IDF NVS v2 partition binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedNvsPartition {
    pub page_count: usize,
    pub active_pages: usize,
    pub full_pages: usize,
    pub empty_spare_pages: usize,
    pub namespaces: BTreeMap<String, u8>,
    pub entries: BTreeMap<(String, String), NvsValue>,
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
                        "forbidden `min` key `{loc}` is prohibited in NVS manifest JSON"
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

fn validate_nvs_name(label: &str, name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 15 {
        return Err(format!(
            "NVS {label} `{name}` length {} must be in 1..=15 bytes",
            name.len()
        ));
    }
    if !name.is_ascii() || name.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7F) {
        return Err(format!(
            "NVS {label} `{name}` must contain printable ASCII characters only"
        ));
    }
    Ok(())
}

fn encode_nvs_key(name: &str) -> [u8; 16] {
    let mut key = [0u8; 16];
    let b = name.as_bytes();
    key[..b.len()].copy_from_slice(b);
    key
}

fn decode_nvs_key(raw: &[u8]) -> Result<String, String> {
    let nul_pos = raw
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| "NVS entry key is missing NUL terminator".to_string())?;
    if nul_pos == 0 || nul_pos > 15 {
        return Err(format!("NVS entry key length {nul_pos} outside 1..=15"));
    }
    if raw[nul_pos..].iter().any(|&b| b != 0) {
        return Err("NVS entry key has non-zero bytes after NUL terminator".into());
    }
    let s = std::str::from_utf8(&raw[..nul_pos])
        .map_err(|_| "NVS entry key is not valid UTF-8".to_string())?;
    validate_nvs_name("key", s)?;
    Ok(s.to_string())
}

fn entry_crc32(entry: &[u8; NVS_ENTRY_SIZE]) -> u32 {
    let mut buf = [0u8; 28];
    buf[0..4].copy_from_slice(&entry[0..4]);
    buf[4..28].copy_from_slice(&entry[8..32]);
    nvs_crc32(&buf)
}

fn validate_dmca_blob(blob: &[u8]) -> Result<u32, String> {
    if blob.len() != DMCA_LEN {
        return Err(format!(
            "`calib_dmca_bin` length ({} B) != required {DMCA_LEN} B",
            blob.len()
        ));
    }
    if blob[0..4] != DMCA_MAGIC {
        return Err(format!(
            "`calib_dmca_bin` invalid magic {:?}, expected {:?}",
            &blob[0..4],
            DMCA_MAGIC
        ));
    }
    let version = u16::from_le_bytes([blob[4], blob[5]]);
    if version != 1 {
        return Err(format!(
            "`calib_dmca_bin` unsupported version {version} (expected 1)"
        ));
    }
    let calc = crc32c(&blob[..124]);
    let stored = u32::from_le_bytes([blob[124], blob[125], blob[126], blob[127]]);
    if calc != stored {
        return Err(format!(
            "`calib_dmca_bin` Castagnoli CRC-32C mismatch (stored {stored:08x}, computed {calc:08x})"
        ));
    }
    Ok(calc)
}

fn decode_hex_bytes(hex: &str) -> Result<Vec<u8>, String> {
    let clean = hex.trim();
    if !clean.len().is_multiple_of(2) {
        return Err("hex blob string must have even length".into());
    }
    let bytes = clean.as_bytes();
    let hex_val = |b: u8| -> Result<u8, String> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(format!("invalid hex byte `{}`", b as char)),
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for i in 0..bytes.len() / 2 {
        let hi = hex_val(bytes[2 * i])?;
        let lo = hex_val(bytes[2 * i + 1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn value_digest_sha256(val: &NvsValue) -> String {
    match val {
        NvsValue::U8(v) => Digest::of_bytes(&[*v]).hex(),
        NvsValue::I8(v) => Digest::of_bytes(&[*v as u8]).hex(),
        NvsValue::U16(v) => Digest::of_bytes(&v.to_le_bytes()).hex(),
        NvsValue::I16(v) => Digest::of_bytes(&v.to_le_bytes()).hex(),
        NvsValue::U32(v) => Digest::of_bytes(&v.to_le_bytes()).hex(),
        NvsValue::I32(v) => Digest::of_bytes(&v.to_le_bytes()).hex(),
        NvsValue::U64(v) => Digest::of_bytes(&v.to_le_bytes()).hex(),
        NvsValue::I64(v) => Digest::of_bytes(&v.to_le_bytes()).hex(),
        NvsValue::Str(s) => Digest::of_bytes(s.as_bytes()).hex(),
        NvsValue::Blob(b) => Digest::of_bytes(b).hex(),
    }
}

/// Parsed factory NVS provisioning specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NvsProvisionSpec {
    pub namespace: String,
    pub calib_key: String,
    pub kv: BTreeMap<String, NvsValue>,
}

/// Parses a declarative factory key-value JSON manifest, rejecting forbidden
/// `min` keys and invalid NVS key/namespace names fail-closed.
pub fn parse_nvs_kv_manifest(
    raw_json: &[u8],
    calib_dmca_bin: &[u8],
) -> Result<NvsProvisionSpec, String> {
    validate_dmca_blob(calib_dmca_bin)?;
    let val: Value =
        serde_json::from_slice(raw_json).map_err(|e| format!("parsing NVS kv manifest: {e}"))?;
    reject_forbidden_min_keys(&val, "")?;

    let obj = val
        .as_object()
        .ok_or_else(|| "NVS kv manifest root must be a JSON object".to_string())?;

    let namespace = obj
        .get("namespace")
        .and_then(Value::as_str)
        .unwrap_or("factory")
        .to_string();
    validate_nvs_name("namespace", &namespace)?;

    let calib_key = obj
        .get("calib_key")
        .and_then(Value::as_str)
        .unwrap_or("calib_dmca")
        .to_string();
    validate_nvs_name("calib_key", &calib_key)?;

    let mut kv = BTreeMap::new();
    kv.insert(calib_key.clone(), NvsValue::Blob(calib_dmca_bin.to_vec()));

    for opt_str_key in ["device_role", "device_id"] {
        if let Some(v) = obj.get(opt_str_key) {
            let s = v
                .as_str()
                .ok_or_else(|| format!("NVS field `{opt_str_key}` must be a string"))?;
            if kv.contains_key(opt_str_key) {
                return Err(format!("duplicate NVS key `{opt_str_key}`"));
            }
            kv.insert(opt_str_key.to_string(), NvsValue::Str(s.to_string()));
        }
    }

    if let Some(entries) = obj.get("entries") {
        let arr = entries
            .as_array()
            .ok_or_else(|| "NVS `entries` must be a JSON array".to_string())?;
        for (i, item) in arr.iter().enumerate() {
            let eobj = item
                .as_object()
                .ok_or_else(|| format!("NVS entries[{i}] must be an object"))?;
            let key = eobj
                .get("key")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("NVS entries[{i}] missing string `key`"))?;
            validate_nvs_name("key", key)?;
            if kv.contains_key(key) {
                return Err(format!("duplicate NVS key `{key}`"));
            }
            let ty = eobj
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("NVS entries[{i}] missing string `type`"))?;
            let raw_v = eobj
                .get("value")
                .ok_or_else(|| format!("NVS entries[{i}] missing `value`"))?;

            let parsed_val = match ty {
                "u8" => {
                    let n = raw_v
                        .as_u64()
                        .ok_or_else(|| format!("key `{key}` u8 expects non-negative int"))?;
                    NvsValue::U8(u8::try_from(n).map_err(|_| format!("key `{key}` exceeds u8"))?)
                }
                "i8" => {
                    let n = raw_v
                        .as_i64()
                        .ok_or_else(|| format!("key `{key}` i8 expects integer"))?;
                    NvsValue::I8(i8::try_from(n).map_err(|_| format!("key `{key}` exceeds i8"))?)
                }
                "u16" => {
                    let n = raw_v
                        .as_u64()
                        .ok_or_else(|| format!("key `{key}` u16 expects non-negative int"))?;
                    NvsValue::U16(u16::try_from(n).map_err(|_| format!("key `{key}` exceeds u16"))?)
                }
                "i16" => {
                    let n = raw_v
                        .as_i64()
                        .ok_or_else(|| format!("key `{key}` i16 expects integer"))?;
                    NvsValue::I16(i16::try_from(n).map_err(|_| format!("key `{key}` exceeds i16"))?)
                }
                "u32" => {
                    let n = raw_v
                        .as_u64()
                        .ok_or_else(|| format!("key `{key}` u32 expects non-negative int"))?;
                    NvsValue::U32(u32::try_from(n).map_err(|_| format!("key `{key}` exceeds u32"))?)
                }
                "i32" => {
                    let n = raw_v
                        .as_i64()
                        .ok_or_else(|| format!("key `{key}` i32 expects integer"))?;
                    NvsValue::I32(i32::try_from(n).map_err(|_| format!("key `{key}` exceeds i32"))?)
                }
                "u64" => {
                    let n = raw_v
                        .as_u64()
                        .ok_or_else(|| format!("key `{key}` u64 expects non-negative int"))?;
                    NvsValue::U64(n)
                }
                "i64" => {
                    let n = raw_v
                        .as_i64()
                        .ok_or_else(|| format!("key `{key}` i64 expects integer"))?;
                    NvsValue::I64(n)
                }
                "str" => {
                    let s = raw_v
                        .as_str()
                        .ok_or_else(|| format!("key `{key}` str expects string"))?;
                    if s.contains('\0') {
                        return Err(format!("key `{key}` str must not contain NUL bytes"));
                    }
                    NvsValue::Str(s.to_string())
                }
                "blob" | "blob_hex" => {
                    let h = raw_v
                        .as_str()
                        .ok_or_else(|| format!("key `{key}` blob expects hex string"))?;
                    NvsValue::Blob(decode_hex_bytes(h)?)
                }
                other => {
                    return Err(format!("key `{key}` unsupported NVS entry type `{other}`"));
                }
            };
            kv.insert(key.to_string(), parsed_val);
        }
    }

    Ok(NvsProvisionSpec {
        namespace,
        calib_key,
        kv,
    })
}

struct NvsPageBuilder {
    buf: [u8; NVS_PAGE_SIZE],
    seq_no: u32,
    next_slot: usize,
}

impl NvsPageBuilder {
    fn new(seq_no: u32) -> Self {
        let mut buf = [0xFFu8; NVS_PAGE_SIZE];
        buf[0..4].copy_from_slice(&NVS_PAGE_STATE_ACTIVE.to_le_bytes());
        buf[4..8].copy_from_slice(&seq_no.to_le_bytes());
        buf[8] = NVS_VERSION_V2;
        let hdr_crc = nvs_crc32(&buf[4..28]);
        buf[28..32].copy_from_slice(&hdr_crc.to_le_bytes());
        Self {
            buf,
            seq_no,
            next_slot: 0,
        }
    }

    fn remaining_slots(&self) -> usize {
        NVS_ENTRIES_PER_PAGE - self.next_slot
    }

    fn mark_written(&mut self, slot: usize) {
        let byte_idx = NVS_HEADER_LEN + (slot / 4);
        let shift = (slot % 4) * 2;
        // 0b11 (empty) -> 0b10 (written): clear bit 0 of the 2-bit pair.
        self.buf[byte_idx] &= !(1u8 << shift);
    }

    fn write_entry_slot(&mut self, entry: &[u8; NVS_ENTRY_SIZE]) {
        let slot = self.next_slot;
        let off = NVS_HEADER_LEN + NVS_BITMAP_LEN + slot * NVS_ENTRY_SIZE;
        self.buf[off..off + NVS_ENTRY_SIZE].copy_from_slice(entry);
        self.mark_written(slot);
        self.next_slot += 1;
    }

    fn write_data_slots(&mut self, payload: &[u8]) {
        let data_slots = payload.len().div_ceil(NVS_ENTRY_SIZE);
        for s in 0..data_slots {
            let mut block = [0xFFu8; NVS_ENTRY_SIZE];
            let start = s * NVS_ENTRY_SIZE;
            let end = (start + NVS_ENTRY_SIZE).min(payload.len());
            block[..end - start].copy_from_slice(&payload[start..end]);
            self.write_entry_slot(&block);
        }
    }

    fn mark_full(&mut self) {
        self.buf[0..4].copy_from_slice(&NVS_PAGE_STATE_FULL.to_le_bytes());
    }
}

struct NvsWriter {
    max_data_pages: usize,
    pages: Vec<NvsPageBuilder>,
}

impl NvsWriter {
    fn new(total_pages: usize) -> Result<Self, String> {
        if total_pages < NVS_MIN_PARTITION_PAGES {
            return Err(format!(
                "NVS partition must have at least {NVS_MIN_PARTITION_PAGES} pages (12 KiB), got {total_pages}"
            ));
        }
        Ok(Self {
            // Reserve at least 1 trailing uninitialized spare page per ESP-IDF NVS spec.
            max_data_pages: total_pages - 1,
            pages: vec![NvsPageBuilder::new(0)],
        })
    }

    fn ensure_slots(&mut self, needed: usize) -> Result<&mut NvsPageBuilder, String> {
        if needed == 0 || needed > NVS_ENTRIES_PER_PAGE {
            return Err(format!(
                "NVS entry span {needed} exceeds single-page limit {NVS_ENTRIES_PER_PAGE}"
            ));
        }
        let fits = self
            .pages
            .last()
            .map(|p| p.remaining_slots() >= needed)
            .unwrap_or(false);
        if !fits {
            if self.pages.len() >= self.max_data_pages {
                return Err(format!(
                    "NVS partition full: cannot allocate {needed} slots while keeping 1 spare page (max data pages = {})",
                    self.max_data_pages
                ));
            }
            let next_seq = self.pages.last().map(|p| p.seq_no + 1).unwrap_or(0);
            if let Some(prev) = self.pages.last_mut() {
                prev.mark_full();
            }
            self.pages.push(NvsPageBuilder::new(next_seq));
        }
        self.pages
            .last_mut()
            .ok_or_else(|| "NVS writer page list empty".to_string())
    }

    fn write_primitive(
        &mut self,
        ns_index: u8,
        datatype: u8,
        key: &str,
        data: [u8; 8],
    ) -> Result<(), String> {
        let mut entry = [0xFFu8; NVS_ENTRY_SIZE];
        entry[0] = ns_index;
        entry[1] = datatype;
        entry[2] = 1; // span
        entry[3] = CHUNK_ANY;
        entry[8..24].copy_from_slice(&encode_nvs_key(key));
        entry[24..32].copy_from_slice(&data);
        let crc = entry_crc32(&entry);
        entry[4..8].copy_from_slice(&crc.to_le_bytes());
        let page = self.ensure_slots(1)?;
        page.write_entry_slot(&entry);
        Ok(())
    }

    fn write_str(&mut self, ns_index: u8, key: &str, s: &str) -> Result<(), String> {
        let mut payload = Vec::with_capacity(s.len() + 1);
        payload.extend_from_slice(s.as_bytes());
        payload.push(0);
        let data_slots = payload.len().div_ceil(NVS_ENTRY_SIZE);
        let span = 1 + data_slots;
        if span > NVS_ENTRIES_PER_PAGE {
            return Err(format!(
                "NVS string key `{key}` length {} exceeds single-page capacity",
                payload.len()
            ));
        }
        let size_u16 =
            u16::try_from(payload.len()).map_err(|_| format!("NVS string `{key}` exceeds u16"))?;
        let data_crc = nvs_crc32(&payload);
        let mut entry = [0xFFu8; NVS_ENTRY_SIZE];
        entry[0] = ns_index;
        entry[1] = NVS_TYPE_STR;
        entry[2] = span as u8;
        entry[3] = CHUNK_ANY;
        entry[8..24].copy_from_slice(&encode_nvs_key(key));
        entry[24..26].copy_from_slice(&size_u16.to_le_bytes());
        entry[26..28].copy_from_slice(&[0xFF, 0xFF]);
        entry[28..32].copy_from_slice(&data_crc.to_le_bytes());
        let crc = entry_crc32(&entry);
        entry[4..8].copy_from_slice(&crc.to_le_bytes());

        let page = self.ensure_slots(span)?;
        page.write_entry_slot(&entry);
        page.write_data_slots(&payload);
        Ok(())
    }

    fn write_blob_v2(&mut self, ns_index: u8, key: &str, blob: &[u8]) -> Result<(), String> {
        // Max single chunk fits in one page: (126 - 1) * 32 = 4000 bytes.
        let max_chunk_bytes = (NVS_ENTRIES_PER_PAGE - 1) * NVS_ENTRY_SIZE;
        let total_size = u32::try_from(blob.len())
            .map_err(|_| format!("NVS blob `{key}` length exceeds u32"))?;

        let mut offset = 0usize;
        let mut chunk_idx = 0u8;
        let chunk_start = 0u8;

        // Even a 0-byte blob emits 1 BLOB_DATA chunk + 1 BLOB_IDX in NVS v2.
        loop {
            let rem = blob.len() - offset;
            // Choose chunk size fitting current page if at least 1 data slot remains, else roll page.
            let avail_slots = self
                .pages
                .last()
                .map(NvsPageBuilder::remaining_slots)
                .unwrap_or(0);
            let max_here = if avail_slots >= 2 {
                (avail_slots - 1) * NVS_ENTRY_SIZE
            } else {
                0
            };
            let take = if rem == 0 {
                0
            } else if max_here >= rem {
                rem
            } else if max_here >= NVS_ENTRY_SIZE && rem > max_chunk_bytes {
                max_here
            } else {
                rem.min(max_chunk_bytes)
            };
            let chunk = &blob[offset..offset + take];
            let data_slots = chunk.len().div_ceil(NVS_ENTRY_SIZE);
            let span = 1 + data_slots;
            let size_u16 = u16::try_from(chunk.len())
                .map_err(|_| format!("NVS blob `{key}` chunk exceeds u16"))?;
            let data_crc = nvs_crc32(chunk);

            let mut entry = [0xFFu8; NVS_ENTRY_SIZE];
            entry[0] = ns_index;
            entry[1] = NVS_TYPE_BLOB_DATA;
            entry[2] = span as u8;
            entry[3] = chunk_idx;
            entry[8..24].copy_from_slice(&encode_nvs_key(key));
            entry[24..26].copy_from_slice(&size_u16.to_le_bytes());
            entry[26..28].copy_from_slice(&[0xFF, 0xFF]);
            entry[28..32].copy_from_slice(&data_crc.to_le_bytes());
            let crc = entry_crc32(&entry);
            entry[4..8].copy_from_slice(&crc.to_le_bytes());

            let page = self.ensure_slots(span)?;
            page.write_entry_slot(&entry);
            page.write_data_slots(chunk);

            offset += take;
            chunk_idx = chunk_idx
                .checked_add(1)
                .ok_or_else(|| format!("NVS blob `{key}` exceeds 127 chunks"))?;
            if offset >= blob.len() {
                break;
            }
        }

        // Write BLOB_IDX (1 slot, chunk_index = 0xFF).
        let mut idx_data = [0xFFu8; 8];
        idx_data[0..4].copy_from_slice(&total_size.to_le_bytes());
        idx_data[4] = chunk_idx; // chunk_count
        idx_data[5] = chunk_start;
        self.write_primitive(ns_index, NVS_TYPE_BLOB_IDX, key, idx_data)
    }

    fn finish(self, total_pages: usize) -> (Vec<u8>, usize, usize, usize) {
        let mut out = vec![0xFFu8; total_pages * NVS_PAGE_SIZE];
        let mut active_pages = 0usize;
        let mut full_pages = 0usize;
        for (i, page) in self.pages.iter().enumerate() {
            let off = i * NVS_PAGE_SIZE;
            out[off..off + NVS_PAGE_SIZE].copy_from_slice(&page.buf);
            let state = u32::from_le_bytes([page.buf[0], page.buf[1], page.buf[2], page.buf[3]]);
            if state == NVS_PAGE_STATE_FULL {
                full_pages += 1;
            } else {
                active_pages += 1;
            }
        }
        let empty_spare_pages = total_pages - self.pages.len();
        (out, active_pages, full_pages, empty_spare_pages)
    }
}

/// Packs an [`NvsProvisionSpec`] into a spec-compliant ESP-IDF NVS v2 binary
/// partition (`nvs.bin`), deterministic [`NvsPackManifest`], and Markdown
/// summary (`nvs-pack.md`).
pub fn pack_nvs_v2_partition(
    spec: &NvsProvisionSpec,
    calib_dmca_bin: &[u8],
    partition_size_bytes: usize,
) -> Result<(Vec<u8>, NvsPackManifest, String), String> {
    pack_nvs_v2_partition_with_boot(spec, calib_dmca_bin, None, partition_size_bytes)
}

/// Packs an [`NvsProvisionSpec`] plus optional `64 B` `DMBH` v1 boot-health blob
/// (embedded under NVS key `boot_dmbh` alongside `calib_dmca`) into a
/// spec-compliant ESP-IDF NVS v2 partition binary.
pub fn pack_nvs_v2_partition_with_boot(
    spec: &NvsProvisionSpec,
    calib_dmca_bin: &[u8],
    boot_dmbh_bin: Option<&[u8]>,
    partition_size_bytes: usize,
) -> Result<(Vec<u8>, NvsPackManifest, String), String> {
    let calib_crc = validate_dmca_blob(calib_dmca_bin)?;
    let mut kv = spec.kv.clone();
    let (boot_key, boot_dmbh_size_bytes, boot_dmbh_crc32c, boot_dmbh_sha256) =
        if let Some(boot_bytes) = boot_dmbh_bin {
            crate::boot_health_pack::decode_dmbh_v1(boot_bytes)?;
            let bkey = "boot_dmbh".to_string();
            if bkey == spec.calib_key {
                return Err("`boot_dmbh` key collides with `calib_key`".into());
            }
            if kv
                .insert(bkey.clone(), NvsValue::Blob(boot_bytes.to_vec()))
                .is_some()
            {
                return Err("duplicate NVS key `boot_dmbh` in kv_manifest".into());
            }
            let bcrc = crc32c(&boot_bytes[..crate::boot_health_pack::DMBH_BLOB_PAYLOAD_LEN]);
            (
                Some(bkey),
                Some(boot_bytes.len()),
                Some(fmt_crc32(bcrc)),
                Some(Digest::of_bytes(boot_bytes).hex()),
            )
        } else {
            (None, None, None, None)
        };
    let part_size = if partition_size_bytes == 0 {
        NVS_DEFAULT_PARTITION_SIZE
    } else {
        partition_size_bytes
    };
    if !part_size.is_multiple_of(NVS_PAGE_SIZE) {
        return Err(format!(
            "NVS partition_size_bytes ({part_size}) must be a multiple of {NVS_PAGE_SIZE}"
        ));
    }
    let page_count = part_size / NVS_PAGE_SIZE;
    let mut writer = NvsWriter::new(page_count)?;

    // Namespace 1 definition (ns_index = 0, type = U8, data[0] = 1).
    let ns_id = 1u8;
    let mut ns_data = [0xFFu8; 8];
    ns_data[0] = ns_id;
    writer.write_primitive(0, NVS_TYPE_U8, &spec.namespace, ns_data)?;

    let mut entry_summaries = Vec::with_capacity(kv.len());
    for (key, val) in &kv {
        validate_nvs_name("key", key)?;
        match val {
            NvsValue::U8(v) => {
                let mut d = [0xFFu8; 8];
                d[0] = *v;
                writer.write_primitive(ns_id, NVS_TYPE_U8, key, d)?;
            }
            NvsValue::I8(v) => {
                let mut d = [0xFFu8; 8];
                d[0] = *v as u8;
                writer.write_primitive(ns_id, NVS_TYPE_I8, key, d)?;
            }
            NvsValue::U16(v) => {
                let mut d = [0xFFu8; 8];
                d[0..2].copy_from_slice(&v.to_le_bytes());
                writer.write_primitive(ns_id, NVS_TYPE_U16, key, d)?;
            }
            NvsValue::I16(v) => {
                let mut d = [0xFFu8; 8];
                d[0..2].copy_from_slice(&v.to_le_bytes());
                writer.write_primitive(ns_id, NVS_TYPE_I16, key, d)?;
            }
            NvsValue::U32(v) => {
                let mut d = [0xFFu8; 8];
                d[0..4].copy_from_slice(&v.to_le_bytes());
                writer.write_primitive(ns_id, NVS_TYPE_U32, key, d)?;
            }
            NvsValue::I32(v) => {
                let mut d = [0xFFu8; 8];
                d[0..4].copy_from_slice(&v.to_le_bytes());
                writer.write_primitive(ns_id, NVS_TYPE_I32, key, d)?;
            }
            NvsValue::U64(v) => {
                writer.write_primitive(ns_id, NVS_TYPE_U64, key, v.to_le_bytes())?;
            }
            NvsValue::I64(v) => {
                writer.write_primitive(ns_id, NVS_TYPE_I64, key, v.to_le_bytes())?;
            }
            NvsValue::Str(s) => {
                writer.write_str(ns_id, key, s)?;
            }
            NvsValue::Blob(b) => {
                writer.write_blob_v2(ns_id, key, b)?;
            }
        }
        entry_summaries.push(NvsPackedEntrySummary {
            namespace: spec.namespace.clone(),
            key: key.clone(),
            value_type: val.type_label().to_string(),
            size_bytes: val.payload_len(),
            sha256: value_digest_sha256(val),
        });
    }

    let (nvs_bin, active_pages, full_pages, empty_spare_pages) = writer.finish(page_count);
    let nvs_sha256 = Digest::of_bytes(&nvs_bin).hex();
    let nvs_crc32c = fmt_crc32(crc32c(&nvs_bin));
    let calib_dmca_sha256 = Digest::of_bytes(calib_dmca_bin).hex();

    let manifest = NvsPackManifest {
        format: NVS_PACK_FORMAT.into(),
        version: NVS_PACK_VERSION,
        pass: true,
        verified: true,
        nvs_format_version: 2,
        namespace: spec.namespace.clone(),
        calib_key: spec.calib_key.clone(),
        bin_file: BIN_FILE.into(),
        partition_size_bytes: part_size,
        page_size_bytes: NVS_PAGE_SIZE,
        page_count,
        active_pages,
        full_pages,
        empty_spare_pages,
        entry_count: entry_summaries.len(),
        calib_dmca_size_bytes: calib_dmca_bin.len(),
        calib_dmca_crc32c: fmt_crc32(calib_crc),
        calib_dmca_sha256,
        boot_key,
        boot_dmbh_size_bytes,
        boot_dmbh_crc32c,
        boot_dmbh_sha256,
        nvs_sha256,
        nvs_crc32c,
        entries: entry_summaries,
    };
    let summary = render_nvs_pack_markdown(&manifest);
    Ok((nvs_bin, manifest, summary))
}

/// Independently parses and CRC-32-verifies every page header, entry bitmap,
/// entry CRC-32, and blob/string payload CRC-32 inside an ESP-IDF NVS v2
/// partition binary fail-closed.
pub fn parse_and_verify_nvs_v2(nvs_bytes: &[u8]) -> Result<DecodedNvsPartition, String> {
    if nvs_bytes.len() < NVS_MIN_PARTITION_PAGES * NVS_PAGE_SIZE
        || !nvs_bytes.len().is_multiple_of(NVS_PAGE_SIZE)
    {
        return Err(format!(
            "`{BIN_FILE}` length ({} B) must be a multiple of {NVS_PAGE_SIZE} B and >= {} B",
            nvs_bytes.len(),
            NVS_MIN_PARTITION_PAGES * NVS_PAGE_SIZE
        ));
    }

    let page_count = nvs_bytes.len() / NVS_PAGE_SIZE;
    let mut active_pages = 0usize;
    let mut full_pages = 0usize;
    let mut empty_spare_pages = 0usize;
    let mut expected_seq = 0u32;

    let mut ns_by_id: BTreeMap<u8, String> = BTreeMap::new();
    let mut namespaces: BTreeMap<String, u8> = BTreeMap::new();
    let mut raw_entries: Vec<(u8, String, NvsValue)> = Vec::new();
    let mut blob_chunks: BTreeMap<(u8, String, u8), Vec<u8>> = BTreeMap::new();
    let mut blob_indices: Vec<(u8, String, u32, u8, u8)> = Vec::new();

    for p_idx in 0..page_count {
        let page = &nvs_bytes[p_idx * NVS_PAGE_SIZE..(p_idx + 1) * NVS_PAGE_SIZE];
        let state = u32::from_le_bytes([page[0], page[1], page[2], page[3]]);

        if state == NVS_PAGE_STATE_UNINITIALIZED {
            if page.iter().any(|&b| b != 0xFF) {
                return Err(format!(
                    "NVS page {p_idx} is UNINITIALIZED but contains non-0xFF bytes"
                ));
            }
            empty_spare_pages += 1;
            continue;
        }

        if state == NVS_PAGE_STATE_ACTIVE {
            active_pages += 1;
        } else if state == NVS_PAGE_STATE_FULL {
            full_pages += 1;
        } else {
            return Err(format!(
                "NVS page {p_idx} has unsupported page state {state:#010x}"
            ));
        }

        let seq_no = u32::from_le_bytes([page[4], page[5], page[6], page[7]]);
        if seq_no != expected_seq {
            return Err(format!(
                "NVS page {p_idx} seq_no {seq_no} != expected {expected_seq}"
            ));
        }
        expected_seq += 1;

        if page[8] != NVS_VERSION_V2 {
            return Err(format!(
                "NVS page {p_idx} version {:#04x} != NVS v2 ({NVS_VERSION_V2:#04x})",
                page[8]
            ));
        }
        if page[9..28].iter().any(|&b| b != 0xFF) {
            return Err(format!(
                "NVS page {p_idx} header has non-0xFF reserved bytes"
            ));
        }
        let stored_hdr_crc = u32::from_le_bytes([page[28], page[29], page[30], page[31]]);
        let calc_hdr_crc = nvs_crc32(&page[4..28]);
        if stored_hdr_crc != calc_hdr_crc {
            return Err(format!(
                "NVS page {p_idx} header CRC-32 mismatch (stored {stored_hdr_crc:08x}, computed {calc_hdr_crc:08x})"
            ));
        }

        let bitmap = &page[NVS_HEADER_LEN..NVS_HEADER_LEN + NVS_BITMAP_LEN];
        let slot_state = |slot: usize| -> u8 { (bitmap[slot / 4] >> ((slot % 4) * 2)) & 0b11 };
        // Slots 126..127 are unused and must remain 0b11 (erased).
        if slot_state(126) != 0b11 || slot_state(127) != 0b11 {
            return Err(format!(
                "NVS page {p_idx} entry bitmap has non-erased bits in slots 126..127"
            ));
        }

        let mut slot = 0usize;
        while slot < NVS_ENTRIES_PER_PAGE {
            let st = slot_state(slot);
            let slot_off = NVS_HEADER_LEN + NVS_BITMAP_LEN + slot * NVS_ENTRY_SIZE;
            if st == 0b11 {
                if page[slot_off..slot_off + NVS_ENTRY_SIZE]
                    .iter()
                    .any(|&b| b != 0xFF)
                {
                    return Err(format!(
                        "NVS page {p_idx} empty slot {slot} contains non-0xFF bytes"
                    ));
                }
                slot += 1;
                continue;
            }
            if st != 0b10 {
                return Err(format!(
                    "NVS page {p_idx} slot {slot} has unexpected bitmap state {st:#04b}"
                ));
            }

            let entry: [u8; NVS_ENTRY_SIZE] = page[slot_off..slot_off + NVS_ENTRY_SIZE]
                .try_into()
                .map_err(|_| "entry slice".to_string())?;
            let stored_ecrc = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
            let calc_ecrc = entry_crc32(&entry);
            if stored_ecrc != calc_ecrc {
                return Err(format!(
                    "NVS page {p_idx} slot {slot} entry CRC-32 mismatch (stored {stored_ecrc:08x}, computed {calc_ecrc:08x})"
                ));
            }

            let ns_index = entry[0];
            let datatype = entry[1];
            let span = usize::from(entry[2]);
            let chunk_index = entry[3];
            if span == 0 || slot + span > NVS_ENTRIES_PER_PAGE {
                return Err(format!(
                    "NVS page {p_idx} slot {slot} invalid span {span} (exceeds {NVS_ENTRIES_PER_PAGE})"
                ));
            }
            for s in 1..span {
                if slot_state(slot + s) != 0b10 {
                    return Err(format!(
                        "NVS page {p_idx} slot {} continuation bitmap state != WRITTEN",
                        slot + s
                    ));
                }
            }
            let key = decode_nvs_key(&entry[8..24])?;
            let data = &entry[24..32];

            if ns_index == 0 {
                if datatype != NVS_TYPE_U8 || span != 1 {
                    return Err(format!(
                        "NVS page {p_idx} slot {slot} invalid namespace entry type/span"
                    ));
                }
                let id = data[0];
                if id == 0 || id == 0xFF {
                    return Err(format!("NVS invalid namespace id {id}"));
                }
                ns_by_id.insert(id, key.clone());
                namespaces.insert(key, id);
            } else {
                match datatype {
                    NVS_TYPE_U8 => raw_entries.push((ns_index, key, NvsValue::U8(data[0]))),
                    NVS_TYPE_I8 => raw_entries.push((ns_index, key, NvsValue::I8(data[0] as i8))),
                    NVS_TYPE_U16 => raw_entries.push((
                        ns_index,
                        key,
                        NvsValue::U16(u16::from_le_bytes([data[0], data[1]])),
                    )),
                    NVS_TYPE_I16 => raw_entries.push((
                        ns_index,
                        key,
                        NvsValue::I16(i16::from_le_bytes([data[0], data[1]])),
                    )),
                    NVS_TYPE_U32 => raw_entries.push((
                        ns_index,
                        key,
                        NvsValue::U32(u32::from_le_bytes([data[0], data[1], data[2], data[3]])),
                    )),
                    NVS_TYPE_I32 => raw_entries.push((
                        ns_index,
                        key,
                        NvsValue::I32(i32::from_le_bytes([data[0], data[1], data[2], data[3]])),
                    )),
                    NVS_TYPE_U64 => raw_entries.push((
                        ns_index,
                        key,
                        NvsValue::U64(u64::from_le_bytes(data.try_into().map_err(|_| "u64")?)),
                    )),
                    NVS_TYPE_I64 => raw_entries.push((
                        ns_index,
                        key,
                        NvsValue::I64(i64::from_le_bytes(data.try_into().map_err(|_| "i64")?)),
                    )),
                    NVS_TYPE_STR | NVS_TYPE_BLOB_DATA => {
                        let size = usize::from(u16::from_le_bytes([data[0], data[1]]));
                        let stored_dcrc = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
                        let avail = (span - 1) * NVS_ENTRY_SIZE;
                        if size > avail || size + NVS_ENTRY_SIZE <= avail {
                            return Err(format!(
                                "NVS page {p_idx} slot {slot} key `{key}` size {size} mismatches span {span}"
                            ));
                        }
                        let payload_off = slot_off + NVS_ENTRY_SIZE;
                        let payload_slice = &page[payload_off..payload_off + size];
                        let calc_dcrc = nvs_crc32(payload_slice);
                        if stored_dcrc != calc_dcrc {
                            return Err(format!(
                                "NVS page {p_idx} slot {slot} key `{key}` data CRC-32 mismatch (stored {stored_dcrc:08x}, computed {calc_dcrc:08x})"
                            ));
                        }
                        if page[payload_off + size..payload_off + avail]
                            .iter()
                            .any(|&b| b != 0xFF)
                        {
                            return Err(format!(
                                "NVS page {p_idx} slot {slot} key `{key}` has non-0xFF trailing pad bytes"
                            ));
                        }
                        if datatype == NVS_TYPE_STR {
                            if payload_slice.last() != Some(&0) {
                                return Err(format!(
                                    "NVS string key `{key}` missing NUL terminator"
                                ));
                            }
                            let s = std::str::from_utf8(&payload_slice[..size - 1])
                                .map_err(|_| format!("NVS string key `{key}` invalid UTF-8"))?;
                            raw_entries.push((ns_index, key, NvsValue::Str(s.to_string())));
                        } else {
                            blob_chunks
                                .insert((ns_index, key, chunk_index), payload_slice.to_vec());
                        }
                    }
                    NVS_TYPE_BLOB_IDX => {
                        if span != 1 || chunk_index != CHUNK_ANY {
                            return Err(format!(
                                "NVS page {p_idx} slot {slot} key `{key}` invalid BLOB_IDX span/chunk_index"
                            ));
                        }
                        let total_size = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                        let chunk_count = data[4];
                        let chunk_start = data[5];
                        blob_indices.push((ns_index, key, total_size, chunk_count, chunk_start));
                    }
                    other => {
                        return Err(format!(
                            "NVS page {p_idx} slot {slot} unsupported entry type {other:#04x}"
                        ));
                    }
                }
            }

            slot += span;
        }
    }

    if empty_spare_pages == 0 {
        return Err("NVS partition must contain at least 1 uninitialized spare page".into());
    }

    let mut entries = BTreeMap::new();
    for (ns_id, key, val) in raw_entries {
        let ns = ns_by_id
            .get(&ns_id)
            .ok_or_else(|| format!("NVS entry `{key}` references unknown namespace id {ns_id}"))?;
        entries.insert((ns.clone(), key), val);
    }

    for (ns_id, key, total_size, chunk_count, chunk_start) in blob_indices {
        let ns = ns_by_id
            .get(&ns_id)
            .ok_or_else(|| format!("NVS blob `{key}` references unknown namespace id {ns_id}"))?;
        let mut assembled = Vec::with_capacity(total_size as usize);
        for c in 0..chunk_count {
            let cid = chunk_start.wrapping_add(c);
            let chunk = blob_chunks
                .remove(&(ns_id, key.clone(), cid))
                .ok_or_else(|| format!("NVS blob `{ns}/{key}` missing BLOB_DATA chunk {cid}"))?;
            assembled.extend_from_slice(&chunk);
        }
        if assembled.len() != total_size as usize {
            return Err(format!(
                "NVS blob `{ns}/{key}` assembled length {} != BLOB_IDX total_size {total_size}",
                assembled.len()
            ));
        }
        entries.insert((ns.clone(), key), NvsValue::Blob(assembled));
    }
    if !blob_chunks.is_empty() {
        return Err(format!(
            "NVS partition contains {} orphan BLOB_DATA chunk(s) without BLOB_IDX",
            blob_chunks.len()
        ));
    }

    Ok(DecodedNvsPartition {
        page_count,
        active_pages,
        full_pages,
        empty_spare_pages,
        namespaces,
        entries,
    })
}

/// Renders a deterministic, host-path-free Markdown summary (`nvs-pack.md`).
pub fn render_nvs_pack_markdown(manifest: &NvsPackManifest) -> String {
    let mut out = String::with_capacity(512 + manifest.entries.len() * 64);
    out.push_str("# ESP-IDF NVS v2 Factory Provisioning Partition (`gaia.nvs-pack` v1)\n\n");
    let _ = writeln!(
        out,
        "- **Status:** `PASS` | **Namespace:** `{}` | **Calib Key:** `{}` (`{} B` DMCA v1, CRC-32C `{}`)",
        manifest.namespace,
        manifest.calib_key,
        manifest.calib_dmca_size_bytes,
        manifest.calib_dmca_crc32c
    );
    let _ = writeln!(
        out,
        "- **Partition (`{}`):** `{} B` ({} × {} B pages: active={}, full={}, spare={}) | **Entries:** {}",
        manifest.bin_file,
        manifest.partition_size_bytes,
        manifest.page_count,
        manifest.page_size_bytes,
        manifest.active_pages,
        manifest.full_pages,
        manifest.empty_spare_pages,
        manifest.entry_count
    );
    let _ = writeln!(
        out,
        "- **Partition SHA-256:** `{}` | **CRC-32C:** `{}`",
        manifest.nvs_sha256, manifest.nvs_crc32c
    );

    out.push_str("\n## Packed Entries\n\n");
    out.push_str("| Namespace | Key | Type | Size (B) | SHA-256 |\n");
    out.push_str("| --- | --- | --- | ---: | --- |\n");
    for e in &manifest.entries {
        let short = e.sha256.get(..12).unwrap_or(&e.sha256);
        let _ = writeln!(
            out,
            "| `{}` | `{}` | `{}` | {} | `{short}` |",
            e.namespace, e.key, e.value_type, e.size_bytes
        );
    }
    out
}

/// Fail-closed verifier for `nvs.bin` + `nvs-pack.json` + `calib.dmca.bin`.
pub fn verify_nvs_pack_bytes(
    nvs_bytes: &[u8],
    manifest_bytes: &[u8],
    expected_calib_dmca: &[u8],
) -> Result<NvsPackVerifyReport, String> {
    verify_nvs_pack_bytes_with_boot(nvs_bytes, manifest_bytes, expected_calib_dmca, None)
}

/// Fail-closed verifier for `nvs.bin` + `nvs-pack.json` + `calib.dmca.bin` +
/// optional `boot.dmbh.bin`.
pub fn verify_nvs_pack_bytes_with_boot(
    nvs_bytes: &[u8],
    manifest_bytes: &[u8],
    expected_calib_dmca: &[u8],
    expected_boot_dmbh: Option<&[u8]>,
) -> Result<NvsPackVerifyReport, String> {
    validate_dmca_blob(expected_calib_dmca)?;
    let raw_val: Value = serde_json::from_slice(manifest_bytes)
        .map_err(|e| format!("parsing {MANIFEST_FILE}: {e}"))?;
    reject_forbidden_min_keys(&raw_val, "")?;

    let manifest: NvsPackManifest =
        serde_json::from_value(raw_val).map_err(|e| format!("decoding NvsPackManifest: {e}"))?;
    if manifest.format != NVS_PACK_FORMAT || manifest.version != NVS_PACK_VERSION {
        return Err(format!(
            "`{MANIFEST_FILE}` has format `{}` version {}, expected `{NVS_PACK_FORMAT}` version {NVS_PACK_VERSION}",
            manifest.format, manifest.version
        ));
    }
    if !manifest.pass || !manifest.verified {
        return Err("nvs-pack manifest does not report pass=true and verified=true".into());
    }

    let decoded = parse_and_verify_nvs_v2(nvs_bytes)?;
    if nvs_bytes.len() != manifest.partition_size_bytes
        || decoded.page_count != manifest.page_count
        || decoded.active_pages != manifest.active_pages
        || decoded.full_pages != manifest.full_pages
        || decoded.empty_spare_pages != manifest.empty_spare_pages
        || decoded.entries.len() != manifest.entry_count
    {
        return Err("nvs.bin geometry/counts do not match nvs-pack.json manifest".into());
    }

    let got_sha = Digest::of_bytes(nvs_bytes).hex();
    let got_crc = fmt_crc32(crc32c(nvs_bytes));
    if got_sha != manifest.nvs_sha256 || got_crc != manifest.nvs_crc32c {
        return Err("nvs.bin SHA-256/CRC-32C does not match nvs-pack.json manifest".into());
    }

    let extracted = decoded
        .entries
        .get(&(manifest.namespace.clone(), manifest.calib_key.clone()))
        .ok_or_else(|| {
            format!(
                "nvs.bin missing calibration blob `{}/{}`",
                manifest.namespace, manifest.calib_key
            )
        })?;
    let NvsValue::Blob(extracted_blob) = extracted else {
        return Err(format!(
            "nvs.bin key `{}/{}` is not a blob",
            manifest.namespace, manifest.calib_key
        ));
    };
    if extracted_blob.as_slice() != expected_calib_dmca {
        return Err(format!(
            "extracted NVS blob `{}/{}` does not match expected calib_dmca_bin byte-for-byte",
            manifest.namespace, manifest.calib_key
        ));
    }
    let calib_sha = Digest::of_bytes(expected_calib_dmca).hex();
    if calib_sha != manifest.calib_dmca_sha256 {
        return Err("nvs-pack.json calib_dmca_sha256 does not match calib_dmca_bin".into());
    }

    let (boot_roundtrip_exact, boot_key_out, boot_sha_out) = if let Some(expected_boot) =
        expected_boot_dmbh
    {
        crate::boot_health_pack::decode_dmbh_v1(expected_boot)?;
        let bkey = manifest
            .boot_key
            .clone()
            .ok_or_else(|| "nvs-pack.json missing `boot_key` for boot_dmbh_bin".to_string())?;
        let extracted_b = decoded
            .entries
            .get(&(manifest.namespace.clone(), bkey.clone()))
            .ok_or_else(|| {
                format!(
                    "nvs.bin missing boot-health blob `{}/{}`",
                    manifest.namespace, bkey
                )
            })?;
        let NvsValue::Blob(b_blob) = extracted_b else {
            return Err(format!(
                "nvs.bin key `{}/{}` is not a blob",
                manifest.namespace, bkey
            ));
        };
        if b_blob.as_slice() != expected_boot {
            return Err(format!(
                "extracted NVS blob `{}/{}` does not match expected boot_dmbh_bin byte-for-byte",
                manifest.namespace, bkey
            ));
        }
        let boot_sha = Digest::of_bytes(expected_boot).hex();
        if manifest.boot_dmbh_sha256.as_deref() != Some(boot_sha.as_str()) {
            return Err("nvs-pack.json boot_dmbh_sha256 does not match boot_dmbh_bin".into());
        }
        (Some(true), Some(bkey), Some(boot_sha))
    } else {
        (
            None,
            manifest.boot_key.clone(),
            manifest.boot_dmbh_sha256.clone(),
        )
    };

    Ok(NvsPackVerifyReport {
        format: NVS_PACK_VERIFY_FORMAT.into(),
        version: NVS_PACK_VERIFY_VERSION,
        pass: true,
        verified: true,
        calib_roundtrip_exact: true,
        boot_roundtrip_exact,
        namespace: manifest.namespace,
        calib_key: manifest.calib_key,
        boot_key: boot_key_out,
        partition_size_bytes: nvs_bytes.len(),
        page_count: decoded.page_count,
        active_pages: decoded.active_pages,
        full_pages: decoded.full_pages,
        empty_spare_pages: decoded.empty_spare_pages,
        entry_count: decoded.entries.len(),
        calib_dmca_sha256: calib_sha,
        boot_dmbh_sha256: boot_sha_out,
        nvs_sha256: got_sha,
        nvs_crc32c: got_crc,
        manifest_sha256: Digest::of_bytes(manifest_bytes).hex(),
    })
}

/// Pure-Rust zero-external-tool ESP-IDF NVS v2 partition image packer.
#[node(
    id = "gaia.firmware.nvs-pack",
    inputs(
        store,
        calib_dmca_bin,
        kv_manifest,
        partition_size_bytes,
        boot_dmbh_bin
    ),
    outputs(bin, report, summary)
)]
pub fn firmware_nvs_pack(
    store: &str,
    calib_dmca_bin: Artifact,
    kv_manifest: Artifact,
    partition_size_bytes: u64,
    boot_dmbh_bin: Option<&Artifact>,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(PACK_NAME))?;
    let fail = |msg: String| StepError::body(PACK_NAME, msg);

    let calib_obj = calib_dmca_bin
        .object
        .object_ref()
        .ok_or_else(|| fail("`calib_dmca_bin` artifact is not in the store".into()))?;
    let kv_obj = kv_manifest
        .object
        .object_ref()
        .ok_or_else(|| fail("`kv_manifest` artifact is not in the store".into()))?;
    let boot_obj = match boot_dmbh_bin {
        Some(a) => Some(
            a.object
                .object_ref()
                .ok_or_else(|| fail("`boot_dmbh_bin` artifact is not in the store".into()))?,
        ),
        None => None,
    };
    let part_sz = usize::try_from(partition_size_bytes).map_err(|_| {
        fail(format!(
            "`partition_size_bytes` ({partition_size_bytes}) exceeds usize"
        ))
    })?;

    let mut key = KeyBuilder::new(PACK_NAME, RECIPE_VERSION)
        .config("partition_size_bytes", part_sz.to_string())
        .input("calib_dmca_bin", calib_obj.digest)
        .input("kv_manifest", kv_obj.digest);
    if let Some(o) = boot_obj {
        key = key.input("boot_dmbh_bin", o.digest);
    }

    let made = Step::new(&store, cx, PACK_NAME, key.finish()).look_up_or_make(
        &[
            ("bin", Path::new(BIN_FILE)),
            ("report", Path::new(MANIFEST_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let calib_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&calib_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading calib_dmca_bin: {e}")))?;
            let kv_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&kv_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading kv_manifest: {e}")))?;
            let boot_bytes = match boot_obj {
                Some(o) => Some(
                    std::fs::read(resolve_artifact_file(&store.path(&o)).map_err(fail)?)
                        .map_err(|e| fail(format!("reading boot_dmbh_bin: {e}")))?,
                ),
                None => None,
            };

            let spec = parse_nvs_kv_manifest(&kv_bytes, &calib_bytes).map_err(fail)?;
            let (nvs_bin, manifest, md) = pack_nvs_v2_partition_with_boot(
                &spec,
                &calib_bytes,
                boot_bytes.as_deref(),
                part_sz,
            )
            .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;

            write_file_0644(&work.dir().join(BIN_FILE), &nvs_bin).map_err(fail)?;
            write_file_0644(&work.dir().join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), md.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("bin"),
            object: made.outputs["bin"].into(),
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

/// Fail-closed verifier node independently parsing `nvs.bin` page headers,
/// entry bitmaps, entry/blob CRC-32s, and confirming byte-exact round-trip
/// extraction of `calib_dmca_bin` (and optional `boot_dmbh_bin`).
#[node(
    id = "gaia.check.nvs-pack",
    inputs(store, nvs_bin, manifest, calib_dmca_bin, boot_dmbh_bin),
    outputs(report)
)]
pub fn check_nvs_pack(
    store: &str,
    nvs_bin: Artifact,
    manifest: Artifact,
    calib_dmca_bin: Artifact,
    boot_dmbh_bin: Option<&Artifact>,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let bin_obj = nvs_bin
        .object
        .object_ref()
        .ok_or_else(|| fail("`nvs_bin` artifact is not in the store".into()))?;
    let man_obj = manifest
        .object
        .object_ref()
        .ok_or_else(|| fail("`manifest` artifact is not in the store".into()))?;
    let calib_obj = calib_dmca_bin
        .object
        .object_ref()
        .ok_or_else(|| fail("`calib_dmca_bin` artifact is not in the store".into()))?;
    let boot_obj = match boot_dmbh_bin {
        Some(a) => Some(
            a.object
                .object_ref()
                .ok_or_else(|| fail("`boot_dmbh_bin` artifact is not in the store".into()))?,
        ),
        None => None,
    };

    let mut key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .input("nvs_bin", bin_obj.digest)
        .input("manifest", man_obj.digest)
        .input("calib_dmca_bin", calib_obj.digest);
    if let Some(o) = boot_obj {
        key = key.input("boot_dmbh_bin", o.digest);
    }

    let made = Step::new(&store, cx, CHECK_NAME, key.finish()).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let nvs_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&bin_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading nvs_bin: {e}")))?;
            let man_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&man_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading manifest: {e}")))?;
            let calib_bytes =
                std::fs::read(resolve_artifact_file(&store.path(&calib_obj)).map_err(fail)?)
                    .map_err(|e| fail(format!("reading calib_dmca_bin: {e}")))?;
            let boot_bytes = match boot_obj {
                Some(o) => Some(
                    std::fs::read(resolve_artifact_file(&store.path(&o)).map_err(fail)?)
                        .map_err(|e| fail(format!("reading boot_dmbh_bin: {e}")))?,
                ),
                None => None,
            };

            let ver = verify_nvs_pack_bytes_with_boot(
                &nvs_bytes,
                &man_bytes,
                &calib_bytes,
                boot_bytes.as_deref(),
            )
            .map_err(fail)?;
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

    fn sample_dmca_blob() -> [u8; DMCA_LEN] {
        let mut out = [0u8; DMCA_LEN];
        out[0..4].copy_from_slice(b"DMCA");
        out[4..6].copy_from_slice(&1u16.to_le_bytes());
        out[6] = 0; // factory
        out[7] = 0;
        out[8..12].copy_from_slice(&1u32.to_le_bytes());
        out[12..14].copy_from_slice(&640u16.to_le_bytes());
        out[14..16].copy_from_slice(&480u16.to_le_bytes());
        out[16..20].copy_from_slice(&620.0f32.to_bits().to_le_bytes());
        out[20..24].copy_from_slice(&620.0f32.to_bits().to_le_bytes());
        out[24..28].copy_from_slice(&320.0f32.to_bits().to_le_bytes());
        out[28..32].copy_from_slice(&240.0f32.to_bits().to_le_bytes());
        out[74..76].copy_from_slice(&(i16::MAX as u16).to_le_bytes());
        let crc = crc32c(&out[..124]);
        out[124..128].copy_from_slice(&crc.to_le_bytes());
        out
    }

    #[test]
    fn nvs_crc32_matches_espidf_rom_and_packs_reproducibly_across_stores() {
        assert_eq!(nvs_crc32(b"123456789"), 0xD202_D277);

        let dmca = sample_dmca_blob();
        let kv_json = serde_json::to_vec_pretty(&json!({
            "namespace": "factory",
            "calib_key": "calib_dmca",
            "device_role": "vision-mcu",
            "device_id": "unit-0042",
            "entries": [
                {"key": "hw_rev", "type": "u8", "value": 2},
                {"key": "fps_target", "type": "u32", "value": 30},
                {"key": "cfg_magic", "type": "str", "value": "DMCB-v1"}
            ]
        }))
        .expect("kv json");

        let work = tempfile::tempdir().expect("tempdir");
        let dmca_p = work.path().join("calib.dmca.bin");
        let kv_p = work.path().join("nvs.json");
        std::fs::write(&dmca_p, dmca).expect("w dmca");
        std::fs::write(&kv_p, &kv_json).expect("w kv");

        let sa_p = work.path().join("store-a");
        let sb_p = work.path().join("store-b");
        let store_a = Store::open(&sa_p).expect("store a");
        let store_b = Store::open(&sb_p).expect("store b");
        let sa = sa_p.display().to_string();
        let sb = sb_p.display().to_string();

        let run = |store: &Store, sp: &str| {
            let c_art = Artifact {
                kind: ArtifactKind::parse("bin"),
                object: store.put_file(&dmca_p).expect("put dmca").into(),
            };
            let k_art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&kv_p).expect("put kv").into(),
            };
            let (bin, rep, md) = firmware_nvs_pack(
                sp,
                c_art.clone(),
                k_art,
                NVS_DEFAULT_PARTITION_SIZE as u64,
                None,
                &Ctx::new(),
            )
            .expect("pack");
            let ver = check_nvs_pack(sp, bin.clone(), rep.clone(), c_art, None, &Ctx::new())
                .expect("verify");
            (bin, rep, md, ver)
        };

        let (ba, ra, mda, va) = run(&store_a, &sa);
        let (bb, rb, mdb, vb) = run(&store_b, &sb);
        assert_eq!(ba.object, bb.object);
        assert_eq!(ra.object, rb.object);
        assert_eq!(mda.object, mdb.object);
        assert_eq!(va.object, vb.object);

        let nvs_bytes = std::fs::read(ba.object.path_in(&store_a).expect("ba")).expect("read ba");
        assert_eq!(nvs_bytes.len(), 24 * 1024);
        assert_eq!(&nvs_bytes[0..4], &NVS_PAGE_STATE_ACTIVE.to_le_bytes());
        assert_eq!(nvs_bytes[8], NVS_VERSION_V2);

        let decoded = parse_and_verify_nvs_v2(&nvs_bytes).expect("decode");
        assert_eq!(decoded.page_count, 6);
        assert_eq!(decoded.active_pages, 1);
        assert_eq!(decoded.full_pages, 0);
        assert_eq!(decoded.empty_spare_pages, 5);
        assert_eq!(
            decoded
                .entries
                .get(&("factory".into(), "calib_dmca".into())),
            Some(&NvsValue::Blob(dmca.to_vec()))
        );
        assert_eq!(
            decoded.entries.get(&("factory".into(), "hw_rev".into())),
            Some(&NvsValue::U8(2))
        );
        assert_eq!(
            decoded
                .entries
                .get(&("factory".into(), "fps_target".into())),
            Some(&NvsValue::U32(30))
        );
        assert_eq!(
            decoded
                .entries
                .get(&("factory".into(), "device_role".into())),
            Some(&NvsValue::Str("vision-mcu".into()))
        );

        let rep_text =
            std::fs::read_to_string(ra.object.path_in(&store_a).expect("ra")).expect("read ra");
        assert!(!rep_text.to_ascii_lowercase().contains("\"min"));
    }

    #[test]
    fn fails_closed_on_corrupt_header_entry_blob_crc_truncation_and_min_keys() {
        let dmca = sample_dmca_blob();
        let kv_json = serde_json::to_vec(&json!({
            "namespace": "factory",
            "calib_key": "calib_dmca",
            "device_role": "node"
        }))
        .expect("kv");
        let spec = parse_nvs_kv_manifest(&kv_json, &dmca).expect("spec");
        let (nvs_bin, manifest, _) =
            pack_nvs_v2_partition(&spec, &dmca, NVS_DEFAULT_PARTITION_SIZE).expect("pack");
        let man_bytes = serde_json::to_vec(&manifest).expect("man");

        // 1. Corrupted page header CRC-32.
        let mut bad_hdr = nvs_bin.clone();
        bad_hdr[28] ^= 0x01;
        let err = verify_nvs_pack_bytes(&bad_hdr, &man_bytes, &dmca)
            .expect_err("corrupt page header CRC must fail");
        assert!(err.contains("header CRC-32 mismatch"), "{err}");

        // 2. Corrupted entry CRC-32 (slot 0 = namespace entry at offset 64).
        let mut bad_ent = nvs_bin.clone();
        bad_ent[64 + 4] ^= 0x80;
        let err = verify_nvs_pack_bytes(&bad_ent, &man_bytes, &dmca)
            .expect_err("corrupt entry CRC must fail");
        assert!(err.contains("entry CRC-32 mismatch"), "{err}");

        // 3. Corrupted blob data CRC-32 (slot 1 is `calib_dmca` BLOB_DATA at offset 96;
        //    its 128 B payload starts at slot 2 = offset 128).
        let mut bad_blob = nvs_bin.clone();
        bad_blob[128 + 10] ^= 0x01;
        let err = verify_nvs_pack_bytes(&bad_blob, &man_bytes, &dmca)
            .expect_err("corrupt blob data CRC must fail");
        assert!(err.contains("data CRC-32 mismatch"), "{err}");

        // 4. Truncated partition.
        let err = verify_nvs_pack_bytes(&nvs_bin[..8192], &man_bytes, &dmca)
            .expect_err("truncated partition must fail");
        assert!(
            err.contains("must be a multiple of 4096 B and >= 12288 B"),
            "{err}"
        );

        // 5. Wrong expected calib_dmca_bin.
        let mut other_dmca = dmca;
        other_dmca[8] ^= 0x01;
        let new_crc = crc32c(&other_dmca[..124]);
        other_dmca[124..128].copy_from_slice(&new_crc.to_le_bytes());
        let err = verify_nvs_pack_bytes(&nvs_bin, &man_bytes, &other_dmca)
            .expect_err("mismatched calib_dmca_bin must fail");
        assert!(
            err.contains("does not match expected calib_dmca_bin"),
            "{err}"
        );

        // 6. Forbidden min key in kv_manifest.
        let bad_min = serde_json::to_vec(&json!({
            "namespace": "factory",
            "min_val": 1
        }))
        .expect("min");
        let err = parse_nvs_kv_manifest(&bad_min, &dmca).expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");
    }
}
