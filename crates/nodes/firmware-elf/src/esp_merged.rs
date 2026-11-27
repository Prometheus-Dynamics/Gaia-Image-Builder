//! `gaia.check.esp-merged`: pure-Rust, zero-unsafe deep fail-closed inspector
//! for Espressif merged flash images (`esp-merged`).
//!
//! Catches flash layout, offset, chip-ID, partition-table MD5, flash-size
//! overflow, app-descriptor, and checksum/SHA-256 errors before hardware
//! flashing:
//! 1. Bootloader `0xE9` image at its exact expected offset (`0x0`, `0x1000`, or
//!    `0x2000`; auto-detected when `expected_bootloader_offset` is empty),
//!    non-overlapping with the partition table at `0x8000`, with verified
//!    segments, XOR checksum, optional appended SHA-256, and optional
//!    `expected_chip_id` match.
//! 2. Partition table at `0x8000` (`0xAA 0x50` entries, valid labels, non-zero
//!    sizes, zero overlap with `0x8000..0x9000`, zero overlapping partitions,
//!    and valid `0xEB 0xEB` MD5 terminator — mandatory when
//!    `require_partition_table_md5` is `true`).
//! 3. Flash capacity bounds (`flash_size_bytes > 0`): total image length AND
//!    every partition's `offset + size` fit within `flash_size_bytes`.
//! 4. Populated `app` partition(s) at the exact offset(s) declared in the
//!    partition table: `0xE9` magic, segment bounds, XOR checksum, appended
//!    SHA-256 footer (mandatory when `require_app_sha256` is `true`),
//!    `esp_app_desc_t` (`0xABCD5432`, mandatory when `require_app_desc` is
//!    `true`), `used_bytes <= partition.size`, and `chip_id` match with the
//!    bootloader and optional `expected_chip_id`.

use crate::verify::{
    EspAppDescriptor, PartitionVerifyEntry, esp_part_kind_name, esp_part_subtype_name, hex_bytes,
    md5_digest, verify_esp_single_at,
};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::path::Path;

const NAME: &str = "gaia.check.esp-merged";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "esp-merged-verify.json";

const ESP_IMAGE_MAGIC: u8 = 0xE9;
const ESP_PART_TABLE_OFFSET: usize = 0x8000;
const ESP_PART_TABLE_SECTOR_END: usize = 0x9000;
const ESP_PART_TABLE_MAX_BYTES: usize = 0xC00;
const ESP_PART_MAGIC: [u8; 2] = [0xAA, 0x50];
const ESP_PART_MD5_MAGIC: [u8; 2] = [0xEB, 0xEB];
const ESP_PART_EMPTY_MAGIC: [u8; 2] = [0xFF, 0xFF];
const VALID_BOOTLOADER_OFFSETS: [usize; 3] = [0x0000, 0x1000, 0x2000];

/// Schema identifier of [`EspMergedVerifyReport`].
pub const ESP_MERGED_VERIFY_FORMAT: &str = "gaia.esp-merged-verify";
/// Schema version of [`EspMergedVerifyReport`].
pub const ESP_MERGED_VERIFY_VERSION: u32 = 1;

/// Verification policy options for [`verify_esp_merged_bytes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EspMergedCheckOptions {
    /// Expected 2nd-stage bootloader offset (`0x0`, `0x1000`, or `0x2000`), or
    /// `None` to auto-detect among those three standard offsets.
    pub expected_bootloader_offset: Option<usize>,
    /// Optional expected numeric Espressif `chip_id` (`None` disables check).
    pub expected_chip_id: Option<u16>,
    /// Optional declared flash capacity in bytes (`None` disables cap).
    pub flash_size_bytes: Option<u64>,
    /// When `true`, partition table MUST carry a verified `0xEB 0xEB` MD5 record.
    pub require_partition_table_md5: bool,
    /// When `true`, at least one populated app partition MUST contain a valid `esp_app_desc_t`.
    pub require_app_desc: bool,
    /// When `true`, every populated app partition MUST carry a verified appended SHA-256 footer.
    pub require_app_sha256: bool,
}

impl Default for EspMergedCheckOptions {
    fn default() -> Self {
        Self {
            expected_bootloader_offset: None,
            expected_chip_id: None,
            flash_size_bytes: None,
            require_partition_table_md5: true,
            require_app_desc: false,
            require_app_sha256: true,
        }
    }
}

/// One deeply verified app image found inside a merged Espressif flash image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedEspMergedApp {
    pub label: String,
    pub subtype: String,
    pub offset_hex: String,
    pub partition_size_bytes: u64,
    pub used_bytes: u64,
    pub payload_bytes: u64,
    pub entry_point: String,
    pub chip_id: u16,
    pub segment_count: u64,
    pub hash_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_desc: Option<EspAppDescriptor>,
}

/// Deterministic deep verification report (`esp-merged-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EspMergedVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_size_bytes: Option<u64>,
    pub bootloader_offset_hex: String,
    pub bootloader_size_bytes: u64,
    pub bootloader_chip_id: u16,
    pub bootloader_hash_verified: bool,
    pub partition_table_offset_hex: String,
    pub partition_table_md5_verified: bool,
    pub app_count: usize,
    pub apps: Vec<VerifiedEspMergedApp>,
    pub partitions: Vec<PartitionVerifyEntry>,
}

/// Parses an optional bootloader offset (`""` -> `None`; `"0x0"`, `"0x1000"`,
/// or `"0x2000"` -> `Some(...)`).
pub fn parse_expected_bootloader_offset(raw: &str) -> Result<Option<usize>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .ok_or_else(|| {
            format!(
                "invalid `expected_bootloader_offset` `{raw}` (expected 0x0, 0x1000, or 0x2000)"
            )
        })?;
    let val = usize::from_str_radix(hex, 16).map_err(|_| {
        format!("invalid `expected_bootloader_offset` `{raw}` (expected 0x0, 0x1000, or 0x2000)")
    })?;
    if !VALID_BOOTLOADER_OFFSETS.contains(&val) {
        return Err(format!(
            "unsupported `expected_bootloader_offset` `{val:#x}` (expected 0x0, 0x1000, or 0x2000)"
        ));
    }
    Ok(Some(val))
}

/// Deeply verifies an Espressif merged flash image byte slice against `opts`,
/// failing closed on any bootloader offset, chip-ID, partition-table MD5,
/// overlap, flash-capacity, app-offset, app-descriptor, XOR, or SHA-256 error.
pub fn verify_esp_merged_bytes(
    bytes: &[u8],
    sha256: &str,
    opts: EspMergedCheckOptions,
) -> Result<EspMergedVerifyReport, String> {
    if let Some(cap) = opts.flash_size_bytes
        && bytes.len() as u64 > cap
    {
        return Err(format!(
            "merged image is {} bytes, exceeding declared flash_size_bytes ({cap} bytes)",
            bytes.len()
        ));
    }

    if bytes.len() < ESP_PART_TABLE_OFFSET + 32
        || bytes[ESP_PART_TABLE_OFFSET..ESP_PART_TABLE_OFFSET + 2] != ESP_PART_MAGIC
    {
        return Err(
            "merged image is missing a valid Espressif binary partition table (0xAA 0x50) at 0x8000"
                .into(),
        );
    }

    // 1) Verify 2nd-stage bootloader at exact expected offset or auto-detected standard offset.
    let boot_off = match opts.expected_bootloader_offset {
        Some(want) => {
            if !VALID_BOOTLOADER_OFFSETS.contains(&want) {
                return Err(format!(
                    "unsupported `expected_bootloader_offset` {want:#x} (expected 0x0, 0x1000, or 0x2000)"
                ));
            }
            if bytes.get(want) != Some(&ESP_IMAGE_MAGIC) {
                let found: Vec<String> = VALID_BOOTLOADER_OFFSETS
                    .iter()
                    .filter(|&&off| bytes.get(off) == Some(&ESP_IMAGE_MAGIC))
                    .map(|off| format!("{off:#x}"))
                    .collect();
                let hint = if found.is_empty() {
                    "none of 0x0, 0x1000, 0x2000 starts with 0xE9".to_string()
                } else {
                    format!("found 0xE9 at {}", found.join(", "))
                };
                return Err(format!(
                    "expected bootloader magic 0xE9 at {want:#x}, got {:#04x} ({hint})",
                    bytes.get(want).copied().unwrap_or(0xFF)
                ));
            }
            want
        }
        None => {
            let mut found = None;
            for off in VALID_BOOTLOADER_OFFSETS {
                if bytes.get(off) == Some(&ESP_IMAGE_MAGIC) {
                    found = Some(off);
                    break;
                }
            }
            found.ok_or_else(|| {
                "merged image has no bootloader magic 0xE9 at 0x0, 0x1000, or 0x2000".to_string()
            })?
        }
    };

    let boot = verify_esp_single_at(bytes, boot_off, "bootloader")?;
    if boot_off + boot.total_len > ESP_PART_TABLE_OFFSET {
        return Err(format!(
            "bootloader at {boot_off:#x} ({} bytes) overlaps partition table at 0x8000",
            boot.total_len
        ));
    }
    if let Some(want_chip) = opts.expected_chip_id
        && boot.chip_id != want_chip
    {
        return Err(format!(
            "bootloader chip_id mismatch: expected {want_chip:#06x}, got {:#06x}",
            boot.chip_id
        ));
    }

    // 2) Parse & verify partition table at 0x8000, MD5 terminator, overlaps, and flash capacity.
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
                .map_err(|_| format!("partition table at {p:#x}: non-UTF-8 partition label"))?
                .to_string();
            if label.is_empty() {
                return Err(format!("partition table at {p:#x}: empty partition label"));
            }
            if part_size == 0 {
                return Err(format!("partition `{label}` has size 0"));
            }
            let part_end = part_off.checked_add(part_size).ok_or_else(|| {
                format!(
                    "partition `{label}` offset {part_off:#x} + size {part_size:#x} overflows u64"
                )
            })?;
            if part_off < ESP_PART_TABLE_SECTOR_END as u64 {
                return Err(format!(
                    "partition `{label}` at {part_off:#x} overlaps partition table sector {ESP_PART_TABLE_OFFSET:#x}..{ESP_PART_TABLE_SECTOR_END:#x}"
                ));
            }
            if let Some(cap) = opts.flash_size_bytes
                && part_end > cap
            {
                return Err(format!(
                    "partition `{label}` ({part_off:#x}..{part_end:#x}) exceeds declared flash_size_bytes ({cap:#x} / {cap} bytes)"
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
                    "partition table MD5 record at {p:#x} has invalid padding bytes"
                ));
            }
            let stored = &bytes[p + 16..p + 32];
            let computed = md5_digest(&bytes[ESP_PART_TABLE_OFFSET..p]);
            if stored != computed {
                return Err(format!(
                    "partition table MD5 mismatch (stored {}, computed {})",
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
                "partition table at {p:#x}: unexpected entry magic {:#04x} {:#04x}",
                magic[0], magic[1]
            ));
        }
    }

    if raw_entries.is_empty() {
        return Err("partition table at 0x8000 contains zero entries".into());
    }
    if opts.require_partition_table_md5 && !md5_verified {
        return Err(
            "partition table at 0x8000 is missing required 0xEB 0xEB MD5 terminator record".into(),
        );
    }

    // Check zero overlapping partitions across the entire table.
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
                "partition `{a_label}` ({a_start:#x}..{a_end:#x}) overlaps `{b_label}` ({b_start:#x}..{b_end:#x})"
            ));
        }
    }

    // 3) Deeply verify every populated app partition at its exact declared partition table offset.
    let mut partitions = Vec::with_capacity(raw_entries.len());
    let mut apps = Vec::new();
    let mut any_app_desc = false;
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
                    "app `{}` at {part_off:#x} is {used} bytes, exceeding partition size {} bytes",
                    entry.label, entry.size
                ));
            }
            if let Some(want_chip) = opts.expected_chip_id
                && res.chip_id != want_chip
            {
                return Err(format!(
                    "app `{}` chip_id mismatch: expected {want_chip:#06x}, got {:#06x}",
                    entry.label, res.chip_id
                ));
            }
            if res.chip_id != boot.chip_id {
                return Err(format!(
                    "app `{}` chip_id ({:#06x}) does not match bootloader chip_id ({:#06x})",
                    entry.label, res.chip_id, boot.chip_id
                ));
            }
            if opts.require_app_sha256 && !res.hash_verified {
                return Err(format!(
                    "app `{}` at {part_off:#x} is missing required appended SHA-256 footer (hash_appended=0)",
                    entry.label
                ));
            }
            if res.app_desc.is_some() {
                any_app_desc = true;
            }
            entry.used_bytes = Some(used);
            apps.push(VerifiedEspMergedApp {
                label: entry.label.clone(),
                subtype: entry.subtype.clone(),
                offset_hex: format!("{:#x}", entry.offset),
                partition_size_bytes: entry.size,
                used_bytes: used,
                payload_bytes: res.payload_bytes,
                entry_point: format!("{:#010x}", res.entry_addr),
                chip_id: res.chip_id,
                segment_count: res.segment_count,
                hash_verified: res.hash_verified,
                app_desc: res.app_desc,
            });
        }
        partitions.push(entry);
    }

    if apps.is_empty() {
        return Err(
            "merged image has no populated app (0x00) partition matching the partition table at 0x8000"
                .into(),
        );
    }
    if opts.require_app_desc && !any_app_desc {
        return Err(
            "merged image has no populated app partition containing a valid esp_app_desc_t (0xABCD5432)"
                .into(),
        );
    }

    Ok(EspMergedVerifyReport {
        format: ESP_MERGED_VERIFY_FORMAT.into(),
        version: ESP_MERGED_VERIFY_VERSION,
        verified: true,
        size_bytes: bytes.len() as u64,
        sha256: sha256.into(),
        flash_size_bytes: opts.flash_size_bytes,
        bootloader_offset_hex: format!("{boot_off:#x}"),
        bootloader_size_bytes: boot.total_len as u64,
        bootloader_chip_id: boot.chip_id,
        bootloader_hash_verified: boot.hash_verified,
        partition_table_offset_hex: format!("{ESP_PART_TABLE_OFFSET:#x}"),
        partition_table_md5_verified: md5_verified,
        app_count: apps.len(),
        apps,
        partitions,
    })
}

/// Deep fail-closed verifier node for Espressif merged flash images, catching
/// bootloader offset mismatches (`0x0`/`0x1000`/`0x2000`), chip-ID mismatches,
/// missing/corrupt partition-table MD5, partition overlaps, flash-size
/// overflows, missing `esp_app_desc_t`, and corrupt app XOR/SHA-256 footers.
#[node(
    id = "gaia.check.esp-merged",
    inputs(
        store,
        image,
        expected_bootloader_offset,
        expected_chip_id,
        flash_size_bytes,
        require_partition_table_md5,
        require_app_desc,
        require_app_sha256
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_esp_merged(
    store: &str,
    image: Artifact,
    expected_bootloader_offset: &str,
    expected_chip_id: u64,
    flash_size_bytes: u64,
    require_partition_table_md5: bool,
    require_app_desc: bool,
    require_app_sha256: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let img_obj = image
        .object
        .object_ref()
        .ok_or_else(|| fail("`image` artifact is not in the store".into()))?;
    let boot_off = parse_expected_bootloader_offset(expected_bootloader_offset).map_err(fail)?;
    let chip_id = if expected_chip_id == 0 {
        None
    } else {
        Some(u16::try_from(expected_chip_id).map_err(|_| {
            fail(format!(
                "`expected_chip_id` ({expected_chip_id}) exceeds u16::MAX"
            ))
        })?)
    };
    let flash_cap = (flash_size_bytes > 0).then_some(flash_size_bytes);

    let opts = EspMergedCheckOptions {
        expected_bootloader_offset: boot_off,
        expected_chip_id: chip_id,
        flash_size_bytes: flash_cap,
        require_partition_table_md5,
        require_app_desc,
        require_app_sha256,
    };

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config(
            "expected_bootloader_offset",
            boot_off.map(|o| format!("{o:#x}")).unwrap_or_default(),
        )
        .config(
            "expected_chip_id",
            chip_id.map(|c| format!("{c:#06x}")).unwrap_or_default(),
        )
        .config("flash_size_bytes", flash_size_bytes.to_string())
        .config(
            "require_partition_table_md5",
            require_partition_table_md5.to_string(),
        )
        .config("require_app_desc", require_app_desc.to_string())
        .config("require_app_sha256", require_app_sha256.to_string())
        .input("image", img_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[("report", Path::new(REPORT_FILE))],
        |work| {
            let path = store.path(&img_obj);
            let bytes =
                std::fs::read(&path).map_err(|e| fail(format!("reading merged image: {e}")))?;
            let sha = file_digest(&path)
                .map_err(|e| fail(format!("digesting merged image: {e}")))?
                .hex();
            let report = verify_esp_merged_bytes(&bytes, &sha, opts).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("report"),
        object: made.outputs["report"].into(),
    })
}
