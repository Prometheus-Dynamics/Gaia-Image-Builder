//! `gaia.firmware.image-compose`: pure-Rust, zero-unsafe, zero-external-tool
//! deterministic multi-partition `esp-merged` flash image assembler (schema
//! `gaia.image-compose` v1).
//!
//! Assembles a flashable merged Espressif binary image from:
//! - `bootloader`: 2nd-stage bootloader `.bin` placed at `bootloader_offset`
//!   (`0x0`, `0x1000`, or `0x2000`)
//! - `partition_table`: canonical 3072-byte (`0xC00`) `partitions.bin` (from
//!   `gaia.firmware.partition-plan`) placed at `0x8000` (with verified
//!   `0xEB 0xEB` MD5 terminator)
//! - `app`: standalone `0xE9` firmware app `.bin` placed at its declared
//!   `app` partition offset (`app_partition` label, or first `app` partition
//!   when empty)
//! - `data_names` / `data_payloads`: optional data partition payloads
//!   (e.g. `web_assets`, `clip_fixture`, `calibration`) placed by partition
//!   label into their exact declared partition offsets
//!
//! Pads all gaps with `0xFF`, enforces zero overflows and zero overlaps, and
//! automatically validates the composed merged image via
//! [`crate::esp_merged::verify_esp_merged_bytes`] (`gaia.check.esp-merged`)!
//!
//! Emits deterministic, cross-store byte-reproducible `merged.bin` (`image`)
//! and `image-compose.json` (`manifest`).

use crate::esp_merged::{EspMergedCheckOptions, EspMergedVerifyReport, verify_esp_merged_bytes};
use crate::ota::crc32c;
use crate::partition_plan::{
    DEFAULT_PARTITION_TABLE_OFFSET, PARTITION_TABLE_BIN_BYTES, parse_and_verify_partition_bin,
};
use crate::verify::EspAppDescriptor;
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const NAME: &str = "gaia.firmware.image-compose";
const RECIPE_VERSION: u32 = 1;
const IMAGE_FILE: &str = "merged.bin";
const MANIFEST_FILE: &str = "image-compose.json";

const VALID_BOOTLOADER_OFFSETS: [u64; 3] = [0x0000, 0x1000, 0x2000];

/// Schema identifier of [`ImageComposeManifest`].
pub const IMAGE_COMPOSE_FORMAT: &str = "gaia.image-compose";
/// Schema version of [`ImageComposeManifest`].
pub const IMAGE_COMPOSE_VERSION: u32 = 1;

/// One placed segment recorded in [`ImageComposeManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposedImageSegment {
    pub role: String,
    pub label: String,
    pub offset: u64,
    pub offset_hex: String,
    pub partition_size_bytes: u64,
    pub payload_size_bytes: u64,
    pub headroom_bytes: u64,
    pub sha256: String,
    pub crc32c: String,
}

/// Deterministic multi-partition merged flash assembly manifest (`image-compose.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageComposeManifest {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub bootloader_offset: u64,
    pub bootloader_offset_hex: String,
    pub table_offset: u64,
    pub table_offset_hex: String,
    pub table_md5: String,
    pub flash_size_bytes: u64,
    pub image_size_bytes: u64,
    pub image_sha256: String,
    pub image_crc32c: String,
    pub pad_byte: u8,
    pub esp_merged_verified: bool,
    pub esp_chip_id: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esp_app_desc: Option<EspAppDescriptor>,
    pub segment_count: usize,
    pub segments: Vec<ComposedImageSegment>,
}

/// Inputs for [`compose_esp_merged_image`].
#[derive(Debug, Clone)]
pub struct ImageComposeInputs<'a> {
    pub bootloader: &'a [u8],
    pub bootloader_offset: u64,
    pub partition_table: &'a [u8],
    pub app: &'a [u8],
    pub app_partition: &'a str,
    pub data_payloads: BTreeMap<String, &'a [u8]>,
    pub flash_size_bytes: u64,
    pub pad_to_flash_size: bool,
}

fn fmt_crc32c(v: u32) -> String {
    format!("{v:08x}")
}

fn parse_names(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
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

/// Pure-Rust multi-partition Espressif merged image composer and fail-closed
/// validator (`gaia.check.esp-merged`), returning `(merged_bytes, manifest, esp_verify)`.
pub fn compose_esp_merged_image(
    inputs: &ImageComposeInputs<'_>,
) -> Result<(Vec<u8>, ImageComposeManifest, EspMergedVerifyReport), String> {
    if !VALID_BOOTLOADER_OFFSETS.contains(&inputs.bootloader_offset) {
        return Err(format!(
            "unsupported `bootloader_offset` {:#x} (expected 0x0, 0x1000, or 0x2000)",
            inputs.bootloader_offset
        ));
    }
    if inputs.bootloader.is_empty() {
        return Err("bootloader image is empty".into());
    }
    if inputs.app.is_empty() {
        return Err("app image is empty".into());
    }
    let table_offset = DEFAULT_PARTITION_TABLE_OFFSET;
    let boot_end = inputs
        .bootloader_offset
        .checked_add(inputs.bootloader.len() as u64)
        .ok_or_else(|| "bootloader end offset overflow".to_string())?;
    if boot_end > table_offset {
        return Err(format!(
            "bootloader ({:#x}..{boot_end:#x}, {} B) overlaps partition table at {table_offset:#x}",
            inputs.bootloader_offset,
            inputs.bootloader.len()
        ));
    }

    // Infer flash_size_bytes ceiling for partition parsing when caller leaves it at 0.
    let parse_flash_cap = if inputs.flash_size_bytes > 0 {
        inputs.flash_size_bytes
    } else {
        // Compute max end across all partition entries inside `partitions.bin` (aligned to 4 KiB).
        if inputs.partition_table.len() != PARTITION_TABLE_BIN_BYTES {
            return Err(format!(
                "partition_table length ({} B) must be exactly {PARTITION_TABLE_BIN_BYTES} B (0xC00)",
                inputs.partition_table.len()
            ));
        }
        let mut max_end = table_offset + 0x1000;
        let mut p = 0usize;
        while p + 32 <= inputs.partition_table.len() {
            if inputs.partition_table[p..p + 2] == [0xAA, 0x50] {
                let off = u64::from(u32::from_le_bytes([
                    inputs.partition_table[p + 4],
                    inputs.partition_table[p + 5],
                    inputs.partition_table[p + 6],
                    inputs.partition_table[p + 7],
                ]));
                let sz = u64::from(u32::from_le_bytes([
                    inputs.partition_table[p + 8],
                    inputs.partition_table[p + 9],
                    inputs.partition_table[p + 10],
                    inputs.partition_table[p + 11],
                ]));
                let end = off
                    .checked_add(sz)
                    .ok_or_else(|| "partition offset + size overflow".to_string())?;
                max_end = max_end.max(end);
                p += 32;
            } else {
                break;
            }
        }
        max_end
    };

    let (partitions, table_md5) =
        parse_and_verify_partition_bin(inputs.partition_table, parse_flash_cap, table_offset)?;

    let app_label_trim = inputs.app_partition.trim();
    let app_part = if app_label_trim.is_empty() {
        partitions
            .iter()
            .find(|p| p.kind_id == 0x00)
            .ok_or_else(|| "partition table contains no `app` partition".to_string())?
    } else {
        let p = partitions
            .iter()
            .find(|p| p.name == app_label_trim)
            .ok_or_else(|| {
                format!("app partition `{app_label_trim}` not found in partition table")
            })?;
        if p.kind_id != 0x00 {
            return Err(format!(
                "partition `{}` has type `{}`, expected `app`",
                p.name, p.kind
            ));
        }
        p
    };

    let app_len = inputs.app.len() as u64;
    if app_len > app_part.size_bytes {
        return Err(format!(
            "app image ({app_len} B) exceeds partition `{}` size ({} B)",
            app_part.name, app_part.size_bytes
        ));
    }

    // Build placement list: (offset, partition_size, role, label, payload_slice).
    struct Placement<'a> {
        role: &'static str,
        label: String,
        offset: u64,
        partition_size: u64,
        data: &'a [u8],
    }

    let mut placements: Vec<Placement<'_>> = Vec::with_capacity(3 + inputs.data_payloads.len());
    placements.push(Placement {
        role: "bootloader",
        label: "bootloader".into(),
        offset: inputs.bootloader_offset,
        partition_size: table_offset - inputs.bootloader_offset,
        data: inputs.bootloader,
    });
    placements.push(Placement {
        role: "partition_table",
        label: "partition_table".into(),
        offset: table_offset,
        partition_size: 0x1000,
        data: inputs.partition_table,
    });
    placements.push(Placement {
        role: "app",
        label: app_part.name.clone(),
        offset: app_part.offset,
        partition_size: app_part.size_bytes,
        data: inputs.app,
    });

    for (label, payload) in &inputs.data_payloads {
        if label == &app_part.name {
            return Err(format!(
                "data payload label `{label}` conflicts with app partition `{}`",
                app_part.name
            ));
        }
        let part = partitions
            .iter()
            .find(|p| &p.name == label)
            .ok_or_else(|| {
                format!("data payload partition `{label}` not found in partition table")
            })?;
        if part.kind_id == 0x00 {
            return Err(format!(
                "data payload target `{label}` is an `app` partition; pass app binaries via `app`"
            ));
        }
        let pay_len = payload.len() as u64;
        if pay_len > part.size_bytes {
            return Err(format!(
                "data payload `{label}` ({pay_len} B) exceeds partition size ({} B)",
                part.size_bytes
            ));
        }
        placements.push(Placement {
            role: "data",
            label: label.clone(),
            offset: part.offset,
            partition_size: part.size_bytes,
            data: payload,
        });
    }

    placements.sort_by(|a, b| a.offset.cmp(&b.offset).then_with(|| a.label.cmp(&b.label)));
    let mut highest_written = 0u64;
    for pair in placements.windows(2) {
        let a_end = pair[0].offset + pair[0].data.len() as u64;
        if a_end > pair[1].offset {
            return Err(format!(
                "composed segment `{}` ({:#x}..{a_end:#x}) overlaps `{}` ({:#x})",
                pair[0].label, pair[0].offset, pair[1].label, pair[1].offset
            ));
        }
    }
    for p in &placements {
        let end = p
            .offset
            .checked_add(p.data.len() as u64)
            .ok_or_else(|| format!("segment `{}` end offset overflow", p.label))?;
        highest_written = highest_written.max(end);
    }

    if inputs.flash_size_bytes > 0 && highest_written > inputs.flash_size_bytes {
        return Err(format!(
            "composed image end ({highest_written:#x}) exceeds flash_size_bytes ({:#x})",
            inputs.flash_size_bytes
        ));
    }

    let total_len_u64 = if inputs.pad_to_flash_size && inputs.flash_size_bytes > 0 {
        inputs.flash_size_bytes
    } else {
        highest_written
    };
    let total_len = usize::try_from(total_len_u64)
        .map_err(|_| format!("composed image size {total_len_u64} exceeds usize"))?;

    let mut merged = vec![0xFFu8; total_len];
    let mut segments = Vec::with_capacity(placements.len());
    for p in &placements {
        let start = usize::try_from(p.offset)
            .map_err(|_| format!("segment `{}` offset exceeds usize", p.label))?;
        let end = start + p.data.len();
        merged[start..end].copy_from_slice(p.data);
        let pay_len = p.data.len() as u64;
        segments.push(ComposedImageSegment {
            role: p.role.into(),
            label: p.label.clone(),
            offset: p.offset,
            offset_hex: format!("{:#x}", p.offset),
            partition_size_bytes: p.partition_size,
            payload_size_bytes: pay_len,
            headroom_bytes: p.partition_size.saturating_sub(pay_len),
            sha256: Digest::of_bytes(p.data).hex(),
            crc32c: fmt_crc32c(crc32c(p.data)),
        });
    }

    let image_sha256 = Digest::of_bytes(&merged).hex();
    let image_crc32c = fmt_crc32c(crc32c(&merged));

    // Automatically validate the composed merged image via `gaia.check.esp-merged`!
    let esp_verify = verify_esp_merged_bytes(
        &merged,
        &image_sha256,
        EspMergedCheckOptions {
            expected_bootloader_offset: Some(inputs.bootloader_offset as usize),
            expected_chip_id: None,
            flash_size_bytes: (inputs.flash_size_bytes > 0).then_some(inputs.flash_size_bytes),
            require_partition_table_md5: true,
            require_app_desc: false,
            require_app_sha256: false,
        },
    )
    .map_err(|e| format!("composed image failed gaia.check.esp-merged self-check: {e}"))?;

    let app_desc = esp_verify
        .apps
        .iter()
        .find(|a| a.label == app_part.name)
        .and_then(|a| a.app_desc.clone());

    let manifest = ImageComposeManifest {
        format: IMAGE_COMPOSE_FORMAT.into(),
        version: IMAGE_COMPOSE_VERSION,
        verified: esp_verify.verified,
        bootloader_offset: inputs.bootloader_offset,
        bootloader_offset_hex: format!("{:#x}", inputs.bootloader_offset),
        table_offset,
        table_offset_hex: format!("{table_offset:#x}"),
        table_md5,
        flash_size_bytes: if inputs.flash_size_bytes > 0 {
            inputs.flash_size_bytes
        } else {
            parse_flash_cap
        },
        image_size_bytes: merged.len() as u64,
        image_sha256,
        image_crc32c,
        pad_byte: 0xFF,
        esp_merged_verified: esp_verify.verified,
        esp_chip_id: esp_verify.bootloader_chip_id,
        esp_app_desc: app_desc,
        segment_count: segments.len(),
        segments,
    };

    Ok((merged, manifest, esp_verify))
}

/// Pure-Rust deterministic multi-partition `esp-merged` flash assembler node,
/// placing bootloader, MD5-verified `partitions.bin` (`0x8000`), `app` binary,
/// and optional labeled data partitions into a `0xFF`-padded merged binary and
/// automatically self-verifying it via `gaia.check.esp-merged`.
#[node(
    id = "gaia.firmware.image-compose",
    inputs(
        store,
        bootloader,
        bootloader_offset,
        partition_table,
        app,
        app_partition,
        data_names,
        data_payloads,
        flash_size_bytes,
        pad_to_flash_size
    ),
    outputs(image, manifest)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_image_compose(
    store: &str,
    bootloader: Artifact,
    bootloader_offset: u64,
    partition_table: Artifact,
    app: Artifact,
    app_partition: &str,
    data_names: &str,
    data_payloads: FanIn<'_, Artifact>,
    flash_size_bytes: u64,
    pad_to_flash_size: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let list: Vec<Artifact> = data_payloads.iter().map(|a| (*a).clone()).collect();
    compose_image_artifacts(
        store,
        &bootloader,
        bootloader_offset,
        &partition_table,
        &app,
        app_partition,
        data_names,
        &list,
        flash_size_bytes,
        pad_to_flash_size,
        cx,
    )
}

/// Slice-friendly wrapper around [`firmware_image_compose`].
#[allow(clippy::too_many_arguments)]
pub fn compose_image_artifacts(
    store: &str,
    bootloader: &Artifact,
    bootloader_offset: u64,
    partition_table: &Artifact,
    app: &Artifact,
    app_partition: &str,
    data_names: &str,
    data_payloads: &[Artifact],
    flash_size_bytes: u64,
    pad_to_flash_size: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);

    let boot_obj = bootloader
        .object
        .object_ref()
        .ok_or_else(|| fail("`bootloader` artifact is not in the store".into()))?;
    let pt_obj = partition_table
        .object
        .object_ref()
        .ok_or_else(|| fail("`partition_table` artifact is not in the store".into()))?;
    let app_obj = app
        .object
        .object_ref()
        .ok_or_else(|| fail("`app` artifact is not in the store".into()))?;

    let names = parse_names(data_names);
    if names.len() != data_payloads.len() {
        return Err(fail(format!(
            "`data_names` lists {} partition label(s), but {} `data_payloads` artifact(s) were given",
            names.len(),
            data_payloads.len()
        )));
    }

    let mut data_map: BTreeMap<String, gaia_store::ObjectRef> = BTreeMap::new();
    for (idx, (label, art)) in names.into_iter().zip(data_payloads.iter()).enumerate() {
        let obj = art.object.object_ref().ok_or_else(|| {
            fail(format!(
                "data_payloads[{idx}] (`{label}`) is not in the store"
            ))
        })?;
        if data_map.insert(label.clone(), obj).is_some() {
            return Err(fail(format!(
                "duplicate data partition label `{label}` in `data_names`"
            )));
        }
    }

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("bootloader_offset", bootloader_offset.to_string())
        .config("app_partition", app_partition.trim())
        .config("flash_size_bytes", flash_size_bytes.to_string())
        .config(
            "pad_to_flash_size",
            if pad_to_flash_size { "true" } else { "false" },
        )
        .input("bootloader", boot_obj.digest)
        .input("partition_table", pt_obj.digest)
        .input("app", app_obj.digest);
    for (idx, (label, obj)) in data_map.iter().enumerate() {
        key = key
            .config(&format!("data.{idx}.label"), label)
            .input(&format!("data.{idx}"), obj.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("image", Path::new(IMAGE_FILE)),
            ("manifest", Path::new(MANIFEST_FILE)),
        ],
        |work| {
            let boot_path = resolve_artifact_file(&store.path(&boot_obj)).map_err(fail)?;
            let pt_path = resolve_artifact_file(&store.path(&pt_obj)).map_err(fail)?;
            let app_path = resolve_artifact_file(&store.path(&app_obj)).map_err(fail)?;

            let boot_bytes =
                std::fs::read(&boot_path).map_err(|e| fail(format!("reading bootloader: {e}")))?;
            let pt_bytes = std::fs::read(&pt_path)
                .map_err(|e| fail(format!("reading partition_table: {e}")))?;
            let app_bytes =
                std::fs::read(&app_path).map_err(|e| fail(format!("reading app: {e}")))?;

            let mut loaded_data: BTreeMap<String, Vec<u8>> = BTreeMap::new();
            for (label, obj) in &data_map {
                let p = resolve_artifact_file(&store.path(obj)).map_err(fail)?;
                let b = std::fs::read(&p)
                    .map_err(|e| fail(format!("reading data payload `{label}`: {e}")))?;
                loaded_data.insert(label.clone(), b);
            }
            let data_slices: BTreeMap<String, &[u8]> = loaded_data
                .iter()
                .map(|(k, v)| (k.clone(), v.as_slice()))
                .collect();

            let (merged, manifest, _) = compose_esp_merged_image(&ImageComposeInputs {
                bootloader: &boot_bytes,
                bootloader_offset,
                partition_table: &pt_bytes,
                app: &app_bytes,
                app_partition,
                data_payloads: data_slices,
                flash_size_bytes,
                pad_to_flash_size,
            })
            .map_err(fail)?;

            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;
            write_file_0644(&work.dir().join(IMAGE_FILE), &merged).map_err(fail)?;
            write_file_0644(&work.dir().join(MANIFEST_FILE), &json).map_err(fail)
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("bin"),
            object: made.outputs["image"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: made.outputs["manifest"].into(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::esp_merged::check_esp_merged;
    use crate::partition_plan::{compile_partition_plan, parse_partition_specs};

    fn make_esp_image(chip_id: u16, entry: u32, payload: &[u8], with_sha256: bool) -> Vec<u8> {
        let mut out = vec![0xE9u8, 1, 0x02, 0x20];
        out.extend_from_slice(&entry.to_le_bytes());
        let mut ext = [0u8; 16];
        ext[4..6].copy_from_slice(&chip_id.to_le_bytes());
        ext[15] = u8::from(with_sha256);
        out.extend_from_slice(&ext);
        out.extend_from_slice(&0x3FC9_0000u32.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        let xor = payload.iter().fold(0xEFu8, |acc, &b| acc ^ b);
        while (out.len() + 1) % 16 != 0 {
            out.push(0);
        }
        out.push(xor);
        if with_sha256 {
            let d = Digest::of_bytes(&out);
            out.extend_from_slice(d.as_bytes());
        }
        out
    }

    fn make_app_desc_payload(project: &str, version: &str) -> Vec<u8> {
        let mut desc = vec![0u8; 256];
        desc[0..4].copy_from_slice(&0xABCD_5432u32.to_le_bytes());
        desc[4..8].copy_from_slice(&1u32.to_le_bytes());
        let put = |dst: &mut [u8], s: &str| {
            let b = s.as_bytes();
            let n = b.len().min(dst.len() - 1);
            dst[..n].copy_from_slice(&b[..n]);
        };
        put(&mut desc[16..48], version);
        put(&mut desc[48..80], project);
        desc
    }

    #[test]
    fn composes_multi_partition_esp_merged_reproducibly_and_fails_closed_on_overflow() {
        let spec = r#"[
          {"name":"nvs",          "type":"data", "subtype":"nvs",    "offset":"0x9000", "size":"24K"},
          {"name":"otadata",      "type":"data", "subtype":"ota",    "size":"8K"},
          {"name":"ota_0",        "type":"app",  "subtype":"ota_0",  "size":"64K"},
          {"name":"web_assets",   "type":"data", "subtype":"spiffs", "size":"16K", "flags":["readonly"]},
          {"name":"clip_fixture", "type":"data", "subtype":"0x40",   "size":"16K", "flags":["readonly"]},
          {"name":"calibration",  "type":"data", "subtype":"0x41",   "size":"4K",  "flags":["readonly"]}
        ]"#;
        let flash_size = 512 * 1024u64;
        let (_, pt_bin, _) =
            compile_partition_plan(&parse_partition_specs(spec).expect("spec"), flash_size, 0)
                .expect("plan");

        let boot = make_esp_image(9, 0x4038_0000, &[0x55; 64], true);
        let app = make_esp_image(
            9,
            0x4200_0020,
            &make_app_desc_payload("cam-fw", "1.2.3"),
            true,
        );
        let web_data = b"WEB-BUNDLE-BYTES".to_vec();
        let clip_data = vec![0xA5u8; 4096];
        let cal_data = vec![0x42u8; 64];

        let work = tempfile::tempdir().expect("tempdir");
        let write = |name: &str, bytes: &[u8]| {
            let p = work.path().join(name);
            std::fs::write(&p, bytes).expect("write");
            p
        };
        let boot_p = write("boot.bin", &boot);
        let pt_p = write("partitions.bin", &pt_bin);
        let app_p = write("app.bin", &app);
        let web_p = write("web.bin", &web_data);
        let clip_p = write("clip.bin", &clip_data);
        let cal_p = write("cal.bin", &cal_data);

        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("a");
        let store_b = Store::open(&store_b_path).expect("b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let put_bin = |store: &Store, p: &Path| Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(p).expect("put").into(),
        };

        let (img_a, man_a) = compose_image_artifacts(
            &sa,
            &put_bin(&store_a, &boot_p),
            0x0,
            &put_bin(&store_a, &pt_p),
            &put_bin(&store_a, &app_p),
            "ota_0",
            "web_assets,clip_fixture,calibration",
            &[
                put_bin(&store_a, &web_p),
                put_bin(&store_a, &clip_p),
                put_bin(&store_a, &cal_p),
            ],
            flash_size,
            false,
            &Ctx::new(),
        )
        .expect("compose a");

        // Reversed data_names/data_payloads order in store B must produce identical bytes!
        let (img_b, man_b) = compose_image_artifacts(
            &sb,
            &put_bin(&store_b, &boot_p),
            0x0,
            &put_bin(&store_b, &pt_p),
            &put_bin(&store_b, &app_p),
            "ota_0",
            "calibration,clip_fixture,web_assets",
            &[
                put_bin(&store_b, &cal_p),
                put_bin(&store_b, &clip_p),
                put_bin(&store_b, &web_p),
            ],
            flash_size,
            false,
            &Ctx::new(),
        )
        .expect("compose b");

        assert_eq!(img_a.object, img_b.object);
        assert_eq!(man_a.object, man_b.object);

        let man: ImageComposeManifest = serde_json::from_slice(
            &std::fs::read(man_a.object.path_in(&store_a).expect("man")).expect("read man"),
        )
        .expect("parse man");
        assert_eq!(man.format, IMAGE_COMPOSE_FORMAT);
        assert_eq!(man.version, IMAGE_COMPOSE_VERSION);
        assert!(man.verified);
        assert!(man.esp_merged_verified);
        assert_eq!(man.esp_chip_id, 9);
        assert_eq!(
            man.esp_app_desc.as_ref().map(|d| d.project_name.as_str()),
            Some("cam-fw")
        );
        assert_eq!(man.segment_count, 6);

        // Verify raw bytes at partition offsets and 0xFF gap padding.
        let merged_bytes =
            std::fs::read(img_a.object.path_in(&store_a).expect("img")).expect("read img");
        let web_seg = man
            .segments
            .iter()
            .find(|s| s.label == "web_assets")
            .expect("web_assets");
        let woff = web_seg.offset as usize;
        assert_eq!(&merged_bytes[woff..woff + web_data.len()], &web_data[..]);
        assert!(merged_bytes[boot.len()..0x8000].iter().all(|&b| b == 0xFF));

        // Standalone `gaia.check.esp-merged` node also passes with strict checks!
        let esp_ver = check_esp_merged(
            &sa,
            img_a,
            "0x0",
            9,
            flash_size,
            true,
            true,
            true,
            &Ctx::new(),
        )
        .expect("check.esp-merged");
        let esp_rep: EspMergedVerifyReport = serde_json::from_slice(
            &std::fs::read(esp_ver.object.path_in(&store_a).expect("ev")).expect("read ev"),
        )
        .expect("parse ev");
        assert!(esp_rep.verified);
        assert!(esp_rep.partition_table_md5_verified);

        // Fail-closed: data payload overflowing its partition fails.
        let huge_cal = vec![0x99u8; 8192]; // calibration partition is 4 KiB
        let mut bad_data = BTreeMap::new();
        bad_data.insert("calibration".into(), huge_cal.as_slice());
        let err = compose_esp_merged_image(&ImageComposeInputs {
            bootloader: &boot,
            bootloader_offset: 0x0,
            partition_table: &pt_bin,
            app: &app,
            app_partition: "ota_0",
            data_payloads: bad_data,
            flash_size_bytes: flash_size,
            pad_to_flash_size: false,
        })
        .expect_err("overflowing data payload must fail");
        assert!(err.contains("exceeds partition size"), "{err}");

        // Fail-closed: chip_id mismatch between bootloader and app caught by esp-merged self-check!
        let wrong_chip_app = make_esp_image(12, 0x4200_0020, &[0x11; 64], true);
        let err = compose_esp_merged_image(&ImageComposeInputs {
            bootloader: &boot,
            bootloader_offset: 0x0,
            partition_table: &pt_bin,
            app: &wrong_chip_app,
            app_partition: "ota_0",
            data_payloads: BTreeMap::new(),
            flash_size_bytes: flash_size,
            pad_to_flash_size: false,
        })
        .expect_err("chip_id mismatch must fail");
        assert!(err.contains("chip_id"), "{err}");
    }
}
