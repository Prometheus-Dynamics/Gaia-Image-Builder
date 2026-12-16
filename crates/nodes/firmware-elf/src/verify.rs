//! `gaia.check.firmware-image`: pure-Rust, zero-unsafe firmware image integrity
//! verifier supporting Intel HEX (`.hex`), Microsoft UF2 (`.uf2`), and
//! Espressif standalone/merged flash images (`.bin`).
//!
//! Validates checksums, magic numbers, block/segment bounds, optional UF2
//! family ID, and appended SHA-256 digests (`hash_appended == 1`) with zero
//! external tools, emitting a deterministic `image-verify.json` report
//! (`gaia.firmware-image-verify` v1).

use crate::convert::{
    UF2_BLOCK_BYTES, UF2_FLAG_FAMILY_ID_PRESENT, UF2_MAGIC_END, UF2_MAGIC_START0, UF2_MAGIC_START1,
    UF2_PAYLOAD_BYTES,
};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::{Digest, file_digest};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::path::Path;

const NAME: &str = "gaia.check.firmware-image";
const RECIPE_VERSION: u32 = 3;
const REPORT_FILE: &str = "image-verify.json";

const ESP_IMAGE_MAGIC: u8 = 0xE9;
const ESP_CHECKSUM_MAGIC: u8 = 0xEF;
const ESP_APP_DESC_MAGIC: u32 = 0xABCD_5432;
const ESP_APP_DESC_BYTES: usize = 256;
const ESP_PART_TABLE_OFFSET: usize = 0x8000;
const ESP_PART_TABLE_SECTOR_END: usize = 0x9000;
const ESP_PART_TABLE_MAX_BYTES: usize = 0xC00;
const ESP_PART_MAGIC: [u8; 2] = [0xAA, 0x50];
const ESP_PART_MD5_MAGIC: [u8; 2] = [0xEB, 0xEB];
const ESP_PART_EMPTY_MAGIC: [u8; 2] = [0xFF, 0xFF];

/// Schema identifier of [`ImageVerifyReport`].
pub const IMAGE_VERIFY_FORMAT: &str = "gaia.firmware-image-verify";
/// Schema version of [`ImageVerifyReport`].
pub const IMAGE_VERIFY_VERSION: u32 = 1;

/// Parsed Espressif `esp_app_desc_t` header (`magic_word = 0xABCD5432`)
/// embedded at the start of an app image's DROM/rodata segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EspAppDescriptor {
    pub secure_version: u32,
    pub version: String,
    pub project_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idf_ver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_elf_sha256: Option<String>,
}

/// One verified entry from an Espressif binary partition table (`0x8000`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionVerifyEntry {
    pub label: String,
    pub kind: String,
    pub subtype: String,
    pub offset: u64,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_bytes: Option<u64>,
}

/// Deterministic firmware image integrity report (`image-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageVerifyReport {
    pub format: String,
    pub version: u32,
    pub image_format: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uf2_family_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_point: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esp_chip_id: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esp_segment_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esp_images_verified: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esp_hash_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esp_partition_table_md5_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esp_app_desc: Option<EspAppDescriptor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partitions: Vec<PartitionVerifyEntry>,
}

/// Pure-Rust RFC 1321 MD5 digest, used for verifying Espressif binary partition
/// table integrity records (`0xEB 0xEB`).
pub fn md5_digest(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76a_a478,
        0xe8c7_b756,
        0x2420_70db,
        0xc1bd_ceee,
        0xf57c_0faf,
        0x4787_c62a,
        0xa830_4613,
        0xfd46_9501,
        0x6980_98d8,
        0x8b44_f7af,
        0xffff_5bb1,
        0x895c_d7be,
        0x6b90_1122,
        0xfd98_7193,
        0xa679_438e,
        0x49b4_0821,
        0xf61e_2562,
        0xc040_b340,
        0x265e_5a51,
        0xe9b6_c7aa,
        0xd62f_105d,
        0x0244_1453,
        0xd8a1_e681,
        0xe7d3_fbc8,
        0x21e1_cde6,
        0xc337_07d6,
        0xf4d5_0d87,
        0x455a_14ed,
        0xa9e3_e905,
        0xfcef_a3f8,
        0x676f_02d9,
        0x8d2a_4c8a,
        0xfffa_3942,
        0x8771_f681,
        0x6d9d_6122,
        0xfde5_380c,
        0xa4be_ea44,
        0x4bde_cfa9,
        0xf6bb_4b60,
        0xbebf_bc70,
        0x289b_7ec6,
        0xeaa1_27fa,
        0xd4ef_3085,
        0x0488_1d05,
        0xd9d4_d039,
        0xe6db_99e5,
        0x1fa2_7cf8,
        0xc4ac_5665,
        0xf429_2244,
        0x432a_ff97,
        0xab94_23a7,
        0xfc93_a039,
        0x655b_59c3,
        0x8f0c_cc92,
        0xffef_f47d,
        0x8584_5dd1,
        0x6fa8_7e4f,
        0xfe2c_e6e0,
        0xa301_4314,
        0x4e08_11a1,
        0xf753_7e82,
        0xbd3a_f235,
        0x2ad7_d2bb,
        0xeb86_d391,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (
        0x6745_2301u32,
        0xefcd_ab89u32,
        0x98ba_dcfeu32,
        0x1032_5476u32,
    );

    for block in padded.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, w) in block.as_chunks::<4>().0.iter().enumerate() {
            m[i] = u32::from_le_bytes(*w);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

pub(crate) fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn esp_part_kind_name(kind: u8) -> String {
    match kind {
        0x00 => "app".into(),
        0x01 => "data".into(),
        0x3F => "bootloader".into(),
        other => format!("{other:#04x}"),
    }
}

pub(crate) fn esp_part_subtype_name(kind: u8, subtype: u8) -> String {
    match (kind, subtype) {
        (0x00, 0x00) => "factory".into(),
        (0x00, 0x10..=0x1F) => format!("ota_{}", subtype - 0x10),
        (0x00, 0x20) => "test".into(),
        (0x01, 0x00) => "ota".into(),
        (0x01, 0x01) => "phy".into(),
        (0x01, 0x02) => "nvs".into(),
        (0x01, 0x03) => "coredump".into(),
        (0x01, 0x04) => "nvs_keys".into(),
        (0x01, 0x05) => "efuse".into(),
        (0x01, 0x06) => "undefined".into(),
        (0x01, 0x80) => "esphttpd".into(),
        (0x01, 0x81) => "fat".into(),
        (0x01, 0x82) => "spiffs".into(),
        (0x01, 0x83) => "littlefs".into(),
        (_, other) => format!("{other:#04x}"),
    }
}

/// Detects the firmware image format from its raw bytes.
pub fn detect_format(bytes: &[u8]) -> Result<&'static str, String> {
    if bytes.len() >= UF2_BLOCK_BYTES
        && bytes.len().is_multiple_of(UF2_BLOCK_BYTES)
        && u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == UF2_MAGIC_START0
        && u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) == UF2_MAGIC_START1
    {
        return Ok("uf2");
    }
    if bytes.starts_with(b":") {
        return Ok("hex");
    }
    if bytes.first() == Some(&b'S') && matches!(bytes.get(1), Some(b'0'..=b'9')) {
        return Ok("srec");
    }
    let has_part_table = bytes.len() >= ESP_PART_TABLE_OFFSET + 32
        && bytes[ESP_PART_TABLE_OFFSET..ESP_PART_TABLE_OFFSET + 2] == ESP_PART_MAGIC;
    if bytes.first() == Some(&ESP_IMAGE_MAGIC) || has_part_table {
        return Ok("esp-bin");
    }
    Err(
        "unable to auto-detect firmware image format (expected Intel HEX, S-Record, UF2, or Espressif .bin)"
            .into(),
    )
}

/// Verifies an Intel HEX (I32HEX) image byte slice.
pub fn verify_intel_hex(bytes: &[u8], sha256: &str) -> Result<ImageVerifyReport, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "Intel HEX image is not valid UTF-8/ASCII".to_string())?;
    let mut record_count = 0u64;
    let mut payload_bytes = 0u64;
    let mut entry_point: Option<String> = None;
    let mut saw_eof = false;

    for (line_idx, raw_line) in text.lines().enumerate() {
        let line_no = line_idx + 1;
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if saw_eof {
            return Err(format!(
                "Intel HEX line {line_no}: unexpected record after EOF (01)"
            ));
        }
        let Some(hex_body) = line.strip_prefix(':') else {
            return Err(format!("Intel HEX line {line_no}: missing leading `:`"));
        };
        if hex_body.len() < 10 || hex_body.len() % 2 != 0 {
            return Err(format!(
                "Intel HEX line {line_no}: invalid record length ({} hex chars)",
                hex_body.len()
            ));
        }
        let mut parsed = Vec::with_capacity(hex_body.len() / 2);
        for chunk in hex_body.as_bytes().as_chunks::<2>().0 {
            let s = std::str::from_utf8(chunk)
                .map_err(|_| format!("Intel HEX line {line_no}: non-ASCII hex"))?;
            let b = u8::from_str_radix(s, 16)
                .map_err(|_| format!("Intel HEX line {line_no}: invalid hex byte `{s}`"))?;
            parsed.push(b);
        }
        let sum = parsed.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        if sum != 0 {
            return Err(format!(
                "Intel HEX line {line_no}: checksum failed (sum={sum:#04x}, expected 0x00)"
            ));
        }
        let byte_count = usize::from(parsed[0]);
        let addr16 = u16::from_be_bytes([parsed[1], parsed[2]]);
        let rec_type = parsed[3];
        let payload = &parsed[4..parsed.len() - 1];
        if payload.len() != byte_count {
            return Err(format!(
                "Intel HEX line {line_no}: declared {byte_count} data byte(s), got {}",
                payload.len()
            ));
        }
        record_count += 1;
        match rec_type {
            0x00 => {
                if u32::from(addr16) + payload.len() as u32 > 0x1_0000 {
                    return Err(format!(
                        "Intel HEX line {line_no}: data record crosses 64 KiB boundary"
                    ));
                }
                payload_bytes = payload_bytes.saturating_add(payload.len() as u64);
            }
            0x01 => {
                if byte_count != 0 {
                    return Err(format!(
                        "Intel HEX line {line_no}: EOF record must have 0 data bytes"
                    ));
                }
                saw_eof = true;
            }
            0x02 | 0x04 => {
                if byte_count != 2 {
                    return Err(format!(
                        "Intel HEX line {line_no}: extended address record ({rec_type:#04x}) must have 2 data bytes"
                    ));
                }
            }
            0x03 | 0x05 => {
                if byte_count != 4 {
                    return Err(format!(
                        "Intel HEX line {line_no}: start address record ({rec_type:#04x}) must have 4 data bytes"
                    ));
                }
                if rec_type == 0x05 {
                    let addr = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                    entry_point = Some(format!("{addr:#010x}"));
                }
            }
            other => {
                return Err(format!(
                    "Intel HEX line {line_no}: unknown record type {other:#04x}"
                ));
            }
        }
    }

    if !saw_eof {
        return Err("Intel HEX image is missing EOF (01) record".into());
    }

    Ok(ImageVerifyReport {
        format: IMAGE_VERIFY_FORMAT.into(),
        version: IMAGE_VERIFY_VERSION,
        image_format: "hex".into(),
        size_bytes: bytes.len() as u64,
        sha256: sha256.into(),
        verified: true,
        record_count: Some(record_count),
        block_count: None,
        uf2_family_id: None,
        payload_bytes: Some(payload_bytes),
        entry_point,
        esp_chip_id: None,
        esp_segment_count: None,
        esp_images_verified: None,
        esp_hash_verified: None,
        esp_partition_table_md5_verified: None,
        esp_app_desc: None,
        partitions: Vec::new(),
    })
}

/// Verifies a Motorola S-Record (`.srec`) image byte slice: record framing,
/// byte count, one's-complement checksum (`sum == 0xFF`), optional `S5`/`S6`
/// data-record count, and `S7`/`S8`/`S9` start-address terminator.
pub fn verify_srec(bytes: &[u8], sha256: &str) -> Result<ImageVerifyReport, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "S-Record image is not valid UTF-8/ASCII".to_string())?;
    let mut record_count = 0u64;
    let mut data_records = 0u64;
    let mut payload_bytes = 0u64;
    let mut entry_point: Option<String> = None;
    let mut saw_term = false;

    for (line_idx, raw_line) in text.lines().enumerate() {
        let line_no = line_idx + 1;
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if saw_term {
            return Err(format!(
                "S-Record line {line_no}: unexpected record after terminator (S7/S8/S9)"
            ));
        }
        let Some(rest) = line.strip_prefix('S') else {
            return Err(format!("S-Record line {line_no}: missing leading `S`"));
        };
        let Some(&type_ch) = rest.as_bytes().first() else {
            return Err(format!("S-Record line {line_no}: missing record type"));
        };
        if !type_ch.is_ascii_digit() {
            return Err(format!(
                "S-Record line {line_no}: invalid record type `{}`",
                char::from(type_ch)
            ));
        }
        let rec_type = type_ch - b'0';
        let hex_body = &rest[1..];
        if hex_body.len() < 8 || !hex_body.len().is_multiple_of(2) {
            return Err(format!(
                "S-Record line {line_no}: invalid record length ({} hex chars)",
                hex_body.len()
            ));
        }
        let mut parsed = Vec::with_capacity(hex_body.len() / 2);
        for chunk in hex_body.as_bytes().as_chunks::<2>().0 {
            let s = std::str::from_utf8(chunk)
                .map_err(|_| format!("S-Record line {line_no}: non-ASCII hex"))?;
            let b = u8::from_str_radix(s, 16)
                .map_err(|_| format!("S-Record line {line_no}: invalid hex byte `{s}`"))?;
            parsed.push(b);
        }
        let byte_count = usize::from(parsed[0]);
        if byte_count != parsed.len() - 1 {
            return Err(format!(
                "S-Record line {line_no}: count byte {byte_count} does not match remaining {} bytes",
                parsed.len() - 1
            ));
        }
        let sum = parsed.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        if sum != 0xFF {
            return Err(format!(
                "S-Record line {line_no}: checksum failed (sum={sum:#04x}, expected 0xff)"
            ));
        }
        let addr_len: usize = match rec_type {
            0 | 1 | 5 | 9 => 2,
            2 | 6 | 8 => 3,
            3 | 7 => 4,
            other => {
                return Err(format!(
                    "S-Record line {line_no}: unsupported record type S{other}"
                ));
            }
        };
        if byte_count < addr_len + 1 {
            return Err(format!(
                "S-Record line {line_no}: S{rec_type} count {byte_count} too small for {addr_len}-byte address + checksum"
            ));
        }
        let addr_slice = &parsed[1..1 + addr_len];
        let payload = &parsed[1 + addr_len..parsed.len() - 1];
        let mut addr: u32 = 0;
        for &b in addr_slice {
            addr = (addr << 8) | u32::from(b);
        }
        record_count += 1;
        match rec_type {
            0 => {}
            1..=3 => {
                data_records += 1;
                payload_bytes = payload_bytes.saturating_add(payload.len() as u64);
            }
            5 | 6 => {
                if !payload.is_empty() {
                    return Err(format!(
                        "S-Record line {line_no}: S{rec_type} count record must have 0 data bytes"
                    ));
                }
                if u64::from(addr) != data_records {
                    return Err(format!(
                        "S-Record line {line_no}: S{rec_type} declares {addr} data records, saw {data_records}"
                    ));
                }
            }
            7..=9 => {
                if !payload.is_empty() {
                    return Err(format!(
                        "S-Record line {line_no}: S{rec_type} terminator must have 0 data bytes"
                    ));
                }
                entry_point = Some(format!("{addr:#010x}"));
                saw_term = true;
            }
            _ => unreachable!(),
        }
    }

    if !saw_term {
        return Err("S-Record image is missing start/terminator record (S7/S8/S9)".into());
    }

    Ok(ImageVerifyReport {
        format: IMAGE_VERIFY_FORMAT.into(),
        version: IMAGE_VERIFY_VERSION,
        image_format: "srec".into(),
        size_bytes: bytes.len() as u64,
        sha256: sha256.into(),
        verified: true,
        record_count: Some(record_count),
        block_count: None,
        uf2_family_id: None,
        payload_bytes: Some(payload_bytes),
        entry_point,
        esp_chip_id: None,
        esp_segment_count: None,
        esp_images_verified: None,
        esp_hash_verified: None,
        esp_partition_table_md5_verified: None,
        esp_app_desc: None,
        partitions: Vec::new(),
    })
}

/// Verifies a Microsoft UF2 image byte slice, optionally requiring a specific
/// non-zero 32-bit `expected_family_id`.
pub fn verify_uf2(
    bytes: &[u8],
    sha256: &str,
    expected_family_id: u32,
) -> Result<ImageVerifyReport, String> {
    if bytes.is_empty() {
        return Err("UF2 image is empty".into());
    }
    if !bytes.len().is_multiple_of(UF2_BLOCK_BYTES) {
        return Err(format!(
            "UF2 image size ({} bytes) is not a multiple of {UF2_BLOCK_BYTES} bytes",
            bytes.len()
        ));
    }
    let total_blocks = (bytes.len() / UF2_BLOCK_BYTES) as u32;
    let mut payload_bytes = 0u64;
    let mut seen_family: Option<u32> = None;

    for (idx, blk) in bytes.as_chunks::<UF2_BLOCK_BYTES>().0.iter().enumerate() {
        let u32_at = |off: usize| -> u32 {
            u32::from_le_bytes([blk[off], blk[off + 1], blk[off + 2], blk[off + 3]])
        };
        let magic0 = u32_at(0);
        let magic1 = u32_at(4);
        let flags = u32_at(8);
        let payload_size = u32_at(16);
        let block_no = u32_at(20);
        let num_blocks = u32_at(24);
        let family_id = u32_at(28);
        let magic_end = u32_at(508);

        if magic0 != UF2_MAGIC_START0 || magic1 != UF2_MAGIC_START1 || magic_end != UF2_MAGIC_END {
            return Err(format!(
                "UF2 block {idx}: invalid magic (got {magic0:#010x}/{magic1:#010x}/{magic_end:#010x})"
            ));
        }
        if block_no != idx as u32 {
            return Err(format!(
                "UF2 block {idx}: expected blockNo={idx}, got {block_no}"
            ));
        }
        if num_blocks != total_blocks {
            return Err(format!(
                "UF2 block {idx}: expected numBlocks={total_blocks}, got {num_blocks}"
            ));
        }
        if payload_size == 0 || payload_size as usize > 476 {
            return Err(format!(
                "UF2 block {idx}: payloadSize {payload_size} out of bounds (1..=476)"
            ));
        }
        if payload_size as usize > UF2_PAYLOAD_BYTES {
            return Err(format!(
                "UF2 block {idx}: payloadSize {payload_size} exceeds standard {UF2_PAYLOAD_BYTES} bytes"
            ));
        }
        let has_family = flags & UF2_FLAG_FAMILY_ID_PRESENT != 0;
        let block_family = if has_family { family_id } else { 0 };
        if expected_family_id != 0 && (!has_family || family_id != expected_family_id) {
            return Err(format!(
                "UF2 block {idx}: expected family_id {expected_family_id:#010x} (with family flag), got flags={flags:#010x} family_id={family_id:#010x}"
            ));
        }
        match seen_family {
            None => seen_family = Some(block_family),
            Some(prev) if prev != block_family => {
                return Err(format!(
                    "UF2 block {idx}: inconsistent family_id ({block_family:#010x} vs {prev:#010x})"
                ));
            }
            Some(_) => {}
        }
        payload_bytes = payload_bytes.saturating_add(u64::from(payload_size));
    }

    let uf2_family_id = seen_family
        .filter(|&id| id != 0)
        .map(|id| format!("{id:#010x}"));

    Ok(ImageVerifyReport {
        format: IMAGE_VERIFY_FORMAT.into(),
        version: IMAGE_VERIFY_VERSION,
        image_format: "uf2".into(),
        size_bytes: bytes.len() as u64,
        sha256: sha256.into(),
        verified: true,
        record_count: None,
        block_count: Some(u64::from(total_blocks)),
        uf2_family_id,
        payload_bytes: Some(payload_bytes),
        entry_point: None,
        esp_chip_id: None,
        esp_segment_count: None,
        esp_images_verified: None,
        esp_hash_verified: None,
        esp_partition_table_md5_verified: None,
        esp_app_desc: None,
        partitions: Vec::new(),
    })
}

fn cstr_field(bytes: &[u8], label: &str) -> Result<String, String> {
    let nul = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..nul])
        .map(String::from)
        .map_err(|_| format!("esp_app_desc_t `{label}` is not valid UTF-8"))
}

/// Parses an Espressif `esp_app_desc_t` structure (256 bytes, magic
/// `0xABCD5432`) from the start of a segment payload, if present.
pub fn parse_esp_app_desc(seg_data: &[u8]) -> Result<Option<EspAppDescriptor>, String> {
    if seg_data.len() < ESP_APP_DESC_BYTES {
        return Ok(None);
    }
    let magic = u32::from_le_bytes([seg_data[0], seg_data[1], seg_data[2], seg_data[3]]);
    if magic != ESP_APP_DESC_MAGIC {
        return Ok(None);
    }
    let secure_version = u32::from_le_bytes([seg_data[4], seg_data[5], seg_data[6], seg_data[7]]);
    let version = cstr_field(&seg_data[16..48], "version")?;
    let project_name = cstr_field(&seg_data[48..80], "project_name")?;
    let compile_time = Some(cstr_field(&seg_data[80..96], "time")?).filter(|s| !s.is_empty());
    let compile_date = Some(cstr_field(&seg_data[96..112], "date")?).filter(|s| !s.is_empty());
    let idf_ver = Some(cstr_field(&seg_data[112..144], "idf_ver")?).filter(|s| !s.is_empty());
    let elf_sha = &seg_data[144..176];
    let app_elf_sha256 = if elf_sha.iter().any(|&b| b != 0) {
        Some(hex_bytes(elf_sha))
    } else {
        None
    };
    Ok(Some(EspAppDescriptor {
        secure_version,
        version,
        project_name,
        compile_time,
        compile_date,
        idf_ver,
        app_elf_sha256,
    }))
}

pub(crate) struct EspSingleResult {
    pub(crate) total_len: usize,
    pub(crate) payload_bytes: u64,
    pub(crate) entry_addr: u32,
    pub(crate) chip_id: u16,
    pub(crate) segment_count: u64,
    pub(crate) hash_verified: bool,
    pub(crate) app_desc: Option<EspAppDescriptor>,
}

pub(crate) fn verify_esp_single_at(
    bytes: &[u8],
    offset: usize,
    label: &str,
) -> Result<EspSingleResult, String> {
    let slice = bytes
        .get(offset..)
        .ok_or_else(|| format!("Espressif {label} offset {offset:#x} out of bounds"))?;
    if slice.len() < 24 {
        return Err(format!(
            "Espressif {label} at {offset:#x} is truncated (< 24-byte header)"
        ));
    }
    if slice[0] != ESP_IMAGE_MAGIC {
        return Err(format!(
            "Espressif {label} at {offset:#x}: bad magic {:#04x} (expected 0xe9)",
            slice[0]
        ));
    }
    let seg_count = usize::from(slice[1]);
    if seg_count == 0 {
        return Err(format!(
            "Espressif {label} at {offset:#x}: segment_count is 0"
        ));
    }
    let entry_addr = u32::from_le_bytes([slice[4], slice[5], slice[6], slice[7]]);
    let chip_id = u16::from_le_bytes([slice[12], slice[13]]);
    let hash_appended = slice[23];
    if hash_appended > 1 {
        return Err(format!(
            "Espressif {label} at {offset:#x}: invalid hash_appended={hash_appended} (expected 0 or 1)"
        ));
    }

    let mut rel = 24usize;
    let mut xor_sum = ESP_CHECKSUM_MAGIC;
    let mut payload_bytes = 0u64;
    let mut app_desc: Option<EspAppDescriptor> = None;
    for seg_idx in 0..seg_count {
        let hdr = slice.get(rel..rel + 8).ok_or_else(|| {
            format!("Espressif {label} at {offset:#x}: segment {seg_idx} header truncated")
        })?;
        let data_len = usize::try_from(u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]))
            .map_err(|_| "segment length overflow".to_string())?;
        rel += 8;
        let data_end = rel
            .checked_add(data_len)
            .ok_or_else(|| "segment length overflow".to_string())?;
        let seg_data = slice.get(rel..data_end).ok_or_else(|| {
            format!(
                "Espressif {label} at {offset:#x}: segment {seg_idx} ({data_len} bytes) exceeds image size"
            )
        })?;
        if app_desc.is_none()
            && let Some(desc) = parse_esp_app_desc(seg_data)?
        {
            app_desc = Some(desc);
        }
        for &b in seg_data {
            xor_sum ^= b;
        }
        payload_bytes = payload_bytes.saturating_add(data_len as u64);
        rel = data_end;
    }

    let pad = (15 - (rel % 16)) % 16;
    let chk_pos = rel + pad;
    let stored_chk = *slice.get(chk_pos).ok_or_else(|| {
        format!("Espressif {label} at {offset:#x}: missing checksum byte at +{chk_pos:#x}")
    })?;
    if stored_chk != xor_sum {
        return Err(format!(
            "Espressif {label} at {offset:#x}: XOR checksum mismatch (stored {stored_chk:#04x}, computed {xor_sum:#04x})"
        ));
    }

    let hashed_len = chk_pos + 1;
    let mut total_len = hashed_len;
    let hash_verified = if hash_appended == 1 {
        let hash_end = hashed_len + 32;
        let stored_hash = slice.get(hashed_len..hash_end).ok_or_else(|| {
            format!("Espressif {label} at {offset:#x}: truncated 32-byte appended SHA-256")
        })?;
        let computed = Digest::of_bytes(&slice[..hashed_len]);
        if computed.as_bytes() != stored_hash {
            let stored_hex: String = stored_hash.iter().map(|b| format!("{b:02x}")).collect();
            return Err(format!(
                "Espressif {label} at {offset:#x}: appended SHA-256 mismatch (stored {stored_hex}, computed {})",
                computed.hex()
            ));
        }
        total_len = hash_end;
        true
    } else {
        false
    };

    Ok(EspSingleResult {
        total_len,
        payload_bytes,
        entry_addr,
        chip_id,
        segment_count: seg_count as u64,
        hash_verified,
        app_desc,
    })
}

/// Verifies an Espressif standalone app image or merged flash image (`.bin`),
/// checking `0xE9` magic, segment bounds, XOR checksum, and appended SHA-256
/// digest when `hash_appended == 1`.
pub fn verify_esp_bin(bytes: &[u8], sha256: &str) -> Result<ImageVerifyReport, String> {
    let has_part_table = bytes.len() >= ESP_PART_TABLE_OFFSET + 32
        && bytes[ESP_PART_TABLE_OFFSET..ESP_PART_TABLE_OFFSET + 2] == ESP_PART_MAGIC;

    if has_part_table {
        let mut verified_count = 0u64;
        let mut total_payload = 0u64;
        let mut total_segments = 0u64;
        let mut any_hash_verified = false;
        let mut app_entry: Option<u32> = None;
        let mut app_chip_id: Option<u16> = None;
        let mut app_desc: Option<EspAppDescriptor> = None;

        // Check standard 2nd-stage bootloader offsets (0x0000, 0x1000, 0x2000).
        for boot_off in [0x0000usize, 0x1000, 0x2000] {
            if boot_off < ESP_PART_TABLE_OFFSET && bytes.get(boot_off) == Some(&ESP_IMAGE_MAGIC) {
                let res = verify_esp_single_at(bytes, boot_off, "bootloader")?;
                if boot_off + res.total_len > ESP_PART_TABLE_OFFSET {
                    return Err(format!(
                        "Espressif bootloader at {boot_off:#x} ({} bytes) overlaps partition table at 0x8000",
                        res.total_len
                    ));
                }
                verified_count += 1;
                total_payload = total_payload.saturating_add(res.payload_bytes);
                total_segments = total_segments.saturating_add(res.segment_count);
                any_hash_verified |= res.hash_verified;
                app_chip_id.get_or_insert(res.chip_id);
                break;
            }
        }

        // Parse and deeply verify the binary partition table at 0x8000 (32 B/entry,
        // optional trailing 0xEB 0xEB MD5 checksum, non-overlapping bounds, and
        // per-app partition fit).
        let mut p = ESP_PART_TABLE_OFFSET;
        let p_limit = (ESP_PART_TABLE_OFFSET + ESP_PART_TABLE_MAX_BYTES).min(bytes.len());
        let mut md5_verified = false;
        let mut raw_entries: Vec<(u8, PartitionVerifyEntry)> = Vec::new();
        while p + 32 <= p_limit {
            let magic = [bytes[p], bytes[p + 1]];
            if magic == ESP_PART_MAGIC {
                let part_type = bytes[p + 2];
                let part_subtype = bytes[p + 3];
                let part_off = u64::from(u32::from_le_bytes([
                    bytes[p + 4],
                    bytes[p + 5],
                    bytes[p + 6],
                    bytes[p + 7],
                ]));
                let part_size = u64::from(u32::from_le_bytes([
                    bytes[p + 8],
                    bytes[p + 9],
                    bytes[p + 10],
                    bytes[p + 11],
                ]));
                let label_raw = &bytes[p + 12..p + 28];
                let nul = label_raw
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(label_raw.len());
                let label = std::str::from_utf8(&label_raw[..nul])
                    .map_err(|_| {
                        format!("Espressif partition table at {p:#x}: non-UTF-8 partition label")
                    })?
                    .to_string();
                if label.is_empty() {
                    return Err(format!(
                        "Espressif partition table at {p:#x}: empty partition label"
                    ));
                }
                if part_size == 0 {
                    return Err(format!("Espressif partition `{label}` has size 0"));
                }
                if part_off.checked_add(part_size).is_none() {
                    return Err(format!(
                        "Espressif partition `{label}` offset {part_off:#x} + size {part_size:#x} overflows u64"
                    ));
                }
                if part_off < ESP_PART_TABLE_SECTOR_END as u64 {
                    return Err(format!(
                        "Espressif partition `{label}` at {part_off:#x} overlaps partition table sector {ESP_PART_TABLE_OFFSET:#x}..{ESP_PART_TABLE_SECTOR_END:#x}"
                    ));
                }
                raw_entries.push((
                    part_type,
                    PartitionVerifyEntry {
                        label,
                        kind: esp_part_kind_name(part_type),
                        subtype: esp_part_subtype_name(part_type, part_subtype),
                        offset: part_off,
                        size: part_size,
                        used_bytes: None,
                    },
                ));
                p += 32;
            } else if magic == ESP_PART_MD5_MAGIC {
                if !bytes[p + 2..p + 16].iter().all(|&b| b == 0xFF) {
                    return Err(format!(
                        "Espressif partition table MD5 record at {p:#x} has invalid padding bytes"
                    ));
                }
                let stored = &bytes[p + 16..p + 32];
                let computed = md5_digest(&bytes[ESP_PART_TABLE_OFFSET..p]);
                if stored != computed {
                    return Err(format!(
                        "Espressif partition table MD5 mismatch (stored {}, computed {})",
                        hex_bytes(stored),
                        hex_bytes(&computed)
                    ));
                }
                md5_verified = true;
                break;
            } else if magic == ESP_PART_EMPTY_MAGIC {
                break;
            } else {
                return Err(format!(
                    "Espressif partition table at {p:#x}: unexpected entry magic {:#04x} {:#04x}",
                    magic[0], magic[1]
                ));
            }
        }

        // Verify zero overlapping partitions across the entire table.
        let mut spans: Vec<(u64, u64, &str)> = raw_entries
            .iter()
            .map(|(_, e)| (e.offset, e.offset + e.size, e.label.as_str()))
            .collect();
        spans.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(b.2))
        });
        for pair in spans.windows(2) {
            let (a_start, a_end, a_label) = pair[0];
            let (b_start, b_end, b_label) = pair[1];
            if a_end > b_start {
                return Err(format!(
                    "Espressif partition `{a_label}` ({a_start:#x}..{a_end:#x}) overlaps `{b_label}` ({b_start:#x}..{b_end:#x})"
                ));
            }
        }

        // Verify every populated app partition image and enforce partition bounds.
        let mut partitions = Vec::with_capacity(raw_entries.len());
        for (part_type, mut entry) in raw_entries {
            if part_type == 0x00
                && let Ok(part_off) = usize::try_from(entry.offset)
                && part_off < bytes.len()
                && bytes[part_off] != 0xFF
            {
                let res = verify_esp_single_at(bytes, part_off, &format!("app `{}`", entry.label))?;
                let used = res.total_len as u64;
                if used > entry.size {
                    return Err(format!(
                        "Espressif app `{}` at {part_off:#x} is {used} bytes, exceeding partition size {} bytes",
                        entry.label, entry.size
                    ));
                }
                entry.used_bytes = Some(used);
                verified_count += 1;
                total_payload = total_payload.saturating_add(res.payload_bytes);
                total_segments = total_segments.saturating_add(res.segment_count);
                any_hash_verified |= res.hash_verified;
                app_entry.get_or_insert(res.entry_addr);
                app_chip_id = Some(res.chip_id);
                if app_desc.is_none() {
                    app_desc = res.app_desc;
                }
            }
            partitions.push(entry);
        }

        if verified_count == 0 {
            return Err(
                "Espressif merged image has a partition table at 0x8000 but no verifiable 0xE9 bootloader or app image"
                    .into(),
            );
        }

        return Ok(ImageVerifyReport {
            format: IMAGE_VERIFY_FORMAT.into(),
            version: IMAGE_VERIFY_VERSION,
            image_format: "esp-merged".into(),
            size_bytes: bytes.len() as u64,
            sha256: sha256.into(),
            verified: true,
            record_count: None,
            block_count: None,
            uf2_family_id: None,
            payload_bytes: Some(total_payload),
            entry_point: app_entry.map(|a| format!("{a:#010x}")),
            esp_chip_id: app_chip_id,
            esp_segment_count: Some(total_segments),
            esp_images_verified: Some(verified_count),
            esp_hash_verified: Some(any_hash_verified),
            esp_partition_table_md5_verified: Some(md5_verified),
            esp_app_desc: app_desc,
            partitions,
        });
    }

    let res = verify_esp_single_at(bytes, 0, "image")?;
    if !bytes[res.total_len..].iter().all(|&b| b == 0xFF) {
        return Err(format!(
            "Espressif image has unexpected non-0xFF trailing bytes after offset {:#x}",
            res.total_len
        ));
    }
    Ok(ImageVerifyReport {
        format: IMAGE_VERIFY_FORMAT.into(),
        version: IMAGE_VERIFY_VERSION,
        image_format: "esp-app".into(),
        size_bytes: bytes.len() as u64,
        sha256: sha256.into(),
        verified: true,
        record_count: None,
        block_count: None,
        uf2_family_id: None,
        payload_bytes: Some(res.payload_bytes),
        entry_point: Some(format!("{:#010x}", res.entry_addr)),
        esp_chip_id: Some(res.chip_id),
        esp_segment_count: Some(res.segment_count),
        esp_images_verified: Some(1),
        esp_hash_verified: Some(res.hash_verified),
        esp_partition_table_md5_verified: None,
        esp_app_desc: res.app_desc,
        partitions: Vec::new(),
    })
}

/// Verifies a packed firmware image byte slice according to `format`
/// (`""`/`"auto"`, `"hex"`/`"ihex"`, `"uf2"`, or `"esp-bin"`/`"esp"`/`"espressif"`).
pub fn verify_image_bytes(
    bytes: &[u8],
    sha256: &str,
    format: &str,
    expected_uf2_family_id: u32,
) -> Result<ImageVerifyReport, String> {
    let kind = match format.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => detect_format(bytes)?,
        "hex" | "ihex" => "hex",
        "srec" | "srecord" | "mot" => "srec",
        "uf2" => "uf2",
        "esp-bin" | "esp" | "espressif" => "esp-bin",
        other => {
            return Err(format!(
                "unsupported firmware image format `{other}` (expected auto, hex, srec, uf2, or esp-bin)"
            ));
        }
    };
    match kind {
        "hex" => verify_intel_hex(bytes, sha256),
        "srec" => verify_srec(bytes, sha256),
        "uf2" => verify_uf2(bytes, sha256, expected_uf2_family_id),
        "esp-bin" => verify_esp_bin(bytes, sha256),
        _ => unreachable!(),
    }
}

/// Verifies a packed firmware image artifact (`hex`, `uf2`, or `esp-bin`),
/// failing deterministically on any magic, framing, checksum, family ID, or
/// SHA-256 mismatch, and emitting `image-verify.json`.
#[node(
    id = "gaia.check.firmware-image",
    inputs(store, image, format, expected_uf2_family_id),
    outputs(report)
)]
pub fn check_firmware_image(
    store: &str,
    image: Artifact,
    format: &str,
    expected_uf2_family_id: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let expected_family = u32::try_from(expected_uf2_family_id).map_err(|_| {
        fail(format!(
            "`expected_uf2_family_id` must fit in u32 (0..=0xFFFFFFFF), got {expected_uf2_family_id}"
        ))
    })?;
    let img_obj = image
        .object
        .object_ref()
        .ok_or_else(|| fail("`image` artifact is not in the store".into()))?;
    let fmt_norm = format.trim().to_ascii_lowercase();

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("format", &fmt_norm)
        .config("expected_uf2_family_id", format!("{expected_family:#010x}"))
        .input("image", img_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[("report", Path::new(REPORT_FILE))],
        |work| {
            let path = store.path(&img_obj);
            let bytes =
                std::fs::read(&path).map_err(|e| fail(format!("reading firmware image: {e}")))?;
            let sha = file_digest(&path)
                .map_err(|e| fail(format!("digesting firmware image: {e}")))?
                .hex();
            let report =
                verify_image_bytes(&bytes, &sha, &fmt_norm, expected_family).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing report: {e}")))?;
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("report"),
        object: made.outputs["report"].into(),
    })
}
