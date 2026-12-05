//! `gaia.firmware.elf-image`: pure-Rust, zero-external-tool converter from any
//! bare-metal ELF's `PT_LOAD` segments to a flat binary (`firmware.bin`),
//! Intel HEX (`firmware.hex`), Microsoft UF2 (`firmware.uf2`), and Motorola
//! S-Record (`firmware.srec`).
//!
//! Works across bare-metal MCU architectures without requiring `objcopy` or
//! vendor flashing tools.

pub mod boot_health_pack;
pub mod convert;
pub mod elf_repro;
pub mod esp_merged;
pub mod flash_fill;
pub mod flash_image_compose;
pub mod image_compose;
pub mod image_inspect;
pub mod nvs_pack;
pub mod ofw1;
pub mod ota;
pub mod ota_apply_verify;
pub mod ota_delta;
pub mod ota_sector_diff;
pub mod ota_verify_chain;
pub mod partition_plan;
pub mod partition_table;
pub mod release_merkle_seal;
pub mod verify;

pub use boot_health_pack::{
    BOOT_HEALTH_PACK_FORMAT, BOOT_HEALTH_PACK_VERIFY_FORMAT, BOOT_HEALTH_PACK_VERIFY_VERSION,
    BOOT_HEALTH_PACK_VERSION, BootHealthPackManifest, BootHealthPackVerifyReport, BootResetReason,
    BootSlot, BootSlotState, DMBH_BLOB_LEN, DMBH_BLOB_MAGIC, DMBH_BLOB_PAYLOAD_LEN,
    DMBH_BLOB_VERSION, DMBH_DEFAULT_MAX_BOOT_ATTEMPTS, DMBH_DEFAULT_STABLE_FRAMES_REQUIRED,
    DmbhRecord, check_boot_health_pack, decode_dmbh_v1, encode_dmbh_v1, firmware_boot_health_pack,
    pack_boot_health_blob, render_boot_health_pack_markdown, verify_boot_health_pack_bytes,
};
pub use convert::{
    ElfLoadImage, LoadSegment, UF2_BLOCK_BYTES, UF2_FLAG_FAMILY_ID_PRESENT, UF2_MAGIC_END,
    UF2_MAGIC_START0, UF2_MAGIC_START1, UF2_PAYLOAD_BYTES, parse_load_segments, to_flat_bin,
    to_intel_hex, to_srec, to_uf2,
};
pub use elf_repro::{
    ELF_REPRO_FORMAT, ELF_REPRO_VERSION, ElfReproOptions, ElfReproReport, SectionReproEntry,
    SectionReproStatus, check_elf_repro, compare_elf_repro, parse_ignore_sections,
    render_elf_repro_markdown,
};
pub use esp_merged::{
    ESP_MERGED_VERIFY_FORMAT, ESP_MERGED_VERIFY_VERSION, EspMergedCheckOptions,
    EspMergedVerifyReport, VerifiedEspMergedApp, check_esp_merged,
    parse_expected_bootloader_offset, verify_esp_merged_bytes,
};
pub use flash_image_compose::{
    FLASH_IMAGE_COMPOSE_FORMAT, FLASH_IMAGE_COMPOSE_VERSION, FLASH_IMAGE_VERIFY_FORMAT,
    FLASH_IMAGE_VERIFY_VERSION, FlashImageComposeInputs, FlashImageComposeManifest,
    FlashImageSegment, FlashImageVerifyReport, check_flash_image_compose, compose_flash_image,
    firmware_flash_image_compose, render_flash_image_markdown, verify_flash_image_compose_dir,
};
pub use image_compose::{
    ComposedImageSegment, IMAGE_COMPOSE_FORMAT, IMAGE_COMPOSE_VERSION, ImageComposeInputs,
    ImageComposeManifest, compose_esp_merged_image, compose_image_artifacts,
    firmware_image_compose,
};
pub use image_inspect::{
    DetectedPartitionPayload, IMAGE_INSPECT_FORMAT, IMAGE_INSPECT_VERSION, ImageInspectReport,
    InspectedPartition, firmware_image_inspect, inspect_esp_merged_bytes,
    render_image_inspect_markdown, render_image_inspect_svg,
};
pub use nvs_pack::{
    DecodedNvsPartition, NVS_BITMAP_LEN, NVS_DEFAULT_PARTITION_SIZE, NVS_ENTRIES_PER_PAGE,
    NVS_ENTRY_SIZE, NVS_HEADER_LEN, NVS_MIN_PARTITION_PAGES, NVS_PACK_FORMAT,
    NVS_PACK_VERIFY_FORMAT, NVS_PACK_VERIFY_VERSION, NVS_PACK_VERSION, NVS_PAGE_SIZE,
    NVS_PAGE_STATE_ACTIVE, NVS_PAGE_STATE_FULL, NVS_PAGE_STATE_UNINITIALIZED, NVS_TYPE_BLOB_DATA,
    NVS_TYPE_BLOB_IDX, NVS_TYPE_I8, NVS_TYPE_I16, NVS_TYPE_I32, NVS_TYPE_I64, NVS_TYPE_STR,
    NVS_TYPE_U8, NVS_TYPE_U16, NVS_TYPE_U32, NVS_TYPE_U64, NVS_VERSION_V2, NvsPackManifest,
    NvsPackVerifyReport, NvsPackedEntrySummary, NvsProvisionSpec, NvsValue, check_nvs_pack,
    firmware_nvs_pack, nvs_crc32, pack_nvs_v2_partition, pack_nvs_v2_partition_with_boot,
    parse_and_verify_nvs_v2, parse_nvs_kv_manifest, render_nvs_pack_markdown,
    verify_nvs_pack_bytes, verify_nvs_pack_bytes_with_boot,
};
pub use ofw1::{
    OFW1_HEADER_LEN, OFW1_HEADER_VERSION, OFW1_MAGIC, OFW1_META_FORMAT, OFW1_META_VERSION,
    OFW1_TARGET_LEN, Ofw1Decoded, Ofw1HeaderInfo, Ofw1Location, decode_ofw1_header,
    detect_and_verify_ofw1, encode_ofw1_header, firmware_ota_header, stamp_ofw1_image,
};
pub use ota::{
    DEFAULT_OTA_CHUNK_SIZE, OTA_BUNDLE_FORMAT, OTA_BUNDLE_VERSION, OTA_VERIFY_FORMAT,
    OTA_VERIFY_VERSION, OtaChunkEntry, OtaManifest, OtaVerifyReport, build_ota_manifest,
    check_ota_bundle, crc32c, firmware_ota_bundle, verify_ota_bundle_dir,
};
pub use ota_apply_verify::{
    OTA_APPLY_VERIFY_CHECK_FORMAT, OTA_APPLY_VERIFY_CHECK_VERSION, OTA_APPLY_VERIFY_FORMAT,
    OTA_APPLY_VERIFY_VERSION, OtaApplyVerifyCheckReport, OtaApplyVerifyReceipt,
    apply_and_verify_gspd_v1, check_ota_apply_verify, firmware_ota_apply_verify,
    render_ota_apply_verify_markdown, verify_ota_apply_receipt_bytes,
};
pub use ota_delta::{
    DEFAULT_DELTA_BLOCK_SIZE, OTA_DELTA_FORMAT, OTA_DELTA_VERIFY_FORMAT, OTA_DELTA_VERIFY_VERSION,
    OTA_DELTA_VERSION, OtaDeltaManifest, OtaDeltaOp, OtaDeltaVerifyReport,
    apply_and_verify_ota_delta_dir, apply_ota_delta, build_ota_delta, check_ota_delta,
    firmware_ota_delta,
};
pub use ota_sector_diff::{
    DEFAULT_OTA_SECTOR_SIZE, DecodedOtaSectorPatch, OTA_SECTOR_DIFF_FORMAT,
    OTA_SECTOR_DIFF_VERIFY_FORMAT, OTA_SECTOR_DIFF_VERIFY_VERSION, OTA_SECTOR_DIFF_VERSION,
    OTA_SECTOR_PATCH_BIN_VERSION, OTA_SECTOR_PATCH_HEADER_LEN, OTA_SECTOR_PATCH_MAGIC,
    OtaSectorDiffManifest, OtaSectorDiffVerifyReport, OtaSectorOp, OtaSectorRecord,
    apply_ota_sector_patch, build_ota_sector_diff, check_ota_sector_diff, firmware_ota_sector_diff,
    render_ota_sector_diff_markdown, verify_ota_sector_diff_dir,
};
pub use ota_verify_chain::{
    OTA_VERIFY_CHAIN_FORMAT, OTA_VERIFY_CHAIN_VERSION, OtaVerifyChainOptions, OtaVerifyChainReport,
    VersionComparison, check_ota_verify_chain, compare_firmware_versions,
    firmware_ota_verify_chain, parse_firmware_version, render_ota_verify_chain_markdown,
    verify_ota_chain_dir,
};
pub use partition_plan::{
    APP_PARTITION_ALIGN, CompiledPartitionEntry, DEFAULT_PARTITION_TABLE_OFFSET,
    FLASH_SECTOR_ALIGN, MAX_PARTITION_ENTRIES, OTADATA_EXACT_SIZE, PARTITION_PLAN_FORMAT,
    PARTITION_PLAN_VERIFY_FORMAT, PARTITION_PLAN_VERIFY_VERSION, PARTITION_PLAN_VERSION,
    PARTITION_TABLE_BIN_BYTES, PartitionPlanManifest, PartitionPlanVerifyReport, PartitionSpec,
    check_partition_plan, compile_partition_plan, firmware_partition_plan,
    parse_and_verify_partition_bin, parse_flash_u64, parse_partition_kind, parse_partition_specs,
    parse_partition_subtype, render_partition_csv, verify_partition_plan_dir,
};
pub use partition_table::{
    PARTITION_TABLE_FORMAT, PARTITION_TABLE_VERIFY_FORMAT, PARTITION_TABLE_VERIFY_VERSION,
    PARTITION_TABLE_VERSION, PartitionTableManifest, PartitionTableVerifyReport,
    check_partition_table, compile_partition_table, firmware_partition_table,
    render_partition_table_markdown, verify_partition_table_bin, verify_partition_table_dir,
};
pub use release_merkle_seal::{
    MERKLE_LEAF_DOMAIN, MERKLE_NODE_DOMAIN, RELEASE_MERKLE_SEAL_FORMAT,
    RELEASE_MERKLE_SEAL_VERIFY_FORMAT, RELEASE_MERKLE_SEAL_VERIFY_VERSION,
    RELEASE_MERKLE_SEAL_VERSION, ReleaseMerkleLeaf, ReleaseMerkleSeal,
    ReleaseMerkleSealVerifyReport, build_release_merkle_seal, check_release_merkle_seal,
    firmware_release_merkle_seal, merkle_leaf_hash, merkle_node_hash, merkle_proof_depth,
    render_release_merkle_seal_markdown, verify_merkle_inclusion_proof,
    verify_release_merkle_seal_bytes,
};
pub use verify::{
    EspAppDescriptor, IMAGE_VERIFY_FORMAT, IMAGE_VERIFY_VERSION, ImageVerifyReport,
    PartitionVerifyEntry, check_firmware_image, detect_format, md5_digest, parse_esp_app_desc,
    verify_esp_bin, verify_image_bytes, verify_intel_hex, verify_srec, verify_uf2,
};

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use std::path::{Component, Path, PathBuf};

const NAME: &str = "gaia.firmware.elf-image";
const RECIPE_VERSION: u32 = 1;
const BIN_FILE: &str = "firmware.bin";
const HEX_FILE: &str = "firmware.hex";
const UF2_FILE: &str = "firmware.uf2";
const SREC_FILE: &str = "firmware.srec";

/// The nodes, for a registry.
pub const NODES: [&NodeRecord; 30] = [
    &FIRMWARE_ELF_IMAGE_NODE,
    &verify::CHECK_FIRMWARE_IMAGE_NODE,
    &boot_health_pack::FIRMWARE_BOOT_HEALTH_PACK_NODE,
    &boot_health_pack::CHECK_BOOT_HEALTH_PACK_NODE,
    &elf_repro::CHECK_ELF_REPRO_NODE,
    &esp_merged::CHECK_ESP_MERGED_NODE,
    &flash_fill::FIRMWARE_FLASH_FILL_NODE,
    &flash_image_compose::FIRMWARE_FLASH_IMAGE_COMPOSE_NODE,
    &flash_image_compose::CHECK_FLASH_IMAGE_COMPOSE_NODE,
    &image_compose::FIRMWARE_IMAGE_COMPOSE_NODE,
    &image_inspect::FIRMWARE_IMAGE_INSPECT_NODE,
    &nvs_pack::FIRMWARE_NVS_PACK_NODE,
    &nvs_pack::CHECK_NVS_PACK_NODE,
    &ofw1::FIRMWARE_OTA_HEADER_NODE,
    &ota::FIRMWARE_OTA_BUNDLE_NODE,
    &ota::CHECK_OTA_BUNDLE_NODE,
    &ota_apply_verify::FIRMWARE_OTA_APPLY_VERIFY_NODE,
    &ota_apply_verify::CHECK_OTA_APPLY_VERIFY_NODE,
    &ota_delta::FIRMWARE_OTA_DELTA_NODE,
    &ota_delta::CHECK_OTA_DELTA_NODE,
    &ota_sector_diff::FIRMWARE_OTA_SECTOR_DIFF_NODE,
    &ota_sector_diff::CHECK_OTA_SECTOR_DIFF_NODE,
    &ota_verify_chain::FIRMWARE_OTA_VERIFY_CHAIN_NODE,
    &ota_verify_chain::CHECK_OTA_VERIFY_CHAIN_NODE,
    &partition_plan::FIRMWARE_PARTITION_PLAN_NODE,
    &partition_plan::CHECK_PARTITION_PLAN_NODE,
    &partition_table::FIRMWARE_PARTITION_TABLE_NODE,
    &partition_table::CHECK_PARTITION_TABLE_NODE,
    &release_merkle_seal::FIRMWARE_RELEASE_MERKLE_SEAL_NODE,
    &release_merkle_seal::CHECK_RELEASE_MERKLE_SEAL_NODE,
];

fn plain_relative(rel: &str) -> Result<PathBuf, String> {
    let path = Path::new(rel);
    let plain = !rel.is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
    if plain {
        Ok(path.to_path_buf())
    } else {
        Err(format!(
            "`elf` `{rel}` must be a plain relative path inside the input tree"
        ))
    }
}

/// Resolves the ELF file inside `root`: explicit relative path `elf`, or (when
/// empty) the single regular file under `bin/` or `root`.
pub fn resolve_elf(root: &Path, elf: &str) -> Result<(String, PathBuf), String> {
    let elf = elf.trim();
    if !elf.is_empty() {
        let rel = plain_relative(elf)?;
        let full = root.join(&rel);
        if !full.is_file() {
            return Err(format!(
                "`elf` `{elf}` is not a file in the input tree ({})",
                root.display()
            ));
        }
        return Ok((rel.to_string_lossy().into_owned(), full));
    }
    let bin_dir = root.join("bin");
    let (search_dir, prefix) = if bin_dir.is_dir() {
        (bin_dir, "bin/")
    } else {
        (root.to_path_buf(), "")
    };
    let mut found = Vec::new();
    let entries = std::fs::read_dir(&search_dir)
        .map_err(|e| format!("reading {}: {e}", search_dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", search_dir.display()))?;
        if entry.path().is_file() {
            found.push(format!("{prefix}{}", entry.file_name().to_string_lossy()));
        }
    }
    found.sort();
    match found.as_slice() {
        [only] => Ok((only.clone(), root.join(only))),
        [] => Err(format!(
            "no ELF file found in {} (set `elf` to its path inside the tree)",
            search_dir.display()
        )),
        many => Err(format!(
            "multiple files in {} ({}): set `elf` to choose one",
            search_dir.display(),
            many.join(", ")
        )),
    }
}

/// Converts a bare-metal ELF inside `tree` into a flat binary (`bin`,
/// `firmware.bin`), Intel HEX (`hex`, `firmware.hex`), Microsoft UF2 (`uf2`,
/// `firmware.uf2`), and Motorola S-Record (`srec`, `firmware.srec`).
///
/// - `pad_byte`: fills inter-segment gaps in the flat binary (`0..=255`,
///   typically `255` / `0xff` for erased NOR flash).
/// - `max_bytes`: caps the flat binary span when non-zero.
/// - `uf2_family_id`: optional 32-bit UF2 family ID (`0` clears
///   `FLAG_FAMILY_ID_PRESENT`; non-zero sets it).
#[node(
    id = "gaia.firmware.elf-image",
    inputs(store, tree, elf, pad_byte, max_bytes, uf2_family_id),
    outputs(bin, hex, uf2, srec)
)]
pub fn firmware_elf_image(
    store: &str,
    tree: Tree,
    elf: &str,
    pad_byte: u64,
    max_bytes: u64,
    uf2_family_id: u64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let pad = u8::try_from(pad_byte)
        .map_err(|_| fail(format!("`pad_byte` must be in 0..=255, got {pad_byte}")))?;
    let family_id = u32::try_from(uf2_family_id).map_err(|_| {
        fail(format!(
            "`uf2_family_id` must fit in u32 (0..=0xFFFFFFFF), got {uf2_family_id}"
        ))
    })?;
    let tree_dir = tree
        .object
        .path_in(&store)
        .ok_or_else(|| fail("input tree is not in the store".into()))?;
    let (elf_rel, elf_path) = resolve_elf(&tree_dir, elf).map_err(fail)?;
    let digest = file_digest(&elf_path).map_err(|e| fail(format!("elf `{elf_rel}`: {e}")))?;

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("elf", &elf_rel)
        .config("pad_byte", pad.to_string())
        .config("max_bytes", max_bytes.to_string())
        .config("uf2_family_id", format!("{family_id:#010x}"))
        .input("elf", digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("bin", Path::new(BIN_FILE)),
            ("hex", Path::new(HEX_FILE)),
            ("uf2", Path::new(UF2_FILE)),
            ("srec", Path::new(SREC_FILE)),
        ],
        |work| {
            let bytes =
                std::fs::read(&elf_path).map_err(|e| fail(format!("reading `{elf_rel}`: {e}")))?;
            let loaded = parse_load_segments(&elf_rel, &bytes).map_err(fail)?;
            let (_base, bin) = to_flat_bin(&loaded, pad, max_bytes).map_err(fail)?;
            let hex = to_intel_hex(&loaded).map_err(fail)?;
            let uf2 = to_uf2(&loaded, family_id).map_err(fail)?;
            let srec = to_srec(&loaded).map_err(fail)?;
            std::fs::write(work.dir().join(BIN_FILE), bin)
                .map_err(|e| fail(format!("writing {BIN_FILE}: {e}")))?;
            std::fs::write(work.dir().join(HEX_FILE), hex)
                .map_err(|e| fail(format!("writing {HEX_FILE}: {e}")))?;
            std::fs::write(work.dir().join(UF2_FILE), uf2)
                .map_err(|e| fail(format!("writing {UF2_FILE}: {e}")))?;
            std::fs::write(work.dir().join(SREC_FILE), srec)
                .map_err(|e| fail(format!("writing {SREC_FILE}: {e}")))
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("bin"),
            object: made.outputs["bin"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("hex"),
            object: made.outputs["hex"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("uf2"),
            object: made.outputs["uf2"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("srec"),
            object: made.outputs["srec"].into(),
        },
    ))
}
