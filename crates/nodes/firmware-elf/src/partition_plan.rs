//! `gaia.firmware.partition-plan` & `gaia.check.partition-plan`: pure-Rust,
//! zero-unsafe declarative board-agnostic Espressif flash partition-table
//! compiler and fail-closed binary verifier (schema `gaia.partition-plan` v1 /
//! `gaia.partition-plan-verify` v1).
//!
//! Accepts either a declarative JSON partition list or canonical Espressif CSV
//! (`# Name, Type, SubType, Offset, Size, Flags`) describing partitions such as
//! `nvs`, `otadata`, `ota_0`, `ota_1`, `spiffs`/`web_assets`, `clip_fixture`,
//! and `coredump`.
//!
//! Enforces:
//! - 4 KiB (`0x1000`) sector alignment on every partition offset and size
//! - 64 KiB (`0x10000`) alignment on every `app` (`0x00`) partition offset
//! - Exact `0x2000` (8 KiB) size for `data/ota` (`otadata`) partitions
//! - Zero overlap with bootloader/table sector (`offset >= table_offset + 0x1000`)
//! - Zero overlapping partitions and strict fit within `flash_size_bytes`
//! - Unique 1..=15-byte printable ASCII labels and max 95 entries (`0xC00` table)
//!
//! Emits a deterministic `Tree` (`partition-plan/`):
//! - `partitions.bin` (`0o644`, canonical 3072-byte `0xC00` binary table with
//!   `0xAA 0x50` 32-byte entries, trailing `0xEB 0xEB` MD5 terminator record,
//!   and `0xFF` padding)
//! - `partitions.csv` (`0o644`, canonical Espressif CSV)
//! - `partition-plan.json` (`0o644`, `gaia.partition-plan` v1)
//!
//! Zero host paths, zero timestamps, cross-store byte-reproducible, and
//! fail-closed on any binary/MD5/CSV/manifest tamper, extra file, or symlink.

use crate::ota::crc32c;
use crate::verify::{esp_part_kind_name, esp_part_subtype_name, hex_bytes, md5_digest};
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

const MAKE_NAME: &str = "gaia.firmware.partition-plan";
const CHECK_NAME: &str = "gaia.check.partition-plan";
const RECIPE_VERSION: u32 = 1;
const PLAN_DIR: &str = "partition-plan";
const BIN_FILE: &str = "partitions.bin";
const CSV_FILE: &str = "partitions.csv";
const MANIFEST_FILE: &str = "partition-plan.json";
const VERIFY_FILE: &str = "partition-plan-verify.json";

/// Canonical Espressif binary partition table size in bytes (`0xC00` = 3072 B).
pub const PARTITION_TABLE_BIN_BYTES: usize = 0xC00;
/// Default partition table offset in flash (`0x8000`).
pub const DEFAULT_PARTITION_TABLE_OFFSET: u64 = 0x8000;
/// Standard NOR flash erase sector alignment (4 KiB).
pub const FLASH_SECTOR_ALIGN: u64 = 0x1000;
/// Mandatory Espressif app-partition MMU alignment (64 KiB).
pub const APP_PARTITION_ALIGN: u64 = 0x10000;
/// Mandatory `data/ota` (`otadata`) partition size (8 KiB = 2 sectors).
pub const OTADATA_EXACT_SIZE: u64 = 0x2000;
/// Maximum partition records before the 32-byte MD5 terminator inside `0xC00`.
pub const MAX_PARTITION_ENTRIES: usize = (PARTITION_TABLE_BIN_BYTES / 32) - 1;

const ESP_PART_MAGIC: [u8; 2] = [0xAA, 0x50];
const ESP_PART_MD5_MAGIC: [u8; 2] = [0xEB, 0xEB];
const ESP_PART_EMPTY_MAGIC: [u8; 2] = [0xFF, 0xFF];
const FLAG_ENCRYPTED: u32 = 1 << 0;
const FLAG_READONLY: u32 = 1 << 1;

/// Schema identifier of [`PartitionPlanManifest`].
pub const PARTITION_PLAN_FORMAT: &str = "gaia.partition-plan";
/// Schema version of [`PartitionPlanManifest`].
pub const PARTITION_PLAN_VERSION: u32 = 1;

/// Schema identifier of [`PartitionPlanVerifyReport`].
pub const PARTITION_PLAN_VERIFY_FORMAT: &str = "gaia.partition-plan-verify";
/// Schema version of [`PartitionPlanVerifyReport`].
pub const PARTITION_PLAN_VERIFY_VERSION: u32 = 1;

/// Declarative input record for one flash partition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionSpec {
    pub name: String,
    pub kind: u8,
    pub subtype: u8,
    pub offset: Option<u64>,
    pub size: u64,
    pub flags: u32,
}

/// One resolved, aligned, validated flash partition entry in [`PartitionPlanManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledPartitionEntry {
    pub name: String,
    pub kind: String,
    pub kind_id: u8,
    pub subtype: String,
    pub subtype_id: u8,
    pub offset: u64,
    pub offset_hex: String,
    pub size_bytes: u64,
    pub size_hex: String,
    pub end_offset: u64,
    pub flags: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flag_names: Vec<String>,
}

/// Deterministic compiled partition table manifest (`partition-plan.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionPlanManifest {
    pub format: String,
    pub version: u32,
    pub flash_size_bytes: u64,
    pub table_offset: u64,
    pub table_offset_hex: String,
    pub partition_count: usize,
    pub ota_slot_count: usize,
    pub has_otadata: bool,
    pub used_bytes: u64,
    pub highest_end_offset: u64,
    pub tail_free_bytes: u64,
    pub unallocated_bytes: u64,
    pub bin_file: String,
    pub bin_size_bytes: u64,
    pub bin_sha256: String,
    pub bin_crc32c: String,
    pub table_md5: String,
    pub csv_file: String,
    pub csv_sha256: String,
    pub partitions: Vec<CompiledPartitionEntry>,
}

/// Deterministic fail-closed verification report (`partition-plan-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionPlanVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub md5_verified: bool,
    pub csv_verified: bool,
    pub flash_size_bytes: u64,
    pub table_offset: u64,
    pub partition_count: usize,
    pub ota_slot_count: usize,
    pub used_bytes: u64,
    pub tail_free_bytes: u64,
    pub bin_sha256: String,
    pub table_md5: String,
}

fn fmt_crc32c(v: u32) -> String {
    format!("{v:08x}")
}

fn fmt_hex_u64(v: u64) -> String {
    format!("{v:#x}")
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

fn align_up(value: u64, align: u64) -> Result<u64, String> {
    let rem = value % align;
    if rem == 0 {
        Ok(value)
    } else {
        value
            .checked_add(align - rem)
            .ok_or_else(|| format!("alignment overflow aligning {value:#x} to {align:#x}"))
    }
}

/// Parses a flash offset or size literal: integer (`65536`), hex (`0x10000`),
/// or binary-suffixed size (`24K`, `1536KiB`, `2M`, `4MiB`).
pub fn parse_flash_u64(raw: &str, label: &str) -> Result<u64, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(format!("empty `{label}` value"));
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16)
            .map_err(|_| format!("invalid hex `{label}` value `{s}`"));
    }
    let lower = s.to_ascii_lowercase();
    let (num_part, mult) = if let Some(n) = lower.strip_suffix("mib") {
        (n, 1024u64 * 1024)
    } else if let Some(n) = lower.strip_suffix('m') {
        (n, 1024u64 * 1024)
    } else if let Some(n) = lower.strip_suffix("kib") {
        (n, 1024u64)
    } else if let Some(n) = lower.strip_suffix('k') {
        (n, 1024u64)
    } else {
        (lower.as_str(), 1u64)
    };
    let base: u64 = num_part
        .trim()
        .parse()
        .map_err(|_| format!("invalid `{label}` value `{s}`"))?;
    base.checked_mul(mult)
        .ok_or_else(|| format!("`{label}` value `{s}` overflows u64"))
}

fn parse_byte_token(raw: &str, label: &str) -> Result<u8, String> {
    let v = parse_flash_u64(raw, label)?;
    u8::try_from(v).map_err(|_| format!("`{label}` `{raw}` exceeds u8 (0..=255)"))
}

/// Parses a partition type name (`app`, `data`, `bootloader`, or numeric byte).
pub fn parse_partition_kind(raw: &str) -> Result<u8, String> {
    let s = raw.trim().to_ascii_lowercase();
    match s.as_str() {
        "app" => Ok(0x00),
        "data" => Ok(0x01),
        "bootloader" => Ok(0x3F),
        _ => {
            let b = parse_byte_token(&s, "type")?;
            if b == 0xFF {
                return Err("partition type `0xff` is reserved".into());
            }
            Ok(b)
        }
    }
}

/// Parses a partition subtype name for the given `kind` byte.
pub fn parse_partition_subtype(kind: u8, raw: &str) -> Result<u8, String> {
    let s = raw.trim().to_ascii_lowercase();
    match (kind, s.as_str()) {
        (0x00, "factory") => Ok(0x00),
        (0x00, "test") => Ok(0x20),
        (0x00, name) if name.starts_with("ota_") => {
            let idx_str = &name[4..];
            let idx: u8 = idx_str
                .parse()
                .map_err(|_| format!("invalid app OTA subtype `{raw}`"))?;
            if idx > 15 {
                return Err(format!("app OTA subtype `{raw}` exceeds ota_15"));
            }
            Ok(0x10 + idx)
        }
        (0x01, "ota" | "otadata") => Ok(0x00),
        (0x01, "phy") => Ok(0x01),
        (0x01, "nvs") => Ok(0x02),
        (0x01, "coredump") => Ok(0x03),
        (0x01, "nvs_keys") => Ok(0x04),
        (0x01, "efuse") => Ok(0x05),
        (0x01, "undefined") => Ok(0x06),
        (0x01, "esphttpd") => Ok(0x80),
        (0x01, "fat") => Ok(0x81),
        (0x01, "spiffs") => Ok(0x82),
        (0x01, "littlefs") => Ok(0x83),
        _ => {
            let b = parse_byte_token(&s, "subtype")?;
            if b == 0xFF {
                return Err("partition subtype `0xff` is reserved".into());
            }
            Ok(b)
        }
    }
}

fn parse_flag_names(tokens: &[String]) -> Result<u32, String> {
    let mut mask = 0u32;
    for raw in tokens {
        for part in raw.split(|c: char| c == ':' || c == ',' || c.is_ascii_whitespace()) {
            let tok = part.trim().to_ascii_lowercase();
            if tok.is_empty() {
                continue;
            }
            match tok.as_str() {
                "encrypted" => mask |= FLAG_ENCRYPTED,
                "readonly" => mask |= FLAG_READONLY,
                other => {
                    return Err(format!(
                        "unsupported partition flag `{other}` (expected `encrypted` or `readonly`)"
                    ));
                }
            }
        }
    }
    Ok(mask)
}

fn flag_names_from_mask(flags: u32) -> Vec<String> {
    let mut names = Vec::new();
    if flags & FLAG_ENCRYPTED != 0 {
        names.push("encrypted".into());
    }
    if flags & FLAG_READONLY != 0 {
        names.push("readonly".into());
    }
    names
}

fn validate_label(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 15 {
        return Err(format!(
            "partition name `{name}` must be 1..=15 ASCII characters"
        ));
    }
    if !name
        .bytes()
        .all(|b| (0x21..=0x7E).contains(&b) && b != b',' && b != b'#')
    {
        return Err(format!(
            "partition name `{name}` contains unsupported characters (must be printable non-whitespace ASCII without `,` or `#`)"
        ));
    }
    Ok(())
}

fn value_to_u64(val: &Value, label: &str) -> Result<u64, String> {
    match val {
        Value::Number(n) => n
            .as_u64()
            .ok_or_else(|| format!("`{label}` must be a non-negative integer")),
        Value::String(s) => parse_flash_u64(s, label),
        _ => Err(format!("`{label}` must be an integer or size string")),
    }
}

/// Parses a declarative partition table specification in either JSON
/// (`[{"name":"nvs","type":"data","subtype":"nvs","size":"24K"}, ...]` or
/// `{"partitions":[...]}`) or canonical Espressif CSV format.
pub fn parse_partition_specs(spec_text: &str) -> Result<Vec<PartitionSpec>, String> {
    let trimmed = spec_text.trim();
    if trimmed.is_empty() {
        return Err("partition plan specification is empty".into());
    }

    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("parsing partition spec JSON: {e}"))?;
        let arr = match &val {
            Value::Array(a) => a,
            Value::Object(obj) => {
                obj.get("partitions")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        "partition spec JSON object must contain a `partitions` array".to_string()
                    })?
            }
            _ => return Err("partition spec JSON must be an array or object".into()),
        };

        let mut specs = Vec::with_capacity(arr.len());
        for (idx, item) in arr.iter().enumerate() {
            let obj = item
                .as_object()
                .ok_or_else(|| format!("partition[{idx}] must be a JSON object"))?;
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("partition[{idx}] missing string `name`"))?
                .trim()
                .to_string();
            let kind_str = obj
                .get("type")
                .or_else(|| obj.get("kind"))
                .and_then(Value::as_str)
                .ok_or_else(|| format!("partition `{name}` missing string `type`"))?;
            let subtype_str = obj
                .get("subtype")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("partition `{name}` missing string `subtype`"))?;
            let kind = parse_partition_kind(kind_str)?;
            let subtype = parse_partition_subtype(kind, subtype_str)?;
            let offset = match obj.get("offset") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s.trim().is_empty() => None,
                Some(v) => Some(value_to_u64(v, &format!("partition `{name}` offset"))?),
            };
            let size_val = obj
                .get("size")
                .or_else(|| obj.get("size_bytes"))
                .ok_or_else(|| format!("partition `{name}` missing `size`"))?;
            let size = value_to_u64(size_val, &format!("partition `{name}` size"))?;
            let mut flag_tokens = Vec::new();
            match obj.get("flags") {
                None | Some(Value::Null) => {}
                Some(Value::String(s)) => flag_tokens.push(s.clone()),
                Some(Value::Array(list)) => {
                    for f in list {
                        let s = f.as_str().ok_or_else(|| {
                            format!("partition `{name}` flags array must contain strings")
                        })?;
                        flag_tokens.push(s.to_string());
                    }
                }
                Some(_) => {
                    return Err(format!(
                        "partition `{name}` `flags` must be a string or array of strings"
                    ));
                }
            }
            let flags = parse_flag_names(&flag_tokens)?;
            specs.push(PartitionSpec {
                name,
                kind,
                subtype,
                offset,
                size,
                flags,
            });
        }
        return Ok(specs);
    }

    // Canonical Espressif CSV format:
    // # Name, Type, SubType, Offset, Size, Flags
    let mut specs = Vec::new();
    for (line_idx, raw_line) in trimmed.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() < 5 || cols.len() > 6 {
            return Err(format!(
                "CSV line {}: expected 5 or 6 comma-separated columns (Name, Type, SubType, Offset, Size[, Flags]), got {}",
                line_idx + 1,
                cols.len()
            ));
        }
        let name = cols[0].to_string();
        let kind = parse_partition_kind(cols[1])?;
        let subtype = parse_partition_subtype(kind, cols[2])?;
        let offset = if cols[3].is_empty() {
            None
        } else {
            Some(parse_flash_u64(
                cols[3],
                &format!("CSV line {} offset", line_idx + 1),
            )?)
        };
        let size = parse_flash_u64(cols[4], &format!("CSV line {} size", line_idx + 1))?;
        let flags = if cols.len() == 6 && !cols[5].is_empty() {
            parse_flag_names(&[cols[5].to_string()])?
        } else {
            0
        };
        specs.push(PartitionSpec {
            name,
            kind,
            subtype,
            offset,
            size,
            flags,
        });
    }
    Ok(specs)
}

/// Renders canonical Espressif CSV for a compiled partition slice.
pub fn render_partition_csv(entries: &[CompiledPartitionEntry]) -> String {
    let mut out = String::new();
    out.push_str("# Name, Type, SubType, Offset, Size, Flags\n");
    for e in entries {
        let flags = e.flag_names.join(":");
        let _ = writeln!(
            out,
            "{},{},{},{},{},{}",
            e.name, e.kind, e.subtype, e.offset_hex, e.size_hex, flags
        );
    }
    out
}

fn encode_partition_bin(entries: &[CompiledPartitionEntry]) -> Result<(Vec<u8>, [u8; 16]), String> {
    if entries.len() > MAX_PARTITION_ENTRIES {
        return Err(format!(
            "partition count ({}) exceeds maximum {MAX_PARTITION_ENTRIES} for 0xC00 binary table",
            entries.len()
        ));
    }
    let mut buf = vec![0xFFu8; PARTITION_TABLE_BIN_BYTES];
    let mut pos = 0usize;
    for e in entries {
        let off_u32 = u32::try_from(e.offset)
            .map_err(|_| format!("partition `{}` offset {:#x} exceeds u32", e.name, e.offset))?;
        let sz_u32 = u32::try_from(e.size_bytes).map_err(|_| {
            format!(
                "partition `{}` size {:#x} exceeds u32",
                e.name, e.size_bytes
            )
        })?;
        buf[pos..pos + 2].copy_from_slice(&ESP_PART_MAGIC);
        buf[pos + 2] = e.kind_id;
        buf[pos + 3] = e.subtype_id;
        buf[pos + 4..pos + 8].copy_from_slice(&off_u32.to_le_bytes());
        buf[pos + 8..pos + 12].copy_from_slice(&sz_u32.to_le_bytes());
        let label_slot = &mut buf[pos + 12..pos + 28];
        label_slot.fill(0);
        let name_bytes = e.name.as_bytes();
        label_slot[..name_bytes.len()].copy_from_slice(name_bytes);
        buf[pos + 28..pos + 32].copy_from_slice(&e.flags.to_le_bytes());
        pos += 32;
    }

    let md5 = md5_digest(&buf[..pos]);
    buf[pos..pos + 2].copy_from_slice(&ESP_PART_MD5_MAGIC);
    buf[pos + 2..pos + 16].fill(0xFF);
    buf[pos + 16..pos + 32].copy_from_slice(&md5);

    Ok((buf, md5))
}

fn validate_compiled_entries(
    entries: &[CompiledPartitionEntry],
    flash_size_bytes: u64,
    table_offset: u64,
) -> Result<(u64, u64, usize, bool), String> {
    if flash_size_bytes == 0 || !flash_size_bytes.is_multiple_of(FLASH_SECTOR_ALIGN) {
        return Err(format!(
            "`flash_size_bytes` ({flash_size_bytes:#x}) must be > 0 and 4 KiB aligned"
        ));
    }
    if flash_size_bytes > u64::from(u32::MAX) {
        return Err(format!(
            "`flash_size_bytes` ({flash_size_bytes:#x}) exceeds 32-bit Espressif partition table limit"
        ));
    }
    if !table_offset.is_multiple_of(FLASH_SECTOR_ALIGN) {
        return Err(format!(
            "`table_offset` ({table_offset:#x}) must be 4 KiB aligned"
        ));
    }
    let min_part_offset = table_offset
        .checked_add(FLASH_SECTOR_ALIGN)
        .ok_or_else(|| "table_offset overflow".to_string())?;
    if min_part_offset >= flash_size_bytes {
        return Err(format!(
            "`table_offset` ({table_offset:#x}) + 4 KiB exceeds `flash_size_bytes` ({flash_size_bytes:#x})"
        ));
    }
    if entries.is_empty() {
        return Err("partition table contains zero partitions".into());
    }
    if entries.len() > MAX_PARTITION_ENTRIES {
        return Err(format!(
            "partition count ({}) exceeds maximum {MAX_PARTITION_ENTRIES}",
            entries.len()
        ));
    }

    let mut seen_names = BTreeSet::new();
    let mut used_bytes = 0u64;
    let mut highest_end = min_part_offset;
    let mut ota_slot_count = 0usize;
    let mut has_otadata = false;
    let mut spans: Vec<(u64, u64, &str)> = Vec::with_capacity(entries.len());

    for e in entries {
        validate_label(&e.name)?;
        if !seen_names.insert(e.name.clone()) {
            return Err(format!("duplicate partition name `{}`", e.name));
        }
        if e.size_bytes == 0 || !e.size_bytes.is_multiple_of(FLASH_SECTOR_ALIGN) {
            return Err(format!(
                "partition `{}` size ({:#x}) must be > 0 and 4 KiB aligned",
                e.name, e.size_bytes
            ));
        }
        if !e.offset.is_multiple_of(FLASH_SECTOR_ALIGN) {
            return Err(format!(
                "partition `{}` offset ({:#x}) must be 4 KiB aligned",
                e.name, e.offset
            ));
        }
        if e.kind_id == 0x00 && !e.offset.is_multiple_of(APP_PARTITION_ALIGN) {
            return Err(format!(
                "app partition `{}` offset ({:#x}) must be 64 KiB (0x10000) aligned",
                e.name, e.offset
            ));
        }
        if e.kind_id == 0x01 && e.subtype_id == 0x00 {
            if e.size_bytes != OTADATA_EXACT_SIZE {
                return Err(format!(
                    "otadata partition `{}` size ({:#x}) must be exactly 0x2000 (8 KiB)",
                    e.name, e.size_bytes
                ));
            }
            has_otadata = true;
        }
        if e.kind_id == 0x00 && (0x10..=0x1F).contains(&e.subtype_id) {
            ota_slot_count += 1;
        }
        if e.offset < min_part_offset {
            return Err(format!(
                "partition `{}` offset ({:#x}) overlaps bootloader/partition-table area (< {min_part_offset:#x})",
                e.name, e.offset
            ));
        }
        let end = e
            .offset
            .checked_add(e.size_bytes)
            .ok_or_else(|| format!("partition `{}` offset + size overflow", e.name))?;
        if end != e.end_offset {
            return Err(format!(
                "partition `{}` end_offset ({:#x}) does not equal offset + size ({end:#x})",
                e.name, e.end_offset
            ));
        }
        if end > flash_size_bytes {
            return Err(format!(
                "partition `{}` ({:#x}..{end:#x}) exceeds flash_size_bytes ({flash_size_bytes:#x})",
                e.name, e.offset
            ));
        }
        if e.flags & !(FLAG_ENCRYPTED | FLAG_READONLY) != 0 {
            return Err(format!(
                "partition `{}` has unsupported flag bits {:#x}",
                e.name, e.flags
            ));
        }
        used_bytes = used_bytes.saturating_add(e.size_bytes);
        highest_end = highest_end.max(end);
        spans.push((e.offset, end, e.name.as_str()));
    }

    spans.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(b.2))
    });
    for pair in spans.windows(2) {
        let (a_start, a_end, a_name) = pair[0];
        let (b_start, b_end, b_name) = pair[1];
        if a_end > b_start {
            return Err(format!(
                "partition `{a_name}` ({a_start:#x}..{a_end:#x}) overlaps `{b_name}` ({b_start:#x}..{b_end:#x})"
            ));
        }
    }

    Ok((used_bytes, highest_end, ota_slot_count, has_otadata))
}

/// Compiles declarative [`PartitionSpec`] entries into a validated
/// [`PartitionPlanManifest`], canonical 3072-byte `partitions.bin` (with
/// `0xEB 0xEB` MD5 terminator), and canonical `partitions.csv`.
pub fn compile_partition_plan(
    specs: &[PartitionSpec],
    flash_size_bytes: u64,
    table_offset: u64,
) -> Result<(PartitionPlanManifest, Vec<u8>, String), String> {
    let table_offset = if table_offset == 0 {
        DEFAULT_PARTITION_TABLE_OFFSET
    } else {
        table_offset
    };
    if flash_size_bytes == 0 || !flash_size_bytes.is_multiple_of(FLASH_SECTOR_ALIGN) {
        return Err(format!(
            "`flash_size_bytes` ({flash_size_bytes:#x}) must be > 0 and 4 KiB aligned"
        ));
    }
    if !table_offset.is_multiple_of(FLASH_SECTOR_ALIGN) {
        return Err(format!(
            "`table_offset` ({table_offset:#x}) must be 4 KiB aligned"
        ));
    }
    let min_part_offset = table_offset
        .checked_add(FLASH_SECTOR_ALIGN)
        .ok_or_else(|| "table_offset overflow".to_string())?;

    let mut cursor = min_part_offset;
    let mut entries = Vec::with_capacity(specs.len());
    for spec in specs {
        validate_label(&spec.name)?;
        let align = if spec.kind == 0x00 {
            APP_PARTITION_ALIGN
        } else {
            FLASH_SECTOR_ALIGN
        };
        let offset = match spec.offset {
            Some(off) => off,
            None => align_up(cursor, align)?,
        };
        let end_offset = offset
            .checked_add(spec.size)
            .ok_or_else(|| format!("partition `{}` offset + size overflow", spec.name))?;
        cursor = cursor.max(end_offset);

        entries.push(CompiledPartitionEntry {
            name: spec.name.clone(),
            kind: esp_part_kind_name(spec.kind),
            kind_id: spec.kind,
            subtype: esp_part_subtype_name(spec.kind, spec.subtype),
            subtype_id: spec.subtype,
            offset,
            offset_hex: fmt_hex_u64(offset),
            size_bytes: spec.size,
            size_hex: fmt_hex_u64(spec.size),
            end_offset,
            flags: spec.flags,
            flag_names: flag_names_from_mask(spec.flags),
        });
    }

    let (used_bytes, highest_end, ota_slot_count, has_otadata) =
        validate_compiled_entries(&entries, flash_size_bytes, table_offset)?;

    let (bin, md5) = encode_partition_bin(&entries)?;
    let csv = render_partition_csv(&entries);

    let avail_bytes = flash_size_bytes.saturating_sub(min_part_offset);
    let tail_free_bytes = flash_size_bytes.saturating_sub(highest_end);
    let unallocated_bytes = avail_bytes.saturating_sub(used_bytes);

    let manifest = PartitionPlanManifest {
        format: PARTITION_PLAN_FORMAT.into(),
        version: PARTITION_PLAN_VERSION,
        flash_size_bytes,
        table_offset,
        table_offset_hex: fmt_hex_u64(table_offset),
        partition_count: entries.len(),
        ota_slot_count,
        has_otadata,
        used_bytes,
        highest_end_offset: highest_end,
        tail_free_bytes,
        unallocated_bytes,
        bin_file: BIN_FILE.into(),
        bin_size_bytes: bin.len() as u64,
        bin_sha256: Digest::of_bytes(&bin).hex(),
        bin_crc32c: fmt_crc32c(crc32c(&bin)),
        table_md5: hex_bytes(&md5),
        csv_file: CSV_FILE.into(),
        csv_sha256: Digest::of_bytes(csv.as_bytes()).hex(),
        partitions: entries,
    };

    Ok((manifest, bin, csv))
}

/// Parses and fail-closed verifies a raw `partitions.bin` (`0xC00` bytes) and
/// its trailing `0xEB 0xEB` MD5 record, returning `(entries, md5_hex)`.
pub fn parse_and_verify_partition_bin(
    bin: &[u8],
    flash_size_bytes: u64,
    table_offset: u64,
) -> Result<(Vec<CompiledPartitionEntry>, String), String> {
    if bin.len() != PARTITION_TABLE_BIN_BYTES {
        return Err(format!(
            "`{BIN_FILE}` length ({} B) must be exactly {PARTITION_TABLE_BIN_BYTES} B (0xC00)",
            bin.len()
        ));
    }

    let mut pos = 0usize;
    let mut entries = Vec::new();
    let mut md5_hex: Option<String> = None;

    while pos + 32 <= bin.len() {
        let magic = [bin[pos], bin[pos + 1]];
        if magic == ESP_PART_MAGIC {
            let kind_id = bin[pos + 2];
            let subtype_id = bin[pos + 3];
            let offset = u64::from(u32::from_le_bytes([
                bin[pos + 4],
                bin[pos + 5],
                bin[pos + 6],
                bin[pos + 7],
            ]));
            let size_bytes = u64::from(u32::from_le_bytes([
                bin[pos + 8],
                bin[pos + 9],
                bin[pos + 10],
                bin[pos + 11],
            ]));
            let label_raw = &bin[pos + 12..pos + 28];
            let nul = label_raw
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(label_raw.len());
            if label_raw[nul..].iter().any(|&b| b != 0) {
                return Err(format!(
                    "`{BIN_FILE}` entry at {pos:#x} has non-zero trailing bytes after NUL in label"
                ));
            }
            let name = std::str::from_utf8(&label_raw[..nul])
                .map_err(|_| format!("`{BIN_FILE}` entry at {pos:#x}: non-UTF-8 label"))?
                .to_string();
            let flags =
                u32::from_le_bytes([bin[pos + 28], bin[pos + 29], bin[pos + 30], bin[pos + 31]]);
            let end_offset = offset
                .checked_add(size_bytes)
                .ok_or_else(|| format!("partition `{name}` offset + size overflow"))?;
            entries.push(CompiledPartitionEntry {
                name,
                kind: esp_part_kind_name(kind_id),
                kind_id,
                subtype: esp_part_subtype_name(kind_id, subtype_id),
                subtype_id,
                offset,
                offset_hex: fmt_hex_u64(offset),
                size_bytes,
                size_hex: fmt_hex_u64(size_bytes),
                end_offset,
                flags,
                flag_names: flag_names_from_mask(flags),
            });
            pos += 32;
        } else if magic == ESP_PART_MD5_MAGIC {
            if !bin[pos + 2..pos + 16].iter().all(|&b| b == 0xFF) {
                return Err(format!(
                    "`{BIN_FILE}` MD5 record at {pos:#x} has invalid non-0xFF padding"
                ));
            }
            let stored = &bin[pos + 16..pos + 32];
            let computed = md5_digest(&bin[..pos]);
            if stored != computed {
                return Err(format!(
                    "`{BIN_FILE}` MD5 mismatch (stored {}, computed {})",
                    hex_bytes(stored),
                    hex_bytes(&computed)
                ));
            }
            md5_hex = Some(hex_bytes(&computed));
            pos += 32;
            if !bin[pos..].iter().all(|&b| b == 0xFF) {
                return Err(format!(
                    "`{BIN_FILE}` has non-0xFF trailing bytes after MD5 record at {pos:#x}"
                ));
            }
            break;
        } else if magic == ESP_PART_EMPTY_MAGIC {
            return Err(format!(
                "`{BIN_FILE}` is missing mandatory 0xEB 0xEB MD5 terminator record"
            ));
        } else {
            return Err(format!(
                "`{BIN_FILE}` at {pos:#x}: unexpected entry magic {:#04x} {:#04x}",
                magic[0], magic[1]
            ));
        }
    }

    let Some(md5) = md5_hex else {
        return Err(format!(
            "`{BIN_FILE}` reached EOF without 0xEB 0xEB MD5 terminator record"
        ));
    };

    validate_compiled_entries(&entries, flash_size_bytes, table_offset)?;
    Ok((entries, md5))
}

/// Fail-closed offline verifier for a `partition-plan/` directory on disk.
pub fn verify_partition_plan_dir(
    plan_dir: &Path,
    expected_flash_size_bytes: u64,
) -> Result<PartitionPlanVerifyReport, String> {
    if !plan_dir.is_dir() {
        return Err("partition-plan root is not a directory".into());
    }

    let mut entries: Vec<_> = std::fs::read_dir(plan_dir)
        .map_err(|e| format!("reading partition-plan directory: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating partition-plan directory: {e}"))?;
    entries.sort_by_key(|e| e.file_name());

    let mut found = BTreeSet::new();
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("non-UTF-8 filename in partition-plan tree".into());
        };
        let meta = std::fs::symlink_metadata(entry.path())
            .map_err(|e| format!("stat `{name_str}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "symlink `{name_str}` is forbidden in partition-plan tree"
            ));
        }
        if !meta.is_file() {
            return Err(format!(
                "non-regular file `{name_str}` is forbidden in partition-plan tree"
            ));
        }
        found.insert(name_str.to_string());
    }

    let allowed: BTreeSet<String> = [
        BIN_FILE.to_string(),
        CSV_FILE.to_string(),
        MANIFEST_FILE.to_string(),
    ]
    .into_iter()
    .collect();
    if found != allowed {
        return Err(format!(
            "partition-plan tree must contain exactly `{BIN_FILE}`, `{CSV_FILE}`, and `{MANIFEST_FILE}`, found {:?}",
            found
        ));
    }

    let man_bytes = std::fs::read(plan_dir.join(MANIFEST_FILE))
        .map_err(|e| format!("reading `{MANIFEST_FILE}`: {e}"))?;
    let manifest: PartitionPlanManifest = serde_json::from_slice(&man_bytes)
        .map_err(|e| format!("parsing `{MANIFEST_FILE}`: {e}"))?;
    if manifest.format != PARTITION_PLAN_FORMAT || manifest.version != PARTITION_PLAN_VERSION {
        return Err(format!(
            "`{MANIFEST_FILE}` has format `{}` version {}, expected `{PARTITION_PLAN_FORMAT}` version {PARTITION_PLAN_VERSION}",
            manifest.format, manifest.version
        ));
    }
    if expected_flash_size_bytes > 0 && manifest.flash_size_bytes > expected_flash_size_bytes {
        return Err(format!(
            "partition plan flash_size_bytes ({:#x}) exceeds expected ceiling ({expected_flash_size_bytes:#x})",
            manifest.flash_size_bytes
        ));
    }

    let effective_flash = if expected_flash_size_bytes > 0 {
        expected_flash_size_bytes
    } else {
        manifest.flash_size_bytes
    };

    let bin =
        std::fs::read(plan_dir.join(BIN_FILE)).map_err(|e| format!("reading `{BIN_FILE}`: {e}"))?;
    let (parsed_entries, computed_md5) =
        parse_and_verify_partition_bin(&bin, effective_flash, manifest.table_offset)?;

    if parsed_entries != manifest.partitions {
        return Err(format!(
            "`{BIN_FILE}` entries do not match `{MANIFEST_FILE}` partitions"
        ));
    }
    if computed_md5 != manifest.table_md5 {
        return Err(format!(
            "`{MANIFEST_FILE}` table_md5 ({}) does not match `{BIN_FILE}` MD5 ({computed_md5})",
            manifest.table_md5
        ));
    }

    let got_bin_sha = Digest::of_bytes(&bin).hex();
    if got_bin_sha != manifest.bin_sha256 {
        return Err(format!(
            "`{BIN_FILE}` SHA-256 mismatch (expected {}, got {got_bin_sha})",
            manifest.bin_sha256
        ));
    }
    let got_bin_crc = fmt_crc32c(crc32c(&bin));
    if got_bin_crc != manifest.bin_crc32c {
        return Err(format!(
            "`{BIN_FILE}` CRC-32C mismatch (expected {}, got {got_bin_crc})",
            manifest.bin_crc32c
        ));
    }

    let csv_on_disk = std::fs::read_to_string(plan_dir.join(CSV_FILE))
        .map_err(|e| format!("reading `{CSV_FILE}`: {e}"))?;
    let expected_csv = render_partition_csv(&parsed_entries);
    if csv_on_disk != expected_csv {
        return Err(format!(
            "`{CSV_FILE}` does not match canonical rendering of `{BIN_FILE}`"
        ));
    }
    let got_csv_sha = Digest::of_bytes(csv_on_disk.as_bytes()).hex();
    if got_csv_sha != manifest.csv_sha256 {
        return Err(format!(
            "`{CSV_FILE}` SHA-256 mismatch (expected {}, got {got_csv_sha})",
            manifest.csv_sha256
        ));
    }

    let (used_bytes, highest_end, ota_slot_count, has_otadata) = validate_compiled_entries(
        &parsed_entries,
        manifest.flash_size_bytes,
        manifest.table_offset,
    )?;
    let tail_free_bytes = manifest.flash_size_bytes.saturating_sub(highest_end);
    if manifest.partition_count != parsed_entries.len()
        || manifest.used_bytes != used_bytes
        || manifest.highest_end_offset != highest_end
        || manifest.tail_free_bytes != tail_free_bytes
        || manifest.ota_slot_count != ota_slot_count
        || manifest.has_otadata != has_otadata
    {
        return Err(format!(
            "`{MANIFEST_FILE}` summary counters do not match verified `{BIN_FILE}`"
        ));
    }

    Ok(PartitionPlanVerifyReport {
        format: PARTITION_PLAN_VERIFY_FORMAT.into(),
        version: PARTITION_PLAN_VERIFY_VERSION,
        verified: true,
        md5_verified: true,
        csv_verified: true,
        flash_size_bytes: manifest.flash_size_bytes,
        table_offset: manifest.table_offset,
        partition_count: parsed_entries.len(),
        ota_slot_count,
        used_bytes,
        tail_free_bytes,
        bin_sha256: got_bin_sha,
        table_md5: computed_md5,
    })
}

/// Compiles a declarative board-agnostic Espressif partition-table spec (JSON
/// or CSV) into a deterministic `Tree` (`partitions.bin`, `partitions.csv`,
/// `partition-plan.json`) plus standalone `bin`, `csv`, and `manifest`
/// artifacts.
#[node(
    id = "gaia.firmware.partition-plan",
    inputs(store, spec, flash_size_bytes, table_offset),
    outputs(plan, bin, csv, manifest)
)]
pub fn firmware_partition_plan(
    store: &str,
    spec: &str,
    flash_size_bytes: u64,
    table_offset: u64,
    cx: &Ctx,
) -> Result<(Tree, Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);
    let eff_table_offset = if table_offset == 0 {
        DEFAULT_PARTITION_TABLE_OFFSET
    } else {
        table_offset
    };

    let key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("spec", spec)
        .config("flash_size_bytes", flash_size_bytes.to_string())
        .config("table_offset", eff_table_offset.to_string())
        .finish();

    let made = Step::new(&store, cx, MAKE_NAME, key).look_up_or_make(
        &[
            ("plan", Path::new(PLAN_DIR)),
            ("bin", Path::new(BIN_FILE)),
            ("csv", Path::new(CSV_FILE)),
            ("manifest", Path::new(MANIFEST_FILE)),
        ],
        |work| {
            let specs = parse_partition_specs(spec).map_err(fail)?;
            let (manifest, bin, csv) =
                compile_partition_plan(&specs, flash_size_bytes, eff_table_offset).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;

            let root = work.dir().join(PLAN_DIR);
            mkdir_0755(&root).map_err(fail)?;
            write_file_0644(&root.join(BIN_FILE), &bin).map_err(fail)?;
            write_file_0644(&root.join(CSV_FILE), csv.as_bytes()).map_err(fail)?;
            write_file_0644(&root.join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(BIN_FILE), &bin).map_err(fail)?;
            write_file_0644(&work.dir().join(CSV_FILE), csv.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(MANIFEST_FILE), &json).map_err(fail)
        },
    )?;

    Ok((
        Tree {
            object: made.outputs["plan"].into(),
            entries: Vec::new(),
        },
        Artifact {
            kind: ArtifactKind::parse("bin"),
            object: made.outputs["bin"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("csv"),
            object: made.outputs["csv"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: made.outputs["manifest"].into(),
        },
    ))
}

/// Fail-closed offline verifier re-parsing `partitions.bin` and its `0xEB 0xEB`
/// MD5 terminator, re-checking 4 KiB / 64 KiB alignment, overlap, flash fit,
/// and canonical `partitions.csv` + `partition-plan.json` parity.
#[node(
    id = "gaia.check.partition-plan",
    inputs(store, plan, expected_flash_size_bytes),
    outputs(report)
)]
pub fn check_partition_plan(
    store: &str,
    plan: Tree,
    expected_flash_size_bytes: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let plan_obj = plan
        .object
        .object_ref()
        .ok_or_else(|| fail("`plan` tree is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config(
            "expected_flash_size_bytes",
            expected_flash_size_bytes.to_string(),
        )
        .input("plan", plan_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let report =
                verify_partition_plan_dir(&store.path(&plan_obj), expected_flash_size_bytes)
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
    use crate::verify::verify_esp_bin;

    const SAMPLE_JSON: &str = r#"[
      {"name":"nvs",          "type":"data", "subtype":"nvs",      "offset":"0x9000", "size":"24K"},
      {"name":"otadata",      "type":"data", "subtype":"ota",      "size":"8K"},
      {"name":"ota_0",        "type":"app",  "subtype":"ota_0",    "size":"1536K"},
      {"name":"ota_1",        "type":"app",  "subtype":"ota_1",    "size":"1536K"},
      {"name":"web_assets",   "type":"data", "subtype":"spiffs",   "size":"512K", "flags":["readonly"]},
      {"name":"clip_fixture", "type":"data", "subtype":"0x40",     "size":"256K", "flags":"readonly"},
      {"name":"coredump",     "type":"data", "subtype":"coredump", "size":"64K"}
    ]"#;

    #[test]
    fn compiles_verifies_partition_plan_round_trips_esp_bin_and_fails_closed() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let _store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let flash_4m = 4 * 1024 * 1024u64;
        let (plan_a, bin_a, csv_a, man_a) =
            firmware_partition_plan(&sa, SAMPLE_JSON, flash_4m, 0, &Ctx::new()).expect("plan a");
        let (plan_b, bin_b, csv_b, man_b) =
            firmware_partition_plan(&sb, SAMPLE_JSON, flash_4m, 0, &Ctx::new()).expect("plan b");
        assert_eq!(plan_a.object, plan_b.object);
        assert_eq!(bin_a.object, bin_b.object);
        assert_eq!(csv_a.object, csv_b.object);
        assert_eq!(man_a.object, man_b.object);

        let ver_a =
            check_partition_plan(&sa, plan_a.clone(), flash_4m, &Ctx::new()).expect("ver a");
        let ver_b = check_partition_plan(&sb, plan_b, flash_4m, &Ctx::new()).expect("ver b");
        assert_eq!(ver_a.object, ver_b.object);

        let man: PartitionPlanManifest = serde_json::from_slice(
            &std::fs::read(man_a.object.path_in(&store_a).expect("man")).expect("read man"),
        )
        .expect("parse man");
        assert_eq!(man.format, PARTITION_PLAN_FORMAT);
        assert_eq!(man.version, PARTITION_PLAN_VERSION);
        assert_eq!(man.partition_count, 7);
        assert_eq!(man.ota_slot_count, 2);
        assert!(man.has_otadata);
        assert_eq!(man.partitions[0].name, "nvs");
        assert_eq!(man.partitions[0].offset, 0x9000);
        assert_eq!(man.partitions[1].name, "otadata");
        assert_eq!(man.partitions[1].offset, 0xF000);
        assert_eq!(man.partitions[1].size_bytes, 0x2000);
        // 0xF000 + 0x2000 = 0x11000 -> app partition ota_0 auto-aligned up to 64 KiB (0x20000)!
        assert_eq!(man.partitions[2].name, "ota_0");
        assert_eq!(man.partitions[2].offset, 0x20000);
        assert_eq!(man.partitions[3].name, "ota_1");
        assert_eq!(man.partitions[3].offset, 0x1A0000);
        assert_eq!(man.partitions[4].name, "web_assets");
        assert_eq!(man.partitions[4].flag_names, vec!["readonly"]);
        assert_eq!(man.partitions[5].name, "clip_fixture");
        assert_eq!(man.partitions[5].subtype_id, 0x40);
        assert_eq!(man.partitions[6].name, "coredump");
        assert!(man.highest_end_offset <= flash_4m);

        // Compiling the emitted CSV reproduces the exact same binary & manifest!
        let csv_text =
            std::fs::read_to_string(csv_a.object.path_in(&store_a).expect("csv")).expect("csv");
        let (plan_csv, bin_csv, _, man_csv) =
            firmware_partition_plan(&sa, &csv_text, flash_4m, 0, &Ctx::new()).expect("from csv");
        assert_eq!(plan_csv.object, plan_a.object);
        assert_eq!(bin_csv.object, bin_a.object);
        assert_eq!(man_csv.object, man_a.object);

        // Verify the emitted `partitions.bin` at 0x8000 directly via Gaia's `verify_esp_bin`!
        let bin_bytes =
            std::fs::read(bin_a.object.path_in(&store_a).expect("bin")).expect("read bin");
        assert_eq!(bin_bytes.len(), PARTITION_TABLE_BIN_BYTES);
        let mut synthetic_flash = vec![0xFFu8; 0x9000];
        // Minimal valid 1-segment Espressif bootloader at 0x0000 (24B header + 8B seg hdr + 16B payload + 16B padded XOR checksum).
        let mut boot = vec![0xE9, 1, 0x02, 0x20]; // magic, segment_count, spi_mode, spi_speed/size
        boot.extend_from_slice(&0x4038_0000u32.to_le_bytes()); // entry
        boot.extend_from_slice(&[0u8; 16]); // extended header (hash_appended=0)
        boot.extend_from_slice(&0x3FC9_0000u32.to_le_bytes()); // load_addr
        boot.extend_from_slice(&16u32.to_le_bytes()); // data_len
        let seg_data = [0xA5u8; 16];
        boot.extend_from_slice(&seg_data);
        let xor = seg_data.iter().fold(0xEFu8, |acc, &b| acc ^ b);
        while (boot.len() + 1) % 16 != 0 {
            boot.push(0);
        }
        boot.push(xor);
        synthetic_flash[..boot.len()].copy_from_slice(&boot);
        synthetic_flash[0x8000..0x8000 + PARTITION_TABLE_BIN_BYTES].copy_from_slice(&bin_bytes);
        let flash_sha = Digest::of_bytes(&synthetic_flash).hex();
        let esp_rep = verify_esp_bin(&synthetic_flash, &flash_sha)
            .expect("verify_esp_bin must accept compiled partitions.bin");
        assert_eq!(esp_rep.esp_partition_table_md5_verified, Some(true));
        assert_eq!(esp_rep.partitions.len(), 7);
        assert_eq!(esp_rep.partitions[2].label, "ota_0");
        assert_eq!(esp_rep.partitions[2].offset, 0x20000);

        let ver: PartitionPlanVerifyReport = serde_json::from_slice(
            &std::fs::read(ver_a.object.path_in(&store_a).expect("ver")).expect("read ver"),
        )
        .expect("parse ver");
        assert_eq!(ver.format, PARTITION_PLAN_VERIFY_FORMAT);
        assert_eq!(ver.version, PARTITION_PLAN_VERIFY_VERSION);
        assert!(ver.verified);
        assert!(ver.md5_verified);
        assert!(ver.csv_verified);

        // Fail-closed checks:
        // 1) App partition not 64 KiB aligned.
        let bad_app_align =
            r#"[{"name":"ota_0","type":"app","subtype":"ota_0","offset":"0x11000","size":"1M"}]"#;
        let err = compile_partition_plan(
            &parse_partition_specs(bad_app_align).expect("parse"),
            flash_4m,
            0,
        )
        .expect_err("unaligned app must fail");
        assert!(err.contains("64 KiB"), "{err}");

        // 2) Overlapping partitions.
        let overlap = r#"[
          {"name":"nvs","type":"data","subtype":"nvs","offset":"0x9000","size":"24K"},
          {"name":"bad","type":"data","subtype":"spiffs","offset":"0xA000","size":"16K"}
        ]"#;
        let err =
            compile_partition_plan(&parse_partition_specs(overlap).expect("parse"), flash_4m, 0)
                .expect_err("overlap must fail");
        assert!(err.contains("overlaps"), "{err}");

        // 3) Overflows flash_size_bytes.
        let err = compile_partition_plan(
            &parse_partition_specs(SAMPLE_JSON).expect("parse"),
            2 * 1024 * 1024,
            0,
        )
        .expect_err("overflow must fail");
        assert!(err.contains("exceeds flash_size_bytes"), "{err}");

        // 4) Wrong otadata size (!= 8 KiB).
        let bad_otadata =
            r#"[{"name":"otadata","type":"data","subtype":"ota","offset":"0x9000","size":"4K"}]"#;
        let err = compile_partition_plan(
            &parse_partition_specs(bad_otadata).expect("parse"),
            flash_4m,
            0,
        )
        .expect_err("bad otadata size must fail");
        assert!(err.contains("0x2000"), "{err}");

        // 5) Single-bit tamper in partitions.bin caught by MD5 check!
        let tamper_dir = work.path().join("tamper");
        std::fs::create_dir_all(&tamper_dir).expect("mkdir");
        let plan_dir = plan_a.object.path_in(&store_a).expect("plan dir");
        for f in [BIN_FILE, CSV_FILE, MANIFEST_FILE] {
            gaia_store::copy_file(plan_dir.join(f), tamper_dir.join(f)).expect("cp");
        }
        let mut flipped = std::fs::read(tamper_dir.join(BIN_FILE)).expect("r bin");
        flipped[15] ^= 0x01;
        std::fs::write(tamper_dir.join(BIN_FILE), flipped).expect("w bin");
        let err = verify_partition_plan_dir(&tamper_dir, flash_4m)
            .expect_err("tampered partitions.bin must fail");
        assert!(err.contains("MD5 mismatch"), "{err}");

        // 6) Extra file inside plan tree fails closed.
        let extra_dir = work.path().join("extra");
        std::fs::create_dir_all(&extra_dir).expect("mkdir");
        for f in [BIN_FILE, CSV_FILE, MANIFEST_FILE] {
            gaia_store::copy_file(plan_dir.join(f), extra_dir.join(f)).expect("cp");
        }
        std::fs::write(extra_dir.join("junk.txt"), b"x").expect("w junk");
        let err =
            verify_partition_plan_dir(&extra_dir, flash_4m).expect_err("extra file must fail");
        assert!(err.contains("must contain exactly"), "{err}");
    }
}
