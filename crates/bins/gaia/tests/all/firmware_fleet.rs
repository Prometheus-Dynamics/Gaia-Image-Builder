//! End-to-end multi-board firmware fleet tests:
//! - builds multiple `esp-flash-prebuilt` images through `gaia build` with
//!   build-time ELF target-architecture validation (pass + mismatch refusal),
//! - wires their emitted `gaia.report.firmware` manifests into
//!   `gaia.report.firmware-bundle` (fleet JSON + Markdown, order-independent,
//!   reproducible across fresh stores), and
//! - diffs baseline vs current `gaia.size.elf` reports through `gaia.size.diff`
//!   (both pass and over-budget CI regression failure paths).

use gaia_firmware_elf::{
    ELF_REPRO_FORMAT, ELF_REPRO_VERSION, ESP_MERGED_VERIFY_FORMAT, ESP_MERGED_VERIFY_VERSION,
    ElfReproReport, EspAppDescriptor, EspMergedVerifyReport, FLASH_IMAGE_COMPOSE_FORMAT,
    FLASH_IMAGE_VERIFY_FORMAT, FlashImageComposeManifest, FlashImageVerifyReport,
    IMAGE_COMPOSE_FORMAT, IMAGE_COMPOSE_VERSION, IMAGE_INSPECT_FORMAT, IMAGE_INSPECT_VERSION,
    IMAGE_VERIFY_FORMAT, IMAGE_VERIFY_VERSION, ImageComposeManifest, ImageInspectReport,
    ImageVerifyReport, OTA_BUNDLE_FORMAT, OTA_BUNDLE_VERSION, OTA_DELTA_FORMAT,
    OTA_DELTA_VERIFY_FORMAT, OTA_DELTA_VERIFY_VERSION, OTA_DELTA_VERSION, OTA_SECTOR_DIFF_FORMAT,
    OTA_SECTOR_DIFF_VERIFY_FORMAT, OTA_VERIFY_FORMAT, OTA_VERIFY_VERSION, Ofw1Location,
    OtaDeltaManifest, OtaDeltaVerifyReport, OtaManifest, OtaSectorDiffManifest,
    OtaSectorDiffVerifyReport, OtaVerifyReport, PARTITION_PLAN_FORMAT,
    PARTITION_PLAN_VERIFY_FORMAT, PARTITION_PLAN_VERIFY_VERSION, PARTITION_PLAN_VERSION,
    PARTITION_TABLE_BIN_BYTES, PARTITION_TABLE_FORMAT, PARTITION_TABLE_VERIFY_FORMAT,
    PartitionPlanManifest, PartitionPlanVerifyReport, PartitionTableManifest,
    PartitionTableVerifyReport, SectionReproStatus, apply_and_verify_ota_delta_dir,
    check_elf_repro, check_esp_merged, check_firmware_image, check_ota_bundle, check_ota_delta,
    check_partition_plan, compose_image_artifacts, crc32c, firmware_ota_bundle, firmware_ota_delta,
    firmware_ota_header, firmware_partition_plan, md5_digest, verify_flash_image_compose_dir,
    verify_ota_bundle_dir, verify_ota_sector_diff_dir, verify_partition_table_bin,
};
use gaia_report::{
    BUNDLE_FORMAT, BUNDLE_VERIFY_FORMAT, BUNDLE_VERIFY_VERSION, BUNDLE_VERSION, BoardChangeKind,
    BundleVerifyReport, CALIBRATION_BIN_BYTES, CALIBRATION_BUNDLE_FORMAT,
    CALIBRATION_BUNDLE_VERSION, CALIBRATION_VERIFY_FORMAT, CALIBRATION_VERIFY_VERSION,
    CHANGELOG_FORMAT, CHANGELOG_VERSION, CLIP_BUNDLE_FORMAT, CLIP_BUNDLE_VERSION,
    CLIP_VERIFY_FORMAT, CLIP_VERIFY_VERSION, CalibrationBundleManifest, CalibrationVerifyReport,
    CargoSbom, CargoSbomDiff, ChangelogReport, ClipManifest, ClipVerifyReport,
    FIRMWARE_SBOM_FORMAT, FIRMWARE_SBOM_VERIFY_FORMAT, FIRMWARE_SBOM_VERIFY_VERSION,
    FIRMWARE_SBOM_VERSION, FLASH_MANIFEST_FILE, FLASH_MANIFEST_FORMAT, FLASH_MANIFEST_VERSION,
    FLASH_VERIFY_FORMAT, FLASH_VERIFY_VERSION, FLEET_DIFF_FORMAT, FLEET_DIFF_VERSION,
    FLEET_MATRIX_FORMAT, FLEET_MATRIX_VERSION, FLEET_POLICY_FORMAT, FLEET_POLICY_VERSION,
    FirmwareBundle, FirmwareSbom, FirmwareSbomVerifyReport, FlashManifest,
    FlashManifestVerifyReport, FleetHtmlArtifacts, FleetMatrixReport, FleetPolicyReport,
    FleetSizeDiff, HARDWARE_PROOF_FORMAT, HARDWARE_PROOF_VERIFY_FORMAT,
    HARDWARE_PROOF_VERIFY_VERSION, HARDWARE_PROOF_VERSION, HardwareProofReport,
    HardwareProofVerifyReport, MCU_BUDGET_DIFF_FORMAT, MCU_BUDGET_DIFF_VERIFY_FORMAT,
    MCU_IMAGE_PACK_VERIFY_FORMAT, MCU_LATENCY_GATE_FORMAT, MCU_LATENCY_GATE_VERIFY_FORMAT,
    MCU_OTA_BUNDLE_FORMAT, McuBudgetDiffReport, McuBudgetDiffVerifyReport,
    McuImagePackVerifyReport, McuLatencyGateReport, McuLatencyGateVerifyReport,
    McuOtaBundleManifest, OTA_CATALOG_FILE, OTA_CATALOG_FORMAT, OTA_CATALOG_VERIFY_FORMAT,
    OTA_CATALOG_VERIFY_VERSION, OTA_CATALOG_VERSION, OtaCatalog, OtaCatalogVerifyReport,
    PackageSourceKind, PolicyGateStatus, RELEASE_DIFF_FORMAT, RELEASE_DIFF_VERSION,
    RELEASE_VERIFY_FORMAT, RELEASE_VERIFY_VERSION, ReleaseDiffReport, ReleaseExtras,
    ReleaseVerifyReport, SBOM_DIFF_FORMAT, SBOM_DIFF_VERSION, SBOM_FORMAT, SBOM_VERSION,
    SOAK_SUMMARY_FORMAT, SOAK_SUMMARY_VERSION, SbomPresenceChange, SoakSummaryReport, UsbMatch,
    WEB_BUNDLE_FORMAT, WEB_BUNDLE_VERIFY_FORMAT, WEB_BUNDLE_VERIFY_VERSION, WEB_BUNDLE_VERSION,
    WebBundleManifest, WebBundleVerifyReport, build_firmware_release, build_firmware_release_full,
    build_firmware_release_with_extras, build_firmware_release_with_section_map,
    build_flash_manifest_artifact, build_fleet_html, build_fleet_matrix,
    build_ota_manifest_artifact, bundle_manifests, check_calibration_bundle, check_clip_bundle,
    check_flash_manifest, check_hardware_proof, check_ota_manifest, check_release_verify,
    check_sbom, check_web_bundle, evaluate_fleet_policy, firmware_calibration_bundle,
    firmware_clip_bundle, firmware_sbom, firmware_soak_summary, firmware_web_bundle,
    report_cargo_sbom, report_hardware_proof, report_release_diff, report_release_html,
    report_sbom_diff, size_fleet_diff, verify_clip_bundle_dir, verify_firmware_bundle,
    verify_flash_manifest_in_tree, verify_ota_manifest_in_tree, verify_release_dir,
};
use gaia_sign::minisign::{PublicKey, SecretKey, verify as minisign_verify};
use gaia_sign::{sign, verify, verify_key};
use gaia_size::{
    BENCH_COMPARE_FORMAT, BENCH_COMPARE_VERSION, BENCH_TREND_FORMAT, BENCH_TREND_VERSION,
    BLOAT_DIFF_FORMAT, BLOAT_DIFF_VERSION, BenchCompareReport, BenchTrendReport, BloatDiffReport,
    DIFF_FORMAT, DIFF_VERSION, EM_ARM, EM_RISCV, EM_XTENSA, ElfDiffReport, FLEET_BENCH_FORMAT,
    FLEET_BENCH_VERSION, FLEET_BUDGET_FORMAT, FLEET_BUDGET_VERSION, FleetBenchGateReport,
    FleetBudgetCaps, FleetBudgetReport, MEMORY_BUDGET_FORMAT, MEMORY_BUDGET_VERSION,
    MemoryBudgetReport, SECTION_MAP_FORMAT, SECTION_MAP_VERSION, SYMBOL_AUDIT_FORMAT,
    SYMBOL_AUDIT_VERSION, SectionMapReport, SymbolAuditReport, check_fleet_bench,
    check_symbol_audit, evaluate_bench_trend, evaluate_fleet_budget, firmware_bloat_diff,
    firmware_section_map, firmware_symbol_audit, report_bench_compare, size_diff,
};
use gaia_step::Ctx;
use gaia_store::Store;
use gaia_types::{Artifact, ArtifactKind, Tree};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("repository root")
}

fn push_strtab(buf: &mut Vec<u8>, s: &str) -> u32 {
    let off = buf.len() as u32;
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
    off
}

/// Builds a valid ELF32 little-endian binary with real `.text`, `.rodata`,
/// `.data`, `.bss`, `.symtab`, `.strtab`, and `.shstrtab` sections so both
/// `gaia.size.elf` (section/symbol analysis + `e_machine` check) and
/// `espflash` stubs see realistic firmware inputs.
fn build_elf32_le(
    e_machine: u16,
    render_size: u32,
    lut_size: u32,
    data_size: u32,
    bss_size: u32,
) -> Vec<u8> {
    let main_size: u32 = 1024;
    let text_size = main_size + render_size;

    let mut strtab = vec![0u8];
    let sym_main = push_strtab(&mut strtab, "main");
    let sym_render = push_strtab(&mut strtab, "render_frame");
    let sym_lut = push_strtab(&mut strtab, "COLOR_LUT");
    let sym_cfg = push_strtab(&mut strtab, "CONFIG_STATE");
    let sym_fb = push_strtab(&mut strtab, "FRAMEBUFFER");

    let mut symtab = Vec::new();
    let mut add_sym = |name: u32, info: u8, shndx: u16, val: u32, size: u32| {
        symtab.extend_from_slice(&name.to_le_bytes());
        symtab.extend_from_slice(&val.to_le_bytes());
        symtab.extend_from_slice(&size.to_le_bytes());
        symtab.push(info);
        symtab.push(0);
        symtab.extend_from_slice(&shndx.to_le_bytes());
    };
    add_sym(0, 0, 0, 0, 0);
    add_sym(sym_main, 2, 1, 0x1000, main_size); // STT_FUNC in .text
    add_sym(sym_render, 2, 1, 0x1400, render_size); // STT_FUNC in .text
    add_sym(sym_lut, 1, 2, 0x8000, lut_size); // STT_OBJECT in .rodata
    add_sym(sym_cfg, 1, 3, 0x2000_0000, data_size); // STT_OBJECT in .data
    add_sym(sym_fb, 1, 4, 0x2000_1000, bss_size); // STT_OBJECT in .bss

    struct Sec<'a> {
        name: &'a str,
        kind: u32,
        flags: u32,
        addr: u32,
        size: u32,
        data: Vec<u8>,
        link: u32,
        entsize: u32,
    }

    let mut shstrtab = vec![0u8];
    let mut secs = vec![
        Sec {
            name: "",
            kind: 0,
            flags: 0,
            addr: 0,
            size: 0,
            data: Vec::new(),
            link: 0,
            entsize: 0,
        },
        Sec {
            name: ".text",
            kind: 1,
            flags: 0x6, // SHF_ALLOC | SHF_EXECINSTR
            addr: 0x1000,
            size: text_size,
            data: vec![0x13; text_size as usize],
            link: 0,
            entsize: 0,
        },
        Sec {
            name: ".rodata",
            kind: 1,
            flags: 0x2, // SHF_ALLOC
            addr: 0x8000,
            size: lut_size,
            data: vec![0x42; lut_size as usize],
            link: 0,
            entsize: 0,
        },
        Sec {
            name: ".data",
            kind: 1,
            flags: 0x3, // SHF_ALLOC | SHF_WRITE
            addr: 0x2000_0000,
            size: data_size,
            data: vec![0x5a; data_size as usize],
            link: 0,
            entsize: 0,
        },
        Sec {
            name: ".bss",
            kind: 8,    // SHT_NOBITS
            flags: 0x3, // SHF_ALLOC | SHF_WRITE
            addr: 0x2000_1000,
            size: bss_size,
            data: Vec::new(),
            link: 0,
            entsize: 0,
        },
        Sec {
            name: ".symtab",
            kind: 2, // SHT_SYMTAB
            flags: 0,
            addr: 0,
            size: symtab.len() as u32,
            data: symtab,
            link: 6,
            entsize: 16,
        },
        Sec {
            name: ".strtab",
            kind: 3, // SHT_STRTAB
            flags: 0,
            addr: 0,
            size: strtab.len() as u32,
            data: strtab,
            link: 0,
            entsize: 0,
        },
        Sec {
            name: ".shstrtab",
            kind: 3,
            flags: 0,
            addr: 0,
            size: 0,
            data: Vec::new(),
            link: 0,
            entsize: 0,
        },
    ];
    let mut name_offs = Vec::with_capacity(secs.len());
    for s in &secs {
        name_offs.push(if s.name.is_empty() {
            0
        } else {
            push_strtab(&mut shstrtab, s.name)
        });
    }
    let last = secs.len() - 1;
    secs[last].size = shstrtab.len() as u32;
    secs[last].data = shstrtab;

    let mut out = vec![0u8; 52];
    let mut offsets = Vec::with_capacity(secs.len());
    for s in &secs {
        if s.data.is_empty() {
            offsets.push(0u32);
        } else {
            offsets.push(out.len() as u32);
            out.extend_from_slice(&s.data);
        }
    }
    let shoff = out.len() as u32;
    for (i, s) in secs.iter().enumerate() {
        out.extend_from_slice(&name_offs[i].to_le_bytes());
        out.extend_from_slice(&s.kind.to_le_bytes());
        out.extend_from_slice(&s.flags.to_le_bytes());
        out.extend_from_slice(&s.addr.to_le_bytes());
        out.extend_from_slice(&offsets[i].to_le_bytes());
        out.extend_from_slice(&s.size.to_le_bytes());
        out.extend_from_slice(&s.link.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(&s.entsize.to_le_bytes());
    }

    let mut hdr = Vec::with_capacity(52);
    hdr.extend_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    hdr.extend_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    hdr.extend_from_slice(&e_machine.to_le_bytes());
    hdr.extend_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
    hdr.extend_from_slice(&0x1000u32.to_le_bytes()); // e_entry
    hdr.extend_from_slice(&0u32.to_le_bytes()); // e_phoff
    hdr.extend_from_slice(&shoff.to_le_bytes()); // e_shoff
    hdr.extend_from_slice(&0u32.to_le_bytes()); // e_flags
    hdr.extend_from_slice(&52u16.to_le_bytes()); // e_ehsize
    hdr.extend_from_slice(&0u16.to_le_bytes()); // e_phentsize
    hdr.extend_from_slice(&0u16.to_le_bytes()); // e_phnum
    hdr.extend_from_slice(&40u16.to_le_bytes()); // e_shentsize
    hdr.extend_from_slice(&(secs.len() as u16).to_le_bytes()); // e_shnum
    hdr.extend_from_slice(&(last as u16).to_le_bytes()); // e_shstrndx
    out[..52].copy_from_slice(&hdr);
    out
}

fn write_espflash_stub(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let stub = dir.join("espflash-stub");
    std::fs::write(
        &stub,
        r#"#!/usr/bin/env python3
import hashlib, struct, sys
if len(sys.argv) > 1 and sys.argv[1] == "--version":
    print("espflash 4.7.0-stub")
    sys.exit(0)
chip, size = "", ""
pos = []
i = 2
while i < len(sys.argv):
    a = sys.argv[i]
    if a == "--chip":
        chip = sys.argv[i + 1]; i += 2
    elif a == "--flash-size":
        size = sys.argv[i + 1]; i += 2
    elif a in ("--flash-mode","--flash-freq","--xtal-freq","--min-chip-rev","--bootloader","--partition-table","--partition-table-offset"):
        i += 2
    elif a in ("--merge","--skip-padding","--ignore-app-descriptor","--skip-update-check"):
        i += 1
    else:
        pos.append(a); i += 1
elf_path, out_path = pos[0], pos[1]
elf = open(elf_path, "rb").read()
payload = f"CHIP={chip} SIZE={size} LEN={len(elf)}\n".encode() + elf
hdr = bytearray(24)
hdr[0] = 0xE9
hdr[1] = 1
hdr[2] = 0x02
hdr[3] = 0x20
struct.pack_into("<I", hdr, 4, 0x40800000)
hdr[23] = 1
seg = struct.pack("<II", 0x40800000, len(payload)) + payload
img = bytearray(hdr) + seg
chk = 0xEF
for b in payload:
    chk ^= b
pad = (15 - (len(img) % 16)) % 16
img.extend(b"\x00" * pad)
img.append(chk)
img.extend(hashlib.sha256(img).digest())
open(out_path, "wb").write(img)
"#,
    )
    .expect("write stub");
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    stub
}

fn run_gaia_build(
    root: &Path,
    recipes_dir: &Path,
    stub: &Path,
    store: &Path,
) -> Result<BTreeMap<String, PathBuf>, String> {
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "build",
            "product.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
            "--tool",
            &format!("espflash={}", stub.display()),
        ])
        .current_dir(root)
        .env("GAIA_STORE", store)
        .output()
        .expect("gaia build");
    if !out.status.success() {
        return Err(format!(
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let mut map = BTreeMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut parts = line.split_whitespace();
        if let (Some(port), Some(path)) = (parts.next(), parts.next())
            && port.contains('.')
        {
            map.insert(port.to_string(), PathBuf::from(path));
        }
    }
    Ok(map)
}

fn artifact_from_store_file(store: &Store, kind: &str, path: &Path) -> Artifact {
    Artifact {
        kind: ArtifactKind::parse(kind),
        object: store.put_file(path).expect("put_file").into(),
    }
}

#[test]
fn multi_board_esp_flash_prebuilt_bundles_fleet_and_catches_arch_mismatch() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let stub = write_espflash_stub(root);

    std::fs::create_dir_all(root.join("boards/mcu-rv")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu-rv/board.toml"),
        "version = 1\nname = \"mcu-rv\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n",
    )
    .expect("board rv");

    std::fs::create_dir_all(root.join("boards/mcu-xt")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu-xt/board.toml"),
        "version = 1\nname = \"mcu-xt\"\n[target]\narch = \"xtensa\"\nos = \"none\"\ntriple = \"xtensa-unknown-none-elf\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n",
    )
    .expect("board xt");

    let elf_rv = build_elf32_le(EM_RISCV, 3072, 1024, 256, 2048);
    let elf_xt = build_elf32_le(EM_XTENSA, 5120, 2048, 512, 4096);

    std::fs::create_dir_all(root.join("components/app-rv/elf")).expect("mkdir");
    std::fs::write(root.join("components/app-rv/elf/app"), &elf_rv).expect("elf rv");
    std::fs::write(
        root.join("components/app-rv/component.toml"),
        "version = 1\nname = \"app-rv\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp rv");

    std::fs::create_dir_all(root.join("components/app-xt/elf")).expect("mkdir");
    std::fs::write(root.join("components/app-xt/elf/app"), &elf_xt).expect("elf xt");
    std::fs::write(
        root.join("components/app-xt/component.toml"),
        "version = 1\nname = \"app-xt\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp xt");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "multi-mcu-fleet"

[components]
app_rv = "components/app-rv/component.toml"
app_xt = "components/app-xt/component.toml"

[[images]]
name = "node_rv"
board = "boards/mcu-rv/board.toml"
components = ["app_rv"]
recipe = "esp-flash-prebuilt"

[images.settings]
chip = "esp32c5"
target_triple = "riscv32imac-unknown-none-elf"
flash_size = "4mb"
flash_mode = "dio"
flash_freq = "40mhz"
xtal_freq = "48mhz"
skip_padding = true
max_bytes = 4194304

[[images]]
name = "node_xt"
board = "boards/mcu-xt/board.toml"
components = ["app_xt"]
recipe = "esp-flash-prebuilt"

[images.settings]
chip = "esp32s3"
target_triple = "xtensa-unknown-none-elf"
flash_size = "16mb"
flash_mode = "qio"
flash_freq = "80mhz"
skip_padding = true
max_bytes = 16777216
"#,
    )
    .expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let out_a = run_gaia_build(root, &recipes_dir, &stub, &store_a_path).expect("build a");
    let out_b = run_gaia_build(root, &recipes_dir, &stub, &store_b_path).expect("build b");

    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    let man_rv_a = artifact_from_store_file(&store_a, "manifest", &out_a["node_rv.manifest"]);
    let man_xt_a = artifact_from_store_file(&store_a, "manifest", &out_a["node_xt.manifest"]);
    let man_rv_b = artifact_from_store_file(&store_b, "manifest", &out_b["node_rv.manifest"]);
    let man_xt_b = artifact_from_store_file(&store_b, "manifest", &out_b["node_xt.manifest"]);

    // Wire both built manifests into gaia.report.firmware-bundle (normal + reversed order).
    let (bun_a1, sum_a1) = bundle_manifests(
        &sa,
        "multi-mcu-fleet",
        "node_rv,node_xt",
        &[man_rv_a.clone(), man_xt_a.clone()],
        &Ctx::new(),
    )
    .expect("bundle a1");
    let (bun_a2, sum_a2) = bundle_manifests(
        &sa,
        "multi-mcu-fleet",
        "node_xt,node_rv",
        &[man_xt_a, man_rv_a],
        &Ctx::new(),
    )
    .expect("bundle a2 reversed");
    assert_eq!(bun_a1.object, bun_a2.object);
    assert_eq!(sum_a1.object, sum_a2.object);

    // Fresh store produces byte-identical fleet manifest and Markdown summary.
    let (bun_b, sum_b) = bundle_manifests(
        &sb,
        "multi-mcu-fleet",
        "node_rv node_xt",
        &[man_rv_b, man_xt_b],
        &Ctx::new(),
    )
    .expect("bundle b");
    assert_eq!(bun_a1.object, bun_b.object);
    assert_eq!(sum_a1.object, sum_b.object);

    let bundle: FirmwareBundle = serde_json::from_slice(
        &std::fs::read(bun_a1.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("json");
    assert_eq!(bundle.format, BUNDLE_FORMAT);
    assert_eq!(bundle.version, BUNDLE_VERSION);
    assert_eq!(bundle.product, "multi-mcu-fleet");
    assert_eq!(bundle.totals.image_count, 2);
    // node_rv flash: (1024+3072) + 1024 + 256 = 5376, ram: 256 + 2048 = 2304
    // node_xt flash: (1024+5120) + 2048 + 512 = 8704, ram: 512 + 4096 = 4608
    assert_eq!(bundle.totals.flash_bytes, 5376 + 8704);
    assert_eq!(bundle.totals.ram_bytes, 2304 + 4608);
    assert_eq!(bundle.images[0].name, "node_rv");
    assert_eq!(
        bundle.images[0].target_triple.as_deref(),
        Some("riscv32imac-unknown-none-elf")
    );
    assert_eq!(bundle.images[1].name, "node_xt");
    assert_eq!(
        bundle.images[1].target_triple.as_deref(),
        Some("xtensa-unknown-none-elf")
    );

    let md = std::fs::read_to_string(sum_a1.object.path_in(&store_a).expect("in store"))
        .expect("read md");
    assert!(md.contains("| node_rv | esp32c5 |"), "{md}");
    assert!(md.contains("| node_xt | esp32s3 |"), "{md}");
    assert!(md.contains("| **Total (2)** |"), "{md}");
    assert!(
        !md.contains(&root.display().to_string()),
        "fleet summary must not leak host paths"
    );

    // Feed the Xtensa ELF into the RISC-V image slot: must fail deterministically at build time.
    std::fs::write(root.join("components/app-rv/elf/app"), &elf_xt).expect("swap elf");
    let err = run_gaia_build(root, &recipes_dir, &stub, &root.join("c/store"))
        .expect_err("architecture mismatch must fail gaia build");
    assert!(
        err.contains("target mismatch")
            && err.contains("e_machine=243 (RISC-V)")
            && err.contains("e_machine=94 (Xtensa)"),
        "{err}"
    );
}

#[test]
fn esp_flash_prebuilt_size_diff_gates_pass_and_over_budget_fail() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let stub = write_espflash_stub(root);

    std::fs::create_dir_all(root.join("boards/mcu-rv")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu-rv/board.toml"),
        "version = 1\nname = \"mcu-rv\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n",
    )
    .expect("board");

    let elf_v1 = build_elf32_le(EM_RISCV, 3072, 1024, 256, 2048);
    // v2 grows render_frame by +1024 B and shrinks COLOR_LUT by -256 B => net flash +768 B, ram 0 B.
    let elf_v2 = build_elf32_le(EM_RISCV, 4096, 768, 256, 2048);

    std::fs::create_dir_all(root.join("components/app/elf")).expect("mkdir");
    std::fs::write(root.join("components/app/elf/app"), &elf_v1).expect("elf v1");
    std::fs::write(
        root.join("components/app/component.toml"),
        "version = 1\nname = \"app\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "size-diff-e2e"

[components]
app = "components/app/component.toml"

[[images]]
name = "fw"
board = "boards/mcu-rv/board.toml"
components = ["app"]
recipe = "esp-flash-prebuilt"

[images.settings]
chip = "esp32c5"
target_triple = "riscv32imac-unknown-none-elf"
flash_size = "4mb"
skip_padding = true
"#,
    )
    .expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    let store_path = root.join("store");
    let store = Store::open(&store_path).expect("store");
    let s = store_path.display().to_string();

    let out_v1 = run_gaia_build(root, &recipes_dir, &stub, &store_path).expect("build v1");
    let base_rep = artifact_from_store_file(&store, "report", &out_v1["fw.size_report"]);

    std::fs::write(root.join("components/app/elf/app"), &elf_v2).expect("elf v2");
    let out_v2 = run_gaia_build(root, &recipes_dir, &stub, &store_path).expect("build v2");
    let cur_rep = artifact_from_store_file(&store, "report", &out_v2["fw.size_report"]);

    // Pass path: inclusive exact cap (+768 B flash, 0 B RAM).
    let (diff_art, sum_art) = size_diff(
        &s,
        base_rep.clone(),
        cur_rep.clone(),
        768,
        0,
        10,
        &Ctx::new(),
    )
    .expect("within exact regression cap");
    let diff: ElfDiffReport = serde_json::from_slice(
        &std::fs::read(diff_art.object.path_in(&store).expect("in store")).expect("read"),
    )
    .expect("json");
    assert_eq!(diff.format, DIFF_FORMAT);
    assert_eq!(diff.version, DIFF_VERSION);
    assert_eq!(diff.text.delta, 1024);
    assert_eq!(diff.rodata.delta, -256);
    assert_eq!(diff.flash.delta, 768);
    assert_eq!(diff.ram.delta, 0);
    assert_eq!(diff.top_growing[0].name, "render_frame");
    assert_eq!(diff.top_growing[0].delta, 1024);
    assert_eq!(diff.top_shrinking[0].name, "COLOR_LUT");
    assert_eq!(diff.top_shrinking[0].delta, -256);

    let txt = std::fs::read_to_string(sum_art.object.path_in(&store).expect("in store"))
        .expect("read summary");
    assert!(
        txt.contains("+768") && txt.contains("render_frame"),
        "{txt}"
    );

    // Strict zero-regression passes when baseline == current.
    size_diff(
        &s,
        base_rep.clone(),
        base_rep.clone(),
        0,
        0,
        10,
        &Ctx::new(),
    )
    .expect("identical reports pass strict zero-regression");

    // Over-budget fail path: 512 B flash cap rejects +768 B growth and names top growing symbol.
    let err = size_diff(
        &s,
        base_rep.clone(),
        cur_rep.clone(),
        512,
        0,
        10,
        &Ctx::new(),
    )
    .expect_err("over flash regression cap");
    let msg = err.to_string();
    assert!(
        msg.contains("flash grew by +768 B") && msg.contains("render_frame (+1024 B in .text)"),
        "{msg}"
    );

    // Strict zero-regression (0, 0) also rejects +768 B growth.
    assert!(size_diff(&s, base_rep, cur_rep, 0, 0, 10, &Ctx::new()).is_err());
}

/// Builds an ELF32 LE firmware image containing both `PT_LOAD` program headers
/// (`.text`/`.rodata` in flash, `.data` with flash LMA and SRAM VMA) and full
/// section headers + `SHT_SYMTAB` (including optional extra symbols).
fn build_full_mcu_elf32(
    e_machine: u16,
    flash_base: u32,
    ram_base: u32,
    extra_syms: &[(&str, u32)],
) -> Vec<u8> {
    let text_bytes = vec![0xaa; 64];
    let data_bytes = vec![0x55; 16];
    let bss_size: u32 = 256;

    let mut strtab = vec![0u8];
    let sym_reset = push_strtab(&mut strtab, "Reset_Handler");
    let sym_data = push_strtab(&mut strtab, "STATE");
    let sym_bss = push_strtab(&mut strtab, "HEAP");
    let extra_offs: Vec<(u32, u32)> = extra_syms
        .iter()
        .map(|(name, sz)| (push_strtab(&mut strtab, name), *sz))
        .collect();

    let mut symtab = Vec::new();
    let mut add_sym = |name: u32, info: u8, shndx: u16, val: u32, size: u32| {
        symtab.extend_from_slice(&name.to_le_bytes());
        symtab.extend_from_slice(&val.to_le_bytes());
        symtab.extend_from_slice(&size.to_le_bytes());
        symtab.push(info);
        symtab.push(0);
        symtab.extend_from_slice(&shndx.to_le_bytes());
    };
    add_sym(0, 0, 0, 0, 0);
    add_sym(sym_reset, 2, 1, flash_base, text_bytes.len() as u32);
    add_sym(sym_data, 1, 2, ram_base, data_bytes.len() as u32);
    add_sym(sym_bss, 1, 3, ram_base + 16, bss_size);
    for (name_off, sz) in extra_offs {
        add_sym(name_off, 2, 1, flash_base + 16, sz);
    }

    let mut shstrtab = vec![0u8];
    let s_text = push_strtab(&mut shstrtab, ".text");
    let s_data = push_strtab(&mut shstrtab, ".data");
    let s_bss = push_strtab(&mut shstrtab, ".bss");
    let s_symtab = push_strtab(&mut shstrtab, ".symtab");
    let s_strtab = push_strtab(&mut shstrtab, ".strtab");
    let s_shstrtab = push_strtab(&mut shstrtab, ".shstrtab");

    // Layout: ehdr (52) + 2 phdrs (64) = 116 -> payloads -> shdrs.
    let phoff: u32 = 52;
    let phnum: u16 = 2;
    let mut out = vec![0u8; 52 + 2 * 32];

    let off_text = out.len() as u32;
    out.extend_from_slice(&text_bytes);
    let off_data = out.len() as u32;
    out.extend_from_slice(&data_bytes);
    let off_symtab = out.len() as u32;
    out.extend_from_slice(&symtab);
    let off_strtab = out.len() as u32;
    out.extend_from_slice(&strtab);
    let off_shstrtab = out.len() as u32;
    out.extend_from_slice(&shstrtab);

    let shoff = out.len() as u32;
    let shdrs: [[u32; 8]; 7] = [
        [0, 0, 0, 0, 0, 0, 0, 0],
        [
            s_text,
            1,
            0x6,
            flash_base,
            off_text,
            text_bytes.len() as u32,
            0,
            0,
        ],
        [
            s_data,
            1,
            0x3,
            ram_base,
            off_data,
            data_bytes.len() as u32,
            0,
            0,
        ],
        [s_bss, 8, 0x3, ram_base + 16, 0, bss_size, 0, 0],
        [s_symtab, 2, 0, 0, off_symtab, symtab.len() as u32, 5, 16],
        [s_strtab, 3, 0, 0, off_strtab, strtab.len() as u32, 0, 0],
        [
            s_shstrtab,
            3,
            0,
            0,
            off_shstrtab,
            shstrtab.len() as u32,
            0,
            0,
        ],
    ];
    for [name, kind, flags, addr, off, size, link, entsize] in shdrs {
        out.extend_from_slice(&name.to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&addr.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&link.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(&entsize.to_le_bytes());
    }

    // Write ELF header.
    let mut hdr = Vec::with_capacity(52);
    hdr.extend_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    hdr.extend_from_slice(&2u16.to_le_bytes());
    hdr.extend_from_slice(&e_machine.to_le_bytes());
    hdr.extend_from_slice(&1u32.to_le_bytes());
    hdr.extend_from_slice(&(flash_base | 1).to_le_bytes()); // e_entry
    hdr.extend_from_slice(&phoff.to_le_bytes());
    hdr.extend_from_slice(&shoff.to_le_bytes());
    hdr.extend_from_slice(&0u32.to_le_bytes());
    hdr.extend_from_slice(&52u16.to_le_bytes());
    hdr.extend_from_slice(&32u16.to_le_bytes());
    hdr.extend_from_slice(&phnum.to_le_bytes());
    hdr.extend_from_slice(&40u16.to_le_bytes());
    hdr.extend_from_slice(&(shdrs.len() as u16).to_le_bytes());
    hdr.extend_from_slice(&6u16.to_le_bytes());
    out[..52].copy_from_slice(&hdr);

    // Program header 0: .text at flash_base (64 B).
    // Program header 1: .data at LMA flash_base + 0x50 (leaving a 16-byte pad gap), VMA ram_base.
    let phdrs: [(u32, u32, u32, u32, u32, u32); 2] = [
        (
            off_text,
            flash_base,
            flash_base,
            text_bytes.len() as u32,
            text_bytes.len() as u32,
            5,
        ),
        (
            off_data,
            ram_base,
            flash_base + 0x50,
            data_bytes.len() as u32,
            data_bytes.len() as u32 + bss_size,
            6,
        ),
    ];
    for (idx, (off, vaddr, paddr, filesz, memsz, flags)) in phdrs.into_iter().enumerate() {
        let mut ph = Vec::with_capacity(32);
        ph.extend_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        ph.extend_from_slice(&off.to_le_bytes());
        ph.extend_from_slice(&vaddr.to_le_bytes());
        ph.extend_from_slice(&paddr.to_le_bytes());
        ph.extend_from_slice(&filesz.to_le_bytes());
        ph.extend_from_slice(&memsz.to_le_bytes());
        ph.extend_from_slice(&flags.to_le_bytes());
        ph.extend_from_slice(&4u32.to_le_bytes());
        let at = 52 + idx * 32;
        out[at..at + 32].copy_from_slice(&ph);
    }
    out
}

#[test]
fn mcu_firmware_prebuilt_builds_bin_hex_manifest_with_zero_tools_and_forbid_symbols() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board arm");

    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board rv");

    let elf_arm = build_full_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, &[]);
    let elf_rv = build_full_mcu_elf32(EM_RISCV, 0x2000_0000, 0x3000_0000, &[]);

    std::fs::create_dir_all(root.join("components/fw-arm/elf")).expect("mkdir");
    std::fs::write(root.join("components/fw-arm/elf/app"), &elf_arm).expect("arm elf");
    std::fs::write(
        root.join("components/fw-arm/component.toml"),
        "version = 1\nname = \"fw-arm\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp arm");

    std::fs::create_dir_all(root.join("components/fw-rv/elf")).expect("mkdir");
    std::fs::write(root.join("components/fw-rv/elf/app"), &elf_rv).expect("rv elf");
    std::fs::write(
        root.join("components/fw-rv/component.toml"),
        "version = 1\nname = \"fw-rv\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp rv");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "generic-mcu-fleet"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_rv = "components/fw-rv/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "cortex-m4"
target_triple = "thumbv7em-none-eabihf"
forbid_symbols = "__adddf3,__muldf3,core::fmt::*"
section_caps = ".text=64,.bss=256"
pad_byte = 255
max_bytes = 65536
uf2_family_id = 0x57755A57

[[images]]
name = "riscv_node"
board = "boards/rv-mcu/board.toml"
components = ["fw_rv"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "rv32-generic"
target_triple = "riscv32imac-unknown-none-elf"
forbid_symbols = "__adddf3,__muldf3,core::fmt::*"
pad_byte = 0
max_bytes = 65536
uf2_family_id = 0
"#,
    )
    .expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    // Note: NO --tool flags and EMPTY PATH — proves zero external tools needed!
    let build_no_tools = |store: &Path| -> Result<BTreeMap<String, PathBuf>, String> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .output()
            .expect("gaia build");
        if !out.status.success() {
            return Err(format!(
                "stdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        Ok(map)
    };

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let out_a = build_no_tools(&store_a_path).expect("build a with empty PATH");
    let out_b = build_no_tools(&store_b_path).expect("build b with empty PATH");

    // Verify flat .bin gap padding (0xff for cortex_node, 0x00 for riscv_node) and byte-reproducibility.
    let arm_bin_a = std::fs::read(&out_a["cortex_node.image"]).expect("arm bin a");
    let arm_bin_b = std::fs::read(&out_b["cortex_node.image"]).expect("arm bin b");
    assert_eq!(arm_bin_a, arm_bin_b);
    assert_eq!(arm_bin_a.len(), 0x50 + 16);
    assert!(arm_bin_a[..64].iter().all(|&b| b == 0xaa));
    assert!(arm_bin_a[64..0x50].iter().all(|&b| b == 0xff));
    assert!(arm_bin_a[0x50..].iter().all(|&b| b == 0x55));

    let rv_bin_a = std::fs::read(&out_a["riscv_node.image"]).expect("rv bin a");
    let rv_bin_b = std::fs::read(&out_b["riscv_node.image"]).expect("rv bin b");
    assert_eq!(rv_bin_a, rv_bin_b);
    assert!(rv_bin_a[64..0x50].iter().all(|&b| b == 0x00));

    let arm_hex_a = std::fs::read_to_string(&out_a["cortex_node.hex"]).expect("arm hex a");
    let arm_hex_b = std::fs::read_to_string(&out_b["cortex_node.hex"]).expect("arm hex b");
    assert_eq!(arm_hex_a, arm_hex_b);
    assert!(arm_hex_a.contains(":020000040800F2\n"), "{arm_hex_a}");
    assert!(arm_hex_a.contains(":0400000508000001EE\n"), "{arm_hex_a}");
    assert!(arm_hex_a.ends_with(":00000001FF\n"), "{arm_hex_a}");

    // Verify Microsoft UF2 output (with family_id on cortex_node, disabled on riscv_node) across stores.
    let arm_uf2_a = std::fs::read(&out_a["cortex_node.uf2"]).expect("arm uf2 a");
    let arm_uf2_b = std::fs::read(&out_b["cortex_node.uf2"]).expect("arm uf2 b");
    assert_eq!(arm_uf2_a, arm_uf2_b);
    assert_eq!(arm_uf2_a.len(), 2 * 512);
    let read_u32 = |buf: &[u8], off: usize| -> u32 {
        u32::from_le_bytes(buf[off..off + 4].try_into().expect("u32"))
    };
    assert_eq!(read_u32(&arm_uf2_a, 0), 0x0A32_4655);
    assert_eq!(read_u32(&arm_uf2_a, 4), 0x9E5D_5157);
    assert_eq!(read_u32(&arm_uf2_a, 8), 0x0000_2000); // FLAG_FAMILY_ID_PRESENT
    assert_eq!(read_u32(&arm_uf2_a, 12), 0x0800_0000);
    assert_eq!(read_u32(&arm_uf2_a, 16), 64);
    assert_eq!(read_u32(&arm_uf2_a, 20), 0);
    assert_eq!(read_u32(&arm_uf2_a, 24), 2);
    assert_eq!(read_u32(&arm_uf2_a, 28), 0x5775_5A57);
    assert_eq!(read_u32(&arm_uf2_a, 508), 0x0AB1_6F30);
    assert_eq!(read_u32(&arm_uf2_a, 512 + 12), 0x0800_0050);
    assert_eq!(read_u32(&arm_uf2_a, 512 + 16), 16);
    assert_eq!(read_u32(&arm_uf2_a, 512 + 20), 1);
    assert_eq!(read_u32(&arm_uf2_a, 512 + 24), 2);
    assert!(arm_uf2_a[512 + 32..512 + 48].iter().all(|&b| b == 0x55));

    let rv_uf2_a = std::fs::read(&out_a["riscv_node.uf2"]).expect("rv uf2 a");
    let rv_uf2_b = std::fs::read(&out_b["riscv_node.uf2"]).expect("rv uf2 b");
    assert_eq!(rv_uf2_a, rv_uf2_b);
    assert_eq!(rv_uf2_a.len(), 2 * 512);
    assert_eq!(read_u32(&rv_uf2_a, 8), 0); // family flag cleared when uf2_family_id == 0
    assert_eq!(read_u32(&rv_uf2_a, 28), 0);

    // Verify both .hex and .uf2 artifacts through gaia.check.firmware-image (auto-detected).
    let store_a = Store::open(&store_a_path).expect("store a");
    let sa = store_a_path.display().to_string();
    let hex_art = artifact_from_store_file(&store_a, "hex", &out_a["cortex_node.hex"]);
    let uf2_art = artifact_from_store_file(&store_a, "uf2", &out_a["cortex_node.uf2"]);
    let hex_check = check_firmware_image(&sa, hex_art, "auto", 0, &Ctx::new()).expect("verify hex");
    let hex_rep: ImageVerifyReport = serde_json::from_slice(
        &std::fs::read(hex_check.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("hex verify json");
    assert_eq!(hex_rep.format, IMAGE_VERIFY_FORMAT);
    assert_eq!(hex_rep.version, IMAGE_VERIFY_VERSION);
    assert_eq!(hex_rep.image_format, "hex");
    assert!(hex_rep.verified);

    let uf2_check = check_firmware_image(&sa, uf2_art.clone(), "auto", 0x5775_5A57, &Ctx::new())
        .expect("verify uf2");
    let uf2_rep: ImageVerifyReport = serde_json::from_slice(
        &std::fs::read(uf2_check.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("uf2 verify json");
    assert_eq!(uf2_rep.image_format, "uf2");
    assert_eq!(uf2_rep.uf2_family_id.as_deref(), Some("0x57755a57"));
    assert!(check_firmware_image(&sa, uf2_art, "auto", 0xE48B_FF56, &Ctx::new()).is_err());

    // Verify recipe-emitted image_verify and srec outputs across fresh stores.
    let img_ver_a = std::fs::read(&out_a["cortex_node.image_verify"]).expect("image_verify a");
    let img_ver_b = std::fs::read(&out_b["cortex_node.image_verify"]).expect("image_verify b");
    assert_eq!(img_ver_a, img_ver_b);
    let img_ver: ImageVerifyReport = serde_json::from_slice(&img_ver_a).expect("verify json");
    assert_eq!(img_ver.image_format, "uf2");
    assert!(img_ver.verified);
    assert_eq!(img_ver.uf2_family_id.as_deref(), Some("0x57755a57"));

    let srec_a = std::fs::read_to_string(&out_a["cortex_node.srec"]).expect("srec a");
    let srec_b = std::fs::read_to_string(&out_b["cortex_node.srec"]).expect("srec b");
    assert_eq!(srec_a, srec_b);
    let srec_art = artifact_from_store_file(&store_a, "srec", &out_a["cortex_node.srec"]);
    let srec_check = check_firmware_image(&sa, srec_art, "auto", 0, &Ctx::new()).expect("srec ok");
    let srec_rep: ImageVerifyReport = serde_json::from_slice(
        &std::fs::read(srec_check.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("srec verify json");
    assert_eq!(srec_rep.image_format, "srec");
    assert!(srec_rep.verified);

    // Expected float ABI check enforced via --setting (riscv_node has e_flags=0 => soft; requiring single fails!).
    let ok_float = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "build",
            "product.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
            "--setting",
            "riscv_node.expected_float_abi=soft",
        ])
        .current_dir(root)
        .env("GAIA_STORE", root.join("e/store"))
        .env("PATH", "")
        .output()
        .expect("gaia build float ok");
    assert!(
        ok_float.status.success(),
        "matching expected_float_abi=soft must pass:\n{}",
        String::from_utf8_lossy(&ok_float.stderr)
    );
    let bad_float = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "build",
            "product.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
            "--setting",
            "riscv_node.expected_float_abi=single",
        ])
        .current_dir(root)
        .env("GAIA_STORE", root.join("f/store"))
        .env("PATH", "")
        .output()
        .expect("gaia build float fail");
    assert!(
        !bad_float.status.success(),
        "mismatched expected_float_abi=single must fail"
    );
    let float_stderr = String::from_utf8_lossy(&bad_float.stderr);
    assert!(
        float_stderr.contains("float ABI mismatch: expected `single`, got `soft`"),
        "{float_stderr}"
    );

    // Bundle both chip-agnostic manifests into a fleet bundle.
    let m_arm = artifact_from_store_file(&store_a, "manifest", &out_a["cortex_node.manifest"]);
    let m_rv = artifact_from_store_file(&store_a, "manifest", &out_a["riscv_node.manifest"]);
    let (bun, sum) = bundle_manifests(
        &store_a_path.display().to_string(),
        "generic-mcu-fleet",
        "cortex_node,riscv_node",
        &[m_arm, m_rv],
        &Ctx::new(),
    )
    .expect("bundle");
    let parsed: FirmwareBundle = serde_json::from_slice(
        &std::fs::read(bun.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("json");
    assert_eq!(parsed.totals.image_count, 2);
    assert_eq!(parsed.totals.image_bytes, (0x50 + 16) * 2);

    // Verify the fleet bundle against the actual built packed .bin images via gaia.check.firmware-bundle.
    let img_arm = artifact_from_store_file(&store_a, "bin", &out_a["cortex_node.image"]);
    let img_rv = artifact_from_store_file(&store_a, "bin", &out_a["riscv_node.image"]);
    let verify_art = verify_firmware_bundle(
        &store_a_path.display().to_string(),
        &bun,
        "cortex_node,riscv_node",
        &[img_arm.clone(), img_rv.clone()],
        1024,
        1024,
        &Ctx::new(),
    )
    .expect("gaia.check.firmware-bundle must pass");
    let vrep: BundleVerifyReport = serde_json::from_slice(
        &std::fs::read(verify_art.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("verify json");
    assert_eq!(vrep.format, BUNDLE_VERIFY_FORMAT);
    assert_eq!(vrep.version, BUNDLE_VERIFY_VERSION);
    assert!(vrep.verified);
    assert_eq!(vrep.image_count, 2);
    assert_eq!(vrep.total_image_bytes, (0x50 + 16) * 2);

    // Assemble a deterministic firmware release tree + standalone SHA256SUMS across two fresh stores.
    let (rel_a, sums_a) = build_firmware_release(
        &store_a_path.display().to_string(),
        &bun,
        &sum,
        &verify_art,
        "cortex_node,riscv_node",
        &[img_arm.clone(), img_rv.clone()],
        None,
        &Ctx::new(),
    )
    .expect("gaia.report.firmware-release store a");

    let store_b = Store::open(&store_b_path).expect("store b");
    let sb = store_b_path.display().to_string();
    let m_arm_b = artifact_from_store_file(&store_b, "manifest", &out_b["cortex_node.manifest"]);
    let m_rv_b = artifact_from_store_file(&store_b, "manifest", &out_b["riscv_node.manifest"]);
    let img_arm_b = artifact_from_store_file(&store_b, "bin", &out_b["cortex_node.image"]);
    let img_rv_b = artifact_from_store_file(&store_b, "bin", &out_b["riscv_node.image"]);
    let (bun_b, sum_b) = bundle_manifests(
        &sb,
        "generic-mcu-fleet",
        "riscv_node,cortex_node",
        &[m_rv_b, m_arm_b],
        &Ctx::new(),
    )
    .expect("bundle b");
    let ver_b = verify_firmware_bundle(
        &sb,
        &bun_b,
        "riscv_node,cortex_node",
        &[img_rv_b.clone(), img_arm_b.clone()],
        1024,
        1024,
        &Ctx::new(),
    )
    .expect("verify b");
    let (rel_b, sums_b) = build_firmware_release(
        &sb,
        &bun_b,
        &sum_b,
        &ver_b,
        "riscv_node,cortex_node",
        &[img_rv_b, img_arm_b],
        None,
        &Ctx::new(),
    )
    .expect("gaia.report.firmware-release store b");
    assert_eq!(rel_a.object, rel_b.object);
    assert_eq!(sums_a.object, sums_b.object);

    let rel_root = rel_a.object.path_in(&store_a).expect("release in store");
    let sha_sums = std::fs::read_to_string(rel_root.join("SHA256SUMS")).expect("SHA256SUMS");
    assert!(
        sha_sums.contains("  images/cortex_node.bin\n"),
        "{sha_sums}"
    );
    assert!(sha_sums.contains("  images/riscv_node.bin\n"), "{sha_sums}");
    assert!(sha_sums.contains("  fleet-manifest.json\n"), "{sha_sums}");
    assert!(sha_sums.contains("  bundle-verify.json\n"), "{sha_sums}");

    // Passing swapped images to gaia.check.firmware-bundle must fail deterministically.
    assert!(
        verify_firmware_bundle(
            &store_a_path.display().to_string(),
            &bun,
            "cortex_node,riscv_node",
            &[img_rv, img_arm],
            0,
            0,
            &Ctx::new(),
        )
        .is_err()
    );

    // Tightening a hardware memory-bank cap via --setting fails deterministically naming the section and top symbol.
    let over_bank = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "build",
            "product.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
            "--setting",
            "riscv_node.section_caps=.bss=128",
        ])
        .current_dir(root)
        .env("GAIA_STORE", root.join("d/store"))
        .env("PATH", "")
        .output()
        .expect("gaia build section_caps");
    assert!(!over_bank.status.success(), "tight section_caps must fail");
    let bank_stderr = String::from_utf8_lossy(&over_bank.stderr);
    assert!(
        bank_stderr.contains("section `.bss` is 256 bytes, over cap 128 bytes")
            && bank_stderr.contains("HEAP (256 B in .bss)"),
        "{bank_stderr}"
    );

    // Inject forbidden soft-float + panic-formatting symbols into cortex_node -> must fail build!
    let bloated = build_full_mcu_elf32(
        EM_ARM,
        0x0800_0000,
        0x2000_0000,
        &[("__adddf3", 0), ("core::fmt::write", 1200)],
    );
    std::fs::write(root.join("components/fw-arm/elf/app"), &bloated).expect("write bloated");
    let err = build_no_tools(&root.join("c/store"))
        .expect_err("forbid_symbols must fail build when __adddf3 or core::fmt::* appears");
    assert!(
        err.contains("2 forbidden symbol(s)")
            && err.contains("__adddf3")
            && err.contains("core::fmt::write"),
        "{err}"
    );
}

fn build_sized_mcu_elf32(
    e_machine: u16,
    flash_base: u32,
    ram_base: u32,
    text_len: usize,
    data_len: usize,
    bss_size: u32,
) -> Vec<u8> {
    let text_bytes = vec![0xaa; text_len];
    let data_bytes = vec![0x55; data_len];

    let mut strtab = vec![0u8];
    let sym_reset = push_strtab(&mut strtab, "Reset_Handler");
    let sym_data = push_strtab(&mut strtab, "STATE");
    let sym_bss = push_strtab(&mut strtab, "HEAP");

    let mut symtab = Vec::new();
    let mut add_sym = |name: u32, info: u8, shndx: u16, val: u32, size: u32| {
        symtab.extend_from_slice(&name.to_le_bytes());
        symtab.extend_from_slice(&val.to_le_bytes());
        symtab.extend_from_slice(&size.to_le_bytes());
        symtab.push(info);
        symtab.push(0);
        symtab.extend_from_slice(&shndx.to_le_bytes());
    };
    add_sym(0, 0, 0, 0, 0);
    add_sym(sym_reset, 2, 1, flash_base, text_len as u32);
    add_sym(sym_data, 1, 2, ram_base, data_len as u32);
    add_sym(sym_bss, 1, 3, ram_base + data_len as u32, bss_size);

    let mut shstrtab = vec![0u8];
    let s_text = push_strtab(&mut shstrtab, ".text");
    let s_data = push_strtab(&mut shstrtab, ".data");
    let s_bss = push_strtab(&mut shstrtab, ".bss");
    let s_symtab = push_strtab(&mut shstrtab, ".symtab");
    let s_strtab = push_strtab(&mut shstrtab, ".strtab");
    let s_shstrtab = push_strtab(&mut shstrtab, ".shstrtab");

    let phoff: u32 = 52;
    let phnum: u16 = 2;
    let mut out = vec![0u8; 52 + 2 * 32];

    let off_text = out.len() as u32;
    out.extend_from_slice(&text_bytes);
    let off_data = out.len() as u32;
    out.extend_from_slice(&data_bytes);
    let off_symtab = out.len() as u32;
    out.extend_from_slice(&symtab);
    let off_strtab = out.len() as u32;
    out.extend_from_slice(&strtab);
    let off_shstrtab = out.len() as u32;
    out.extend_from_slice(&shstrtab);

    let shoff = out.len() as u32;
    let shdrs: [[u32; 8]; 7] = [
        [0, 0, 0, 0, 0, 0, 0, 0],
        [s_text, 1, 0x6, flash_base, off_text, text_len as u32, 0, 0],
        [s_data, 1, 0x3, ram_base, off_data, data_len as u32, 0, 0],
        [s_bss, 8, 0x3, ram_base + data_len as u32, 0, bss_size, 0, 0],
        [s_symtab, 2, 0, 0, off_symtab, symtab.len() as u32, 5, 16],
        [s_strtab, 3, 0, 0, off_strtab, strtab.len() as u32, 0, 0],
        [
            s_shstrtab,
            3,
            0,
            0,
            off_shstrtab,
            shstrtab.len() as u32,
            0,
            0,
        ],
    ];
    for [name, kind, flags, addr, off, size, link, entsize] in shdrs {
        out.extend_from_slice(&name.to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&addr.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&link.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(&entsize.to_le_bytes());
    }

    let mut hdr = Vec::with_capacity(52);
    hdr.extend_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    hdr.extend_from_slice(&2u16.to_le_bytes());
    hdr.extend_from_slice(&e_machine.to_le_bytes());
    hdr.extend_from_slice(&1u32.to_le_bytes());
    hdr.extend_from_slice(&(flash_base | 1).to_le_bytes());
    hdr.extend_from_slice(&phoff.to_le_bytes());
    hdr.extend_from_slice(&shoff.to_le_bytes());
    hdr.extend_from_slice(&0u32.to_le_bytes());
    hdr.extend_from_slice(&52u16.to_le_bytes());
    hdr.extend_from_slice(&32u16.to_le_bytes());
    hdr.extend_from_slice(&phnum.to_le_bytes());
    hdr.extend_from_slice(&40u16.to_le_bytes());
    hdr.extend_from_slice(&(shdrs.len() as u16).to_le_bytes());
    hdr.extend_from_slice(&6u16.to_le_bytes());
    out[..52].copy_from_slice(&hdr);

    let phdrs: [(u32, u32, u32, u32, u32, u32); 2] = [
        (
            off_text,
            flash_base,
            flash_base,
            text_len as u32,
            text_len as u32,
            5,
        ),
        (
            off_data,
            ram_base,
            flash_base + text_len as u32,
            data_len as u32,
            data_len as u32 + bss_size,
            6,
        ),
    ];
    for (idx, (off, vaddr, paddr, filesz, memsz, flags)) in phdrs.into_iter().enumerate() {
        let mut ph = Vec::with_capacity(32);
        ph.extend_from_slice(&1u32.to_le_bytes());
        ph.extend_from_slice(&off.to_le_bytes());
        ph.extend_from_slice(&vaddr.to_le_bytes());
        ph.extend_from_slice(&paddr.to_le_bytes());
        ph.extend_from_slice(&filesz.to_le_bytes());
        ph.extend_from_slice(&memsz.to_le_bytes());
        ph.extend_from_slice(&flags.to_le_bytes());
        ph.extend_from_slice(&4u32.to_le_bytes());
        let at = 52 + idx * 32;
        out[at..at + 32].copy_from_slice(&ph);
    }
    out
}

fn in_signing_child(test: &str, key_text: &str) -> bool {
    if std::env::var("GAIA_FLEET_SIGN_CHILD").is_ok() {
        return false;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let key_path = dir.path().join("fleet.key");
    std::fs::write(&key_path, key_text).expect("write key");
    let status = Command::new(std::env::current_exe().expect("exe"))
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env("GAIA_FLEET_SIGN_CHILD", "1")
        .env("GAIA_TEST_FLEET_SIGNING_KEY", &key_path)
        .status()
        .expect("spawn child");
    assert!(status.success(), "{test} failed in child");
    true
}

fn public_key_text(secret: &SecretKey) -> String {
    format!(
        "untrusted comment: minisign public key {}\n{}\n",
        secret.public().id_hex(),
        secret.public().to_line()
    )
}

#[test]
fn firmware_release_signs_and_verifies_sha256sums_and_fleet_diff_gates() {
    let secret = SecretKey::from_seed(&[11; 32], [1, 2, 3, 4, 5, 6, 7, 8]);
    let other_secret = SecretKey::from_seed(&[22; 32], [8, 7, 6, 5, 4, 3, 2, 1]);
    if in_signing_child(
        "firmware_fleet::firmware_release_signs_and_verifies_sha256sums_and_fleet_diff_gates",
        &secret.to_file(),
    ) {
        return;
    }

    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board arm");
    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board rv");

    // v1: cortex_node (text=128, data=32, bss=256 => flash=160, ram=288)
    //     riscv_node  (text=192, data=16, bss=128 => flash=208, ram=144)
    //     v1 totals: flash=368, ram=432
    std::fs::create_dir_all(root.join("components/fw-arm/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 128, 32, 256),
    )
    .expect("arm v1");
    std::fs::write(
        root.join("components/fw-arm/component.toml"),
        "version = 1\nname = \"fw-arm\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp arm");

    std::fs::create_dir_all(root.join("components/fw-rv/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-rv/elf/app"),
        build_sized_mcu_elf32(EM_RISCV, 0x2000_0000, 0x3000_0000, 192, 16, 128),
    )
    .expect("rv v1");
    std::fs::write(
        root.join("components/fw-rv/component.toml"),
        "version = 1\nname = \"fw-rv\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp rv");

    std::fs::create_dir_all(root.join("components/fw-extra/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-extra/elf/app"),
        build_sized_mcu_elf32(EM_RISCV, 0x2000_0000, 0x3000_0000, 512, 64, 512),
    )
    .expect("extra v2");
    std::fs::write(
        root.join("components/fw-extra/component.toml"),
        "version = 1\nname = \"fw-extra\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp extra");

    std::fs::write(
        root.join("product-v1.toml"),
        r#"version = 1
name = "signed-fleet"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_rv = "components/fw-rv/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "cortex-m4"
target_triple = "thumbv7em-none-eabihf"

[[images]]
name = "riscv_node"
board = "boards/rv-mcu/board.toml"
components = ["fw_rv"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "rv32-generic"
target_triple = "riscv32imac-unknown-none-elf"
"#,
    )
    .expect("product v1");

    std::fs::write(
        root.join("product-v2.toml"),
        r#"version = 1
name = "signed-fleet"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_extra = "components/fw-extra/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "cortex-m4"
target_triple = "thumbv7em-none-eabihf"

[[images]]
name = "extra_node"
board = "boards/rv-mcu/board.toml"
components = ["fw_extra"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "rv32-plus"
target_triple = "riscv32imac-unknown-none-elf"
"#,
    )
    .expect("product v2");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    let build_product = |product_file: &str, store: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                product_file,
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .output()
            .expect("gaia build");
        assert!(
            out.status.success(),
            "build {product_file} failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let v1_a = build_product("product-v1.toml", &store_a_path);
    let v1_b = build_product("product-v1.toml", &store_b_path);
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    let assemble_v1 = |store: &Store, sp: &str, out: &BTreeMap<String, PathBuf>| {
        let m_arm = artifact_from_store_file(store, "manifest", &out["cortex_node.manifest"]);
        let m_rv = artifact_from_store_file(store, "manifest", &out["riscv_node.manifest"]);
        let img_arm = artifact_from_store_file(store, "bin", &out["cortex_node.image"]);
        let img_rv = artifact_from_store_file(store, "bin", &out["riscv_node.image"]);
        let (bun, sum) = bundle_manifests(
            sp,
            "signed-fleet",
            "cortex_node,riscv_node",
            &[m_arm, m_rv],
            &Ctx::new(),
        )
        .expect("bundle v1");
        let ver = verify_firmware_bundle(
            sp,
            &bun,
            "cortex_node,riscv_node",
            &[img_arm.clone(), img_rv.clone()],
            0,
            0,
            &Ctx::new(),
        )
        .expect("verify v1");
        let (rel, sums) = build_firmware_release(
            sp,
            &bun,
            &sum,
            &ver,
            "cortex_node,riscv_node",
            &[img_arm, img_rv],
            None,
            &Ctx::new(),
        )
        .expect("release v1");
        (bun, rel, sums)
    };

    let (bun_v1_a, rel_a, sums_a) = assemble_v1(&store_a, &sa, &v1_a);
    let (bun_v1_b, rel_b, sums_b) = assemble_v1(&store_b, &sb, &v1_b);
    assert_eq!(rel_a.object, rel_b.object);
    assert_eq!(sums_a.object, sums_b.object);

    // Sign SHA256SUMS directly via gaia.sign across two fresh stores -> deterministic .minisig!
    let pub_text = public_key_text(&secret);
    let other_pub = public_key_text(&other_secret);
    let sig_sums_a = sign(
        &sa,
        sums_a.clone(),
        &pub_text,
        "GAIA_TEST_FLEET_SIGNING_KEY",
        &Ctx::new(),
    )
    .expect("sign sha256sums store a");
    let sig_sums_b = sign(
        &sb,
        sums_b,
        &pub_text,
        "GAIA_TEST_FLEET_SIGNING_KEY",
        &Ctx::new(),
    )
    .expect("sign sha256sums store b");
    assert_eq!(
        sig_sums_a.object, sig_sums_b.object,
        "SHA256SUMS signature must be byte-identical across fresh stores"
    );

    let sig_text =
        std::fs::read_to_string(sig_sums_a.object.path_in(&store_a).expect("sig in store"))
            .expect("read sig");
    assert!(
        sig_text.contains("trusted comment: checksums sha256:"),
        "{sig_text}"
    );

    // gaia.verify succeeds with the trusted key, fails with an untrusted key, and fails on 1-byte tamper.
    let verified_sums = verify(
        &sa,
        sums_a.clone(),
        sig_sums_a.clone(),
        vec![other_pub.clone(), pub_text.clone()],
        &Ctx::new(),
    )
    .expect("verify SHA256SUMS with trusted key");
    assert_eq!(verified_sums.object, sums_a.object);

    assert!(
        verify(
            &sa,
            sums_a.clone(),
            sig_sums_a.clone(),
            vec![other_pub],
            &Ctx::new(),
        )
        .is_err(),
        "untrusted key must fail gaia.verify"
    );

    let mut tampered =
        std::fs::read(sums_a.object.path_in(&store_a).expect("sums in store")).expect("read");
    tampered[0] ^= 1;
    let tampered_path = root.join("tampered.sums");
    std::fs::write(&tampered_path, &tampered).expect("write tampered");
    let tampered_art = artifact_from_store_file(&store_a, "checksums", &tampered_path);
    assert!(
        verify(
            &sa,
            tampered_art,
            sig_sums_a,
            vec![pub_text.clone()],
            &Ctx::new(),
        )
        .is_err(),
        "1-byte tampered SHA256SUMS must fail gaia.verify"
    );

    // fleet-manifest.json also signs & verifies cleanly with gaia.sign / gaia.verify.
    let sig_manifest = sign(
        &sa,
        bun_v1_a.clone(),
        &pub_text,
        "GAIA_TEST_FLEET_SIGNING_KEY",
        &Ctx::new(),
    )
    .expect("sign fleet-manifest.json");
    verify(
        &sa,
        bun_v1_a.clone(),
        sig_manifest,
        vec![pub_text],
        &Ctx::new(),
    )
    .expect("verify fleet-manifest.json");

    // Now build v2: cortex_node grows (+256 B text => +256 B flash, +128 B bss => +128 B RAM),
    // riscv_node is removed (-208 B flash, -144 B RAM),
    // extra_node is added (+576 B flash, +576 B RAM).
    // Net totals: flash 368 -> 416 + 576 = 992 (+624 B), ram 432 -> 416 + 576 = 992 (+560 B).
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 384, 32, 384),
    )
    .expect("arm v2");
    let v2_a = build_product("product-v2.toml", &store_a_path);
    let v2_b = build_product("product-v2.toml", &store_b_path);

    let bundle_v2 = |store: &Store, sp: &str, out: &BTreeMap<String, PathBuf>| {
        let m_arm = artifact_from_store_file(store, "manifest", &out["cortex_node.manifest"]);
        let m_extra = artifact_from_store_file(store, "manifest", &out["extra_node.manifest"]);
        bundle_manifests(
            sp,
            "signed-fleet",
            "cortex_node,extra_node",
            &[m_arm, m_extra],
            &Ctx::new(),
        )
        .expect("bundle v2")
        .0
    };
    let bun_v2_a = bundle_v2(&store_a, &sa, &v2_a);
    let bun_v2_b = bundle_v2(&store_b, &sb, &v2_b);

    // Pass path: exact inclusive caps (+624 total flash, +560 total RAM, +256 per-image flash)
    // and cross-store reproducibility.
    let (diff_a, md_a) = size_fleet_diff(
        &sa,
        bun_v1_a.clone(),
        bun_v2_a.clone(),
        624,
        560,
        256,
        &Ctx::new(),
    )
    .expect("exact inclusive fleet-diff caps must pass");
    let (diff_b, md_b) = size_fleet_diff(&sb, bun_v1_b, bun_v2_b, 624, 560, 256, &Ctx::new())
        .expect("store b fleet-diff");
    assert_eq!(diff_a.object, diff_b.object);
    assert_eq!(md_a.object, md_b.object);

    let diff: FleetSizeDiff = serde_json::from_slice(
        &std::fs::read(diff_a.object.path_in(&store_a).expect("diff in store")).expect("read"),
    )
    .expect("fleet diff json");
    assert_eq!(diff.format, FLEET_DIFF_FORMAT);
    assert_eq!(diff.version, FLEET_DIFF_VERSION);
    assert_eq!(diff.added, vec!["extra_node"]);
    assert_eq!(diff.removed, vec!["riscv_node"]);
    assert_eq!(diff.changed, vec!["cortex_node"]);
    assert!(diff.unchanged.is_empty());
    assert_eq!(diff.total_flash.baseline, 368);
    assert_eq!(diff.total_flash.current, 992);
    assert_eq!(diff.total_flash.delta, 624);
    assert_eq!(diff.total_ram.baseline, 432);
    assert_eq!(diff.total_ram.current, 992);
    assert_eq!(diff.total_ram.delta, 560);
    assert_eq!(diff.images[0].name, "cortex_node");
    assert_eq!(diff.images[0].status, BoardChangeKind::Changed);
    assert_eq!(diff.images[0].flash.delta, 256);
    assert_eq!(diff.images[0].ram.delta, 128);

    let md = std::fs::read_to_string(md_a.object.path_in(&store_a).expect("md in store"))
        .expect("read md");
    assert!(
        md.contains("# Firmware Fleet Size Diff: signed-fleet"),
        "{md}"
    );
    assert!(
        md.contains("| cortex_node | changed | 416 | +256 | 416 | +128 |"),
        "{md}"
    );
    assert!(md.contains("| extra_node | added | 576 | +576 |"), "{md}");
    assert!(md.contains("| riscv_node | removed | 0 | -208 |"), "{md}");
    assert!(
        md.contains("| **Total** | - | **992** | **+624** | **992** | **+560** |"),
        "{md}"
    );
    assert!(
        !md.contains(&root.display().to_string()),
        "fleet diff markdown must not leak host paths"
    );

    // Over-budget fail paths: total flash, total RAM, and per-image flash caps all fire cleanly.
    let err = size_fleet_diff(
        &sa,
        bun_v1_a.clone(),
        bun_v2_a.clone(),
        512,
        500,
        128,
        &Ctx::new(),
    )
    .expect_err("over all fleet-diff caps must fail");
    let msg = err.to_string();
    assert!(msg.contains("fleet total flash grew by +624 B"), "{msg}");
    assert!(msg.contains("fleet total ram grew by +560 B"), "{msg}");
    assert!(
        msg.contains("image `cortex_node` flash grew by +256 B"),
        "{msg}"
    );

    // Strict zero-growth on per-image flash catches cortex_node even with fleet total caps disabled.
    let zero_err = size_fleet_diff(&sa, bun_v1_a, bun_v2_a, -1, -1, 0, &Ctx::new())
        .expect_err("strict zero per-image flash growth must fail");
    assert!(
        zero_err
            .to_string()
            .contains("image `cortex_node` flash grew by +256 B"),
        "{zero_err}"
    );
}

#[test]
fn firmware_fleet_recipe_plans_builds_reproduces_and_gates_budgets() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board arm");
    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board rv");

    std::fs::create_dir_all(root.join("components/fw-arm/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 128, 32, 256),
    )
    .expect("arm elf");
    std::fs::write(
        root.join("components/fw-arm/component.toml"),
        "version = 1\nname = \"fw-arm\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp arm");

    std::fs::create_dir_all(root.join("components/fw-rv/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-rv/elf/app"),
        build_sized_mcu_elf32(EM_RISCV, 0x2000_0000, 0x3000_0000, 192, 16, 128),
    )
    .expect("rv elf");
    std::fs::write(
        root.join("components/fw-rv/component.toml"),
        "version = 1\nname = \"fw-rv\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp rv");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "fleet-recipe-e2e"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_rv = "components/fw-rv/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "cortex-m4"
target_triple = "thumbv7em-none-eabihf"

[[images]]
name = "riscv_node"
board = "boards/rv-mcu/board.toml"
components = ["fw_rv"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "rv32-generic"
target_triple = "riscv32imac-unknown-none-elf"

[[images]]
name = "fleet"
board = "boards/arm-mcu/board.toml"
recipe = "firmware-fleet"

[images.settings]
max_total_flash_bytes = 1024
max_total_ram_bytes = 1024
"#,
    )
    .expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    // 1) `gaia plan` wires fan-in edges from prior images into fleet::bundle/verify/release.
    let plan = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "plan",
            "product.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
        ])
        .current_dir(root)
        .env("GAIA_STORE", root.join("plan-store"))
        .env("PATH", "")
        .output()
        .expect("gaia plan");
    assert!(
        plan.status.success(),
        "gaia plan failed:\n{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let plan_stdout = String::from_utf8_lossy(&plan.stdout);
    assert!(plan_stdout.contains("fleet::bundle"), "{plan_stdout}");
    assert!(plan_stdout.contains("fleet::verify"), "{plan_stdout}");
    assert!(plan_stdout.contains("fleet::release"), "{plan_stdout}");
    assert!(
        plan_stdout.contains("cortex_node::manifest.manifest -> fleet::bundle.manifests0"),
        "{plan_stdout}"
    );
    assert!(
        plan_stdout.contains("riscv_node::manifest.manifest -> fleet::bundle.manifests1"),
        "{plan_stdout}"
    );
    assert!(!root.join("plan-store").exists(), "plan touched store");

    // 2) `gaia build` with empty PATH builds the entire multi-board fleet + release tree reproducibly.
    let run_build = |store: &Path, extra: &[&str]| -> Result<BTreeMap<String, PathBuf>, String> {
        let mut args = vec![
            "build".to_string(),
            "product.toml".to_string(),
            "--recipes".to_string(),
            recipes_dir.display().to_string(),
        ];
        args.extend(extra.iter().map(|s| (*s).to_string()));
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args(&args)
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .output()
            .expect("gaia build");
        if !out.status.success() {
            return Err(format!(
                "stdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        Ok(map)
    };

    let out_a = run_build(&root.join("a/store"), &[]).expect("build a");
    let out_b = run_build(&root.join("b/store"), &[]).expect("build b");

    let bundle_a = std::fs::read(&out_a["fleet.bundle"]).expect("bundle a");
    let bundle_b = std::fs::read(&out_b["fleet.bundle"]).expect("bundle b");
    assert_eq!(bundle_a, bundle_b);
    let parsed: FirmwareBundle = serde_json::from_slice(&bundle_a).expect("bundle json");
    assert_eq!(parsed.format, BUNDLE_FORMAT);
    assert_eq!(parsed.version, BUNDLE_VERSION);
    assert_eq!(parsed.product, "fleet-recipe-e2e");
    assert_eq!(parsed.totals.image_count, 2);
    assert_eq!(parsed.totals.flash_bytes, 160 + 208);
    assert_eq!(parsed.totals.ram_bytes, 288 + 144);

    let sum_a = std::fs::read_to_string(&out_a["fleet.summary"]).expect("summary a");
    let sum_b = std::fs::read_to_string(&out_b["fleet.summary"]).expect("summary b");
    assert_eq!(sum_a, sum_b);
    assert!(sum_a.contains("# Firmware Fleet Manifest: fleet-recipe-e2e"));
    assert!(!sum_a.contains(&root.display().to_string()));

    let ver_a: BundleVerifyReport =
        serde_json::from_slice(&std::fs::read(&out_a["fleet.verify"]).expect("verify a"))
            .expect("verify json");
    assert!(ver_a.verified);
    assert_eq!(ver_a.image_count, 2);

    let sums_a = std::fs::read_to_string(&out_a["fleet.sha256sums"]).expect("sums a");
    let sums_b = std::fs::read_to_string(&out_b["fleet.sha256sums"]).expect("sums b");
    assert_eq!(sums_a, sums_b);
    let rel_sums = std::fs::read_to_string(out_a["fleet.release"].join("SHA256SUMS"))
        .expect("release/SHA256SUMS");
    assert_eq!(sums_a, rel_sums);
    assert!(
        out_a["fleet.release"]
            .join("images/cortex_node.bin")
            .is_file()
    );
    assert!(
        out_a["fleet.release"]
            .join("images/riscv_node.bin")
            .is_file()
    );

    // 3) Tightening fleet flash budget fails cleanly at build time.
    let tight_product = std::fs::read_to_string(root.join("product.toml"))
        .expect("read product")
        .replace(
            "max_total_flash_bytes = 1024",
            "max_total_flash_bytes = 200",
        );
    std::fs::write(root.join("product.toml"), tight_product).expect("write tight product");
    let err = run_build(&root.join("c/store"), &[]).expect_err("over fleet flash cap must fail");
    assert!(
        err.contains("fleet total flash is 368 bytes, over max_total_flash_bytes (200)"),
        "{err}"
    );

    // 4) A product with only `firmware-fleet` (no prior firmware images) fails cleanly at plan time.
    std::fs::write(
        root.join("empty-fleet.toml"),
        "version = 1\nname = \"empty-fleet\"\n[[images]]\nname = \"fleet\"\nboard = \"boards/arm-mcu/board.toml\"\nrecipe = \"firmware-fleet\"\n",
    )
    .expect("empty fleet");
    let bad_plan = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "plan",
            "empty-fleet.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
        ])
        .current_dir(root)
        .env("GAIA_STORE", root.join("d/store"))
        .env("PATH", "")
        .output()
        .expect("plan empty fleet");
    assert!(!bad_plan.status.success(), "empty fleet must fail plan");
    let bad_stderr = String::from_utf8_lossy(&bad_plan.stderr);
    assert!(
        bad_stderr.contains("aggregates outputs")
            && bad_stderr.contains("none of the 0 prior image(s)"),
        "{bad_stderr}"
    );
}

#[test]
fn cargo_sbom_parses_real_workspace_cargo_lock_deterministically() {
    let lock_src = repo().join("Cargo.lock");
    let work = tempfile::tempdir().expect("tempdir");
    let src_dir = work.path().join("workspace");
    std::fs::create_dir_all(&src_dir).expect("mkdir");
    gaia_store::copy_file(&lock_src, src_dir.join("Cargo.lock")).expect("copy Cargo.lock");

    let store_a_path = work.path().join("a/store");
    let store_b_path = work.path().join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    let tree_a = Tree {
        object: store_a.put_tree(&src_dir).expect("put tree a").into(),
        entries: Vec::new(),
    };
    let tree_b = Tree {
        object: store_b.put_tree(&src_dir).expect("put tree b").into(),
        entries: Vec::new(),
    };

    let (sbom_a, md_a) = report_cargo_sbom(&sa, tree_a, "", &Ctx::new()).expect("sbom a");
    let (sbom_b, md_b) = report_cargo_sbom(&sb, tree_b, "Cargo.lock", &Ctx::new()).expect("sbom b");
    assert_eq!(
        sbom_a.object, sbom_b.object,
        "sbom.json must be byte-identical across fresh stores"
    );
    assert_eq!(
        md_a.object, md_b.object,
        "sbom.md must be byte-identical across fresh stores"
    );

    let json_bytes =
        std::fs::read(sbom_a.object.path_in(&store_a).expect("sbom in store")).expect("read sbom");
    let sbom: CargoSbom = serde_json::from_slice(&json_bytes).expect("parse sbom json");
    assert_eq!(sbom.format, SBOM_FORMAT);
    assert_eq!(sbom.version, SBOM_VERSION);
    assert_eq!(sbom.lockfile, "Cargo.lock");
    std::assert_matches!(sbom.lockfile_version, 3 | 4);
    assert_eq!(
        sbom.counts.total,
        sbom.counts.registry + sbom.counts.git + sbom.counts.workspace_path
    );
    assert!(sbom.counts.registry > 50, "expected crates.io packages");
    assert!(sbom.counts.git > 0, "expected git packages (daedalus)");
    assert!(
        sbom.counts.workspace_path > 10,
        "expected workspace path packages (gaia-*)"
    );
    assert!(
        sbom.packages
            .iter()
            .any(|p| p.name == "daedalus" && p.source_kind == PackageSourceKind::Git),
        "expected daedalus git package"
    );
    assert!(
        sbom.packages
            .iter()
            .any(|p| p.name == "gaia-report" && p.source_kind == PackageSourceKind::WorkspacePath),
        "expected gaia-report workspace-path package"
    );
    for pair in sbom.packages.windows(2) {
        assert!(
            (&pair[0].name, &pair[0].version) <= (&pair[1].name, &pair[1].version),
            "unsorted SBOM packages: {:?} > {:?}",
            pair[0].name,
            pair[1].name
        );
    }

    let md = std::fs::read_to_string(md_a.object.path_in(&store_a).expect("md in store"))
        .expect("read md");
    assert!(md.contains("# Cargo SBOM: `Cargo.lock`"), "{md}");
    assert!(md.contains("| gaia-report |"), "{md}");
    assert!(
        !md.contains(&work.path().display().to_string()),
        "no host paths in sbom.md"
    );
    assert!(
        !String::from_utf8_lossy(&json_bytes).contains(&work.path().display().to_string()),
        "no host paths in sbom.json"
    );
}

#[test]
fn firmware_fleet_signed_recipe_signs_verifies_and_refuses_untrusted_key() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let secret = SecretKey::from_seed(&[33; 32], [9, 8, 7, 6, 5, 4, 3, 2]);
    let other_secret = SecretKey::from_seed(&[44; 32], [2, 3, 4, 5, 6, 7, 8, 9]);
    let key_path = root.join("release.key");
    std::fs::write(&key_path, secret.to_file().as_str()).expect("write secret key");
    let pub_line = secret.public().to_line();
    let other_pub_line = other_secret.public().to_line();

    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board arm");
    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board rv");

    std::fs::create_dir_all(root.join("components/fw-arm/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 128, 32, 256),
    )
    .expect("arm elf");
    std::fs::write(
        root.join("components/fw-arm/component.toml"),
        "version = 1\nname = \"fw-arm\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp arm");

    std::fs::create_dir_all(root.join("components/fw-rv/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-rv/elf/app"),
        build_sized_mcu_elf32(EM_RISCV, 0x2000_0000, 0x3000_0000, 192, 16, 128),
    )
    .expect("rv elf");
    std::fs::write(
        root.join("components/fw-rv/component.toml"),
        "version = 1\nname = \"fw-rv\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp rv");

    let write_product = |trusted_key: &str| {
        std::fs::write(
            root.join("product.toml"),
            format!(
                r#"version = 1
name = "signed-fleet-recipe"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_rv = "components/fw-rv/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "cortex-m4"
target_triple = "thumbv7em-none-eabihf"

[[images]]
name = "riscv_node"
board = "boards/rv-mcu/board.toml"
components = ["fw_rv"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "rv32-generic"
target_triple = "riscv32imac-unknown-none-elf"

[[images]]
name = "fleet"
board = "boards/arm-mcu/board.toml"
recipe = "firmware-fleet-signed"

[images.settings]
max_total_flash_bytes = 1024
max_total_ram_bytes = 1024
public_key = "{pub_line}"
key_env = "GAIA_TEST_FLEET_RECIPE_KEY"
trusted = "{trusted_key}"
"#
            ),
        )
        .expect("product");
    };
    write_product(&format!("{other_pub_line},{pub_line}"));
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    // 1) `gaia plan` includes sign + verify stages for both bundle and sha256sums.
    let plan = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "plan",
            "product.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
        ])
        .current_dir(root)
        .env("GAIA_STORE", root.join("plan-store"))
        .env("PATH", "")
        .output()
        .expect("gaia plan");
    assert!(
        plan.status.success(),
        "gaia plan failed:\n{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let plan_stdout = String::from_utf8_lossy(&plan.stdout);
    for stage in [
        "fleet::sign_bundle",
        "fleet::verify_bundle",
        "fleet::sign_sums",
        "fleet::verify_sums",
    ] {
        assert!(
            plan_stdout.contains(stage),
            "missing {stage}:\n{plan_stdout}"
        );
    }

    // 2) `gaia build` across two fresh stores produces byte-identical signed artifacts & signatures.
    let run_build = |store: &Path, with_key: bool| -> Result<BTreeMap<String, PathBuf>, String> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_gaia"));
        cmd.args([
            "build",
            "product.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
        ])
        .current_dir(root)
        .env("GAIA_STORE", store)
        .env("PATH", "")
        .env_remove("GAIA_TEST_FLEET_RECIPE_KEY");
        if with_key {
            cmd.env("GAIA_TEST_FLEET_RECIPE_KEY", &key_path);
        }
        let out = cmd.output().expect("gaia build");
        if !out.status.success() {
            return Err(format!(
                "stdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        Ok(map)
    };

    let out_a = run_build(&root.join("a/store"), true).expect("signed build a");
    let out_b = run_build(&root.join("b/store"), true).expect("signed build b");

    let bundle_bytes = std::fs::read(&out_a["fleet.bundle"]).expect("bundle");
    let bundle_sig_a =
        std::fs::read_to_string(&out_a["fleet.bundle_signature"]).expect("bundle sig a");
    let bundle_sig_b =
        std::fs::read_to_string(&out_b["fleet.bundle_signature"]).expect("bundle sig b");
    assert_eq!(bundle_sig_a, bundle_sig_b);

    let sums_bytes = std::fs::read(&out_a["fleet.sha256sums"]).expect("sums");
    let sums_sig_a =
        std::fs::read_to_string(&out_a["fleet.sha256sums_signature"]).expect("sums sig a");
    let sums_sig_b =
        std::fs::read_to_string(&out_b["fleet.sha256sums_signature"]).expect("sums sig b");
    assert_eq!(sums_sig_a, sums_sig_b);

    let pk = PublicKey::parse(&pub_line).expect("parse pubkey");
    let (_, bundle_comment) =
        minisign_verify(&bundle_bytes, &bundle_sig_a, std::slice::from_ref(&pk))
            .expect("verify bundle sig");
    assert!(
        bundle_comment.starts_with("manifest sha256:"),
        "{bundle_comment}"
    );
    let (_, sums_comment) = minisign_verify(&sums_bytes, &sums_sig_a, std::slice::from_ref(&pk))
        .expect("verify sums sig");
    assert!(
        sums_comment.starts_with("checksums sha256:"),
        "{sums_comment}"
    );

    // 3) Missing secret key env var fails cleanly at gaia.sign.
    let no_key = run_build(&root.join("c/store"), false).expect_err("missing key must fail");
    assert!(
        no_key.contains("GAIA_TEST_FLEET_RECIPE_KEY is not set"),
        "{no_key}"
    );

    // 4) Untrusted verification key fails deterministically at gaia.verify.
    write_product(&other_pub_line);
    let untrusted =
        run_build(&root.join("d/store"), true).expect_err("untrusted key must fail gaia.verify");
    assert!(untrusted.contains("is not trusted"), "{untrusted}");
}

#[test]
fn firmware_release_with_cargo_sbom_and_sbom_diff_gates() {
    let secret = SecretKey::from_seed(&[55; 32], [5, 4, 3, 2, 1, 0, 9, 8]);
    if in_signing_child(
        "firmware_fleet::firmware_release_with_cargo_sbom_and_sbom_diff_gates",
        &secret.to_file(),
    ) {
        return;
    }

    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    // Build a real firmware image via mcu-firmware-prebuilt (empty PATH, zero external tools).
    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board");
    std::fs::create_dir_all(root.join("components/fw-arm/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 128, 32, 256),
    )
    .expect("elf");
    std::fs::write(
        root.join("components/fw-arm/component.toml"),
        "version = 1\nname = \"fw-arm\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "sbom-release-e2e"

[components]
fw_arm = "components/fw-arm/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "cortex-m4"
target_triple = "thumbv7em-none-eabihf"
"#,
    )
    .expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    let build = |store: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .output()
            .expect("gaia build");
        assert!(
            out.status.success(),
            "build failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let out_a = build(&store_a_path);
    let out_b = build(&store_b_path);
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    // Generate v1 SBOM from the real workspace Cargo.lock and v2 SBOM with an added git crate.
    let real_lock = std::fs::read_to_string(repo().join("Cargo.lock")).expect("read Cargo.lock");
    let v2_lock = format!(
        "{real_lock}\n[[package]]\nname = \"extra-git-driver\"\nversion = \"0.1.0\"\nsource = \"git+https://example.com/org/driver.git?rev=deadbeef#deadbeef\"\n"
    );
    let lock_v1_dir = root.join("lock-v1");
    let lock_v2_dir = root.join("lock-v2");
    std::fs::create_dir_all(&lock_v1_dir).expect("mkdir v1");
    std::fs::create_dir_all(&lock_v2_dir).expect("mkdir v2");
    std::fs::write(lock_v1_dir.join("Cargo.lock"), &real_lock).expect("write v1");
    std::fs::write(lock_v2_dir.join("Cargo.lock"), &v2_lock).expect("write v2");

    let make_sbom_in = |store: &Store, sp: &str, dir: &Path| {
        let tree = Tree {
            object: store.put_tree(dir).expect("put tree").into(),
            entries: Vec::new(),
        };
        report_cargo_sbom(sp, tree, "", &Ctx::new())
            .expect("sbom")
            .0
    };
    let sbom_v1_a = make_sbom_in(&store_a, &sa, &lock_v1_dir);
    let sbom_v2_a = make_sbom_in(&store_a, &sa, &lock_v2_dir);
    let sbom_v1_b = make_sbom_in(&store_b, &sb, &lock_v1_dir);
    let sbom_v2_b = make_sbom_in(&store_b, &sb, &lock_v2_dir);

    // 1) gaia.report.sbom-diff: cross-store reproducibility + CI policy gate refusal.
    let (diff_a, md_a) = report_sbom_diff(
        &sa,
        sbom_v1_a.clone(),
        sbom_v2_a.clone(),
        false,
        false,
        &Ctx::new(),
    )
    .expect("sbom diff a");
    let (diff_b, md_b) =
        report_sbom_diff(&sb, sbom_v1_b.clone(), sbom_v2_b, false, false, &Ctx::new())
            .expect("sbom diff b");
    assert_eq!(diff_a.object, diff_b.object);
    assert_eq!(md_a.object, md_b.object);

    let parsed_diff: CargoSbomDiff = serde_json::from_slice(
        &std::fs::read(diff_a.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("diff json");
    assert_eq!(parsed_diff.format, SBOM_DIFF_FORMAT);
    assert_eq!(parsed_diff.version, SBOM_DIFF_VERSION);
    assert_eq!(parsed_diff.added.len(), 1);
    assert_eq!(parsed_diff.added[0].name, "extra-git-driver");
    assert_eq!(parsed_diff.added[0].source_kind, PackageSourceKind::Git);
    assert!(parsed_diff.removed.is_empty());

    let gate_err = report_sbom_diff(&sa, sbom_v1_a.clone(), sbom_v2_a, true, true, &Ctx::new())
        .expect_err("new git dep + added crate must fail strict SBOM policy");
    let gate_msg = gate_err.to_string();
    assert!(
        gate_msg.contains("fail_on_added_crates")
            && gate_msg.contains("fail_on_new_git_deps")
            && gate_msg.contains("extra-git-driver@0.1.0"),
        "{gate_msg}"
    );

    // 2) Wire optional sbom into gaia.report.firmware-release across fresh stores -> sbom.json
    //    is included in release/ and covered by canonical SHA256SUMS + gaia.sign / gaia.verify.key!
    let make_release =
        |store: &Store, sp: &str, out: &BTreeMap<String, PathBuf>, sbom: &Artifact| {
            let m = artifact_from_store_file(store, "manifest", &out["cortex_node.manifest"]);
            let img = artifact_from_store_file(store, "bin", &out["cortex_node.image"]);
            let (bun, sum) =
                bundle_manifests(sp, "sbom-release-e2e", "cortex_node", &[m], &Ctx::new())
                    .expect("bundle");
            let ver = verify_firmware_bundle(
                sp,
                &bun,
                "cortex_node",
                std::slice::from_ref(&img),
                0,
                0,
                &Ctx::new(),
            )
            .expect("verify");
            build_firmware_release(
                sp,
                &bun,
                &sum,
                &ver,
                "cortex_node",
                &[img],
                Some(sbom),
                &Ctx::new(),
            )
            .expect("release with sbom")
        };

    let (rel_a, sums_a) = make_release(&store_a, &sa, &out_a, &sbom_v1_a);
    let (rel_b, sums_b) = make_release(&store_b, &sb, &out_b, &sbom_v1_b);
    assert_eq!(rel_a.object, rel_b.object);
    assert_eq!(sums_a.object, sums_b.object);

    let rel_root = rel_a.object.path_in(&store_a).expect("release in store");
    let rel_sbom_bytes = std::fs::read(rel_root.join("sbom.json")).expect("release/sbom.json");
    let orig_sbom_bytes =
        std::fs::read(sbom_v1_a.object.path_in(&store_a).expect("sbom in store")).expect("orig");
    assert_eq!(rel_sbom_bytes, orig_sbom_bytes);
    let sums_text =
        std::fs::read_to_string(sums_a.object.path_in(&store_a).expect("sums in store"))
            .expect("sums");
    assert!(sums_text.contains("  sbom.json\n"), "{sums_text}");

    let pub_line = secret.public().to_line();
    let sig_a = sign(
        &sa,
        sums_a.clone(),
        &pub_line,
        "GAIA_TEST_FLEET_SIGNING_KEY",
        &Ctx::new(),
    )
    .expect("sign SHA256SUMS covering sbom.json");
    let sig_b = sign(
        &sb,
        sums_b,
        &pub_line,
        "GAIA_TEST_FLEET_SIGNING_KEY",
        &Ctx::new(),
    )
    .expect("sign store b");
    assert_eq!(sig_a.object, sig_b.object);
    let checked = verify_key(&sa, sums_a.clone(), sig_a, &pub_line, &Ctx::new())
        .expect("verify SHA256SUMS signature");
    assert_eq!(checked.object, sums_a.object);
}

#[test]
fn signed_fleet_recipe_with_cargo_sbom_and_fleet_budget_gates() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let secret = SecretKey::from_seed(&[77; 32], [7, 6, 5, 4, 3, 2, 1, 0]);
    let key_path = root.join("fleet.key");
    std::fs::write(&key_path, secret.to_file().as_str()).expect("write key");
    let pub_line = secret.public().to_line();

    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board arm");
    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board rv");

    std::fs::create_dir_all(root.join("components/fw-arm/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 1000, 100, 400),
    )
    .expect("arm elf v1");
    std::fs::write(
        root.join("components/fw-arm/component.toml"),
        "version = 1\nname = \"fw-arm\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp arm");

    std::fs::create_dir_all(root.join("components/fw-rv/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-rv/elf/app"),
        build_sized_mcu_elf32(EM_RISCV, 0x2000_0000, 0x3000_0000, 2000, 200, 800),
    )
    .expect("rv elf v1");
    std::fs::write(
        root.join("components/fw-rv/component.toml"),
        "version = 1\nname = \"fw-rv\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp rv");

    std::fs::create_dir_all(root.join("components/lock-src/files")).expect("mkdir");
    gaia_store::copy_file(
        repo().join("Cargo.lock"),
        root.join("components/lock-src/files/Cargo.lock"),
    )
    .expect("copy Cargo.lock");
    std::fs::write(
        root.join("components/lock-src/component.toml"),
        "version = 1\nname = \"lock-src\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("comp lock");

    std::fs::write(
        root.join("product.toml"),
        format!(
            r#"version = 1
name = "signed-sbom-fleet"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_rv = "components/fw-rv/component.toml"
lock_src = "components/lock-src/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "cortex-m4"
target_triple = "thumbv7em-none-eabihf"

[[images]]
name = "riscv_node"
board = "boards/rv-mcu/board.toml"
components = ["fw_rv"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "rv32-generic"
target_triple = "riscv32imac-unknown-none-elf"

[[images]]
name = "workspace_sbom"
board = "boards/arm-mcu/board.toml"
components = ["lock_src"]
recipe = "cargo-sbom"

[[images]]
name = "fleet"
board = "boards/arm-mcu/board.toml"
recipe = "firmware-fleet-signed"

[images.settings]
public_key = "{pub_line}"
key_env = "GAIA_TEST_SBOM_FLEET_KEY"
trusted = "{pub_line}"
"#
        ),
    )
    .expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    // 1) `gaia plan` wires optional workspace_sbom::sbom.sbom -> fleet::release.sbom!
    let plan = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "plan",
            "product.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
        ])
        .current_dir(root)
        .env("GAIA_STORE", root.join("plan-store"))
        .env("PATH", "")
        .output()
        .expect("gaia plan");
    assert!(
        plan.status.success(),
        "gaia plan failed:\n{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let plan_stdout = String::from_utf8_lossy(&plan.stdout);
    assert!(
        plan_stdout.contains("workspace_sbom::sbom.sbom -> fleet::release.sbom"),
        "{plan_stdout}"
    );

    let run_build = |store: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .env("GAIA_TEST_SBOM_FLEET_KEY", &key_path)
            .output()
            .expect("gaia build");
        assert!(
            out.status.success(),
            "build failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 2) Cross-store reproducible signed release with embedded sbom.json covered by SHA256SUMS.
    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let out_a = run_build(&store_a_path);
    let out_b = run_build(&store_b_path);

    let sbom_bytes = std::fs::read(&out_a["workspace_sbom.sbom"]).expect("sbom");
    let rel_sbom = std::fs::read(out_a["fleet.release"].join("sbom.json")).expect("rel sbom");
    assert_eq!(sbom_bytes, rel_sbom);

    let sums_a = std::fs::read_to_string(&out_a["fleet.sha256sums"]).expect("sums a");
    let sums_b = std::fs::read_to_string(&out_b["fleet.sha256sums"]).expect("sums b");
    assert_eq!(sums_a, sums_b);
    assert!(sums_a.contains("  sbom.json\n"), "{sums_a}");
    assert!(sums_a.contains("  images/cortex_node.bin\n"), "{sums_a}");
    assert!(sums_a.contains("  images/riscv_node.bin\n"), "{sums_a}");
    assert_eq!(sums_a.lines().count(), 6, "{sums_a}");

    let sig_a = std::fs::read_to_string(&out_a["fleet.sha256sums_signature"]).expect("sums sig a");
    let sig_b = std::fs::read_to_string(&out_b["fleet.sha256sums_signature"]).expect("sums sig b");
    assert_eq!(sig_a, sig_b);
    let pk = PublicKey::parse(&pub_line).expect("pk");
    minisign_verify(sums_a.as_bytes(), &sig_a, std::slice::from_ref(&pk))
        .expect("signed SHA256SUMS covering sbom.json must verify");

    // 2b) Offline fail-closed gaia.check.release-verify directly on the produced release/ tree!
    let offline = verify_release_dir(&out_a["fleet.release"], Some(&sig_a), Some(&pub_line))
        .expect("offline release verification must pass");
    assert_eq!(offline.format, RELEASE_VERIFY_FORMAT);
    assert_eq!(offline.version, RELEASE_VERIFY_VERSION);
    assert!(offline.verified);
    assert!(offline.signature_verified);
    assert!(offline.sbom_verified);
    assert!(offline.sbom_package_count.unwrap_or(0) > 50);
    assert_eq!(offline.file_count, 6);

    let store_a_check = Store::open(&store_a_path).expect("store a check");
    let rel_tree_art = Tree {
        object: store_a_check
            .put_tree(&out_a["fleet.release"])
            .expect("put tree")
            .into(),
        entries: Vec::new(),
    };
    let sig_art_a = artifact_from_store_file(
        &store_a_check,
        "signature",
        &out_a["fleet.sha256sums_signature"],
    );
    let rv_art = check_release_verify(
        &store_a_path.display().to_string(),
        rel_tree_art,
        Some(&sig_art_a),
        Some(&pub_line),
        &Ctx::new(),
    )
    .expect("gaia.check.release-verify node must pass");
    let rv_json: ReleaseVerifyReport = serde_json::from_slice(
        &std::fs::read(rv_art.object.path_in(&store_a_check).expect("in store")).expect("read"),
    )
    .expect("release-verify json");
    assert_eq!(rv_json, offline);

    // 2c) End-to-end gaia.check.fleet-bench Stretch-Ladder gate (pass + fail).
    let bench_json_path = root.join("stretch-ladder.json");
    std::fs::write(
        &bench_json_path,
        r#"{"rows":[
          {"device_id":"cortex_node","width":640,"height":480,"fourcc":"RAW8","samples":100,"fps_x10":605,"avg_us":16200,"p50_us":16000,"p90_us":16800,"p99_us":17400,"max_us":18200},
          {"device_id":"riscv_node","width":1280,"height":720,"fourcc":"RAW8","samples":100,"fps_x10":310,"avg_us":31900,"p50_us":31600,"p90_us":32500,"p99_us":33200,"max_us":34100}
        ]}"#,
    )
    .expect("write bench");
    let bench_art = artifact_from_store_file(&store_a_check, "report", &bench_json_path);
    let (bg_rep, bg_md) = check_fleet_bench(
        &store_a_path.display().to_string(),
        bench_art.clone(),
        r#"{"default":{"min_fps":30.0,"max_p99_us":35000},"rules":[{"board":"cortex_node","width":640,"height":480,"min_fps":60.0,"max_p99_us":18000}]}"#,
        &Ctx::new(),
    )
    .expect("fleet bench gate must pass");
    let bg_parsed: FleetBenchGateReport = serde_json::from_slice(
        &std::fs::read(bg_rep.object.path_in(&store_a_check).expect("in store")).expect("read"),
    )
    .expect("bench gate json");
    assert_eq!(bg_parsed.format, FLEET_BENCH_FORMAT);
    assert_eq!(bg_parsed.version, FLEET_BENCH_VERSION);
    assert!(bg_parsed.passed);
    assert_eq!(bg_parsed.row_count, 2);
    let bg_md_text =
        std::fs::read_to_string(bg_md.object.path_in(&store_a_check).expect("md in store"))
            .expect("read md");
    assert!(
        bg_md_text.contains("| cortex_node | 640x480 |"),
        "{bg_md_text}"
    );
    assert!(
        bg_md_text.contains("| riscv_node | 1280x720 |"),
        "{bg_md_text}"
    );
    assert!(
        check_fleet_bench(
            &store_a_path.display().to_string(),
            bench_art,
            r#"[{"board":"riscv_node","width":1280,"height":720,"min_fps":60.0}]"#,
            &Ctx::new(),
        )
        .is_err(),
        "over-tight min_fps threshold must fail gaia.check.fleet-bench"
    );

    // 3) End-to-end gaia.check.fleet-budget baseline -> v2 growth gating over real built ELFs.
    let store_a = Store::open(&store_a_path).expect("store a");
    let sa = store_a_path.display().to_string();
    let no_caps = FleetBudgetCaps {
        max_flash_growth_bytes: -1,
        max_ram_growth_bytes: -1,
        max_total_flash_growth_bytes: -1,
        max_total_ram_growth_bytes: -1,
        max_pct_growth: -1.0,
    };
    let arm_rep_v1 =
        artifact_from_store_file(&store_a, "report", &out_a["cortex_node.size_report"]);
    let rv_rep_v1 = artifact_from_store_file(&store_a, "report", &out_a["riscv_node.size_report"]);
    let (baseline_budget, _) = evaluate_fleet_budget(
        &sa,
        "signed-sbom-fleet",
        "cortex_node,riscv_node",
        &[arm_rep_v1, rv_rep_v1],
        None,
        no_caps,
        &Ctx::new(),
    )
    .expect("initial fleet budget baseline");

    // Grow cortex_node text by +110 B (+10.00% of 1100 B flash) and bss by +50 B (+10.00% of 500 B RAM).
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 1110, 100, 450),
    )
    .expect("arm elf v2");
    let out_v2 = run_build(&store_a_path);
    let arm_rep_v2 =
        artifact_from_store_file(&store_a, "report", &out_v2["cortex_node.size_report"]);
    let rv_rep_v2 = artifact_from_store_file(&store_a, "report", &out_v2["riscv_node.size_report"]);

    let (budget_v2, summary_v2) = evaluate_fleet_budget(
        &sa,
        "signed-sbom-fleet",
        "cortex_node,riscv_node",
        &[arm_rep_v2.clone(), rv_rep_v2.clone()],
        Some(&baseline_budget),
        FleetBudgetCaps {
            max_flash_growth_bytes: 110,
            max_ram_growth_bytes: 50,
            max_total_flash_growth_bytes: 110,
            max_total_ram_growth_bytes: 50,
            max_pct_growth: 10.0,
        },
        &Ctx::new(),
    )
    .expect("within exact +10% / +110 B / +50 B budget caps");
    let parsed_budget: FleetBudgetReport = serde_json::from_slice(
        &std::fs::read(budget_v2.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("budget json");
    assert_eq!(parsed_budget.format, FLEET_BUDGET_FORMAT);
    assert_eq!(parsed_budget.version, FLEET_BUDGET_VERSION);
    assert_eq!(parsed_budget.boards[0].name, "cortex_node");
    assert_eq!(parsed_budget.boards[0].arch, "ARM");
    assert_eq!(parsed_budget.boards[0].flash_delta, Some(110));
    assert_eq!(parsed_budget.boards[0].ram_delta, Some(50));
    assert_eq!(
        parsed_budget.boards[0].flash_pct_delta.as_deref(),
        Some("+10.00%")
    );
    assert_eq!(parsed_budget.boards[1].name, "riscv_node");
    assert_eq!(parsed_budget.boards[1].arch, "RISC-V");
    assert_eq!(parsed_budget.boards[1].float_abi.as_deref(), Some("soft"));

    let md = std::fs::read_to_string(summary_v2.object.path_in(&store_a).expect("in store"))
        .expect("read summary");
    assert!(md.contains("| cortex_node | ARM |"), "{md}");
    assert!(md.contains("| riscv_node | RISC-V | - | soft |"), "{md}");
    assert!(md.contains("+110 (+10.00%)"), "{md}");

    // Tightening max_pct_growth to 5.0% rejects cortex_node's +10.00% flash & RAM growth.
    let err = evaluate_fleet_budget(
        &sa,
        "signed-sbom-fleet",
        "cortex_node,riscv_node",
        &[arm_rep_v2, rv_rep_v2],
        Some(&baseline_budget),
        FleetBudgetCaps {
            max_pct_growth: 5.0,
            ..no_caps
        },
        &Ctx::new(),
    )
    .expect_err("5% cap must fail on +10% growth");
    assert!(
        err.to_string()
            .contains("board `cortex_node` flash grew by +10.00%")
            && err
                .to_string()
                .contains("board `cortex_node` ram grew by +10.00%"),
        "{err}"
    );
}

#[test]
fn signed_multi_mcu_fleet_ota_bundles_and_fail_closed_verifiers() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let secret = SecretKey::from_seed(&[88; 32], [8, 7, 6, 5, 4, 3, 2, 1]);
    let key_path = root.join("ota-fleet.key");
    std::fs::write(&key_path, secret.to_file().as_str()).expect("write key");
    let pub_line = secret.public().to_line();

    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board arm");
    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board rv");

    std::fs::create_dir_all(root.join("components/fw-arm/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 1024, 128, 256),
    )
    .expect("arm elf");
    std::fs::write(
        root.join("components/fw-arm/component.toml"),
        "version = 1\nname = \"fw-arm\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp arm");

    std::fs::create_dir_all(root.join("components/fw-rv/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-rv/elf/app"),
        build_sized_mcu_elf32(EM_RISCV, 0x2000_0000, 0x3000_0000, 1536, 128, 512),
    )
    .expect("rv elf");
    std::fs::write(
        root.join("components/fw-rv/component.toml"),
        "version = 1\nname = \"fw-rv\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp rv");

    std::fs::create_dir_all(root.join("components/lock-src/files")).expect("mkdir");
    gaia_store::copy_file(
        repo().join("Cargo.lock"),
        root.join("components/lock-src/files/Cargo.lock"),
    )
    .expect("copy lock");
    std::fs::write(
        root.join("components/lock-src/component.toml"),
        "version = 1\nname = \"lock-src\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("comp lock");

    std::fs::write(
        root.join("product.toml"),
        format!(
            r#"version = 1
name = "ota-signed-fleet"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_rv = "components/fw-rv/component.toml"
lock_src = "components/lock-src/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "cortex-m4"
target_triple = "thumbv7em-none-eabihf"

[[images]]
name = "riscv_node"
board = "boards/rv-mcu/board.toml"
components = ["fw_rv"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "rv32-generic"
target_triple = "riscv32imac-unknown-none-elf"

[[images]]
name = "workspace_sbom"
board = "boards/arm-mcu/board.toml"
components = ["lock_src"]
recipe = "cargo-sbom"

[[images]]
name = "fleet"
board = "boards/arm-mcu/board.toml"
recipe = "firmware-fleet-signed"

[images.settings]
public_key = "{pub_line}"
key_env = "GAIA_TEST_OTA_FLEET_KEY"
trusted = "{pub_line}"
"#
        ),
    )
    .expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    let run_build = |store: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .env("GAIA_TEST_OTA_FLEET_KEY", &key_path)
            .output()
            .expect("gaia build");
        assert!(
            out.status.success(),
            "build failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let out_a = run_build(&store_a_path);
    let out_b = run_build(&store_b_path);
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    // 1) Verify signed release tree via gaia.check.release-verify + fail-closed tamper check.
    let rel_sig =
        std::fs::read_to_string(&out_a["fleet.sha256sums_signature"]).expect("read release sig");
    let rel_check = verify_release_dir(&out_a["fleet.release"], Some(&rel_sig), Some(&pub_line))
        .expect("signed release tree must verify");
    assert!(rel_check.verified && rel_check.signature_verified && rel_check.sbom_verified);
    assert_eq!(rel_check.file_count, 6);

    let tampered_rel = root.join("tampered-release");
    std::fs::create_dir_all(tampered_rel.join("images")).expect("mkdir");
    for f in [
        "SHA256SUMS",
        "bundle-verify.json",
        "fleet-manifest.json",
        "fleet-summary.md",
        "sbom.json",
        "images/cortex_node.bin",
        "images/riscv_node.bin",
    ] {
        gaia_store::copy_file(out_a["fleet.release"].join(f), tampered_rel.join(f)).expect("copy");
    }
    let mut c_bytes = std::fs::read(tampered_rel.join("images/cortex_node.bin")).expect("read");
    c_bytes[0] ^= 0x01;
    std::fs::write(tampered_rel.join("images/cortex_node.bin"), &c_bytes).expect("write");
    let rel_err = verify_release_dir(&tampered_rel, Some(&rel_sig), Some(&pub_line))
        .expect_err("tampered release image must fail closed");
    assert!(
        rel_err.contains("SHA-256 mismatch for `images/cortex_node.bin`"),
        "{rel_err}"
    );

    // 2) Build cross-store reproducible OTA bundles for both MCUs (chunk_size = 256 B).
    for (board, triple, port) in [
        ("cortex_node", "thumbv7em-none-eabihf", "cortex_node.image"),
        (
            "riscv_node",
            "riscv32imac-unknown-none-elf",
            "riscv_node.image",
        ),
    ] {
        let img_a = artifact_from_store_file(&store_a, "bin", &out_a[port]);
        let img_b = artifact_from_store_file(&store_b, "bin", &out_b[port]);

        let (ota_a, man_a) =
            firmware_ota_bundle(&sa, img_a, board, triple, "2.1.0", 256, &Ctx::new())
                .expect("ota bundle a");
        let (ota_b, man_b) =
            firmware_ota_bundle(&sb, img_b, board, triple, "2.1.0", 256, &Ctx::new())
                .expect("ota bundle b");
        assert_eq!(
            ota_a.object, ota_b.object,
            "OTA bundle tree for {board} must be byte-identical across fresh stores"
        );
        assert_eq!(
            man_a.object, man_b.object,
            "ota-manifest.json for {board} must be byte-identical across fresh stores"
        );

        let man: OtaManifest = serde_json::from_slice(
            &std::fs::read(man_a.object.path_in(&store_a).expect("man in store")).expect("read"),
        )
        .expect("ota manifest json");
        assert_eq!(man.format, OTA_BUNDLE_FORMAT);
        assert_eq!(man.version, OTA_BUNDLE_VERSION);
        assert_eq!(man.board, board);
        assert_eq!(man.target_triple, triple);
        assert_eq!(man.firmware_version, "2.1.0");
        assert_eq!(man.chunk_size, 256);
        assert!(man.chunk_count >= 5, "expected multi-chunk OTA image");

        let want_b = board.to_string();
        let want_t = triple.to_string();
        let ver_art = check_ota_bundle(
            &sa,
            ota_a.clone(),
            Some(&want_b),
            Some(&want_t),
            &Ctx::new(),
        )
        .expect("gaia.check.ota-bundle must pass");
        let ver: OtaVerifyReport = serde_json::from_slice(
            &std::fs::read(ver_art.object.path_in(&store_a).expect("ver in store")).expect("read"),
        )
        .expect("ota verify json");
        assert_eq!(ver.format, OTA_VERIFY_FORMAT);
        assert_eq!(ver.version, OTA_VERIFY_VERSION);
        assert!(ver.verified);
        assert_eq!(ver.chunk_count, man.chunk_count);

        // Wrong expected target_triple fails closed.
        let wrong_t = "xtensa-unknown-none-elf".to_string();
        assert!(
            check_ota_bundle(
                &sa,
                ota_a.clone(),
                Some(&want_b),
                Some(&wrong_t),
                &Ctx::new()
            )
            .is_err()
        );

        // Single-bit tamper tests on a mutable copy of the OTA bundle directory.
        let src_dir = ota_a.object.path_in(&store_a).expect("ota dir in store");
        let copy_ota = |dst: &Path| {
            std::fs::create_dir_all(dst).expect("mkdir");
            gaia_store::copy_file(src_dir.join("firmware.bin"), dst.join("firmware.bin"))
                .expect("copy bin");
            gaia_store::copy_file(
                src_dir.join("ota-manifest.json"),
                dst.join("ota-manifest.json"),
            )
            .expect("copy man");
        };

        // 2a) Single-bit flip in chunk 1 payload fails closed on whole-image hash check.
        let tamper_payload = root.join(format!("tamper-payload-{board}"));
        copy_ota(&tamper_payload);
        let mut fw_bytes = std::fs::read(tamper_payload.join("firmware.bin")).expect("read fw");
        fw_bytes[300] ^= 0x01;
        std::fs::write(tamper_payload.join("firmware.bin"), &fw_bytes).expect("write fw");
        let err_p = verify_ota_bundle_dir(&tamper_payload, Some(board), Some(triple))
            .expect_err("single-bit payload flip must fail closed");
        assert!(err_p.contains("whole-image SHA-256 mismatch"), "{err_p}");

        // 2b) Even if whole-image SHA-256 & CRC-32C are forged to match tampered payload,
        //     per-chunk CRC-32C catches the exact single-bit flip in chunk[1]!
        let mut forged = man.clone();
        forged.sha256 = gaia_store::Digest::of_bytes(&fw_bytes).hex();
        forged.crc32c = format!("{:08x}", crc32c(&fw_bytes));
        std::fs::write(
            tamper_payload.join("ota-manifest.json"),
            serde_json::to_vec_pretty(&forged).expect("json"),
        )
        .expect("write forged");
        let err_chunk = verify_ota_bundle_dir(&tamper_payload, Some(board), Some(triple))
            .expect_err("per-chunk CRC-32C must catch chunk[1] tamper");
        assert!(
            err_chunk.contains("chunk[1] CRC-32C mismatch"),
            "{err_chunk}"
        );

        // 2c) Single-bit tamper in manifest chunk[0] SHA-256 fails closed.
        let tamper_manifest = root.join(format!("tamper-manifest-{board}"));
        copy_ota(&tamper_manifest);
        let mut bad_man = man.clone();
        let first_char = if bad_man.chunks[0].sha256.starts_with('0') {
            "1"
        } else {
            "0"
        };
        bad_man.chunks[0].sha256.replace_range(0..1, first_char);
        std::fs::write(
            tamper_manifest.join("ota-manifest.json"),
            serde_json::to_vec_pretty(&bad_man).expect("json"),
        )
        .expect("write bad man");
        let err_m = verify_ota_bundle_dir(&tamper_manifest, Some(board), Some(triple))
            .expect_err("manifest chunk SHA-256 tamper must fail closed");
        assert!(err_m.contains("chunk[0] SHA-256 mismatch"), "{err_m}");
    }
}

#[test]
fn ota_bundle_recipes_compose_with_signed_fleet_and_release_diff() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let secret = SecretKey::from_seed(&[99; 32], [1, 1, 2, 3, 5, 8, 13, 21]);
    let key_path = root.join("ota-recipe.key");
    std::fs::write(&key_path, secret.to_file().as_str()).expect("write key");
    let pub_line = secret.public().to_line();

    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board arm");
    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board rv");

    std::fs::create_dir_all(root.join("components/fw-arm/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 512, 64, 256),
    )
    .expect("arm v1");
    std::fs::write(
        root.join("components/fw-arm/component.toml"),
        "version = 1\nname = \"fw-arm\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp arm");

    std::fs::create_dir_all(root.join("components/fw-rv/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-rv/elf/app"),
        build_sized_mcu_elf32(EM_RISCV, 0x2000_0000, 0x3000_0000, 768, 64, 256),
    )
    .expect("rv v1");
    std::fs::write(
        root.join("components/fw-rv/component.toml"),
        "version = 1\nname = \"fw-rv\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp rv");

    std::fs::create_dir_all(root.join("components/fw-extra/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-extra/elf/app"),
        build_sized_mcu_elf32(EM_RISCV, 0x2000_0000, 0x3000_0000, 640, 32, 128),
    )
    .expect("extra v2");
    std::fs::write(
        root.join("components/fw-extra/component.toml"),
        "version = 1\nname = \"fw-extra\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp extra");

    std::fs::create_dir_all(root.join("components/lock-src/files")).expect("mkdir");
    std::fs::write(
        root.join("components/lock-src/files/Cargo.lock"),
        "version = 4\n[[package]]\nname = \"hal\"\nversion = \"1.9.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n",
    )
    .expect("lock v1");
    std::fs::write(
        root.join("components/lock-src/component.toml"),
        "version = 1\nname = \"lock-src\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("comp lock");

    std::fs::write(
        root.join("product-v1.toml"),
        format!(
            r#"version = 1
name = "ota-composed-fleet"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_rv = "components/fw-rv/component.toml"
lock_src = "components/lock-src/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "ota-bundle"

[images.settings]
board = "cortex_node"
target_triple = "thumbv7em-none-eabihf"
firmware_version = "1.0.0"
chunk_size = 256

[[images]]
name = "riscv_node"
board = "boards/rv-mcu/board.toml"
components = ["fw_rv"]
recipe = "ota-bundle-signed"

[images.settings]
board = "riscv_node"
target_triple = "riscv32imac-unknown-none-elf"
firmware_version = "1.0.0"
chunk_size = 256
public_key = "{pub_line}"
key_env = "GAIA_TEST_OTA_RECIPE_KEY"
trusted = "{pub_line}"

[[images]]
name = "workspace_sbom"
board = "boards/arm-mcu/board.toml"
components = ["lock_src"]
recipe = "cargo-sbom"

[[images]]
name = "fleet"
board = "boards/arm-mcu/board.toml"
recipe = "firmware-fleet-signed"

[images.settings]
public_key = "{pub_line}"
key_env = "GAIA_TEST_OTA_RECIPE_KEY"
trusted = "{pub_line}"
"#
        ),
    )
    .expect("product v1");

    std::fs::write(
        root.join("product-v2.toml"),
        format!(
            r#"version = 1
name = "ota-composed-fleet"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_extra = "components/fw-extra/component.toml"
lock_src = "components/lock-src/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "ota-bundle"

[images.settings]
board = "cortex_node"
target_triple = "thumbv7em-none-eabihf"
firmware_version = "1.1.0"
chunk_size = 256

[[images]]
name = "extra_node"
board = "boards/rv-mcu/board.toml"
components = ["fw_extra"]
recipe = "ota-bundle"

[images.settings]
board = "extra_node"
target_triple = "riscv32imac-unknown-none-elf"
firmware_version = "1.1.0"
chunk_size = 256

[[images]]
name = "workspace_sbom"
board = "boards/arm-mcu/board.toml"
components = ["lock_src"]
recipe = "cargo-sbom"

[[images]]
name = "fleet"
board = "boards/arm-mcu/board.toml"
recipe = "firmware-fleet-signed"

[images.settings]
public_key = "{pub_line}"
key_env = "GAIA_TEST_OTA_RECIPE_KEY"
trusted = "{pub_line}"
"#
        ),
    )
    .expect("product v2");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    let run_build = |product: &str, store: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                product,
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .env("GAIA_TEST_OTA_RECIPE_KEY", &key_path)
            .output()
            .expect("gaia build");
        assert!(
            out.status.success(),
            "build {product} failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let v1_a = run_build("product-v1.toml", &store_a_path);
    let v1_b = run_build("product-v1.toml", &store_b_path);

    // Signed ota-bundle recipe emits deterministic signed ota-manifest.json + verified OTA bundle.
    let ota_man_a = std::fs::read(&v1_a["riscv_node.ota_manifest"]).expect("ota man a");
    let ota_man_b = std::fs::read(&v1_b["riscv_node.ota_manifest"]).expect("ota man b");
    assert_eq!(ota_man_a, ota_man_b);
    let ota_sig_a =
        std::fs::read_to_string(&v1_a["riscv_node.ota_manifest_signature"]).expect("ota sig a");
    let ota_sig_b =
        std::fs::read_to_string(&v1_b["riscv_node.ota_manifest_signature"]).expect("ota sig b");
    assert_eq!(ota_sig_a, ota_sig_b);
    let pk = PublicKey::parse(&pub_line).expect("pk");
    minisign_verify(&ota_man_a, &ota_sig_a, std::slice::from_ref(&pk))
        .expect("signed ota-manifest.json must verify");

    let ota_ver: OtaVerifyReport = serde_json::from_slice(
        &std::fs::read(&v1_a["cortex_node.ota_verify"]).expect("read ota_verify"),
    )
    .expect("json");
    assert!(ota_ver.verified);
    assert_eq!(ota_ver.board, "cortex_node");
    assert_eq!(ota_ver.firmware_version, "1.0.0");

    // Mutate cortex_node (+128 B text) & Cargo.lock (upgrade hal 1.9.0 -> 1.10.0, add sensor-drv) for v2.
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 640, 64, 256),
    )
    .expect("arm v2");
    std::fs::write(
        root.join("components/lock-src/files/Cargo.lock"),
        "version = 4\n[[package]]\nname = \"hal\"\nversion = \"1.10.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\"\n[[package]]\nname = \"sensor-drv\"\nversion = \"0.3.0\"\n",
    )
    .expect("lock v2");

    let v2_a = run_build("product-v2.toml", &store_a_path);
    let v2_b = run_build("product-v2.toml", &store_b_path);

    // Run gaia.report.release-diff across both fresh stores and verify byte-reproducibility.
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    let tree_in = |store: &Store, path: &Path| Tree {
        object: store.put_tree(path).expect("put tree").into(),
        entries: Vec::new(),
    };
    let (rd_a, md_a, deltas_a) = report_release_diff(
        &sa,
        tree_in(&store_a, &v1_a["fleet.release"]),
        tree_in(&store_a, &v2_a["fleet.release"]),
        &Ctx::new(),
    )
    .expect("release diff a");
    let (rd_b, md_b, deltas_b) = report_release_diff(
        &sb,
        tree_in(&store_b, &v1_b["fleet.release"]),
        tree_in(&store_b, &v2_b["fleet.release"]),
        &Ctx::new(),
    )
    .expect("release diff b");
    assert_eq!(rd_a.object, rd_b.object);
    assert_eq!(md_a.object, md_b.object);
    assert_eq!(deltas_a.object, deltas_b.object);

    let diff: ReleaseDiffReport = serde_json::from_slice(
        &std::fs::read(rd_a.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("release diff json");
    assert_eq!(diff.format, RELEASE_DIFF_FORMAT);
    assert_eq!(diff.version, RELEASE_DIFF_VERSION);
    assert_eq!(diff.fleet.added, vec!["extra_node"]);
    assert_eq!(diff.fleet.removed, vec!["riscv_node"]);
    assert_eq!(diff.fleet.changed, vec!["cortex_node"]);
    assert_eq!(diff.files_added, vec!["images/extra_node.bin"]);
    assert_eq!(diff.files_removed, vec!["images/riscv_node.bin"]);
    assert_eq!(diff.sbom_status, SbomPresenceChange::Compared);
    assert_eq!(diff.ota_deltas.len(), 1);
    assert_eq!(diff.ota_deltas[0].name, "cortex_node");
    assert!(diff.ota_deltas[0].verified);
    // Cross-verify the release-diff emitted delta directory using gaia-firmware-elf's fail-closed checker!
    let cortex_base = std::fs::read(v1_a["fleet.release"].join("images/cortex_node.bin"))
        .expect("read base cortex");
    let cortex_cur = std::fs::read(v2_a["fleet.release"].join("images/cortex_node.bin"))
        .expect("read cur cortex");
    let delta_check = apply_and_verify_ota_delta_dir(
        &deltas_a
            .object
            .path_in(&store_a)
            .expect("deltas in store")
            .join("cortex_node"),
        &cortex_base,
        Some(&cortex_cur),
    )
    .expect("release-diff emitted delta must pass gaia.check.ota-delta bit-for-bit");
    assert!(delta_check.verified);
    assert!(delta_check.target_bytes_matched);
    let sbom = diff.sbom.as_ref().expect("embedded sbom diff");
    assert_eq!(sbom.upgraded.len(), 1);
    assert_eq!(sbom.upgraded[0].name, "hal");
    assert_eq!(sbom.upgraded[0].current_version, "1.10.0");
    assert_eq!(sbom.added.len(), 1);
    assert_eq!(sbom.added[0].name, "sensor-drv");

    let md = std::fs::read_to_string(md_a.object.path_in(&store_a).expect("md in store"))
        .expect("read md");
    assert!(
        md.contains("# Firmware Release Diff: ota-composed-fleet"),
        "{md}"
    );
    assert!(
        md.contains("| cortex_node | changed | 704 | +128 |"),
        "{md}"
    );
    assert!(
        md.contains("| upgraded | hal | 1.9.0 | 1.10.0 | registry |"),
        "{md}"
    );
    assert!(
        md.contains("| added | sensor-drv | - | 0.3.0 | workspace-path |"),
        "{md}"
    );
    assert!(!md.contains(&root.display().to_string()));
}

fn build_standalone_esp_ota_app(chip_id: u16, project_name: &str, version: &str) -> Vec<u8> {
    let mut desc = [0u8; 256];
    desc[0..4].copy_from_slice(&0xABCD_5432u32.to_le_bytes());
    desc[4..8].copy_from_slice(&1u32.to_le_bytes());
    let put = |dst: &mut [u8], s: &str| {
        let b = s.as_bytes();
        let n = b.len().min(dst.len() - 1);
        dst[..n].copy_from_slice(&b[..n]);
    };
    put(&mut desc[16..48], version);
    put(&mut desc[48..80], project_name);
    put(&mut desc[80..96], "09:15:00");
    put(&mut desc[96..112], "Nov 26 2026");
    put(&mut desc[112..144], "v5.3.1");
    desc[144..176].copy_from_slice(&[0xCDu8; 32]);

    let mut rodata = Vec::with_capacity(320);
    rodata.extend_from_slice(&desc);
    rodata.extend_from_slice(&[0x44; 64]);
    let code = [0x13u8; 160];
    let segments: &[(u32, &[u8])] = &[(0x3C00_0020, &rodata), (0x4200_0020, &code)];

    let mut out = vec![0u8; 24];
    out[0] = 0xE9;
    out[1] = segments.len() as u8;
    out[2] = 0x02;
    out[3] = 0x20;
    out[4..8].copy_from_slice(&0x4200_0020u32.to_le_bytes());
    out[12..14].copy_from_slice(&chip_id.to_le_bytes());
    out[23] = 1; // hash_appended = true

    let mut xor_sum = 0xEFu8;
    for &(addr, data) in segments {
        out.extend_from_slice(&addr.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        for &b in data {
            xor_sum ^= b;
        }
    }
    let pad = (15 - (out.len() % 16)) % 16;
    out.resize(out.len() + pad, 0);
    out.push(xor_sum);
    let digest = gaia_store::Digest::of_bytes(&out);
    out.extend_from_slice(digest.as_bytes());
    out
}

#[test]
fn fleet_policy_aggregates_real_gate_reports_and_verifies_standalone_esp_ota() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    // 1) Real standalone Espressif app .bin with esp_app_desc_t -> verify via
    //    gaia.check.firmware-image AND gaia.firmware.ota-bundle -> gaia.check.ota-bundle.
    let esp_app = build_standalone_esp_ota_app(0x0017, "ota-demo", "3.0.0");
    let app_path = root.join("ota-demo.bin");
    std::fs::write(&app_path, &esp_app).expect("write app");

    let run_gates = |store: &Store, sp: &str| -> Vec<Artifact> {
        let app_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&app_path).expect("put app").into(),
        };
        let img_ver = check_firmware_image(sp, app_art.clone(), "auto", 0, &Ctx::new())
            .expect("check_firmware_image");
        let (ota_bun, _) = firmware_ota_bundle(
            sp,
            app_art,
            "node-riscv",
            "riscv32imac-unknown-none-elf",
            "3.0.0",
            256,
            &Ctx::new(),
        )
        .expect("firmware_ota_bundle");
        let want_board = "node-riscv".to_string();
        let ota_ver = check_ota_bundle(sp, ota_bun, Some(&want_board), None, &Ctx::new())
            .expect("check_ota_bundle");

        // 2) Real gaia.check.fleet-budget from a real gaia.size.elf report.
        let elf_dir = root.join("elf-tree");
        std::fs::create_dir_all(&elf_dir).expect("mkdir elf");
        std::fs::write(
            elf_dir.join("app"),
            build_sized_mcu_elf32(EM_RISCV, 0x4200_0000, 0x3FC8_0000, 512, 64, 128),
        )
        .expect("write elf");
        let elf_tree = Tree {
            object: store.put_tree(&elf_dir).expect("put elf tree").into(),
            entries: Vec::new(),
        };
        let (size_rep, _) = gaia_size::size_elf(
            sp,
            elf_tree,
            "app",
            "riscv32imac-unknown-none-elf",
            "",
            "",
            "",
            0,
            0,
            "",
            0,
            &Ctx::new(),
        )
        .expect("size_elf");
        let (budget_rep, _) = evaluate_fleet_budget(
            sp,
            "policy-fleet",
            "node-riscv",
            std::slice::from_ref(&size_rep),
            None,
            FleetBudgetCaps {
                max_flash_growth_bytes: -1,
                max_ram_growth_bytes: -1,
                max_total_flash_growth_bytes: -1,
                max_total_ram_growth_bytes: -1,
                max_pct_growth: -1.0,
            },
            &Ctx::new(),
        )
        .expect("fleet_budget");

        // 3) Real gaia.report.sbom-diff from two Cargo.lock trees.
        let lock_v1 = root.join("lock-v1");
        let lock_v2 = root.join("lock-v2");
        std::fs::create_dir_all(&lock_v1).expect("mkdir v1");
        std::fs::create_dir_all(&lock_v2).expect("mkdir v2");
        std::fs::write(
            lock_v1.join("Cargo.lock"),
            "version = 4\n[[package]]\nname = \"hal\"\nversion = \"1.0.0\"\n",
        )
        .expect("lock v1");
        std::fs::write(
            lock_v2.join("Cargo.lock"),
            "version = 4\n[[package]]\nname = \"hal\"\nversion = \"1.1.0\"\n",
        )
        .expect("lock v2");
        let (sbom_v1, _) = report_cargo_sbom(
            sp,
            Tree {
                object: store.put_tree(&lock_v1).expect("put v1").into(),
                entries: Vec::new(),
            },
            "Cargo.lock",
            &Ctx::new(),
        )
        .expect("sbom v1");
        let (sbom_v2, _) = report_cargo_sbom(
            sp,
            Tree {
                object: store.put_tree(&lock_v2).expect("put v2").into(),
                entries: Vec::new(),
            },
            "Cargo.lock",
            &Ctx::new(),
        )
        .expect("sbom v2");
        let (sbom_diff, _) =
            report_sbom_diff(sp, sbom_v1, sbom_v2, false, false, &Ctx::new()).expect("sbom_diff");

        // 4) Real gaia.check.fleet-bench report.
        let bench_path = root.join("bench.json");
        std::fs::write(
            &bench_path,
            r#"{"rows":[{"device_id":"node-riscv","width":160,"height":120,"fps_x10":300,"avg_us":18000,"p50_us":17500,"p90_us":19500,"p99_us":21000,"max_us":23000}]}"#,
        )
        .expect("write bench");
        let bench_art = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store.put_file(&bench_path).expect("put bench").into(),
        };
        let (bench_rep, _) = check_fleet_bench(
            sp,
            bench_art,
            r#"{"default":{"min_fps":15.0,"max_p99_us":40000}}"#,
            &Ctx::new(),
        )
        .expect("fleet_bench");

        vec![img_ver, ota_ver, budget_rep, sbom_diff, bench_rep]
    };

    let gates_a = run_gates(&store_a, &sa);
    let mut gates_b = run_gates(&store_b, &sb);
    gates_b.reverse();

    // Verify the OTA verify report captured the standalone Espressif app_desc.
    let ota_ver_parsed: OtaVerifyReport = serde_json::from_slice(
        &std::fs::read(gates_a[1].object.path_in(&store_a).expect("ota in store")).expect("read"),
    )
    .expect("ota json");
    assert_eq!(ota_ver_parsed.esp_image_format.as_deref(), Some("esp-app"));
    assert_eq!(ota_ver_parsed.esp_chip_id, Some(0x0017));
    assert_eq!(
        ota_ver_parsed.esp_app_desc,
        Some(EspAppDescriptor {
            secure_version: 1,
            version: "3.0.0".into(),
            project_name: "ota-demo".into(),
            compile_time: Some("09:15:00".into()),
            compile_date: Some("Nov 26 2026".into()),
            idf_ver: Some("v5.3.1".into()),
            app_elf_sha256: Some("cd".repeat(32)),
        })
    );

    let req = "gaia.firmware-image-verify, gaia.ota-bundle-verify, gaia.fleet-budget, gaia.cargo-sbom-diff, gaia.fleet-bench-gate";
    let (pol_a, md_a) =
        evaluate_fleet_policy(&sa, "policy-fleet", &gates_a, req, true, &Ctx::new())
            .expect("policy a");
    let (pol_b, md_b) =
        evaluate_fleet_policy(&sb, "policy-fleet", &gates_b, req, true, &Ctx::new())
            .expect("policy b reversed");
    assert_eq!(pol_a.object, pol_b.object);
    assert_eq!(md_a.object, md_b.object);

    let pol: FleetPolicyReport = serde_json::from_slice(
        &std::fs::read(pol_a.object.path_in(&store_a).expect("pol in store")).expect("read"),
    )
    .expect("pol json");
    assert_eq!(pol.format, FLEET_POLICY_FORMAT);
    assert_eq!(pol.version, FLEET_POLICY_VERSION);
    assert!(pol.passed);
    assert_eq!(pol.total_gates, 5);
    assert_eq!(pol.passed_gates, 5);
    assert_eq!(pol.failed_gates, 0);
    assert!(pol.gates.iter().all(|g| g.status == PolicyGateStatus::Pass));

    let md = std::fs::read_to_string(md_a.object.path_in(&store_a).expect("md in store"))
        .expect("read md");
    assert!(md.contains("**Verdict:** PASS (5/5 gates passed"), "{md}");
    assert!(md.contains("chip_id=0x0017"), "{md}");
    assert!(md.contains("app=ota-demo@3.0.0"), "{md}");
    assert!(md.contains("esp=esp-app"), "{md}");
    assert!(!md.contains(&root.display().to_string()));

    // Missing required gate (`gaia.release-verify`) fails closed in strict mode
    // and emits a `passed = false` scorecard in report-only mode.
    let stricter_req = format!("{req}, gaia.release-verify");
    let err = evaluate_fleet_policy(
        &sa,
        "policy-fleet",
        &gates_a,
        &stricter_req,
        true,
        &Ctx::new(),
    )
    .expect_err("missing required gate must fail");
    assert!(
        err.to_string().contains("gaia.release-verify [missing]"),
        "{err}"
    );

    let (fail_rep, _) = evaluate_fleet_policy(
        &sa,
        "policy-fleet",
        &gates_a,
        &stricter_req,
        false,
        &Ctx::new(),
    )
    .expect("report-only emits scorecard");
    let fail_pol: FleetPolicyReport = serde_json::from_slice(
        &std::fs::read(fail_rep.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("json");
    assert!(!fail_pol.passed);
    assert_eq!(fail_pol.missing_formats, vec!["gaia.release-verify"]);
}

#[test]
fn firmware_fleet_ci_recipe_passes_reproducibly_refuses_policy_violations_and_stamps_ofw1() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let secret = SecretKey::from_seed(&[77; 32], [7, 6, 5, 4, 3, 2, 1, 0]);
    let pub_line = secret.public().to_line();
    let key_path = root.join("ci.key");
    std::fs::write(&key_path, secret.to_file().as_str()).expect("write key");

    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board arm");
    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board rv");

    std::fs::create_dir_all(root.join("components/fw-arm/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 512, 64, 256),
    )
    .expect("arm elf");
    std::fs::write(
        root.join("components/fw-arm/component.toml"),
        "version = 1\nname = \"fw-arm\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp arm");

    std::fs::create_dir_all(root.join("components/fw-rv/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-rv/elf/app"),
        build_sized_mcu_elf32(EM_RISCV, 0x4200_0000, 0x3FC8_0000, 640, 48, 192),
    )
    .expect("rv elf");
    std::fs::write(
        root.join("components/fw-rv/component.toml"),
        "version = 1\nname = \"fw-rv\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp rv");

    std::fs::create_dir_all(root.join("components/lock-src/files")).expect("mkdir");
    std::fs::write(
        root.join("components/lock-src/files/Cargo.lock"),
        "version = 4\n[[package]]\nname = \"hal\"\nversion = \"2.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n",
    )
    .expect("cargo lock");
    std::fs::write(
        root.join("components/lock-src/component.toml"),
        "version = 1\nname = \"lock-src\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("comp lock");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("gaia lock");

    let write_product = |filename: &str, extra_ci_settings: &str| {
        std::fs::write(
            root.join(filename),
            format!(
                r#"version = 1
name = "ci-gated-fleet"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_rv = "components/fw-rv/component.toml"
lock_src = "components/lock-src/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "ota-bundle"

[images.settings]
board = "cortex_node"
target_triple = "thumbv7em-none-eabihf"
firmware_version = "2.0.0"
chunk_size = 256

[[images]]
name = "riscv_node"
board = "boards/rv-mcu/board.toml"
components = ["fw_rv"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
target_triple = "riscv32imac-unknown-none-elf"

[[images]]
name = "sbom_img"
board = "boards/rv-mcu/board.toml"
components = ["lock_src"]
recipe = "cargo-sbom"

[[images]]
name = "fleet_ci"
board = "boards/rv-mcu/board.toml"
components = []
recipe = "firmware-fleet-ci"

[images.settings]
public_key = "{pub_line}"
key_env = "GAIA_TEST_CI_KEY"
trusted = "{pub_line}"
{extra_ci_settings}
"#
            ),
        )
        .expect("write product");
    };

    write_product("product-pass.toml", "");
    write_product(
        "product-strict-fail.toml",
        "required_formats = \"gaia.firmware-bundle-verify,gaia.fleet-budget,gaia.release-verify,gaia.fleet-bench-gate\"\nfail_on_policy_violation = true\n",
    );
    write_product(
        "product-report-only.toml",
        "required_formats = \"gaia.firmware-bundle-verify,gaia.fleet-budget,gaia.release-verify,gaia.fleet-bench-gate\"\nfail_on_policy_violation = false\n",
    );

    let run_cli = |product: &str, store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                product,
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .env("GAIA_TEST_CI_KEY", &key_path)
            .output()
            .expect("gaia build")
    };
    let parse_outputs = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let out_a = run_cli("product-pass.toml", &store_a_path);
    assert!(
        out_a.status.success(),
        "product-pass (a) failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out_a.stdout),
        String::from_utf8_lossy(&out_a.stderr)
    );
    let out_b = run_cli("product-pass.toml", &store_b_path);
    assert!(
        out_b.status.success(),
        "product-pass (b) failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out_b.stdout),
        String::from_utf8_lossy(&out_b.stderr)
    );
    let map_a = parse_outputs(&out_a.stdout);
    let map_b = parse_outputs(&out_b.stdout);

    // Cross-store byte-reproducibility across all CI gate outputs.
    for key in [
        "fleet_ci.policy_report",
        "fleet_ci.policy_summary",
        "fleet_ci.release_verify",
        "fleet_ci.budget_report",
        "fleet_ci.sha256sums_signature",
    ] {
        let a_bytes = std::fs::read(&map_a[key]).expect("read a");
        let b_bytes = std::fs::read(&map_b[key]).expect("read b");
        assert_eq!(a_bytes, b_bytes, "mismatch on {key}");
    }

    let pol: FleetPolicyReport =
        serde_json::from_slice(&std::fs::read(&map_a["fleet_ci.policy_report"]).expect("read pol"))
            .expect("pol json");
    assert_eq!(pol.format, FLEET_POLICY_FORMAT);
    assert_eq!(pol.version, FLEET_POLICY_VERSION);
    assert_eq!(pol.product, "ci-gated-fleet");
    assert!(pol.passed);
    assert_eq!(pol.total_gates, 3);
    assert_eq!(pol.passed_gates, 3);
    assert_eq!(pol.failed_gates, 0);

    let rel_ver: ReleaseVerifyReport = serde_json::from_slice(
        &std::fs::read(&map_a["fleet_ci.release_verify"]).expect("read rel_ver"),
    )
    .expect("rel_ver json");
    assert!(rel_ver.verified);
    assert!(rel_ver.signature_verified);
    assert!(rel_ver.sbom_verified);
    assert_eq!(rel_ver.sbom_package_count, Some(1));

    let md = std::fs::read_to_string(&map_a["fleet_ci.policy_summary"]).expect("read md");
    assert!(md.contains("**Verdict:** PASS (3/3 gates passed"), "{md}");
    assert!(md.contains("`gaia.firmware-bundle-verify` | PASS"), "{md}");
    assert!(md.contains("`gaia.fleet-budget` | PASS"), "{md}");
    assert!(md.contains("`gaia.release-verify` | PASS"), "{md}");
    assert!(!md.contains(&root.display().to_string()));

    // Fail-closed strict policy violation when a required gate is absent.
    let fail_out = run_cli("product-strict-fail.toml", &store_a_path);
    assert!(
        !fail_out.status.success(),
        "strict policy violation must fail gaia build"
    );
    let fail_stderr = String::from_utf8_lossy(&fail_out.stderr);
    assert!(
        fail_stderr.contains("gaia.fleet-bench-gate [missing]"),
        "{fail_stderr}"
    );

    // Report-only mode succeeds and emits the failed scorecard cleanly.
    let rep_out = run_cli("product-report-only.toml", &store_a_path);
    assert!(
        rep_out.status.success(),
        "report-only failed:\n{}",
        String::from_utf8_lossy(&rep_out.stderr)
    );
    let rep_map = parse_outputs(&rep_out.stdout);
    let rep_pol: FleetPolicyReport = serde_json::from_slice(
        &std::fs::read(&rep_map["fleet_ci.policy_report"]).expect("read rep pol"),
    )
    .expect("json");
    assert!(!rep_pol.passed);
    assert_eq!(rep_pol.passed_gates, 3);
    assert_eq!(rep_pol.failed_gates, 1);
    assert_eq!(rep_pol.missing_formats, vec!["gaia.fleet-bench-gate"]);
    let rep_md = std::fs::read_to_string(&rep_map["fleet_ci.policy_summary"]).expect("read rep md");
    assert!(
        rep_md.contains("**Verdict:** FAIL (3/4 gates passed"),
        "{rep_md}"
    );
    assert!(
        rep_md.contains("`gaia.fleet-bench-gate` | MISSING"),
        "{rep_md}"
    );

    // Stamp the built riscv_node flat .bin with a 40-byte OFW1 trailer, wrap it
    // in gaia.firmware.ota-bundle -> gaia.check.ota-bundle, and verify it shows
    // up cleanly in gaia.check.fleet-policy!
    let store_a = Store::open(&store_a_path).expect("store a");
    let sa = store_a_path.display().to_string();
    let rv_bin = Artifact {
        kind: ArtifactKind::parse("bin"),
        object: store_a
            .put_file(&map_a["riscv_node.image"])
            .expect("put rv")
            .into(),
    };
    let (ofw_bin, _) =
        firmware_ota_header(&sa, rv_bin, "riscv_node", 1, 3, 200, "trailer", &Ctx::new())
            .expect("ofw1 trailer");
    let (ofw_bun, _) = firmware_ota_bundle(
        &sa,
        ofw_bin,
        "riscv_node",
        "riscv32imac-unknown-none-elf",
        "2.0.0",
        256,
        &Ctx::new(),
    )
    .expect("ota bundle");
    let want = "riscv_node".to_string();
    let ofw_ver = check_ota_bundle(&sa, ofw_bun, Some(&want), None, &Ctx::new())
        .expect("check_ota_bundle ofw1");
    let ofw_rep: OtaVerifyReport = serde_json::from_slice(
        &std::fs::read(ofw_ver.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("json");
    assert_eq!(
        ofw_rep
            .ofw1
            .as_ref()
            .map(|o| (o.location, o.firmware_version)),
        Some((Ofw1Location::Trailer, 200))
    );

    let (_pol2, md2) = evaluate_fleet_policy(
        &sa,
        "ci-gated-fleet",
        &[ofw_ver],
        "gaia.ota-bundle-verify",
        true,
        &Ctx::new(),
    )
    .expect("policy with ofw1 ota verify");
    let md2_text =
        std::fs::read_to_string(md2.object.path_in(&store_a).expect("in store")).expect("read md2");
    assert!(md2_text.contains("ofw1=riscv_node@v200"), "{md2_text}");
}

#[test]
fn ota_bundle_ofw1_recipes_compose_with_fleet_ci_bloat_attribution_and_bench_trend() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let secret = SecretKey::from_seed(&[88; 32], [1, 3, 5, 7, 9, 2, 4, 6]);
    let pub_line = secret.public().to_line();
    let key_path = root.join("ofw1.key");
    std::fs::write(&key_path, secret.to_file().as_str()).expect("write key");

    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board arm");
    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board rv");

    std::fs::create_dir_all(root.join("components/fw-arm/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_full_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, &[]),
    )
    .expect("arm elf");
    std::fs::write(
        root.join("components/fw-arm/component.toml"),
        "version = 1\nname = \"fw-arm\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp arm");

    std::fs::create_dir_all(root.join("components/fw-rv/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-rv/elf/app"),
        build_sized_mcu_elf32(EM_RISCV, 0x4200_0000, 0x3FC8_0000, 256, 64, 64),
    )
    .expect("rv elf v1");
    std::fs::write(
        root.join("components/fw-rv/component.toml"),
        "version = 1\nname = \"fw-rv\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp rv");

    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");
    std::fs::write(
        root.join("product.toml"),
        format!(
            r#"version = 1
name = "ofw1-fleet"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_rv = "components/fw-rv/component.toml"

[[images]]
name = "arm_ofw1"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "ota-bundle-ofw1"

[images.settings]
board = "arm_ofw1"
target_triple = "thumbv7em-none-eabihf"
firmware_version = "3.1.0"
ofw1_target_id = "arm-node"
ofw1_version = 310
hw_rev_min = 1
hw_rev_max = 4
ofw1_location = "trailer"
chunk_size = 256

[[images]]
name = "rv_ofw1_signed"
board = "boards/rv-mcu/board.toml"
components = ["fw_rv"]
recipe = "ota-bundle-ofw1-signed"

[images.settings]
board = "rv_ofw1_signed"
target_triple = "riscv32imac-unknown-none-elf"
firmware_version = "3.1.0"
ofw1_target_id = "rv-node"
ofw1_version = 311
hw_rev_min = 2
hw_rev_max = 8
ofw1_location = "prepend"
chunk_size = 256
public_key = "{pub_line}"
key_env = "GAIA_TEST_OFW1_KEY"
trusted = "{pub_line}"

[[images]]
name = "fleet_ci"
board = "boards/rv-mcu/board.toml"
components = []
recipe = "firmware-fleet-ci"

[images.settings]
public_key = "{pub_line}"
key_env = "GAIA_TEST_OFW1_KEY"
trusted = "{pub_line}"
"#
        ),
    )
    .expect("product");

    let run_build = |store: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .env("GAIA_TEST_OFW1_KEY", &key_path)
            .output()
            .expect("gaia build");
        assert!(
            out.status.success(),
            "build failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let out_a = run_build(&store_a_path);
    let out_b = run_build(&store_b_path);

    // Cross-store reproducibility on OFW1-stamped images, OTA verify reports, and CI policy.
    for key in [
        "arm_ofw1.image",
        "arm_ofw1.ota_verify",
        "rv_ofw1_signed.image",
        "rv_ofw1_signed.ota_verify",
        "rv_ofw1_signed.ota_manifest_signature",
        "fleet_ci.policy_report",
    ] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "mismatch on {key}"
        );
    }

    let arm_ver: OtaVerifyReport =
        serde_json::from_slice(&std::fs::read(&out_a["arm_ofw1.ota_verify"]).expect("read"))
            .expect("json");
    let arm_ofw = arm_ver.ofw1.as_ref().expect("arm ofw1");
    assert_eq!(arm_ofw.location, Ofw1Location::Trailer);
    assert_eq!(arm_ofw.target_id, "arm-node");
    assert_eq!(arm_ofw.firmware_version, 310);

    let rv_ver: OtaVerifyReport =
        serde_json::from_slice(&std::fs::read(&out_a["rv_ofw1_signed.ota_verify"]).expect("read"))
            .expect("json");
    let rv_ofw = rv_ver.ofw1.as_ref().expect("rv ofw1");
    assert_eq!(rv_ofw.location, Ofw1Location::Prepend);
    assert_eq!(rv_ofw.target_id, "rv-node");
    assert_eq!(rv_ofw.firmware_version, 311);

    // Verify signed ota-manifest.json with minisign.
    let pk = PublicKey::parse(&pub_line).expect("pk");
    let man_bytes = std::fs::read(&out_a["rv_ofw1_signed.ota_manifest"]).expect("read man");
    let sig_text =
        std::fs::read_to_string(&out_a["rv_ofw1_signed.ota_manifest_signature"]).expect("read sig");
    minisign_verify(&man_bytes, &sig_text, std::slice::from_ref(&pk)).expect("minisign ok");

    // 2) Mutate rv_ofw1_signed ELF to grow `Reset_Handler` (+512 B) and verify
    //    gaia.check.fleet-budget attributes the exact growing symbol + crate!
    let baseline_budget_path = out_a["fleet_ci.budget_report"].clone();
    std::fs::write(
        root.join("components/fw-rv/elf/app"),
        build_sized_mcu_elf32(EM_RISCV, 0x4200_0000, 0x3FC8_0000, 768, 64, 64),
    )
    .expect("rv elf v2");
    let out_v2 = run_build(&store_a_path);

    let store_a = Store::open(&store_a_path).expect("store a");
    let sa = store_a_path.display().to_string();
    let baseline_art = Artifact {
        kind: ArtifactKind::parse("report"),
        object: store_a
            .put_file(&baseline_budget_path)
            .expect("put base")
            .into(),
    };
    let arm_sz = Artifact {
        kind: ArtifactKind::parse("report"),
        object: store_a
            .put_file(&out_v2["arm_ofw1.size_report"])
            .expect("put arm sz")
            .into(),
    };
    let rv_sz = Artifact {
        kind: ArtifactKind::parse("report"),
        object: store_a
            .put_file(&out_v2["rv_ofw1_signed.size_report"])
            .expect("put rv sz")
            .into(),
    };
    let (v2_budget, v2_md) = evaluate_fleet_budget(
        &sa,
        "ofw1-fleet",
        "arm_ofw1,rv_ofw1_signed",
        &[arm_sz.clone(), rv_sz.clone()],
        Some(&baseline_art),
        FleetBudgetCaps {
            max_flash_growth_bytes: -1,
            max_ram_growth_bytes: -1,
            max_total_flash_growth_bytes: -1,
            max_total_ram_growth_bytes: -1,
            max_pct_growth: -1.0,
        },
        &Ctx::new(),
    )
    .expect("v2 budget with attribution");
    let v2_parsed: FleetBudgetReport = serde_json::from_slice(
        &std::fs::read(v2_budget.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("json");
    let rv_board = v2_parsed
        .boards
        .iter()
        .find(|b| b.name == "rv_ofw1_signed")
        .expect("rv board");
    assert_eq!(rv_board.flash_delta, Some(512));
    assert!(
        rv_board
            .top_growing_symbols
            .iter()
            .any(|s| s.name == "Reset_Handler" && s.delta == 512),
        "{:?}",
        rv_board.top_growing_symbols
    );
    let v2_md_text =
        std::fs::read_to_string(v2_md.object.path_in(&store_a).expect("in store")).expect("md");
    assert!(v2_md_text.contains("## Bloat Attribution"), "{v2_md_text}");
    assert!(v2_md_text.contains("`Reset_Handler`"), "{v2_md_text}");

    let bloat_err = evaluate_fleet_budget(
        &sa,
        "ofw1-fleet",
        "arm_ofw1,rv_ofw1_signed",
        &[arm_sz, rv_sz],
        Some(&baseline_art),
        FleetBudgetCaps {
            max_flash_growth_bytes: 128,
            max_ram_growth_bytes: -1,
            max_total_flash_growth_bytes: -1,
            max_total_ram_growth_bytes: -1,
            max_pct_growth: -1.0,
        },
        &Ctx::new(),
    )
    .expect_err("tight cap must fail with symbol attribution");
    assert!(
        bloat_err.to_string().contains("Reset_Handler (+512 B)"),
        "{bloat_err}"
    );

    // 3) Run gaia.report.bench-trend across 2 commits and feed it into gaia.check.fleet-policy!
    let s1_path = root.join("bench-c1.json");
    let s2_path = root.join("bench-c2.json");
    std::fs::write(
        &s1_path,
        r#"{"rows":[{"device_id":"rv_ofw1_signed","width":160,"height":120,"fps_x10":220,"avg_us":41000,"p50_us":40000,"p90_us":44000,"p99_us":46000,"max_us":49000}]}"#,
    )
    .expect("s1");
    std::fs::write(
        &s2_path,
        r#"{"rows":[{"device_id":"rv_ofw1_signed","width":160,"height":120,"fps_x10":275,"avg_us":33000,"p50_us":32000,"p90_us":35000,"p99_us":37000,"max_us":39000}]}"#,
    )
    .expect("s2");
    let s1_art = Artifact {
        kind: ArtifactKind::parse("report"),
        object: store_a.put_file(&s1_path).expect("put s1").into(),
    };
    let s2_art = Artifact {
        kind: ArtifactKind::parse("report"),
        object: store_a.put_file(&s2_path).expect("put s2").into(),
    };
    let (trend_rep, trend_md) = evaluate_bench_trend(
        &sa,
        "ofw1-fleet",
        &[s1_art, s2_art],
        "v1,v2",
        5.0,
        5.0,
        &Ctx::new(),
    )
    .expect("bench trend");
    let trend: BenchTrendReport = serde_json::from_slice(
        &std::fs::read(trend_rep.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("trend json");
    assert_eq!(trend.format, BENCH_TREND_FORMAT);
    assert_eq!(trend.version, BENCH_TREND_VERSION);
    assert!(trend.passed);
    assert_eq!(trend.series[0].fps_x10_delta, 55);
    assert_eq!(trend.series[0].p99_us_delta, -9_000);
    let trend_md_text =
        std::fs::read_to_string(trend_md.object.path_in(&store_a).expect("in store")).expect("md");
    assert!(!trend_md_text.contains("min (us)"), "{trend_md_text}");

    let rv_ota_ver = Artifact {
        kind: ArtifactKind::parse("report"),
        object: store_a
            .put_file(&out_a["rv_ofw1_signed.ota_verify"])
            .expect("put ota ver")
            .into(),
    };
    let (pol, pol_md) = evaluate_fleet_policy(
        &sa,
        "ofw1-fleet",
        &[v2_budget, trend_rep, rv_ota_ver],
        "gaia.fleet-budget,gaia.bench-trend,gaia.ota-bundle-verify",
        true,
        &Ctx::new(),
    )
    .expect("fleet policy with bench-trend + ofw1");
    let pol_parsed: FleetPolicyReport = serde_json::from_slice(
        &std::fs::read(pol.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("pol json");
    assert!(pol_parsed.passed);
    assert_eq!(pol_parsed.passed_gates, 3);
    let pol_md_text =
        std::fs::read_to_string(pol_md.object.path_in(&store_a).expect("in store")).expect("md");
    assert!(
        pol_md_text.contains("`gaia.bench-trend` | PASS"),
        "{pol_md_text}"
    );
    assert!(pol_md_text.contains("ofw1=rv-node@v311"), "{pol_md_text}");
}

#[test]
fn flash_manifest_emits_in_signed_release_reproducibly_and_fails_closed_on_tamper() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let secret = SecretKey::from_seed(&[99; 32], [9, 7, 5, 3, 1, 8, 6, 4]);
    let pub_line = secret.public().to_line();
    let key_path = root.join("flash.key");
    std::fs::write(&key_path, secret.to_file().as_str()).expect("write key");

    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board arm");
    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board rv");

    std::fs::create_dir_all(root.join("components/fw-arm/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-arm/elf/app"),
        build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 512, 64, 128),
    )
    .expect("arm elf");
    std::fs::write(
        root.join("components/fw-arm/component.toml"),
        "version = 1\nname = \"fw-arm\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp arm");

    std::fs::create_dir_all(root.join("components/fw-rv/elf")).expect("mkdir");
    std::fs::write(
        root.join("components/fw-rv/elf/app"),
        build_sized_mcu_elf32(EM_RISCV, 0x4200_0000, 0x3FC8_0000, 640, 48, 128),
    )
    .expect("rv elf");
    std::fs::write(
        root.join("components/fw-rv/component.toml"),
        "version = 1\nname = \"fw-rv\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp rv");

    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");
    let hints_json = r#"{"*":{"baud":921600},"cortex_node":{"flash_offset_hex":"0x08000000","usb_match":[{"vid":"0x0483","pid":"0x3748"}]},"riscv_node":{"flash_offset_hex":"0x10000","usb_match":[{"vid":"0x303a","pid":"0x1001"}]}}"#;
    std::fs::write(
        root.join("product.toml"),
        format!(
            r#"version = 1
name = "flash-ready-fleet"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_rv = "components/fw-rv/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "cortex-m4"
target_triple = "thumbv7em-none-eabihf"
flash_size = "1mb"

[[images]]
name = "riscv_node"
board = "boards/rv-mcu/board.toml"
components = ["fw_rv"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "rv32-soc"
target_triple = "riscv32imac-unknown-none-elf"
flash_size = "16mb"
flash_mode = "dio"
flash_freq = "80mhz"

[[images]]
name = "fleet_ci"
board = "boards/rv-mcu/board.toml"
components = []
recipe = "firmware-fleet-ci"

[images.settings]
public_key = "{pub_line}"
key_env = "GAIA_TEST_FLASH_KEY"
trusted = "{pub_line}"
flash_hints = '{hints_json}'
"#
        ),
    )
    .expect("product");

    let run_build = |store: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .env("GAIA_TEST_FLASH_KEY", &key_path)
            .output()
            .expect("gaia build");
        assert!(
            out.status.success(),
            "build failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let out_a = run_build(&store_a_path);
    let out_b = run_build(&store_b_path);

    // Cross-store byte-reproducibility on flash-manifest.json, SHA256SUMS, signature, and release-verify.
    for key in [
        "fleet_ci.flash_manifest",
        "fleet_ci.sha256sums",
        "fleet_ci.sha256sums_signature",
        "fleet_ci.release_verify",
        "fleet_ci.policy_report",
    ] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "mismatch on {key}"
        );
    }

    // Verify flash-manifest.json is inside release/ AND listed in canonical SHA256SUMS!
    let rel_dir = &out_a["fleet_ci.release"];
    let fm_in_rel = std::fs::read(rel_dir.join(FLASH_MANIFEST_FILE)).expect("read release fm");
    assert_eq!(
        fm_in_rel,
        std::fs::read(&out_a["fleet_ci.flash_manifest"]).expect("read standalone fm")
    );
    let sums_text = std::fs::read_to_string(rel_dir.join("SHA256SUMS")).expect("sums");
    assert!(sums_text.contains("  flash-manifest.json\n"), "{sums_text}");

    let fm: FlashManifest = serde_json::from_slice(&fm_in_rel).expect("fm json");
    assert_eq!(fm.format, FLASH_MANIFEST_FORMAT);
    assert_eq!(fm.version, FLASH_MANIFEST_VERSION);
    assert_eq!(fm.product, "flash-ready-fleet");
    assert_eq!(fm.image_count, 2);
    assert_eq!(fm.images[0].name, "cortex_node");
    assert_eq!(fm.images[0].chip.as_deref(), Some("cortex-m4"));
    assert_eq!(fm.images[0].flash_offset_hex, "0x8000000");
    assert_eq!(fm.images[0].baud, Some(921_600));
    assert_eq!(
        fm.images[0].usb_match,
        vec![UsbMatch {
            vid: "0x0483".into(),
            pid: "0x3748".into()
        }]
    );
    assert_eq!(fm.images[1].name, "riscv_node");
    assert_eq!(fm.images[1].chip.as_deref(), Some("rv32-soc"));
    assert_eq!(fm.images[1].flash_offset_hex, "0x10000");
    assert_eq!(fm.images[1].flash_mode.as_deref(), Some("dio"));
    assert_eq!(
        fm.images[1].usb_match,
        vec![UsbMatch {
            vid: "0x303a".into(),
            pid: "0x1001".into()
        }]
    );

    // release-verify.json verified BOTH the minisign signature AND flash-manifest.json!
    let rel_ver: ReleaseVerifyReport = serde_json::from_slice(
        &std::fs::read(&out_a["fleet_ci.release_verify"]).expect("read rel_ver"),
    )
    .expect("rel_ver json");
    assert!(rel_ver.verified);
    assert!(rel_ver.signature_verified);
    assert!(rel_ver.flash_manifest_verified);
    assert_eq!(rel_ver.flash_manifest_image_count, Some(2));

    let pol_md =
        std::fs::read_to_string(&out_a["fleet_ci.policy_summary"]).expect("read policy md");
    assert!(pol_md.contains("flash_manifest=yes"), "{pol_md}");

    // Independent gaia.check.flash-manifest node verifies the release tree and feeds gaia.check.fleet-policy.
    let store_a = Store::open(&store_a_path).expect("store a");
    let sa = store_a_path.display().to_string();
    let rel_tree = Tree {
        object: store_a.put_tree(rel_dir).expect("put rel tree").into(),
        entries: Vec::new(),
    };
    let fm_ver_art =
        check_flash_manifest(&sa, rel_tree, None, &Ctx::new()).expect("check_flash_manifest");
    let fm_ver: FlashManifestVerifyReport = serde_json::from_slice(
        &std::fs::read(fm_ver_art.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("fm_ver json");
    assert_eq!(fm_ver.format, FLASH_VERIFY_FORMAT);
    assert_eq!(fm_ver.version, FLASH_VERIFY_VERSION);
    assert!(fm_ver.verified);
    assert_eq!(fm_ver.image_count, 2);

    let (pol2, pol2_md) = evaluate_fleet_policy(
        &sa,
        "flash-ready-fleet",
        &[fm_ver_art],
        "gaia.flash-manifest-verify",
        true,
        &Ctx::new(),
    )
    .expect("fleet policy with flash-manifest-verify");
    let pol2_parsed: FleetPolicyReport = serde_json::from_slice(
        &std::fs::read(pol2.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("pol2 json");
    assert!(pol2_parsed.passed);
    let pol2_md_text =
        std::fs::read_to_string(pol2_md.object.path_in(&store_a).expect("in store")).expect("md");
    assert!(
        pol2_md_text.contains("`gaia.flash-manifest-verify` | PASS"),
        "{pol2_md_text}"
    );

    // Fail-closed tamper proofs on a copied release directory:
    let copy_release = |dst: &Path| {
        std::fs::create_dir_all(dst.join("images")).expect("mkdir");
        for name in [
            "SHA256SUMS",
            "bundle-verify.json",
            "flash-manifest.json",
            "fleet-manifest.json",
            "fleet-summary.md",
            "images/cortex_node.bin",
            "images/riscv_node.bin",
        ] {
            gaia_store::copy_file(rel_dir.join(name), dst.join(name)).expect("copy");
        }
    };

    // 1) Single-bit flip in an image fails BOTH verify_release_dir AND verify_flash_manifest_in_tree!
    let tamper_img = root.join("tamper-img");
    copy_release(&tamper_img);
    let mut raw = std::fs::read(tamper_img.join("images/riscv_node.bin")).expect("read");
    raw[0] ^= 0x01;
    std::fs::write(tamper_img.join("images/riscv_node.bin"), &raw).expect("write");
    let sig_text = std::fs::read_to_string(&out_a["fleet_ci.sha256sums_signature"]).expect("sig");
    assert!(verify_release_dir(&tamper_img, Some(&sig_text), Some(&pub_line)).is_err());
    let fm_err = verify_flash_manifest_in_tree(&tamper_img, &fm_in_rel, "00")
        .expect_err("tampered image must fail flash manifest verification");
    assert!(fm_err.contains("SHA-256 mismatch"), "{fm_err}");

    // 2) Tampering flash-manifest.json (even if SHA256SUMS is recomputed unsigned!)
    //    STILL fails verify_release_dir fail-closed!
    let tamper_fm = root.join("tamper-fm");
    copy_release(&tamper_fm);
    let mut bad_fm = fm;
    bad_fm.images[0].crc32c = "00000000".into();
    let bad_fm_bytes = serde_json::to_vec_pretty(&bad_fm).expect("json");
    std::fs::write(tamper_fm.join(FLASH_MANIFEST_FILE), &bad_fm_bytes).expect("write bad fm");
    // Recompute SHA256SUMS with the tampered flash-manifest.json hash:
    let bad_fm_sha = gaia_store::Digest::of_bytes(&bad_fm_bytes).hex();
    let patched_sums: String = sums_text
        .lines()
        .map(|l| {
            if l.ends_with("  flash-manifest.json") {
                format!("{bad_fm_sha}  flash-manifest.json")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(tamper_fm.join("SHA256SUMS"), patched_sums).expect("write patched sums");
    let err_rel = verify_release_dir(&tamper_fm, None, None)
        .expect_err("tampered flash-manifest CRC must fail verify_release_dir");
    assert!(err_rel.contains("CRC-32C mismatch"), "{err_rel}");
}

#[test]
fn ota_manifest_and_esp_merged_gate_compose_in_signed_release_fail_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let secret = SecretKey::from_seed(&[55; 32], [5, 4, 3, 2, 1, 0, 9, 8]);
    let pub_line = secret.public().to_line();

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    // 1) Synthesize a deep-verifiable Espressif merged image (bootloader at 0x2000,
    //    MD5 partition table at 0x8000, standalone app with esp_app_desc_t at 0x10000).
    let app_bin = build_standalone_esp_ota_app(0x0017, "merged-ota", "4.0.0");
    let mut boot_bin = vec![0u8; 24];
    boot_bin[0] = 0xE9;
    boot_bin[1] = 1;
    boot_bin[2] = 0x02;
    boot_bin[3] = 0x20;
    boot_bin[4..8].copy_from_slice(&0x4000_1000u32.to_le_bytes());
    boot_bin[12..14].copy_from_slice(&0x0017u16.to_le_bytes());
    boot_bin[23] = 0;
    let boot_seg = [0x11u8; 64];
    boot_bin.extend_from_slice(&0x4000_1000u32.to_le_bytes());
    boot_bin.extend_from_slice(&(boot_seg.len() as u32).to_le_bytes());
    boot_bin.extend_from_slice(&boot_seg);
    let mut bxor = 0xEFu8;
    for b in boot_seg {
        bxor ^= b;
    }
    let bpad = (15 - (boot_bin.len() % 16)) % 16;
    boot_bin.resize(boot_bin.len() + bpad, 0);
    boot_bin.push(bxor);

    let mut merged = vec![0xFFu8; 0x10000 + app_bin.len()];
    merged[0x2000..0x2000 + boot_bin.len()].copy_from_slice(&boot_bin);
    let mut part = [0u8; 32];
    part[0] = 0xAA;
    part[1] = 0x50;
    part[2] = 0x00;
    part[3] = 0x00;
    part[4..8].copy_from_slice(&0x10000u32.to_le_bytes());
    part[8..12].copy_from_slice(&0x10_0000u32.to_le_bytes());
    part[12..19].copy_from_slice(b"factory");
    merged[0x8000..0x8020].copy_from_slice(&part);
    let mut md5_rec = [0xFFu8; 32];
    md5_rec[0] = 0xEB;
    md5_rec[1] = 0xEB;
    md5_rec[16..32].copy_from_slice(&md5_digest(&part));
    merged[0x8020..0x8040].copy_from_slice(&md5_rec);
    merged[0x10000..0x10000 + app_bin.len()].copy_from_slice(&app_bin);

    let merged_path = root.join("merged.bin");
    std::fs::write(&merged_path, &merged).expect("write merged");
    let raw_ota_path = root.join("app-raw.bin");
    std::fs::write(&raw_ota_path, &app_bin).expect("write raw app");

    let run_pipeline = |store: &Store, sp: &str| {
        let merged_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&merged_path).expect("put merged").into(),
        };
        let esp_merged_ver = check_esp_merged(
            sp,
            merged_art.clone(),
            "0x2000",
            0x0017,
            4 * 1024 * 1024,
            true,
            true,
            true,
            &Ctx::new(),
        )
        .expect("check_esp_merged");

        let raw_ota_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&raw_ota_path).expect("put raw app").into(),
        };
        let (ofw_app_art, _) = firmware_ota_header(
            sp,
            raw_ota_art,
            "node-ofw1",
            1,
            4,
            400,
            "trailer",
            &Ctx::new(),
        )
        .expect("ofw1 stamp");

        // Build FirmwareManifest + FirmwareBundle for the 2 images (merged + OFW1 OTA app).
        let mk_man = |img: &Artifact, chip: &str| {
            let p = img.object.path_in(store).expect("in store");
            let bytes = std::fs::read(&p).expect("read");
            let sha = gaia_store::Digest::of_bytes(&bytes).hex();
            let man = gaia_report::FirmwareManifest {
                format: gaia_report::FIRMWARE_FORMAT.into(),
                version: gaia_report::FIRMWARE_VERSION,
                target_triple: Some("riscv32imac-unknown-none-elf".into()),
                chip: Some(chip.into()),
                flash: None,
                elf: gaia_report::ElfManifestEntry {
                    path: "bin/app".into(),
                    sha256: "aa".repeat(32),
                    size_bytes: 1024,
                    text_bytes: 512,
                    rodata_bytes: 128,
                    data_bytes: 64,
                    bss_bytes: 64,
                    flash_bytes: 704,
                    ram_bytes: 128,
                },
                image: gaia_report::ImageManifestEntry {
                    kind: "bin".into(),
                    sha256: sha,
                    size_bytes: bytes.len() as u64,
                },
            };
            let mp = root.join(format!("man-{chip}.json"));
            std::fs::write(&mp, serde_json::to_vec_pretty(&man).expect("json")).expect("write");
            Artifact {
                kind: ArtifactKind::parse("manifest"),
                object: store.put_file(&mp).expect("put man").into(),
            }
        };
        let m1 = mk_man(&merged_art, "chip-merged");
        let m2 = mk_man(&ofw_app_art, "chip-ota");
        let (bun, sum) = bundle_manifests(
            sp,
            "atlas-orion-fleet",
            "factory_img,ota_img",
            &[m1, m2],
            &Ctx::new(),
        )
        .expect("bundle");
        let bun_ver = verify_firmware_bundle(
            sp,
            &bun,
            "factory_img,ota_img",
            &[merged_art.clone(), ofw_app_art.clone()],
            0,
            0,
            &Ctx::new(),
        )
        .expect("verify bundle");
        let flash_man = build_flash_manifest_artifact(
            sp,
            &bun,
            "factory_img,ota_img",
            &[merged_art.clone(), ofw_app_art.clone()],
            "",
            &Ctx::new(),
        )
        .expect("flash manifest");
        let ota_man = build_ota_manifest_artifact(
            sp,
            &bun,
            "factory_img,ota_img",
            &[merged_art.clone(), ofw_app_art.clone()],
            "4.0.0",
            4096,
            r#"{"ota_img":{"min_bootloader_rev":2,"require_ofw1":true}}"#,
            &Ctx::new(),
        )
        .expect("ota manifest");

        let (rel_tree, sums_art) = build_firmware_release_full(
            sp,
            &bun,
            &sum,
            &bun_ver,
            "factory_img,ota_img",
            &[merged_art, ofw_app_art],
            None,
            Some(&flash_man),
            Some(&ota_man),
            &Ctx::new(),
        )
        .expect("release full");

        // Sign SHA256SUMS deterministically and verify the full release tree.
        let sums_bytes =
            std::fs::read(sums_art.object.path_in(store).expect("sums in store")).expect("read");
        let sig = secret.sign(&sums_bytes, "signed release");
        let sig_path = root.join("SHA256SUMS.minisig");
        std::fs::write(&sig_path, sig.as_str()).expect("write sig");
        let sig_art = Artifact {
            kind: ArtifactKind::parse("signature"),
            object: store.put_file(&sig_path).expect("put sig").into(),
        };

        let rel_ver = check_release_verify(
            sp,
            rel_tree.clone(),
            Some(&sig_art),
            Some(&pub_line),
            &Ctx::new(),
        )
        .expect("check_release_verify");
        let ota_ver = check_ota_manifest(sp, rel_tree.clone(), None, &Ctx::new())
            .expect("check_ota_manifest");
        let (pol, pol_md) = evaluate_fleet_policy(
            sp,
            "atlas-orion-fleet",
            &[esp_merged_ver.clone(), ota_ver.clone(), rel_ver.clone()],
            "gaia.esp-merged-verify,gaia.ota-manifest-verify,gaia.release-verify",
            true,
            &Ctx::new(),
        )
        .expect("fleet policy");

        (rel_tree, esp_merged_ver, ota_ver, rel_ver, pol, pol_md)
    };

    let (rel_a, esp_a, ota_a, rv_a, pol_a, md_a) = run_pipeline(&store_a, &sa);
    let (rel_b, esp_b, ota_b, rv_b, pol_b, md_b) = run_pipeline(&store_b, &sb);

    // Cross-store reproducibility across every single artifact and tree!
    assert_eq!(rel_a.object, rel_b.object);
    assert_eq!(esp_a.object, esp_b.object);
    assert_eq!(ota_a.object, ota_b.object);
    assert_eq!(rv_a.object, rv_b.object);
    assert_eq!(pol_a.object, pol_b.object);
    assert_eq!(md_a.object, md_b.object);

    let esp_rep: EspMergedVerifyReport = serde_json::from_slice(
        &std::fs::read(esp_a.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("esp json");
    assert_eq!(esp_rep.format, ESP_MERGED_VERIFY_FORMAT);
    assert_eq!(esp_rep.version, ESP_MERGED_VERIFY_VERSION);
    assert!(esp_rep.verified);
    assert_eq!(esp_rep.bootloader_offset_hex, "0x2000");

    let ota_rep: OtaCatalogVerifyReport = serde_json::from_slice(
        &std::fs::read(ota_a.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("ota json");
    assert_eq!(ota_rep.format, OTA_CATALOG_VERIFY_FORMAT);
    assert_eq!(ota_rep.version, OTA_CATALOG_VERIFY_VERSION);
    assert!(ota_rep.verified);
    assert_eq!(ota_rep.entry_count, 2);
    assert_eq!(ota_rep.ofw1_count, 1);

    let rel_rep: ReleaseVerifyReport = serde_json::from_slice(
        &std::fs::read(rv_a.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("rv json");
    assert!(rel_rep.verified);
    assert!(rel_rep.signature_verified);
    assert!(rel_rep.flash_manifest_verified);
    assert!(rel_rep.ota_manifest_verified);
    assert_eq!(rel_rep.ota_manifest_entry_count, Some(2));

    let md_text =
        std::fs::read_to_string(md_a.object.path_in(&store_a).expect("in store")).expect("md");
    assert!(
        md_text.contains("`gaia.esp-merged-verify` | PASS"),
        "{md_text}"
    );
    assert!(
        md_text.contains("`gaia.ota-manifest-verify` | PASS"),
        "{md_text}"
    );
    assert!(
        md_text.contains("flash_manifest=yes, ota_manifest=yes"),
        "{md_text}"
    );

    // Fail-closed tamper: mutating ota-manifest.json's OFW1 firmware_version even
    // after recomputing unsigned SHA256SUMS STILL fails verify_release_dir!
    let rel_src = rel_a.object.path_in(&store_a).expect("rel in store");
    let tamper_dir = root.join("tamper-ota-cat");
    std::fs::create_dir_all(tamper_dir.join("images")).expect("mkdir");
    for name in [
        "SHA256SUMS",
        "bundle-verify.json",
        "flash-manifest.json",
        "fleet-manifest.json",
        "fleet-summary.md",
        "ota-manifest.json",
        "images/factory_img.bin",
        "images/ota_img.bin",
    ] {
        gaia_store::copy_file(rel_src.join(name), tamper_dir.join(name)).expect("copy");
    }
    let mut cat: OtaCatalog = serde_json::from_slice(
        &std::fs::read(tamper_dir.join(OTA_CATALOG_FILE)).expect("read cat"),
    )
    .expect("cat json");
    assert_eq!(cat.format, OTA_CATALOG_FORMAT);
    assert_eq!(cat.version, OTA_CATALOG_VERSION);
    let ota_entry = cat
        .entries
        .iter_mut()
        .find(|e| e.name == "ota_img")
        .expect("ota_img");
    ota_entry.ofw1.as_mut().expect("ofw1").firmware_version = 9999;
    let bad_cat_bytes = serde_json::to_vec_pretty(&cat).expect("json");
    std::fs::write(tamper_dir.join(OTA_CATALOG_FILE), &bad_cat_bytes).expect("write");
    let bad_sha = gaia_store::Digest::of_bytes(&bad_cat_bytes).hex();
    let orig_sums = std::fs::read_to_string(tamper_dir.join("SHA256SUMS")).expect("sums");
    let patched_sums: String = orig_sums
        .lines()
        .map(|l| {
            if l.ends_with("  ota-manifest.json") {
                format!("{bad_sha}  ota-manifest.json")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(tamper_dir.join("SHA256SUMS"), patched_sums).expect("write sums");
    let err = verify_release_dir(&tamper_dir, None, None)
        .expect_err("tampered ota-manifest OFW1 must fail verify_release_dir");
    assert!(err.contains("OFW1 metadata mismatch"), "{err}");
    assert!(verify_ota_manifest_in_tree(&tamper_dir, &bad_cat_bytes, "00").is_err());
}

#[test]
fn section_map_release_diff_and_dark_mode_release_html_reproduce_across_stores() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    let elf_v1_dir = root.join("elf-v1/bin");
    let elf_v2_dir = root.join("elf-v2/bin");
    std::fs::create_dir_all(&elf_v1_dir).expect("mkdir v1");
    std::fs::create_dir_all(&elf_v2_dir).expect("mkdir v2");
    let elf_v1 = build_sized_mcu_elf32(EM_RISCV, 0x4200_0000, 0x3FC8_0000, 512, 64, 128);
    let elf_v2 = build_sized_mcu_elf32(EM_RISCV, 0x4200_0000, 0x3FC8_0000, 1024, 64, 128);
    std::fs::write(elf_v1_dir.join("app"), &elf_v1).expect("write v1");
    std::fs::write(elf_v2_dir.join("app"), &elf_v2).expect("write v2");

    let img_v1_path = root.join("fw-v1.bin");
    let img_v2_path = root.join("fw-v2.bin");
    std::fs::write(&img_v1_path, vec![0x42u8; 640]).expect("img v1");
    std::fs::write(&img_v2_path, vec![0x43u8; 1152]).expect("img v2");

    let bench_s1 = root.join("b1.json");
    let bench_s2 = root.join("b2.json");
    std::fs::write(
        &bench_s1,
        r#"{"rows":[{"device_id":"rv_node","width":160,"height":120,"fps_x10":200,"avg_us":45000,"p50_us":44000,"p90_us":47000,"p99_us":49000,"max_us":52000}]}"#,
    )
    .expect("b1");
    std::fs::write(
        &bench_s2,
        r#"{"rows":[{"device_id":"rv_node","width":160,"height":120,"fps_x10":260,"avg_us":35000,"p50_us":34000,"p90_us":37000,"p99_us":39000,"max_us":42000}]}"#,
    )
    .expect("b2");

    let run = |store: &Store, sp: &str| {
        let tree_v1 = Tree {
            object: store.put_tree(&root.join("elf-v1")).expect("put v1").into(),
            entries: Vec::new(),
        };
        let tree_v2 = Tree {
            object: store.put_tree(&root.join("elf-v2")).expect("put v2").into(),
            entries: Vec::new(),
        };
        let (smap_v1, _smap_md1) =
            firmware_section_map(sp, tree_v1.clone(), "", 15, &Ctx::new()).expect("smap v1");
        let (smap_v2, _smap_md2) =
            firmware_section_map(sp, tree_v2.clone(), "", 15, &Ctx::new()).expect("smap v2");

        let (sz_v1, _) = gaia_size::size_elf(
            sp,
            tree_v1,
            "",
            "riscv32imac-unknown-none-elf",
            "",
            "",
            "",
            0,
            0,
            "",
            10,
            &Ctx::new(),
        )
        .expect("sz v1");
        let (sz_v2, _) = gaia_size::size_elf(
            sp,
            tree_v2,
            "",
            "riscv32imac-unknown-none-elf",
            "",
            "",
            "",
            0,
            0,
            "",
            10,
            &Ctx::new(),
        )
        .expect("sz v2");

        let no_caps = FleetBudgetCaps {
            max_flash_growth_bytes: -1,
            max_ram_growth_bytes: -1,
            max_total_flash_growth_bytes: -1,
            max_total_ram_growth_bytes: -1,
            max_pct_growth: -1.0,
        };
        let (bud_v1, _) = evaluate_fleet_budget(
            sp,
            "html-fleet",
            "rv_node",
            &[sz_v1],
            None,
            no_caps,
            &Ctx::new(),
        )
        .expect("bud v1");
        let (bud_v2, _) = evaluate_fleet_budget(
            sp,
            "html-fleet",
            "rv_node",
            &[sz_v2],
            Some(&bud_v1),
            no_caps,
            &Ctx::new(),
        )
        .expect("bud v2");

        let make_rel = |img_path: &Path, smap: &Artifact, ver_str: &str, flash_b: u64| {
            let img_art = Artifact {
                kind: ArtifactKind::parse("bin"),
                object: store.put_file(img_path).expect("put img").into(),
            };
            let (ofw_img, _) = firmware_ota_header(
                sp,
                img_art,
                "rv_node",
                1,
                3,
                if ver_str == "1.0.0" { 10 } else { 20 },
                "trailer",
                &Ctx::new(),
            )
            .expect("ofw");
            let ofw_bytes =
                std::fs::read(ofw_img.object.path_in(store).expect("in store")).expect("read");
            let ofw_sha = gaia_store::Digest::of_bytes(&ofw_bytes).hex();
            let man = gaia_report::FirmwareManifest {
                format: gaia_report::FIRMWARE_FORMAT.into(),
                version: gaia_report::FIRMWARE_VERSION,
                target_triple: Some("riscv32imac-unknown-none-elf".into()),
                chip: Some("rv32-soc".into()),
                flash: None,
                elf: gaia_report::ElfManifestEntry {
                    path: "bin/app".into(),
                    sha256: "cc".repeat(32),
                    size_bytes: 2048,
                    text_bytes: flash_b - 64,
                    rodata_bytes: 0,
                    data_bytes: 64,
                    bss_bytes: 128,
                    flash_bytes: flash_b,
                    ram_bytes: 192,
                },
                image: gaia_report::ImageManifestEntry {
                    kind: "bin".into(),
                    sha256: ofw_sha,
                    size_bytes: ofw_bytes.len() as u64,
                },
            };
            let mp = root.join(format!("man-{ver_str}.json"));
            std::fs::write(&mp, serde_json::to_vec_pretty(&man).expect("json")).expect("write");
            let man_art = Artifact {
                kind: ArtifactKind::parse("manifest"),
                object: store.put_file(&mp).expect("put man").into(),
            };
            let (bun, sum) = bundle_manifests(sp, "html-fleet", "rv_node", &[man_art], &Ctx::new())
                .expect("bundle");
            let bun_ver = verify_firmware_bundle(
                sp,
                &bun,
                "rv_node",
                std::slice::from_ref(&ofw_img),
                0,
                0,
                &Ctx::new(),
            )
            .expect("verify bun");
            let flash_man = build_flash_manifest_artifact(
                sp,
                &bun,
                "rv_node",
                std::slice::from_ref(&ofw_img),
                r#"{"rv_node":{"usb_match":[{"vid":"0x303a","pid":"0x1001"}]}}"#,
                &Ctx::new(),
            )
            .expect("flash man");
            let ota_man = build_ota_manifest_artifact(
                sp,
                &bun,
                "rv_node",
                std::slice::from_ref(&ofw_img),
                ver_str,
                256,
                "",
                &Ctx::new(),
            )
            .expect("ota man");
            let (rel, _) = build_firmware_release_with_section_map(
                sp,
                &bun,
                &sum,
                &bun_ver,
                "rv_node",
                &[ofw_img],
                None,
                Some(&flash_man),
                Some(&ota_man),
                Some(smap),
                &Ctx::new(),
            )
            .expect("release");
            rel
        };

        let rel_v1 = make_rel(&img_v1_path, &smap_v1, "1.0.0", 576);
        let rel_v2 = make_rel(&img_v2_path, &smap_v2, "2.0.0", 1088);
        let rel_ver = check_release_verify(sp, rel_v2.clone(), None, None, &Ctx::new())
            .expect("release verify");
        let (rdiff, rdiff_md, _rdiff_deltas) =
            report_release_diff(sp, rel_v1, rel_v2.clone(), &Ctx::new()).expect("release diff");

        let b1_art = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store.put_file(&bench_s1).expect("put b1").into(),
        };
        let b2_art = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store.put_file(&bench_s2).expect("put b2").into(),
        };
        let (trend, _) = evaluate_bench_trend(
            sp,
            "html-fleet",
            &[b1_art, b2_art],
            "v1,v2",
            5.0,
            5.0,
            &Ctx::new(),
        )
        .expect("bench trend");

        let (pol, _) = evaluate_fleet_policy(
            sp,
            "html-fleet",
            &[rel_ver.clone(), bud_v2.clone(), trend.clone()],
            "gaia.release-verify,gaia.fleet-budget,gaia.bench-trend",
            true,
            &Ctx::new(),
        )
        .expect("policy");

        let html = report_release_html(
            sp,
            rel_v2,
            Some(&pol),
            Some(&bud_v2),
            None, // auto-loaded from release/section-map.json!
            Some(&trend),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &Ctx::new(),
        )
        .expect("release html");

        (smap_v2, rel_ver, rdiff, rdiff_md, html)
    };

    let (sm_a, rv_a, rd_a, rdmd_a, html_a) = run(&store_a, &sa);
    let (sm_b, rv_b, rd_b, rdmd_b, html_b) = run(&store_b, &sb);

    // Byte-for-byte cross-store reproducibility across section-map, release-diff, and release-report.html!
    assert_eq!(sm_a.object, sm_b.object);
    assert_eq!(rv_a.object, rv_b.object);
    assert_eq!(rd_a.object, rd_b.object);
    assert_eq!(rdmd_a.object, rdmd_b.object);
    assert_eq!(html_a.object, html_b.object);

    let sm: SectionMapReport = serde_json::from_slice(
        &std::fs::read(sm_a.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("smap json");
    assert_eq!(sm.format, SECTION_MAP_FORMAT);
    assert_eq!(sm.version, SECTION_MAP_VERSION);
    assert_eq!(sm.text_bytes, 1024);

    let rv: ReleaseVerifyReport = serde_json::from_slice(
        &std::fs::read(rv_a.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("rv json");
    assert!(rv.verified);
    assert!(rv.flash_manifest_verified);
    assert!(rv.ota_manifest_verified);
    assert!(rv.section_map_verified);

    let rd: ReleaseDiffReport = serde_json::from_slice(
        &std::fs::read(rd_a.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("rd json");
    assert_eq!(rd.section_map_status, SbomPresenceChange::Compared);
    assert_eq!(rd.section_map_crates.len(), 1);
    assert_eq!(rd.section_map_crates[0].text_delta, 512);
    assert_eq!(rd.section_map_crates[0].flash_delta, 512);
    let rd_md = std::fs::read_to_string(rdmd_a.object.path_in(&store_a).expect("in store"))
        .expect("read rd md");
    assert!(rd_md.contains("## Section Map Crate Deltas"), "{rd_md}");

    let html_text = std::fs::read_to_string(html_a.object.path_in(&store_a).expect("in store"))
        .expect("read html");
    assert!(html_text.contains("<!DOCTYPE html>"));
    assert!(html_text.contains("#0d1117"));
    assert!(html_text.contains("POLICY PASS (3/3)"));
    assert!(html_text.contains("ELF Section Map"));
    assert!(html_text.contains("Flash Manifest"));
    assert!(html_text.contains("0x303a:0x1001"));
    assert!(html_text.contains("OTA Manifest"));
    assert!(html_text.contains("rv_node@v20"));
    assert!(html_text.contains("Multi-MCU Benchmark Trend (AVG / P50 / P90 / P99 / MAX)"));
    assert!(!html_text.contains("MIN (us)"));
    assert!(!html_text.contains("min (us)"));
    assert!(!html_text.contains("http://"));
    assert!(!html_text.contains("https://"));
    assert!(!html_text.contains(&root.display().to_string()));
}

#[test]
fn elf_repro_and_clip_bundle_gates_verify_and_aggregate_into_fleet_policy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let build_elf_with_comment = |text: &[u8], rodata: &[u8], comment: &[u8]| -> Vec<u8> {
        let mut shstrtab = vec![0u8];
        let mut add = |s: &str| -> u32 {
            let off = shstrtab.len() as u32;
            shstrtab.extend_from_slice(s.as_bytes());
            shstrtab.push(0);
            off
        };
        let n_text = add(".text");
        let n_rodata = add(".rodata");
        let n_comment = add(".comment");
        let n_shstrtab = add(".shstrtab");

        let mut out = vec![0u8; 52 + 32];
        let off_text = out.len() as u32;
        out.extend_from_slice(text);
        let off_rodata = out.len() as u32;
        out.extend_from_slice(rodata);
        let load_end = out.len() as u32;
        let off_comment = out.len() as u32;
        out.extend_from_slice(comment);
        let off_shstrtab = out.len() as u32;
        out.extend_from_slice(&shstrtab);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let shoff = out.len() as u32;

        // 0: NULL, 1: .text, 2: .rodata, 3: .comment, 4: .shstrtab
        let shdrs: [[u32; 6]; 5] = [
            [0, 0, 0, 0, 0, 0],
            [n_text, 1, 0x6, 0x4200_0000, off_text, text.len() as u32],
            [
                n_rodata,
                1,
                0x2,
                0x4200_0000 + text.len() as u32,
                off_rodata,
                rodata.len() as u32,
            ],
            [n_comment, 1, 0x0, 0, off_comment, comment.len() as u32],
            [n_shstrtab, 3, 0x0, 0, off_shstrtab, shstrtab.len() as u32],
        ];
        for [name, kind, flags, addr, off, size] in shdrs {
            out.extend_from_slice(&name.to_le_bytes());
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&addr.to_le_bytes());
            out.extend_from_slice(&off.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&4u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
        }

        let mut hdr = Vec::with_capacity(52);
        hdr.extend_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        hdr.extend_from_slice(&2u16.to_le_bytes());
        hdr.extend_from_slice(&EM_RISCV.to_le_bytes());
        hdr.extend_from_slice(&1u32.to_le_bytes());
        hdr.extend_from_slice(&0x4200_0000u32.to_le_bytes());
        hdr.extend_from_slice(&52u32.to_le_bytes());
        hdr.extend_from_slice(&shoff.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&52u16.to_le_bytes());
        hdr.extend_from_slice(&32u16.to_le_bytes());
        hdr.extend_from_slice(&1u16.to_le_bytes());
        hdr.extend_from_slice(&40u16.to_le_bytes());
        hdr.extend_from_slice(&(shdrs.len() as u16).to_le_bytes());
        hdr.extend_from_slice(&4u16.to_le_bytes());
        out[..52].copy_from_slice(&hdr);

        let load_len = load_end - off_text;
        let mut ph = Vec::with_capacity(32);
        ph.extend_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        ph.extend_from_slice(&off_text.to_le_bytes());
        ph.extend_from_slice(&0x4200_0000u32.to_le_bytes());
        ph.extend_from_slice(&0x4200_0000u32.to_le_bytes());
        ph.extend_from_slice(&load_len.to_le_bytes());
        ph.extend_from_slice(&load_len.to_le_bytes());
        ph.extend_from_slice(&5u32.to_le_bytes());
        ph.extend_from_slice(&4u32.to_le_bytes());
        out[52..84].copy_from_slice(&ph);
        out
    };

    let text = vec![0x13u8; 512];
    let rodata = vec![0x5Au8; 128];
    let elf_a_path = root.join("build-a.elf");
    let elf_b_path = root.join("build-b.elf");
    let elf_drift_path = root.join("build-drift.elf");
    std::fs::write(
        &elf_a_path,
        build_elf_with_comment(&text, &rodata, b"ci-host-1"),
    )
    .expect("w a");
    std::fs::write(
        &elf_b_path,
        build_elf_with_comment(&text, &rodata, b"ci-host-2"),
    )
    .expect("w b");
    let mut drift_text = text.clone();
    drift_text[123] ^= 0x80;
    std::fs::write(
        &elf_drift_path,
        build_elf_with_comment(&drift_text, &rodata, b"ci-host-2"),
    )
    .expect("w drift");

    // Raw 160x120 R8 clip (2 frames = 38,400 B), 64x48 RGGB clip (2 frames = 6,144 B),
    // and 64x48 BTC4X4 clip (16x12 = 192 blocks * 4 B = 768 B/frame, 2 frames = 1,536 B).
    let r8_path = root.join("corridor_r8.bin");
    let r8_bytes: Vec<u8> = (0..(160 * 120 * 2))
        .map(|i| ((i * 37 + 11) & 0xFF) as u8)
        .collect();
    std::fs::write(&r8_path, &r8_bytes).expect("w r8");

    let rggb_path = root.join("sensor_rggb.bin");
    let rggb_bytes: Vec<u8> = (0..(64 * 48 * 2))
        .map(|i| ((i * 17 + 3) & 0xFF) as u8)
        .collect();
    std::fs::write(&rggb_path, &rggb_bytes).expect("w rggb");

    let btc_path = root.join("tags_btc4x4.bin");
    let btc_bytes: Vec<u8> = (0..(768 * 2))
        .map(|i| ((i * 53 + 19) & 0xFF) as u8)
        .collect();
    std::fs::write(&btc_path, &btc_bytes).expect("w btc");

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    let run = |store: &Store, sp: &str| {
        let a_elf = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store.put_file(&elf_a_path).expect("put a").into(),
        };
        let b_elf = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store.put_file(&elf_b_path).expect("put b").into(),
        };
        let (repro_rep, repro_md) = check_elf_repro(
            sp,
            a_elf,
            b_elf,
            ".debug_*,.comment",
            true,
            true,
            &Ctx::new(),
        )
        .expect("elf repro pass");

        let r8_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&r8_path).expect("put r8").into(),
        };
        let (r8_bun, r8_man) = firmware_clip_bundle(
            sp,
            r8_art,
            "corridor-r8",
            160,
            120,
            "r8",
            2,
            300,
            &Ctx::new(),
        )
        .expect("r8 bundle");
        let exp_name = "corridor-r8".to_string();
        let exp_fc = "R8".to_string();
        let r8_ver = check_clip_bundle(
            sp,
            r8_bun.clone(),
            Some(&exp_name),
            Some(&exp_fc),
            160,
            120,
            &Ctx::new(),
        )
        .expect("r8 verify");

        let rggb_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&rggb_path).expect("put rggb").into(),
        };
        let (rggb_bun, _) = firmware_clip_bundle(
            sp,
            rggb_art,
            "sensor-rggb",
            64,
            48,
            "RGGB",
            2,
            600,
            &Ctx::new(),
        )
        .expect("rggb bundle");
        let exp_rggb = "RGGB".to_string();
        check_clip_bundle(sp, rggb_bun, None, Some(&exp_rggb), 64, 48, &Ctx::new())
            .expect("rggb verify");

        let btc_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&btc_path).expect("put btc").into(),
        };
        let (btc_bun, _) = firmware_clip_bundle(
            sp,
            btc_art,
            "tags-btc4x4",
            64,
            48,
            "btc4x4",
            2,
            1200,
            &Ctx::new(),
        )
        .expect("btc bundle");
        let exp_btc = "BTC4X4".to_string();
        check_clip_bundle(sp, btc_bun, None, Some(&exp_btc), 64, 48, &Ctx::new())
            .expect("btc verify");

        let (pol, pol_md) = evaluate_fleet_policy(
            sp,
            "repro-and-clip-fleet",
            &[repro_rep.clone(), r8_ver.clone()],
            "gaia.elf-repro,gaia.clip-bundle-verify",
            true,
            &Ctx::new(),
        )
        .expect("fleet policy pass");

        (repro_rep, repro_md, r8_bun, r8_man, r8_ver, pol, pol_md)
    };

    let (rep_a, rep_md_a, bun_a, man_a, ver_a, pol_a, pol_md_a) = run(&store_a, &sa);
    let (rep_b, rep_md_b, bun_b, man_b, ver_b, pol_b, pol_md_b) = run(&store_b, &sb);

    // Byte-for-byte cross-store reproducibility across every emitted artifact!
    assert_eq!(rep_a.object, rep_b.object);
    assert_eq!(rep_md_a.object, rep_md_b.object);
    assert_eq!(bun_a.object, bun_b.object);
    assert_eq!(man_a.object, man_b.object);
    assert_eq!(ver_a.object, ver_b.object);
    assert_eq!(pol_a.object, pol_b.object);
    assert_eq!(pol_md_a.object, pol_md_b.object);

    let repro: ElfReproReport = serde_json::from_slice(
        &std::fs::read(rep_a.object.path_in(&store_a).expect("in store")).expect("read repro"),
    )
    .expect("parse repro");
    assert_eq!(repro.format, ELF_REPRO_FORMAT);
    assert_eq!(repro.version, ELF_REPRO_VERSION);
    assert!(repro.reproducible);
    assert!(!repro.whole_file_identical);
    assert_eq!(repro.load_segments_identical, Some(true));
    assert_eq!(repro.diff_sections, 0);
    assert_eq!(repro.ignored_diff_sections, 1);
    assert!(
        repro
            .sections
            .iter()
            .any(|s| s.name == ".comment" && s.status == SectionReproStatus::IgnoredDiff)
    );

    let man: ClipManifest = serde_json::from_slice(
        &std::fs::read(man_a.object.path_in(&store_a).expect("in store")).expect("read man"),
    )
    .expect("parse clip manifest");
    assert_eq!(man.format, CLIP_BUNDLE_FORMAT);
    assert_eq!(man.version, CLIP_BUNDLE_VERSION);
    assert_eq!(man.frame_count, 2);
    assert_eq!(man.frame_bytes, 160 * 120);
    assert_eq!(man.frames.len(), 2);

    let clip_ver: ClipVerifyReport = serde_json::from_slice(
        &std::fs::read(ver_a.object.path_in(&store_a).expect("in store")).expect("read ver"),
    )
    .expect("parse clip verify");
    assert_eq!(clip_ver.format, CLIP_VERIFY_FORMAT);
    assert_eq!(clip_ver.version, CLIP_VERIFY_VERSION);
    assert!(clip_ver.verified);

    let pol: FleetPolicyReport = serde_json::from_slice(
        &std::fs::read(pol_a.object.path_in(&store_a).expect("in store")).expect("read pol"),
    )
    .expect("parse policy");
    assert_eq!(pol.format, FLEET_POLICY_FORMAT);
    assert_eq!(pol.version, FLEET_POLICY_VERSION);
    assert!(pol.passed);
    assert_eq!(pol.passed_gates, 2);
    assert_eq!(pol.failed_gates, 0);
    let pol_md = std::fs::read_to_string(pol_md_a.object.path_in(&store_a).expect("in store"))
        .expect("read pol md");
    assert!(pol_md.contains("PASS (2/2 gates passed"), "{pol_md}");
    assert!(
        pol_md.contains("corridor-r8 (160x120 R8, 2 frames @ 30.0 fps)"),
        "{pol_md}"
    );
    assert!(
        pol_md.contains("3/4 sections identical, 1 ignored"),
        "{pol_md}"
    );
    assert!(!pol_md.contains(&root.display().to_string()));

    // Fail-closed: 1-bit .text drift fails gaia.check.elf-repro AND fails gaia.check.fleet-policy!
    let a_elf = Artifact {
        kind: ArtifactKind::parse("elf"),
        object: store_a.put_file(&elf_a_path).expect("put a").into(),
    };
    let drift_elf = Artifact {
        kind: ArtifactKind::parse("elf"),
        object: store_a.put_file(&elf_drift_path).expect("put d").into(),
    };
    let err_repro = check_elf_repro(
        &sa,
        a_elf.clone(),
        drift_elf.clone(),
        ".debug_*,.comment",
        true,
        true,
        &Ctx::new(),
    )
    .expect_err("1-bit .text drift must fail closed");
    assert!(err_repro.to_string().contains(".text"), "{err_repro}");

    let (drift_rep, _) = check_elf_repro(
        &sa,
        a_elf,
        drift_elf,
        ".debug_*,.comment",
        true,
        false,
        &Ctx::new(),
    )
    .expect("non-fatal drift report");
    let err_pol = evaluate_fleet_policy(
        &sa,
        "repro-and-clip-fleet",
        &[drift_rep, ver_a],
        "gaia.elf-repro,gaia.clip-bundle-verify",
        true,
        &Ctx::new(),
    )
    .expect_err("failing elf-repro must fail fleet policy");
    assert!(err_pol.to_string().contains("gaia.elf-repro"), "{err_pol}");

    // Fail-closed: single-bit tamper in bundled R8 clip fails verify_clip_bundle_dir!
    let tamper_dir = root.join("tampered-clip");
    std::fs::create_dir_all(&tamper_dir).expect("mkdir tamper");
    let src_bun = bun_a.object.path_in(&store_a).expect("bun in store");
    gaia_store::copy_file(src_bun.join("frames.bin"), tamper_dir.join("frames.bin"))
        .expect("copy bin");
    gaia_store::copy_file(
        src_bun.join("clip-manifest.json"),
        tamper_dir.join("clip-manifest.json"),
    )
    .expect("copy man");
    let mut raw = std::fs::read(tamper_dir.join("frames.bin")).expect("read raw");
    raw[20_000] ^= 0x01;
    std::fs::write(tamper_dir.join("frames.bin"), raw).expect("write tampered");
    let err_clip = verify_clip_bundle_dir(&tamper_dir, None, None, None, None)
        .expect_err("tampered clip frame must fail");
    assert!(err_clip.contains("SHA-256 mismatch"), "{err_clip}");
}

#[test]
fn release_with_clip_repro_dark_html_and_cross_target_fleet_matrix_reproduce_across_stores() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let arm_elf = build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 512, 64, 128);
    let rv_elf = build_sized_mcu_elf32(EM_RISCV, 0x4200_0000, 0x3FC8_0000, 1024, 128, 256);
    let arm_elf_path = root.join("arm.elf");
    let rv_elf_path = root.join("rv.elf");
    std::fs::write(&arm_elf_path, &arm_elf).expect("write arm elf");
    std::fs::write(&rv_elf_path, &rv_elf).expect("write rv elf");

    let arm_img_path = root.join("arm.bin");
    let rv_img_path = root.join("rv.bin");
    std::fs::write(&arm_img_path, vec![0xAAu8; 640]).expect("write arm bin");
    std::fs::write(&rv_img_path, vec![0x55u8; 1152]).expect("write rv bin");

    // 160x120 R8 clip (2 frames = 38,400 B)
    let r8_path = root.join("corridor.bin");
    let r8_raw: Vec<u8> = (0..(160 * 120 * 2))
        .map(|i| ((i * 13 + 5) & 0xFF) as u8)
        .collect();
    std::fs::write(&r8_path, &r8_raw).expect("write r8");

    // Multi-MCU bench snapshots (v1 -> v2, strictly omitting `min`)
    let bench_v1 = root.join("bench-v1.json");
    let bench_v2 = root.join("bench-v2.json");
    std::fs::write(
        &bench_v1,
        r#"[
          {"board":"arm_node","width":160,"height":120,"fourcc":"R8","fps":32.0,"avg_us":31250,"p50_us":31000,"p90_us":32500,"p99_us":34000,"max_us":35000,"sram_headroom_kb":96},
          {"board":"rv_node","width":160,"height":120,"fourcc":"R8","fps":40.0,"avg_us":25000,"p50_us":24500,"p90_us":26000,"p99_us":27500,"max_us":29000,"sram_headroom_kb":180}
        ]"#,
    )
    .expect("write bench v1");
    std::fs::write(
        &bench_v2,
        r#"[
          {"board":"arm_node","width":160,"height":120,"fourcc":"R8","fps":35.5,"avg_us":28160,"p50_us":28000,"p90_us":29200,"p99_us":30500,"max_us":31800,"sram_headroom_kb":104},
          {"board":"rv_node","width":160,"height":120,"fourcc":"R8","fps":44.0,"avg_us":22720,"p50_us":22500,"p90_us":23800,"p99_us":25000,"max_us":26400,"sram_headroom_kb":192}
        ]"#,
    )
    .expect("write bench v2");

    let store_a_path = root.join("a/store");
    let store_b_path = root.join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    let run = |store: &Store, sp: &str, reverse_maps: bool| {
        let arm_elf_art = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store.put_file(&arm_elf_path).expect("put arm elf").into(),
        };
        let rv_elf_art = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store.put_file(&rv_elf_path).expect("put rv elf").into(),
        };
        let arm_dir = root.join("tree-arm");
        let rv_dir = root.join("tree-rv");
        std::fs::create_dir_all(&arm_dir).expect("mkdir arm");
        std::fs::create_dir_all(&rv_dir).expect("mkdir rv");
        gaia_store::copy_file(&arm_elf_path, arm_dir.join("app.elf")).expect("cp arm");
        gaia_store::copy_file(&rv_elf_path, rv_dir.join("app.elf")).expect("cp rv");
        let arm_tree = Tree {
            object: store.put_tree(&arm_dir).expect("put arm tree").into(),
            entries: Vec::new(),
        };
        let rv_tree = Tree {
            object: store.put_tree(&rv_dir).expect("put rv tree").into(),
            entries: Vec::new(),
        };

        let (smap_arm, _) = firmware_section_map(sp, arm_tree.clone(), "app.elf", 10, &Ctx::new())
            .expect("smap arm");
        let (smap_rv, _) =
            firmware_section_map(sp, rv_tree.clone(), "app.elf", 10, &Ctx::new()).expect("smap rv");
        let (sz_arm, _) = gaia_size::size_elf(
            sp,
            arm_tree,
            "app.elf",
            "thumbv7em-none-eabihf",
            "",
            "",
            "",
            0,
            0,
            "",
            10,
            &Ctx::new(),
        )
        .expect("sz arm");
        let (sz_rv, _) = gaia_size::size_elf(
            sp,
            rv_tree,
            "app.elf",
            "riscv32imac-unknown-none-elf",
            "",
            "",
            "",
            0,
            0,
            "",
            10,
            &Ctx::new(),
        )
        .expect("sz rv");

        let (bloat_rep, _, bloat_svg) = firmware_bloat_diff(
            sp,
            arm_elf_art.clone(),
            rv_elf_art.clone(),
            -1,
            -1,
            true,
            20,
            &Ctx::new(),
        )
        .expect("bloat diff");
        let (sym_audit_rep, _) = check_symbol_audit(
            sp,
            rv_elf_art.clone(),
            "no-soft-f64,no-u64-div,no-i128-mul,no-core-fmt",
            "",
            "",
            "",
            &Ctx::new(),
        )
        .expect("symbol audit pass");

        let (repro_rep, _) = check_elf_repro(
            sp,
            rv_elf_art.clone(),
            rv_elf_art.clone(),
            ".debug_*,.comment",
            true,
            true,
            &Ctx::new(),
        )
        .expect("repro pass");

        let r8_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&r8_path).expect("put r8").into(),
        };
        let (_, clip_man) = firmware_clip_bundle(
            sp,
            r8_art,
            "corridor-r8",
            160,
            120,
            "R8",
            2,
            300,
            &Ctx::new(),
        )
        .expect("clip bundle");

        let raw_arm_img = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&arm_img_path).expect("put arm bin").into(),
        };
        let raw_rv_img = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&rv_img_path).expect("put rv bin").into(),
        };
        let (ofw_rv_img, _) =
            firmware_ota_header(sp, raw_rv_img, "rv_node", 1, 3, 20, "trailer", &Ctx::new())
                .expect("ofw1 rv");

        let arm_sha = gaia_store::file_digest(&arm_img_path)
            .expect("arm sha")
            .hex();
        let rv_path_in_store = ofw_rv_img.object.path_in(store).expect("rv ofw1 path");
        let rv_bytes = std::fs::read(&rv_path_in_store).expect("read rv ofw1");
        let rv_sha = gaia_store::file_digest(&rv_path_in_store)
            .expect("rv sha")
            .hex();
        let arm_elf_sha = gaia_store::file_digest(&arm_elf_path)
            .expect("arm elf sha")
            .hex();
        let rv_elf_sha = gaia_store::file_digest(&rv_elf_path)
            .expect("rv elf sha")
            .hex();

        let make_man = |name: &str,
                        triple: &str,
                        chip: &str,
                        elf_sha: &str,
                        text: u64,
                        data: u64,
                        bss: u64,
                        img_sha: &str,
                        img_len: u64| {
            let p = root.join(format!("man-{name}.json"));
            let json = serde_json::json!({
                "format": "gaia.firmware-manifest",
                "version": 1,
                "target_triple": triple,
                "chip": chip,
                "elf": {
                    "path": format!("bin/{name}.elf"),
                    "size_bytes": text + data + 256,
                    "sha256": elf_sha,
                    "text_bytes": text,
                    "rodata_bytes": 0,
                    "data_bytes": data,
                    "bss_bytes": bss,
                    "flash_bytes": text + data,
                    "ram_bytes": data + bss
                },
                "image": {
                    "kind": "bin",
                    "size_bytes": img_len,
                    "sha256": img_sha
                }
            });
            std::fs::write(&p, serde_json::to_vec_pretty(&json).expect("json")).expect("w man");
            Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&p).expect("put man").into(),
            }
        };

        let man_arm = make_man(
            "arm_node",
            "thumbv7em-none-eabihf",
            "cortex-m4",
            &arm_elf_sha,
            512,
            64,
            128,
            &arm_sha,
            640,
        );
        let man_rv = make_man(
            "rv_node",
            "riscv32imac-unknown-none-elf",
            "rv32-soc",
            &rv_elf_sha,
            1024,
            128,
            256,
            &rv_sha,
            rv_bytes.len() as u64,
        );

        let (bun, sum) = bundle_manifests(
            sp,
            "matrix-fleet",
            "arm_node,rv_node",
            &[man_arm, man_rv],
            &Ctx::new(),
        )
        .expect("bundle");
        let bun_ver = verify_firmware_bundle(
            sp,
            &bun,
            "arm_node,rv_node",
            &[raw_arm_img.clone(), ofw_rv_img.clone()],
            0,
            0,
            &Ctx::new(),
        )
        .expect("bun ver");
        let flash_man = build_flash_manifest_artifact(
            sp,
            &bun,
            "arm_node,rv_node",
            &[raw_arm_img.clone(), ofw_rv_img.clone()],
            r#"{"arm_node":{"flash_offset_hex":"0x08000000","image_format":"raw-bin"},"rv_node":{"flash_offset_hex":"0x0","image_format":"esp-merged","usb_match":[{"vid":"0x303a","pid":"0x1001"}]}}"#,
            &Ctx::new(),
        )
        .expect("flash man");
        let ota_man = build_ota_manifest_artifact(
            sp,
            &bun,
            "arm_node,rv_node",
            &[raw_arm_img.clone(), ofw_rv_img.clone()],
            "2.1.0",
            4096,
            "",
            &Ctx::new(),
        )
        .expect("ota man");

        let web_src_dir = root.join("matrix-web-ui");
        std::fs::create_dir_all(&web_src_dir).expect("mkdir matrix web");
        std::fs::write(
            web_src_dir.join("index.html"),
            b"<!doctype html><html><body>OK</body></html>",
        )
        .expect("w matrix index");
        std::fs::write(web_src_dir.join("app.js"), b"export const v=1;\n").expect("w matrix js");
        let web_src_tree = Tree {
            object: store.put_tree(&web_src_dir).expect("put matrix web").into(),
            entries: Vec::new(),
        };
        let (_, _, web_man, _) =
            firmware_web_bundle(sp, web_src_tree, None, 4096, false, "", &Ctx::new())
                .expect("matrix web bundle");

        let lock_src_dir = root.join("matrix-cargo-src");
        std::fs::create_dir_all(&lock_src_dir).expect("mkdir lock src");
        std::fs::write(
            lock_src_dir.join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"matrix-fw\"\nversion = \"2.1.0\"\ndependencies = [\n \"dsp-core\",\n]\n\n[[package]]\nname = \"dsp-core\"\nversion = \"0.4.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"2222222222222222222222222222222222222222222222222222222222222222\"\n",
        )
        .expect("write lock");
        let lock_src_tree = Tree {
            object: store.put_tree(&lock_src_dir).expect("put lock src").into(),
            entries: Vec::new(),
        };
        let (fw_sbom_art, _) = firmware_sbom(
            sp,
            "matrix-fleet",
            "2.1.0",
            lock_src_tree.clone(),
            "Cargo.lock",
            rv_elf_art.clone(),
            "riscv32imac-unknown-none-elf",
            "rv32-soc",
            Some(&flash_man),
            Some(&sym_audit_rep),
            &Ctx::new(),
        )
        .expect("firmware sbom");
        let fw_sbom_ver = check_sbom(
            sp,
            fw_sbom_art.clone(),
            Some(&rv_elf_art),
            Some(lock_src_tree),
            "Cargo.lock",
            true,
            true,
            true,
            &Ctx::new(),
        )
        .expect("check sbom");

        let (rel, sums_art) = build_firmware_release_with_extras(
            sp,
            &bun,
            &sum,
            &bun_ver,
            "arm_node,rv_node",
            &[raw_arm_img, ofw_rv_img],
            &ReleaseExtras {
                sbom: None,
                flash_manifest: Some(&flash_man),
                ota_manifest: Some(&ota_man),
                section_map: Some(&smap_rv),
                clip_bundle_manifest: Some(&clip_man),
                elf_repro: Some(&repro_rep),
                web_bundle_manifest: Some(&web_man),
                image_inspect: None,
                image_inspect_svg: None,
                bloat_diff: Some(&bloat_rep),
                bloat_diff_svg: Some(&bloat_svg),
                symbol_audit: Some(&sym_audit_rep),
                firmware_sbom: Some(&fw_sbom_art),
                memory_budget: None,
                memory_budget_svg: None,
                stack_budget: None,
                stack_budget_svg: None,
                elf_strings_audit: None,
            },
            &Ctx::new(),
        )
        .expect("release with extras");

        let rel_ver =
            check_release_verify(sp, rel.clone(), None, None, &Ctx::new()).expect("release verify");

        let (pol, _) = evaluate_fleet_policy(
            sp,
            "matrix-fleet",
            &[
                rel_ver.clone(),
                bloat_rep.clone(),
                sym_audit_rep.clone(),
                fw_sbom_ver.clone(),
            ],
            "gaia.release-verify,gaia.bloat-diff,gaia.symbol-audit,gaia.sbom-verify",
            true,
            &Ctx::new(),
        )
        .expect("matrix policy with bloat-diff, symbol-audit & sbom-verify");

        let no_caps = FleetBudgetCaps {
            max_flash_growth_bytes: -1,
            max_ram_growth_bytes: -1,
            max_total_flash_growth_bytes: -1,
            max_total_ram_growth_bytes: -1,
            max_pct_growth: -1.0,
        };
        let (bud, _) = evaluate_fleet_budget(
            sp,
            "matrix-fleet",
            "arm_node,rv_node",
            &[sz_arm, sz_rv],
            None,
            no_caps,
            &Ctx::new(),
        )
        .expect("fleet budget");

        let b1 = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store.put_file(&bench_v1).expect("put b1").into(),
        };
        let b2 = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store.put_file(&bench_v2).expect("put b2").into(),
        };
        let (trend, _) = evaluate_bench_trend(
            sp,
            "matrix-fleet",
            &[b1, b2],
            "v1,v2",
            5.0,
            5.0,
            &Ctx::new(),
        )
        .expect("bench trend");

        let html = report_release_html(
            sp,
            rel.clone(),
            Some(&pol),
            Some(&bud),
            None,
            Some(&trend),
            None, // auto-loaded from release/clip-manifest.json
            None, // auto-loaded from release/elf-repro.json
            None,
            None,
            None,
            None, // auto-loaded from release/web-bundle.json
            None,
            None,
            None, // auto-loaded from release/bloat-diff.json
            None, // auto-loaded from release/bloat-diff.svg
            None, // auto-loaded from release/symbol-audit.json
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &Ctx::new(),
        )
        .expect("release html");

        let maps = if reverse_maps {
            vec![smap_rv, smap_arm]
        } else {
            vec![smap_arm, smap_rv]
        };
        let (mat_json, mat_md) = build_fleet_matrix(
            sp,
            &rel,
            Some(&bud),
            Some(&trend),
            &maps,
            "arm_node:flash=64K,ram=16K; rv_node:flash=1M,ram=256K",
            &Ctx::new(),
        )
        .expect("fleet matrix");

        let mut mixed_reports = vec![
            rel_ver.clone(),
            sym_audit_rep.clone(),
            bloat_rep.clone(),
            bloat_svg.clone(),
        ];
        if reverse_maps {
            mixed_reports.reverse();
        }
        let fleet_dossier = build_fleet_html(
            sp,
            &mat_json,
            &FleetHtmlArtifacts {
                policy_report: Some(&pol),
                target_reports: &mixed_reports,
                sha256sums: Some(&sums_art),
                ..Default::default()
            },
            &Ctx::new(),
        )
        .expect("fleet html executive dossier");

        (
            rel,
            rel_ver,
            html,
            mat_json,
            mat_md,
            sym_audit_rep,
            fw_sbom_art,
            fw_sbom_ver,
            fleet_dossier,
        )
    };

    let (rel_a, rv_a, html_a, mat_a, md_a, sa_a, sbom_a, sbom_ver_a, dossier_a) =
        run(&store_a, &sa, false);
    let (rel_b, rv_b, html_b, mat_b, md_b, sa_b, sbom_b, sbom_ver_b, dossier_b) =
        run(&store_b, &sb, true);

    // Byte-for-byte cross-store & FanIn-order-independent reproducibility!
    assert_eq!(rel_a.object, rel_b.object);
    assert_eq!(rv_a.object, rv_b.object);
    assert_eq!(html_a.object, html_b.object);
    assert_eq!(mat_a.object, mat_b.object);
    assert_eq!(md_a.object, md_b.object);
    assert_eq!(sa_a.object, sa_b.object);
    assert_eq!(sbom_a.object, sbom_b.object);
    assert_eq!(sbom_ver_a.object, sbom_ver_b.object);
    assert_eq!(dossier_a.object, dossier_b.object);

    let cdx: FirmwareSbom = serde_json::from_slice(
        &std::fs::read(sbom_a.object.path_in(&store_a).expect("cdx")).expect("read cdx"),
    )
    .expect("parse cdx");
    assert_eq!(cdx.format, FIRMWARE_SBOM_FORMAT);
    assert_eq!(cdx.version, FIRMWARE_SBOM_VERSION);
    assert_eq!(cdx.bom_format, "CycloneDX");
    assert_eq!(cdx.spec_version, "1.5");
    assert_eq!(cdx.components.len(), 2);
    assert_eq!(cdx.gaia.symbol_audit_passed, Some(true));

    let cdx_ver: FirmwareSbomVerifyReport = serde_json::from_slice(
        &std::fs::read(sbom_ver_a.object.path_in(&store_a).expect("cdx ver"))
            .expect("read cdx ver"),
    )
    .expect("parse cdx ver");
    assert_eq!(cdx_ver.format, FIRMWARE_SBOM_VERIFY_FORMAT);
    assert_eq!(cdx_ver.version, FIRMWARE_SBOM_VERIFY_VERSION);
    assert!(cdx_ver.verified);
    assert!(cdx_ver.elf_sha256_verified);
    assert!(cdx_ver.lockfile_verified);

    let dossier_html =
        std::fs::read_to_string(dossier_a.object.path_in(&store_a).expect("dossier"))
            .expect("read dossier");
    assert!(dossier_html.contains("Gaia Fleet Executive Dossier"));
    assert!(dossier_html.contains("POLICY: PASS (4/4)"));
    assert!(dossier_html.contains("RELEASE-VERIFY: PASS (1/1)"));
    assert!(dossier_html.contains("SYM-AUDIT: PASS (1/1)"));
    assert!(dossier_html.contains("BLOAT: PASS (1/1)"));
    assert!(dossier_html.contains("Gaia ELF Flash Bloat Waterfall"));
    assert!(dossier_html.contains("firmware-sbom.cdx.json"));
    assert!(dossier_html.contains("cdx-sbom"));
    assert!(!dossier_html.contains("<script"));
    assert!(!dossier_html.contains("http://"));
    assert!(!dossier_html.contains("https://"));
    assert!(!dossier_html.contains("MIN (us)"));
    assert!(!dossier_html.contains("min (us)"));
    assert!(!dossier_html.contains(&root.display().to_string()));

    let sa_parsed: SymbolAuditReport = serde_json::from_slice(
        &std::fs::read(sa_a.object.path_in(&store_a).expect("sa")).expect("read sa"),
    )
    .expect("parse sa");
    assert_eq!(sa_parsed.format, SYMBOL_AUDIT_FORMAT);
    assert_eq!(sa_parsed.version, SYMBOL_AUDIT_VERSION);
    assert!(sa_parsed.passed);
    assert_eq!(sa_parsed.offending_count, 0);

    let rv: ReleaseVerifyReport = serde_json::from_slice(
        &std::fs::read(rv_a.object.path_in(&store_a).expect("rv")).expect("read rv"),
    )
    .expect("parse rv");
    assert!(rv.verified);
    assert!(rv.flash_manifest_verified);
    assert!(rv.ota_manifest_verified);
    assert!(rv.section_map_verified);
    assert!(rv.clip_manifest_verified);
    assert_eq!(rv.clip_manifest_frame_count, Some(2));
    assert!(rv.elf_repro_verified);
    assert_eq!(rv.elf_repro_reproducible, Some(true));
    assert!(rv.web_bundle_manifest_verified);
    assert_eq!(rv.web_bundle_asset_count, Some(2));
    assert_eq!(rv.web_bundle_total_bytes, Some(61));
    assert!(rv.bloat_diff_verified);
    assert!(rv.bloat_diff_svg_verified);
    assert!(rv.symbol_audit_verified);
    assert_eq!(rv.symbol_audit_offending_count, Some(0));
    assert!(rv.firmware_sbom_verified);
    assert_eq!(rv.firmware_sbom_component_count, Some(2));

    let html_text =
        std::fs::read_to_string(html_a.object.path_in(&store_a).expect("html")).expect("read html");
    assert!(html_text.contains("POLICY PASS (4/4)"), "{html_text}");
    assert!(html_text.contains("CDX-SBOM: 2 components"), "{html_text}");
    assert!(html_text.contains("CycloneDX 1.5"), "{html_text}");
    assert!(html_text.contains("BLOAT: PASS"), "{html_text}");
    assert!(
        html_text.contains("SYM-AUDIT: PASS (0 offending)"),
        "{html_text}"
    );
    assert!(
        html_text.contains("ELF Symbol Bloat Diff &amp; Waterfall"),
        "{html_text}"
    );
    assert!(
        html_text.contains("Gaia ELF Flash Bloat Waterfall"),
        "{html_text}"
    );
    assert!(
        html_text.contains("ELF Hot-Path Symbol Audit"),
        "{html_text}"
    );
    assert!(
        html_text.contains("Zero forbidden symbols detected."),
        "{html_text}"
    );
    assert!(!html_text.contains("<script"));
    assert!(!html_text.contains("http://"));
    assert!(!html_text.contains("https://"));
    assert!(html_text.contains("REPRO: PASS"), "{html_text}");
    assert!(
        html_text.contains("CLIP: corridor-r8 (160x120 R8, 2f)"),
        "{html_text}"
    );
    assert!(html_text.contains("Build Reproducibility"), "{html_text}");
    assert!(
        html_text.contains("Verified Vision Clip Fixture"),
        "{html_text}"
    );
    assert!(
        html_text.contains("WEB-UI: 2 assets (61 / 4096 B)"),
        "{html_text}"
    );
    assert!(html_text.contains("Embedded Web UI Bundle"), "{html_text}");
    assert!(html_text.contains("98.5% free"), "{html_text}");
    assert!(html_text.contains("/index.html"), "{html_text}");
    assert!(!html_text.contains("MIN (us)"));
    assert!(!html_text.contains("min (us)"));
    assert!(!html_text.contains(&root.display().to_string()));

    let mat: FleetMatrixReport = serde_json::from_slice(
        &std::fs::read(mat_a.object.path_in(&store_a).expect("mat")).expect("read mat"),
    )
    .expect("parse mat");
    assert_eq!(mat.format, FLEET_MATRIX_FORMAT);
    assert_eq!(mat.version, FLEET_MATRIX_VERSION);
    assert_eq!(mat.target_count, 2);
    assert!(mat.flash_manifest_present);
    assert!(mat.ota_manifest_present);
    assert!(mat.clip_manifest_present);
    assert_eq!(mat.elf_repro_reproducible, Some(true));
    assert_eq!(mat.fleet_budget_passed, Some(true));
    assert_eq!(mat.bench_passed, Some(true));
    assert_eq!(mat.targets[0].name, "arm_node");
    assert_eq!(mat.targets[0].float_abi.as_deref(), Some("hard"));
    assert_eq!(mat.targets[0].flash_cap_bytes, Some(65536));
    assert_eq!(mat.targets[0].flash_headroom_bytes, Some(65536 - 576));
    assert!(mat.targets[0].flash_manifest_present);
    assert!(mat.targets[0].ota_manifest_present);
    assert!(!mat.targets[0].ota_ofw1_present);
    assert_eq!(mat.targets[0].benchmarks.len(), 1);
    assert_eq!(mat.targets[0].benchmarks[0].p99_us, 30500);

    assert_eq!(mat.targets[1].name, "rv_node");
    assert_eq!(mat.targets[1].float_abi.as_deref(), Some("soft"));
    assert_eq!(mat.targets[1].flash_cap_bytes, Some(1024 * 1024));
    assert!(mat.targets[1].ota_ofw1_present);
    assert_eq!(mat.targets[1].benchmarks.len(), 1);
    assert_eq!(mat.targets[1].benchmarks[0].p99_us, 25000);

    let md = std::fs::read_to_string(md_a.object.path_in(&store_a).expect("md")).expect("read md");
    assert!(
        md.contains("# Cross-Target Firmware Fleet Matrix: `matrix-fleet`"),
        "{md}"
    );
    assert!(md.contains("elf-repro=PASS"), "{md}");
    assert!(md.contains("2.1.0 (OFW1)"), "{md}");
    assert!(
        md.contains("AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us)"),
        "{md}"
    );
    assert!(!md.contains("MIN (us)"));
    assert!(!md.contains("min (us)"));
    assert!(!md.contains(&root.display().to_string()));

    // Fail-closed tampering proofs on bloat-diff.svg & symbol-audit.json in release dir:
    let copy_rel = |dest: &Path| {
        let src = rel_a.object.path_in(&store_a).expect("rel path");
        std::fs::create_dir_all(dest.join("images")).expect("mkdir images");
        for ent in std::fs::read_dir(&src).expect("read rel") {
            let ent = ent.expect("ent");
            let p = ent.path();
            if p.is_file() {
                gaia_store::copy_file(&p, dest.join(ent.file_name())).expect("cp rel file");
            }
        }
        for ent in std::fs::read_dir(src.join("images")).expect("read images") {
            let ent = ent.expect("ent");
            gaia_store::copy_file(ent.path(), dest.join("images").join(ent.file_name()))
                .expect("cp img");
        }
    };
    let tamper_svg = root.join("tamper-bloat-svg");
    copy_rel(&tamper_svg);
    std::fs::write(
        tamper_svg.join("bloat-diff.svg"),
        "<svg><script>alert(1)</script></svg>",
    )
    .expect("tamper svg");
    assert!(
        verify_release_dir(&tamper_svg, None, None).is_err(),
        "tampered bloat-diff.svg must fail release verification"
    );

    let tamper_audit = root.join("tamper-sym-audit");
    copy_rel(&tamper_audit);
    std::fs::write(tamper_audit.join("symbol-audit.json"), "{\"corrupt\":true}")
        .expect("tamper audit");
    assert!(
        verify_release_dir(&tamper_audit, None, None).is_err(),
        "tampered symbol-audit.json must fail release verification"
    );

    let tamper_sbom = root.join("tamper-fw-sbom");
    copy_rel(&tamper_sbom);
    std::fs::write(
        tamper_sbom.join("firmware-sbom.cdx.json"),
        "{\"bomFormat\":\"CycloneDX\",\"corrupt\":true}",
    )
    .expect("tamper sbom");
    assert!(
        verify_release_dir(&tamper_sbom, None, None).is_err(),
        "tampered firmware-sbom.cdx.json must fail release verification"
    );

    // Non-failing firmware_symbol_audit reproduces identically to check_symbol_audit on clean ELF:
    let rv_elf_re = Artifact {
        kind: ArtifactKind::parse("elf"),
        object: store_a.put_file(&rv_elf_path).expect("put rv elf").into(),
    };
    let (sa_nf, _) = firmware_symbol_audit(
        &sa,
        rv_elf_re,
        "no-soft-f64,no-u64-div,no-i128-mul,no-core-fmt",
        "",
        "",
        "",
        false,
        &Ctx::new(),
    )
    .expect("non-failing symbol audit");
    let sa_nf_parsed: SymbolAuditReport = serde_json::from_slice(
        &std::fs::read(sa_nf.object.path_in(&store_a).expect("sa nf")).expect("read sa nf"),
    )
    .expect("parse sa nf");
    assert_eq!(sa_nf_parsed, sa_parsed);
}

#[test]
fn firmware_fleet_full_recipe_runs_offline_reproducibly_and_feeds_hardware_proof() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let secret = SecretKey::from_seed(&[77; 32], [7, 6, 5, 4, 3, 2, 1, 0]);
    let key_path = root.join("fleet-full.key");
    std::fs::write(&key_path, secret.to_file().as_str()).expect("write secret key");
    let pub_line = secret.public().to_line();

    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board arm");
    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board rv");

    let arm_elf = build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 512, 64, 128);
    let rv_elf = build_sized_mcu_elf32(EM_RISCV, 0x4200_0000, 0x3FC8_0000, 1024, 128, 256);

    std::fs::create_dir_all(root.join("components/fw-arm/elf")).expect("mkdir");
    std::fs::write(root.join("components/fw-arm/elf/app"), &arm_elf).expect("arm elf");
    std::fs::write(
        root.join("components/fw-arm/component.toml"),
        "version = 1\nname = \"fw-arm\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp arm");

    std::fs::create_dir_all(root.join("components/fw-rv/elf")).expect("mkdir");
    std::fs::write(root.join("components/fw-rv/elf/app"), &rv_elf).expect("rv elf");
    std::fs::write(
        root.join("components/fw-rv/component.toml"),
        "version = 1\nname = \"fw-rv\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp rv");

    // Fleet fixture component holding two independent ELFs (identical loadable code),
    // a 160x120 R8 2-frame vision clip stream (38,400 B), an OTA base/target pair
    // (16 KiB with 1 block changed -> 75.0% savings), and a multi-line serial soak capture.
    std::fs::create_dir_all(root.join("components/fleet-fixtures/files/repro")).expect("mkdir");
    std::fs::write(
        root.join("components/fleet-fixtures/files/repro/first.elf"),
        &rv_elf,
    )
    .expect("repro first");
    std::fs::write(
        root.join("components/fleet-fixtures/files/repro/second.elf"),
        &rv_elf,
    )
    .expect("repro second");
    let clip_bytes: Vec<u8> = (0..(160 * 120 * 2))
        .map(|i| ((i * 31 + 9) & 0xFF) as u8)
        .collect();
    std::fs::write(
        root.join("components/fleet-fixtures/files/clip.bin"),
        &clip_bytes,
    )
    .expect("clip bin");
    std::fs::create_dir_all(root.join("components/fleet-fixtures/files/ota")).expect("mkdir ota");
    let ota_base: Vec<u8> = (0..(4 * 4096))
        .map(|i| ((i * 17 + 5) & 0xFF) as u8)
        .collect();
    let mut ota_target = ota_base.clone();
    for b in &mut ota_target[4096..8192] {
        *b ^= 0x5A;
    }
    std::fs::write(
        root.join("components/fleet-fixtures/files/ota/base.bin"),
        &ota_base,
    )
    .expect("ota base");
    std::fs::write(
        root.join("components/fleet-fixtures/files/ota/target.bin"),
        &ota_target,
    )
    .expect("ota target");
    std::fs::create_dir_all(root.join("components/fleet-fixtures/files/soak")).expect("mkdir soak");
    std::fs::write(
        root.join("components/fleet-fixtures/files/soak/fleet-capture-summary.json"),
        r#"{"streams":[{"board":"riscv_node","port":"/dev/ttyACM0","serial":"RV01","file":"RV01.jsonl","lines":4}]}"#,
    )
    .expect("w recipe soak sum");
    std::fs::write(
        root.join("components/fleet-fixtures/files/soak/RV01.jsonl"),
        concat!(
            "{\"ts_ms\":0,\"seq\":1,\"port\":\"/dev/ttyACM0\",\"serial\":\"RV01\",\"line\":\"boot ok dropped_frames=0 underruns=0 csi_errors=0\"}\n",
            "{\"ts_ms\":1000,\"seq\":2,\"port\":\"/dev/ttyACM0\",\"serial\":\"RV01\",\"line\":\"frame_us=22000 frames=1\"}\n",
            "{\"ts_ms\":2000,\"seq\":3,\"port\":\"/dev/ttyACM0\",\"serial\":\"RV01\",\"line\":\"frame_us=23500 frames=2\"}\n",
            "{\"ts_ms\":3000,\"seq\":4,\"port\":\"/dev/ttyACM0\",\"serial\":\"RV01\",\"line\":\"frame_us=25000 frames=3\"}\n"
        ),
    )
    .expect("w recipe soak rv01");
    std::fs::write(
        root.join("components/fleet-fixtures/component.toml"),
        "version = 1\nname = \"fleet-fixtures\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("comp fixtures");

    std::fs::create_dir_all(root.join("components/lock-src/files")).expect("mkdir");
    gaia_store::copy_file(
        repo().join("Cargo.lock"),
        root.join("components/lock-src/files/Cargo.lock"),
    )
    .expect("copy lock");
    std::fs::write(
        root.join("components/lock-src/component.toml"),
        "version = 1\nname = \"lock-src\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("comp lock");

    std::fs::write(
        root.join("product.toml"),
        format!(
            r#"version = 1
name = "full-modern-fleet"

[components]
fw_arm = "components/fw-arm/component.toml"
fw_rv = "components/fw-rv/component.toml"
lock_src = "components/lock-src/component.toml"
fleet_fixtures = "components/fleet-fixtures/component.toml"

[[images]]
name = "cortex_node"
board = "boards/arm-mcu/board.toml"
components = ["fw_arm"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "cortex-m4"
target_triple = "thumbv7em-none-eabihf"

[[images]]
name = "riscv_node"
board = "boards/rv-mcu/board.toml"
components = ["fw_rv"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
chip = "rv32-soc"
target_triple = "riscv32imac-unknown-none-elf"

[[images]]
name = "sbom"
board = "boards/arm-mcu/board.toml"
components = ["lock_src"]
recipe = "cargo-sbom"

[[images]]
name = "fleet"
board = "boards/arm-mcu/board.toml"
components = ["fleet_fixtures"]
recipe = "firmware-fleet-full"

[images.settings]
max_total_flash_bytes = 65536
max_total_ram_bytes = 65536
flash_hints = '{{"cortex_node":{{"flash_offset_hex":"0x08000000","image_format":"raw-bin"}},"riscv_node":{{"flash_offset_hex":"0x0","image_format":"esp-merged","usb_match":[{{"vid":"0x303a","pid":"0x1001"}}]}}}}'
ota_version = "3.0.0"
ota_chunk_size = 4096
clip_name = "corridor-r8"
clip_width = 160
clip_height = 120
clip_fourcc = "R8"
clip_frame_count = 2
clip_fps_x10 = 300
min_soak_duration_ms = 2000
max_heartbeat_gap_ms = 1500
target_caps = "cortex_node:flash=64K,ram=16K; riscv_node:flash=1M,ram=256K"
public_key = "{pub_line}"
key_env = "GAIA_TEST_FULL_FLEET_KEY"
trusted = "{pub_line}"
"#
        ),
    )
    .expect("write product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    // 1) `gaia plan` wires all modern stages cleanly with empty PATH.
    let plan = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "plan",
            "product.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
        ])
        .current_dir(root)
        .env("GAIA_STORE", root.join("plan-store"))
        .env("PATH", "")
        .output()
        .expect("gaia plan");
    assert!(
        plan.status.success(),
        "gaia plan failed:\n{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let plan_stdout = String::from_utf8_lossy(&plan.stdout);
    for stage in [
        "fleet::section_map",
        "fleet::budget",
        "fleet::flash_manifest",
        "fleet::ota_manifest",
        "fleet::elf_repro",
        "fleet::clip_bundle",
        "fleet::clip_verify",
        "fleet::ota_delta",
        "fleet::ota_delta_verify",
        "fleet::soak_summary",
        "fleet::release",
        "fleet::release_verify",
        "fleet::policy",
        "fleet::matrix",
        "fleet::release_html",
    ] {
        assert!(
            plan_stdout.contains(stage),
            "missing stage `{stage}` in plan:\n{plan_stdout}"
        );
    }

    // 2) `gaia build` across two fresh stores with PATH="" reproduces byte-for-byte!
    let run_build = |store: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .env("GAIA_TEST_FULL_FLEET_KEY", &key_path)
            .output()
            .expect("gaia build");
        assert!(
            out.status.success(),
            "gaia build failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let out_a = run_build(&root.join("a/store"));
    let out_b = run_build(&root.join("b/store"));

    for key in [
        "fleet.bundle",
        "fleet.bundle_signature",
        "fleet.verify",
        "fleet.budget_report",
        "fleet.flash_manifest",
        "fleet.ota_manifest",
        "fleet.section_map",
        "fleet.elf_repro",
        "fleet.clip_manifest",
        "fleet.clip_verify",
        "fleet.ota_delta_manifest",
        "fleet.ota_delta_verify",
        "fleet.soak_summary",
        "fleet.soak_summary_md",
        "fleet.release_verify",
        "fleet.sha256sums",
        "fleet.sha256sums_signature",
        "fleet.policy_report",
        "fleet.policy_summary",
        "fleet.fleet_matrix",
        "fleet.fleet_matrix_summary",
        "fleet.release_html",
    ] {
        let bytes_a = std::fs::read(&out_a[key]).unwrap_or_else(|e| panic!("read a {key}: {e}"));
        let bytes_b = std::fs::read(&out_b[key]).unwrap_or_else(|e| panic!("read b {key}: {e}"));
        assert_eq!(
            bytes_a, bytes_b,
            "{key} must be byte-identical across stores"
        );
    }

    let pol: FleetPolicyReport =
        serde_json::from_slice(&std::fs::read(&out_a["fleet.policy_report"]).expect("pol"))
            .expect("parse pol");
    assert!(pol.passed);
    assert_eq!(pol.passed_gates, 7);
    assert_eq!(pol.failed_gates, 0);

    let recipe_delta_ver: OtaDeltaVerifyReport = serde_json::from_slice(
        &std::fs::read(&out_a["fleet.ota_delta_verify"]).expect("recipe ota delta verify"),
    )
    .expect("parse recipe ota delta verify");
    assert!(recipe_delta_ver.verified);
    assert!(recipe_delta_ver.target_bytes_matched);
    assert_eq!(recipe_delta_ver.copied_blocks, 3);
    assert_eq!(recipe_delta_ver.written_blocks, 1);
    assert_eq!(recipe_delta_ver.savings_pct_x10, 750);

    let recipe_soak: SoakSummaryReport = serde_json::from_slice(
        &std::fs::read(&out_a["fleet.soak_summary"]).expect("recipe soak summary"),
    )
    .expect("parse recipe soak summary");
    assert!(recipe_soak.passed);
    assert_eq!(recipe_soak.board_count, 1);
    assert_eq!(recipe_soak.total_faults, 0);

    let rv: ReleaseVerifyReport =
        serde_json::from_slice(&std::fs::read(&out_a["fleet.release_verify"]).expect("rv"))
            .expect("parse rv");
    assert!(rv.verified);
    assert!(rv.signature_verified);
    assert!(rv.sbom_verified);
    assert!(rv.flash_manifest_verified);
    assert!(rv.ota_manifest_verified);
    assert!(rv.section_map_verified);
    assert!(rv.clip_manifest_verified);
    assert!(rv.elf_repro_verified);

    let mat: FleetMatrixReport =
        serde_json::from_slice(&std::fs::read(&out_a["fleet.fleet_matrix"]).expect("mat"))
            .expect("parse mat");
    assert_eq!(mat.target_count, 2);
    assert!(mat.flash_manifest_present);
    assert!(mat.ota_manifest_present);
    assert!(mat.sbom_present);
    assert!(mat.clip_manifest_present);
    assert_eq!(mat.elf_repro_reproducible, Some(true));

    let html = std::fs::read_to_string(&out_a["fleet.release_html"]).expect("read html");
    assert!(html.contains("POLICY PASS (7/7)"));
    assert!(html.contains("SOAK: PASS"));
    assert!(html.contains("REPRO: PASS"));
    assert!(html.contains("CLIP: corridor-r8 (160x120 R8, 2f)"));
    assert!(html.contains("FLASH-MANIFEST"));
    assert!(html.contains("OTA-MANIFEST"));
    assert!(!html.contains(&root.display().to_string()));

    // 3) Feed the recipe's flash_manifest + clip_verify + elf_repro + hardware bench telemetry
    //    into `gaia.report.hardware-proof` -> `gaia.check.fleet-policy`!
    let bench_hw = root.join("hw-bench.json");
    std::fs::write(
        &bench_hw,
        r#"{"rows":[
          {"board":"cortex_node","width":160,"height":120,"fourcc":"R8","fps":35.0,"avg_us":28500,"p50_us":28200,"p90_us":29500,"p99_us":30800,"max_us":31900,"dropped_frames":0,"underruns":0,"anomalies":[]},
          {"board":"riscv_node","width":160,"height":120,"fourcc":"R8","fps":44.0,"avg_us":22700,"p50_us":22500,"p90_us":23600,"p99_us":24800,"max_us":26000,"dropped_frames":0,"underruns":0,"anomalies":[]}
        ]}"#,
    )
    .expect("write hw bench");

    let soak_dir = root.join("soak-capture");
    std::fs::create_dir_all(&soak_dir).expect("mkdir soak");
    std::fs::write(
        soak_dir.join("fleet-capture-summary.json"),
        r#"{"streams":[{"board":"riscv_node","port":"/dev/ttyACM0","serial":"RV01","file":"RV01.jsonl","lines":4}]}"#,
    )
    .expect("w soak sum");
    std::fs::write(
        soak_dir.join("RV01.jsonl"),
        concat!(
            "{\"ts_ms\":0,\"seq\":1,\"port\":\"/dev/ttyACM0\",\"serial\":\"RV01\",\"line\":\"boot ok dropped_frames=0 underruns=0 csi_errors=0\"}\n",
            "{\"ts_ms\":1000,\"seq\":2,\"port\":\"/dev/ttyACM0\",\"serial\":\"RV01\",\"line\":\"frame_us=22000 frames=1\"}\n",
            "{\"ts_ms\":2000,\"seq\":3,\"port\":\"/dev/ttyACM0\",\"serial\":\"RV01\",\"line\":\"frame_us=23500 frames=2\"}\n",
            "{\"ts_ms\":3000,\"seq\":4,\"port\":\"/dev/ttyACM0\",\"serial\":\"RV01\",\"line\":\"frame_us=25000 frames=3\"}\n"
        ),
    )
    .expect("w rv01");

    let ps_a = root.join("proof-a/store");
    let ps_b = root.join("proof-b/store");
    let store_pa = Store::open(&ps_a).expect("pa");
    let store_pb = Store::open(&ps_b).expect("pb");
    let run_proof = |store: &Store, sp: &str| {
        let soak_tree = Tree {
            object: store.put_tree(&soak_dir).expect("put soak").into(),
            entries: Vec::new(),
        };
        let (soak_rep, soak_md) =
            firmware_soak_summary(sp, soak_tree, None, 2000, 1500, true, &Ctx::new())
                .expect("soak summary");
        let fm = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store
                .put_file(&out_a["fleet.flash_manifest"])
                .expect("put fm")
                .into(),
        };
        let ben = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store.put_file(&bench_hw).expect("put ben").into(),
        };
        let clip = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store
                .put_file(&out_a["fleet.clip_verify"])
                .expect("put clip")
                .into(),
        };
        let repro = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store
                .put_file(&out_a["fleet.elf_repro"])
                .expect("put repro")
                .into(),
        };
        let (rep, md, html) = report_hardware_proof(
            sp,
            "full-modern-fleet",
            fm,
            ben,
            Some(&clip),
            Some(&repro),
            None,
            Some(&soak_rep),
            true,
            &Ctx::new(),
        )
        .expect("hardware proof");
        let (pol, _) = evaluate_fleet_policy(
            sp,
            "full-modern-fleet",
            std::slice::from_ref(&rep),
            "gaia.hardware-proof",
            true,
            &Ctx::new(),
        )
        .expect("hardware proof policy");
        (rep, md, html, pol, soak_rep, soak_md)
    };

    let (pr_a, pmd_a, phtml_a, ppol_a, soak_rep, soak_md) =
        run_proof(&store_pa, &ps_a.display().to_string());
    let (pr_b, pmd_b, phtml_b, ppol_b, soak_rep_b, _) =
        run_proof(&store_pb, &ps_b.display().to_string());
    assert_eq!(pr_a.object, pr_b.object);
    assert_eq!(pmd_a.object, pmd_b.object);
    assert_eq!(phtml_a.object, phtml_b.object);
    assert_eq!(ppol_a.object, ppol_b.object);
    assert_eq!(soak_rep.object, soak_rep_b.object);

    let proof: HardwareProofReport = serde_json::from_slice(
        &std::fs::read(pr_a.object.path_in(&store_pa).expect("pr")).expect("read pr"),
    )
    .expect("parse proof");
    assert_eq!(proof.format, HARDWARE_PROOF_FORMAT);
    assert_eq!(proof.version, HARDWARE_PROOF_VERSION);
    assert!(proof.passed);
    assert!(proof.anomalies.zero_anomalies);
    assert_eq!(proof.flashed_images.len(), 2);
    assert_eq!(proof.bench_rows.len(), 2);

    let phtml =
        std::fs::read_to_string(phtml_a.object.path_in(&store_pa).expect("phtml")).expect("phtml");
    assert!(phtml.contains("HARDWARE PROOF: PASS"));
    assert!(phtml.contains("ZERO ANOMALIES"));
    assert!(phtml.contains("REPRO: PASS"));
    assert!(phtml.contains("CLIP: corridor-r8 (160x120 R8, 2f)"));
    assert!(!phtml.contains("MIN (us)"));
    assert!(!phtml.contains("min (us)"));
    assert!(!phtml.contains(&root.display().to_string()));

    // 4) Sign the hardware-proof dossier and verify offline via `gaia.check.hardware-proof`
    //    against the actual release tree + clip bundle tree, plus compare baseline vs candidate
    //    multi-MCU benchmarks via `gaia.report.bench-compare` (JSON + MD + dark-mode SVG),
    //    then aggregate both into `gaia.check.fleet-policy`!
    let bench_base = root.join("hw-bench-base.json");
    std::fs::write(
        &bench_base,
        r#"{"rows":[
          {"board":"cortex_node","width":160,"height":120,"fourcc":"R8","fps":28.0,"avg_us":35700,"p50_us":35200,"p90_us":36800,"p99_us":38200,"max_us":39600},
          {"board":"riscv_node","width":160,"height":120,"fourcc":"R8","fps":32.0,"avg_us":31250,"p50_us":31000,"p90_us":32500,"p99_us":34000,"max_us":35500}
        ]}"#,
    )
    .expect("write base bench");

    let proof_bytes =
        std::fs::read(pr_a.object.path_in(&store_pa).expect("pr")).expect("read pr bytes");
    let proof_sig_text = secret.sign(&proof_bytes, "hardware-proof-e2e");
    let proof_sig_path = root.join("hardware-proof.minisig");
    std::fs::write(&proof_sig_path, &proof_sig_text).expect("write proof sig");

    let rel_tree_pa = Tree {
        object: store_pa
            .put_tree(&out_a["fleet.release"])
            .expect("put rel tree")
            .into(),
        entries: Vec::new(),
    };
    let clip_tree_pa = Tree {
        object: store_pa
            .put_tree(&out_a["fleet.clip_bundle"])
            .expect("put clip tree")
            .into(),
        entries: Vec::new(),
    };
    let sig_art_pa = Artifact {
        kind: ArtifactKind::parse("signature"),
        object: store_pa.put_file(&proof_sig_path).expect("put sig").into(),
    };
    let hw_ver = check_hardware_proof(
        &ps_a.display().to_string(),
        pr_a.clone(),
        Some(&rel_tree_pa),
        Some(&clip_tree_pa),
        Some(&sig_art_pa),
        Some(&pub_line),
        &Ctx::new(),
    )
    .expect("offline hardware-proof verify");
    let hw_ver_parsed: HardwareProofVerifyReport = serde_json::from_slice(
        &std::fs::read(hw_ver.object.path_in(&store_pa).expect("hw ver")).expect("read hw ver"),
    )
    .expect("parse hw ver");
    assert_eq!(hw_ver_parsed.format, HARDWARE_PROOF_VERIFY_FORMAT);
    assert_eq!(hw_ver_parsed.version, HARDWARE_PROOF_VERIFY_VERSION);
    assert!(hw_ver_parsed.verified);
    assert!(hw_ver_parsed.flashed_files_verified);
    assert!(hw_ver_parsed.clip_verified);
    assert!(hw_ver_parsed.elf_repro_verified);
    assert!(hw_ver_parsed.soak_verified);
    assert_eq!(hw_ver_parsed.soak_duration_ms, Some(3000));
    assert!(hw_ver_parsed.zero_anomalies);
    assert!(hw_ver_parsed.signature_verified);

    let b_base_a = Artifact {
        kind: ArtifactKind::parse("report"),
        object: store_pa.put_file(&bench_base).expect("put base a").into(),
    };
    let b_cand_a = Artifact {
        kind: ArtifactKind::parse("report"),
        object: store_pa.put_file(&bench_hw).expect("put cand a").into(),
    };
    let b_base_b = Artifact {
        kind: ArtifactKind::parse("report"),
        object: store_pb.put_file(&bench_base).expect("put base b").into(),
    };
    let b_cand_b = Artifact {
        kind: ArtifactKind::parse("report"),
        object: store_pb.put_file(&bench_hw).expect("put cand b").into(),
    };
    let specs = "cortex_node:mhz=168,heap_kb=64; riscv_node:mhz=240,heap_kb=96";
    let (cmp_a, cmp_md_a, cmp_svg_a) = report_bench_compare(
        &ps_a.display().to_string(),
        "full-modern-fleet",
        b_base_a,
        b_cand_a,
        "v1",
        "v2",
        specs,
        5.0,
        5.0,
        &Ctx::new(),
    )
    .expect("bench compare a");
    let (cmp_b, cmp_md_b, cmp_svg_b) = report_bench_compare(
        &ps_b.display().to_string(),
        "full-modern-fleet",
        b_base_b,
        b_cand_b,
        "v1",
        "v2",
        specs,
        5.0,
        5.0,
        &Ctx::new(),
    )
    .expect("bench compare b");
    assert_eq!(cmp_a.object, cmp_b.object);
    assert_eq!(cmp_md_a.object, cmp_md_b.object);
    assert_eq!(cmp_svg_a.object, cmp_svg_b.object);

    let cmp: BenchCompareReport = serde_json::from_slice(
        &std::fs::read(cmp_a.object.path_in(&store_pa).expect("cmp")).expect("read cmp"),
    )
    .expect("parse cmp");
    assert_eq!(cmp.format, BENCH_COMPARE_FORMAT);
    assert_eq!(cmp.version, BENCH_COMPARE_VERSION);
    assert!(cmp.passed);
    assert_eq!(cmp.compared_count, 2);
    assert_eq!(cmp.rows[0].fps_ratio.as_deref(), Some("1.25x"));
    assert_eq!(cmp.rows[1].fps_ratio.as_deref(), Some("1.38x"));
    assert_eq!(cmp.rankings[0].entries[0].board, "riscv_node");
    let cmp_svg =
        std::fs::read_to_string(cmp_svg_a.object.path_in(&store_pa).expect("svg")).expect("svg");
    assert!(cmp_svg.starts_with("<svg "));
    assert!(cmp_svg.contains("#0d1117"));
    assert!(cmp_svg.contains("[1.38x]"));
    assert!(!cmp_svg.contains("MIN"));
    assert!(!cmp_svg.contains("min (us)"));

    let (final_pol, _) = evaluate_fleet_policy(
        &ps_a.display().to_string(),
        "full-modern-fleet",
        &[hw_ver.clone(), cmp_a],
        "gaia.hardware-proof-verify,gaia.bench-compare",
        true,
        &Ctx::new(),
    )
    .expect("final policy pass");
    let final_pol_parsed: FleetPolicyReport = serde_json::from_slice(
        &std::fs::read(final_pol.object.path_in(&store_pa).expect("fpol")).expect("read fpol"),
    )
    .expect("parse fpol");
    assert!(final_pol_parsed.passed);
    assert_eq!(final_pol_parsed.passed_gates, 2);

    // 5) Verify serial fleet-capture soak summary -> `gaia.check.fleet-policy`,
    //    AND render the complete unified dark-mode `release-report.html` embedding
    //    `bench-compare.svg`, signed `gaia.hardware-proof-verify` `dossier_sha256`,
    //    AND the continuous soak badge & per-board duration/heartbeat card!
    let soak_parsed: SoakSummaryReport = serde_json::from_slice(
        &std::fs::read(soak_rep.object.path_in(&store_pa).expect("soak")).expect("read soak"),
    )
    .expect("parse soak");
    assert_eq!(soak_parsed.format, SOAK_SUMMARY_FORMAT);
    assert_eq!(soak_parsed.version, SOAK_SUMMARY_VERSION);
    assert!(soak_parsed.passed);
    assert_eq!(soak_parsed.total_frames, 3);
    assert_eq!(soak_parsed.total_faults, 0);
    let soak_md_text = std::fs::read_to_string(soak_md.object.path_in(&store_pa).expect("soak md"))
        .expect("read soak md");
    assert!(!soak_md_text.contains("MIN (us)"));

    let (soak_pol, _) = evaluate_fleet_policy(
        &ps_a.display().to_string(),
        "full-modern-fleet",
        &[soak_rep.clone(), hw_ver.clone()],
        "gaia.soak-summary,gaia.hardware-proof-verify",
        true,
        &Ctx::new(),
    )
    .expect("soak + hw-proof policy");

    let unified_html = report_release_html(
        &ps_a.display().to_string(),
        rel_tree_pa,
        Some(&soak_pol),
        None,
        None,
        None,
        None,
        None,
        Some(&cmp_svg_a),
        Some(&hw_ver),
        Some(&soak_rep),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        &Ctx::new(),
    )
    .expect("unified dark release html");
    let uhtml = std::fs::read_to_string(unified_html.object.path_in(&store_pa).expect("uhtml"))
        .expect("read uhtml");
    let short_dossier = &hw_ver_parsed.dossier_sha256[..12];
    assert!(
        uhtml.contains(&format!("HW-PROOF: PASS ({short_dossier})")),
        "{uhtml}"
    );
    assert!(uhtml.contains("DOSSIER SIGNED"));
    assert!(uhtml.contains("SOAK: PASS (3000 ms, 0 faults)"));
    assert!(uhtml.contains("Continuous Soak Verification"));
    assert!(uhtml.contains("Max Gap (ms)"));
    assert!(uhtml.contains(&hw_ver_parsed.dossier_sha256));
    assert!(uhtml.contains("Multi-MCU Benchmark Comparison Chart"));
    assert!(uhtml.contains("<svg width=\"960\""));
    assert!(uhtml.contains("[1.38x]"));
    assert!(uhtml.contains("REPRO: PASS"));
    assert!(uhtml.contains("CLIP: corridor-r8 (160x120 R8, 2f)"));
    assert!(!uhtml.contains("http://"));
    assert!(!uhtml.contains("https://"));
    assert!(!uhtml.contains("MIN (us)"));
    assert!(!uhtml.contains("min (us)"));
    assert!(!uhtml.contains(&root.display().to_string()));

    // 6) Pure-Rust 4 KiB block-diff OTA patch (`gaia.firmware.ota-delta` ->
    //    `gaia.check.ota-delta`) + `gaia.check.fleet-policy` aggregation!
    let mut base_fw = vec![0x22u8; 6 * 4096];
    for (i, b) in base_fw.iter_mut().enumerate() {
        *b = ((i * 19 + 7) & 0xFF) as u8;
    }
    let mut target_fw = base_fw.clone();
    // Mutate only block 3 -> 5/6 blocks copied (83.3% OTA payload savings).
    for b in &mut target_fw[3 * 4096..4 * 4096] {
        *b ^= 0x3C;
    }
    let base_fw_p = root.join("ota-base.bin");
    let target_fw_p = root.join("ota-target.bin");
    std::fs::write(&base_fw_p, &base_fw).expect("w base fw");
    std::fs::write(&target_fw_p, &target_fw).expect("w target fw");

    let run_delta = |store: &Store, sp: &str| {
        let b = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&base_fw_p).expect("put base fw").into(),
        };
        let t = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&target_fw_p).expect("put target fw").into(),
        };
        let (dtree, dman) =
            firmware_ota_delta(sp, b.clone(), t.clone(), 4096, &Ctx::new()).expect("ota delta");
        let dver = check_ota_delta(sp, b, dtree, Some(&t), &Ctx::new()).expect("check ota delta");
        (dman, dver)
    };
    let (dm_a, dv_a) = run_delta(&store_pa, &ps_a.display().to_string());
    let (dm_b, dv_b) = run_delta(&store_pb, &ps_b.display().to_string());
    assert_eq!(dm_a.object, dm_b.object);
    assert_eq!(dv_a.object, dv_b.object);

    let dm_parsed: OtaDeltaManifest = serde_json::from_slice(
        &std::fs::read(dm_a.object.path_in(&store_pa).expect("dm")).expect("read dm"),
    )
    .expect("parse dm");
    assert_eq!(dm_parsed.format, OTA_DELTA_FORMAT);
    assert_eq!(dm_parsed.version, OTA_DELTA_VERSION);
    assert_eq!(dm_parsed.copied_blocks, 5);
    assert_eq!(dm_parsed.written_blocks, 1);
    assert_eq!(dm_parsed.savings_pct_x10, 833);

    let dv_parsed: OtaDeltaVerifyReport = serde_json::from_slice(
        &std::fs::read(dv_a.object.path_in(&store_pa).expect("dv")).expect("read dv"),
    )
    .expect("parse dv");
    assert_eq!(dv_parsed.format, OTA_DELTA_VERIFY_FORMAT);
    assert_eq!(dv_parsed.version, OTA_DELTA_VERIFY_VERSION);
    assert!(dv_parsed.verified);
    assert!(dv_parsed.target_bytes_matched);

    let (delta_pol, delta_pol_md) = evaluate_fleet_policy(
        &ps_a.display().to_string(),
        "full-modern-fleet",
        &[dv_a],
        "gaia.ota-delta-verify",
        true,
        &Ctx::new(),
    )
    .expect("ota-delta policy pass");
    let _ = delta_pol;
    let dmd =
        std::fs::read_to_string(delta_pol_md.object.path_in(&store_pa).expect("dmd")).expect("dmd");
    assert!(dmd.contains("5 copy / 1 write blocks"), "{dmd}");
    assert!(dmd.contains("83.3% saved"), "{dmd}");

    // 7) Embedded static web asset bundler (`gaia.firmware.web-bundle` ->
    //    `gaia.check.web-bundle` -> `gaia.check.fleet-policy`) with zero-alloc
    //    `no_std` Rust const index generation and cross-store reproducibility!
    let web_src = root.join("web-ui-src");
    std::fs::create_dir_all(web_src.join("assets")).expect("mkdir web");
    std::fs::write(
        web_src.join("index.html"),
        b"<!doctype html><html><body><h1>MCU UI</h1></body></html>",
    )
    .expect("w index");
    std::fs::write(web_src.join("assets/app.js"), b"console.log('ready');\n").expect("w js");
    std::fs::write(
        web_src.join("assets/style.css"),
        b"body{background:#0b1020;}\n",
    )
    .expect("w css");

    let run_web = |store: &Store, sp: &str| {
        let src_tree = Tree {
            object: store.put_tree(&web_src).expect("put web src").into(),
            entries: Vec::new(),
        };
        let (bundle, _, man, idx_rs) =
            firmware_web_bundle(sp, src_tree, None, 4096, false, "", &Ctx::new())
                .expect("web bundle");
        let wver = check_web_bundle(sp, bundle, 4096, &Ctx::new()).expect("check web bundle");
        let (wpol, wpol_md) = evaluate_fleet_policy(
            sp,
            "full-modern-fleet",
            std::slice::from_ref(&wver),
            "gaia.web-bundle-verify",
            true,
            &Ctx::new(),
        )
        .expect("web bundle policy");
        (man, idx_rs, wver, wpol, wpol_md)
    };
    let (wm_a, wi_a, wv_a, wp_a, wpm_a) = run_web(&store_pa, &ps_a.display().to_string());
    let (wm_b, wi_b, wv_b, wp_b, _) = run_web(&store_pb, &ps_b.display().to_string());
    assert_eq!(wm_a.object, wm_b.object);
    assert_eq!(wi_a.object, wi_b.object);
    assert_eq!(wv_a.object, wv_b.object);
    assert_eq!(wp_a.object, wp_b.object);

    let wm_parsed: WebBundleManifest = serde_json::from_slice(
        &std::fs::read(wm_a.object.path_in(&store_pa).expect("wm")).expect("read wm"),
    )
    .expect("parse wm");
    assert_eq!(wm_parsed.format, WEB_BUNDLE_FORMAT);
    assert_eq!(wm_parsed.version, WEB_BUNDLE_VERSION);
    assert_eq!(wm_parsed.asset_count, 3);

    let wv_parsed: WebBundleVerifyReport = serde_json::from_slice(
        &std::fs::read(wv_a.object.path_in(&store_pa).expect("wv")).expect("read wv"),
    )
    .expect("parse wv");
    assert_eq!(wv_parsed.format, WEB_BUNDLE_VERIFY_FORMAT);
    assert_eq!(wv_parsed.version, WEB_BUNDLE_VERIFY_VERSION);
    assert!(wv_parsed.verified);
    assert!(wv_parsed.index_rs_verified);

    let idx_rs_text =
        std::fs::read_to_string(wi_a.object.path_in(&store_pa).expect("wi")).expect("read wi");
    assert!(idx_rs_text.contains("pub struct AssetEntry"));
    assert!(idx_rs_text.contains("pub type WebAssetEntry = AssetEntry;"));
    assert!(idx_rs_text.contains("pub const ASSETS: &[AssetEntry]"));
    assert!(idx_rs_text.contains("pub const WEB_ASSETS: &[WebAssetEntry] = ASSETS;"));
    assert!(idx_rs_text.contains("\"/index.html\""));

    let wmd = std::fs::read_to_string(wpm_a.object.path_in(&store_pa).expect("wpm")).expect("wpm");
    assert!(wmd.contains("gaia.web-bundle-verify"), "{wmd}");
    assert!(wmd.contains("3 asset(s)"), "{wmd}");
    assert!(wmd.contains("index_rs verified"), "{wmd}");

    // 8) Declarative board-agnostic Espressif partition-table compiler &
    //    fail-closed MD5 binary verifier (`gaia.firmware.partition-plan` ->
    //    `gaia.check.partition-plan` -> `gaia.check.fleet-policy`)!
    let part_spec = r#"[
      {"name":"nvs",          "type":"data", "subtype":"nvs",      "offset":"0x9000", "size":"24K"},
      {"name":"otadata",      "type":"data", "subtype":"ota",      "size":"8K"},
      {"name":"ota_0",        "type":"app",  "subtype":"ota_0",    "size":"1536K"},
      {"name":"ota_1",        "type":"app",  "subtype":"ota_1",    "size":"1536K"},
      {"name":"web_assets",   "type":"data", "subtype":"spiffs",   "size":"512K", "flags":["readonly"]},
      {"name":"clip_fixture", "type":"data", "subtype":"0x40",     "size":"256K", "flags":["readonly"]},
      {"name":"coredump",     "type":"data", "subtype":"coredump", "size":"64K"}
    ]"#;
    let flash_4m = 4 * 1024 * 1024u64;
    let run_parts = |sp: &str| {
        let (ptree, pbin, pcsv, pman) =
            firmware_partition_plan(sp, part_spec, flash_4m, 0, &Ctx::new())
                .expect("partition plan");
        let pver =
            check_partition_plan(sp, ptree, flash_4m, &Ctx::new()).expect("check partition plan");
        let (ppol, ppol_md) = evaluate_fleet_policy(
            sp,
            "full-modern-fleet",
            std::slice::from_ref(&pver),
            "gaia.partition-plan-verify",
            true,
            &Ctx::new(),
        )
        .expect("partition plan policy");
        (pbin, pcsv, pman, pver, ppol, ppol_md)
    };
    let (pb_a, pc_a, pm_a, pv_a, pp_a, ppm_a) = run_parts(&ps_a.display().to_string());
    let (pb_b, pc_b, pm_b, pv_b, pp_b, _) = run_parts(&ps_b.display().to_string());
    assert_eq!(pb_a.object, pb_b.object);
    assert_eq!(pc_a.object, pc_b.object);
    assert_eq!(pm_a.object, pm_b.object);
    assert_eq!(pv_a.object, pv_b.object);
    assert_eq!(pp_a.object, pp_b.object);

    let pm_parsed: PartitionPlanManifest = serde_json::from_slice(
        &std::fs::read(pm_a.object.path_in(&store_pa).expect("pm")).expect("read pm"),
    )
    .expect("parse pm");
    assert_eq!(pm_parsed.format, PARTITION_PLAN_FORMAT);
    assert_eq!(pm_parsed.version, PARTITION_PLAN_VERSION);
    assert_eq!(pm_parsed.partition_count, 7);
    assert_eq!(pm_parsed.ota_slot_count, 2);
    assert!(pm_parsed.has_otadata);

    let pv_parsed: PartitionPlanVerifyReport = serde_json::from_slice(
        &std::fs::read(pv_a.object.path_in(&store_pa).expect("pv")).expect("read pv"),
    )
    .expect("parse pv");
    assert_eq!(pv_parsed.format, PARTITION_PLAN_VERIFY_FORMAT);
    assert_eq!(pv_parsed.version, PARTITION_PLAN_VERIFY_VERSION);
    assert!(pv_parsed.verified);
    assert!(pv_parsed.md5_verified);
    assert!(pv_parsed.csv_verified);

    let ppmd = std::fs::read_to_string(ppm_a.object.path_in(&store_pa).expect("ppm")).expect("ppm");
    assert!(ppmd.contains("gaia.partition-plan-verify"), "{ppmd}");
    assert!(ppmd.contains("7 partitions (2 OTA slots)"), "{ppmd}");
    assert!(ppmd.contains("md5=ok"), "{ppmd}");

    // 9) Camera calibration bundler (`gaia.firmware.calibration-bundle` ->
    //    `gaia.check.calibration-bundle`) + full pure-Rust multi-partition
    //    `esp-merged` flash composition (`gaia.firmware.image-compose`) uniting
    //    bootloader + partition-plan + app + web_assets + clip_fixture +
    //    calibration -> `gaia.check.esp-merged` -> `gaia.check.fleet-policy`!
    let cal_spec = r#"{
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
    let compose_part_spec = r#"[
      {"name":"nvs",          "type":"data", "subtype":"nvs",      "offset":"0x9000", "size":"24K"},
      {"name":"otadata",      "type":"data", "subtype":"ota",      "size":"8K"},
      {"name":"ota_0",        "type":"app",  "subtype":"ota_0",    "size":"128K"},
      {"name":"web_assets",   "type":"data", "subtype":"spiffs",   "size":"16K", "flags":["readonly"]},
      {"name":"clip_fixture", "type":"data", "subtype":"0x40",     "size":"64K", "flags":["readonly"]},
      {"name":"calibration",  "type":"data", "subtype":"0x41",     "size":"4K",  "flags":["readonly"]},
      {"name":"coredump",     "type":"data", "subtype":"coredump", "size":"64K"}
    ]"#;
    let boot_bin_bytes = build_standalone_esp_ota_app(9, "bootloader", "1.0.0");
    let app_bin_bytes = build_standalone_esp_ota_app(9, "vision-fw", "2.4.0");
    let boot_bin_p = root.join("compose-boot.bin");
    let app_bin_p = root.join("compose-app.bin");
    std::fs::write(&boot_bin_p, &boot_bin_bytes).expect("w boot");
    std::fs::write(&app_bin_p, &app_bin_bytes).expect("w app");
    let compose_flash = 512 * 1024u64;

    let run_compose = |store: &Store, sp: &str| {
        let (cbun, cbin, cman, crs) =
            firmware_calibration_bundle(sp, cal_spec, &Ctx::new()).expect("cal bundle");
        let cver = check_calibration_bundle(sp, cbun, 640, 480, &Ctx::new()).expect("cal ver");

        let (_, pt_bin, _, _) =
            firmware_partition_plan(sp, compose_part_spec, compose_flash, 0, &Ctx::new())
                .expect("compose pt");
        let web_tree = Tree {
            object: store.put_tree(&web_src).expect("put web").into(),
            entries: Vec::new(),
        };
        let (_, wbin, _, _) = firmware_web_bundle(sp, web_tree, None, 4096, false, "", &Ctx::new())
            .expect("compose web");
        let clip_frames = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store
                .put_file(&root.join("components/fleet-fixtures/files/clip.bin"))
                .expect("put clip")
                .into(),
        };
        let boot_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&boot_bin_p).expect("put boot").into(),
        };
        let app_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&app_bin_p).expect("put app").into(),
        };

        let (merged_img, compose_man) = compose_image_artifacts(
            sp,
            &boot_art,
            0x0,
            &pt_bin,
            &app_art,
            "ota_0",
            "web_assets,clip_fixture,calibration",
            &[wbin, clip_frames, cbin.clone()],
            compose_flash,
            false,
            &Ctx::new(),
        )
        .expect("image compose");
        let esp_ver = check_esp_merged(
            sp,
            merged_img.clone(),
            "0x0",
            9,
            compose_flash,
            true,
            true,
            true,
            &Ctx::new(),
        )
        .expect("esp merged verify");
        let (pol, pol_md) = evaluate_fleet_policy(
            sp,
            "full-modern-fleet",
            &[cver.clone(), compose_man.clone(), esp_ver.clone()],
            "gaia.calibration-bundle-verify,gaia.image-compose,gaia.esp-merged-verify",
            true,
            &Ctx::new(),
        )
        .expect("compose policy");
        (cbin, cman, crs, cver, merged_img, compose_man, pol, pol_md)
    };

    let (cb_a, cm_a, cr_a, cv_a, mi_a, im_a, ip_a, ipm_a) =
        run_compose(&store_pa, &ps_a.display().to_string());
    let (cb_b, cm_b, cr_b, cv_b, mi_b, im_b, ip_b, _) =
        run_compose(&store_pb, &ps_b.display().to_string());
    assert_eq!(cb_a.object, cb_b.object);
    assert_eq!(cm_a.object, cm_b.object);
    assert_eq!(cr_a.object, cr_b.object);
    assert_eq!(cv_a.object, cv_b.object);
    assert_eq!(mi_a.object, mi_b.object);
    assert_eq!(im_a.object, im_b.object);
    assert_eq!(ip_a.object, ip_b.object);

    let cm_parsed: CalibrationBundleManifest = serde_json::from_slice(
        &std::fs::read(cm_a.object.path_in(&store_pa).expect("cm")).expect("read cm"),
    )
    .expect("parse cm");
    assert_eq!(cm_parsed.format, CALIBRATION_BUNDLE_FORMAT);
    assert_eq!(cm_parsed.version, CALIBRATION_BUNDLE_VERSION);
    assert_eq!(cm_parsed.bin_size_bytes, CALIBRATION_BIN_BYTES as u64);

    let cv_parsed: CalibrationVerifyReport = serde_json::from_slice(
        &std::fs::read(cv_a.object.path_in(&store_pa).expect("cv")).expect("read cv"),
    )
    .expect("parse cv");
    assert_eq!(cv_parsed.format, CALIBRATION_VERIFY_FORMAT);
    assert_eq!(cv_parsed.version, CALIBRATION_VERIFY_VERSION);
    assert!(cv_parsed.verified);
    assert!(cv_parsed.const_rs_verified);

    let im_parsed: ImageComposeManifest = serde_json::from_slice(
        &std::fs::read(im_a.object.path_in(&store_pa).expect("im")).expect("read im"),
    )
    .expect("parse im");
    assert_eq!(im_parsed.format, IMAGE_COMPOSE_FORMAT);
    assert_eq!(im_parsed.version, IMAGE_COMPOSE_VERSION);
    assert!(im_parsed.verified);
    assert!(im_parsed.esp_merged_verified);
    assert_eq!(im_parsed.segment_count, 6);

    let ipmd = std::fs::read_to_string(ipm_a.object.path_in(&store_pa).expect("ipm")).expect("ipm");
    assert!(ipmd.contains("gaia.calibration-bundle-verify"), "{ipmd}");
    assert!(ipmd.contains("gaia.image-compose"), "{ipmd}");
    assert!(ipmd.contains("gaia.esp-merged-verify"), "{ipmd}");
}

#[test]
fn firmware_composed_device_recipe_assembles_verifies_inspects_offline_reproducibly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let recipes_dir = repo().join("recipes");

    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board");

    // Single device component containing ELF, bootloader, app, clip fixture, and static Web UI.
    std::fs::create_dir_all(root.join("components/device-src/files/bin")).expect("mkdir bin");
    std::fs::create_dir_all(root.join("components/device-src/files/web/assets"))
        .expect("mkdir web");
    let rv_elf = build_sized_mcu_elf32(EM_RISCV, 0x4200_0000, 0x3FC8_0000, 1024, 128, 256);
    std::fs::write(
        root.join("components/device-src/files/bin/app.elf"),
        &rv_elf,
    )
    .expect("elf");
    let boot_bin = build_standalone_esp_ota_app(9, "bootloader", "1.0.0");
    let app_bin = build_standalone_esp_ota_app(9, "vision-fw", "2.4.0");
    std::fs::write(root.join("components/device-src/files/boot.bin"), &boot_bin).expect("boot");
    std::fs::write(root.join("components/device-src/files/app.bin"), &app_bin).expect("app");
    let clip_bytes: Vec<u8> = (0..(160 * 120 * 2))
        .map(|i| ((i * 29 + 3) & 0xFF) as u8)
        .collect();
    std::fs::write(
        root.join("components/device-src/files/clip.bin"),
        &clip_bytes,
    )
    .expect("clip");
    std::fs::write(
        root.join("components/device-src/files/web/index.html"),
        b"<!doctype html><html><body><h1>Device UI</h1></body></html>",
    )
    .expect("index");
    std::fs::write(
        root.join("components/device-src/files/web/assets/app.js"),
        b"console.log('composed-ok');\n",
    )
    .expect("js");
    std::fs::write(
        root.join("components/device-src/component.toml"),
        "version = 1\nname = \"device-src\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("comp");

    let part_spec = r#"[{"name":"nvs","type":"data","subtype":"nvs","offset":"0x9000","size":"24K"},{"name":"otadata","type":"data","subtype":"ota","size":"8K"},{"name":"ota_0","type":"app","subtype":"ota_0","size":"128K"},{"name":"web_assets","type":"data","subtype":"spiffs","size":"16K","flags":["readonly"]},{"name":"clip_fixture","type":"data","subtype":"0x40","size":"64K","flags":["readonly"]},{"name":"calibration","type":"data","subtype":"0x41","size":"4K","flags":["readonly"]},{"name":"coredump","type":"data","subtype":"coredump","size":"64K"}]"#;
    let cal_spec = r#"{"name":"mono-gs-640x480","width":640,"height":480,"fx":512.25,"fy":511.75,"cx":320.5,"cy":240.25,"k1":-0.125,"k2":0.0625,"p1":0.001,"p2":-0.002,"k3":-0.015625,"tag_size_mm":165.1,"reprojection_error_px":0.24}"#;

    std::fs::write(
        root.join("product.toml"),
        format!(
            r#"version = 1
name = "composed-edge-device"

[components]
device_src = "components/device-src/component.toml"

[[images]]
name = "device"
board = "boards/rv-mcu/board.toml"
components = ["device_src"]
recipe = "firmware-composed-device"

[images.settings]
product_name = "composed-edge-device"
image_name = "device"
chip = "rv32-soc"
target_triple = "riscv32imac-unknown-none-elf"
flash_size_bytes = 524288
flash_size_label = "512KB"
expected_chip_id = 9
partition_spec = '{part_spec}'
calibration_spec = '{cal_spec}'
cal_expected_width = 640
cal_expected_height = 480
clip_name = "corridor-r8"
clip_width = 160
clip_height = 120
clip_fourcc = "R8"
clip_frame_count = 2
clip_fps_x10 = 300
flash_hints = '{{"device":{{"flash_offset_hex":"0x0","image_format":"esp-merged"}}}}'
"#
        ),
    )
    .expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    // 1) `gaia plan` succeeds completely offline with PATH="".
    let plan = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "plan",
            "product.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
        ])
        .current_dir(root)
        .env("GAIA_STORE", root.join("plan-store"))
        .env("PATH", "")
        .output()
        .expect("gaia plan");
    assert!(
        plan.status.success(),
        "gaia plan failed:\n{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let plan_stdout = String::from_utf8_lossy(&plan.stdout);
    for stage in [
        "device::partition_plan",
        "device::partition_verify",
        "device::web_bundle",
        "device::web_verify",
        "device::clip_bundle",
        "device::clip_verify",
        "device::cal_bundle",
        "device::cal_verify",
        "device::image_compose",
        "device::esp_merged_verify",
        "device::image_inspect",
        "device::flash_manifest",
        "device::release",
        "device::release_verify",
        "device::policy",
        "device::release_html",
    ] {
        assert!(
            plan_stdout.contains(stage),
            "missing stage `{stage}` in plan:\n{plan_stdout}"
        );
    }

    // 2) `gaia build` across two fresh stores with PATH="" reproduces every output byte-for-byte!
    let run_build = |store: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .output()
            .expect("gaia build");
        assert!(
            out.status.success(),
            "gaia build failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let out_a = run_build(&root.join("a/store"));
    let out_b = run_build(&root.join("b/store"));

    for key in [
        "device.image",
        "device.compose_manifest",
        "device.partitions_bin",
        "device.partitions_csv",
        "device.partition_plan",
        "device.partition_verify",
        "device.web_manifest",
        "device.web_index_rs",
        "device.web_verify",
        "device.clip_manifest",
        "device.clip_verify",
        "device.cal_bin",
        "device.cal_manifest",
        "device.cal_const_rs",
        "device.cal_verify",
        "device.esp_merged_verify",
        "device.image_inspect",
        "device.image_inspect_md",
        "device.image_inspect_svg",
        "device.flash_manifest",
        "device.release_verify",
        "device.policy_report",
        "device.policy_summary",
        "device.release_html",
    ] {
        let bytes_a = std::fs::read(&out_a[key]).unwrap_or_else(|e| panic!("read a {key}: {e}"));
        let bytes_b = std::fs::read(&out_b[key]).unwrap_or_else(|e| panic!("read b {key}: {e}"));
        assert_eq!(
            bytes_a, bytes_b,
            "{key} must be byte-identical across fresh stores with PATH=\"\""
        );
    }

    let pol: FleetPolicyReport =
        serde_json::from_slice(&std::fs::read(&out_a["device.policy_report"]).expect("pol"))
            .expect("parse pol");
    assert!(pol.passed);
    assert_eq!(pol.passed_gates, 9);
    assert_eq!(pol.failed_gates, 0);

    let insp: ImageInspectReport =
        serde_json::from_slice(&std::fs::read(&out_a["device.image_inspect"]).expect("insp"))
            .expect("parse insp");
    assert_eq!(insp.format, IMAGE_INSPECT_FORMAT);
    assert_eq!(insp.version, IMAGE_INSPECT_VERSION);
    assert!(insp.verified);
    assert!(insp.partition_table_md5_verified);
    assert_eq!(insp.bootloader_chip_id, 9);
    assert_eq!(insp.partition_count, 7);
    assert_eq!(insp.populated_partition_count, 4);
    assert!(insp.partitions.iter().any(|p| {
        p.label == "ota_0"
            && p.app_desc.as_ref().map(|d| d.project_name.as_str()) == Some("vision-fw")
    }));
    assert!(insp.partitions.iter().any(|p| {
        p.label == "calibration"
            && p.detected_payload
                .as_ref()
                .is_some_and(|d| d.kind == "gcal-v1" && d.crc32c_verified == Some(true))
    }));
    assert!(insp.partitions.iter().any(|p| {
        p.label == "web_assets"
            && p.detected_payload
                .as_ref()
                .is_some_and(|d| d.kind == "web-assets")
    }));
    assert!(insp.partitions.iter().any(|p| {
        p.label == "clip_fixture"
            && p.detected_payload
                .as_ref()
                .is_some_and(|d| d.kind == "clip-fixture")
    }));

    let svg = std::fs::read_to_string(&out_a["device.image_inspect_svg"]).expect("svg");
    assert!(svg.starts_with("<svg "));
    assert!(svg.contains("#0d1117"));
    assert!(svg.contains("Gaia Espressif Flash Map"));
    assert!(svg.contains("gcal-v1"));
    assert!(!svg.contains(&root.display().to_string()));

    let rel_ver: ReleaseVerifyReport =
        serde_json::from_slice(&std::fs::read(&out_a["device.release_verify"]).expect("rv"))
            .expect("parse rv");
    assert!(rel_ver.verified);
    assert!(rel_ver.image_inspect_verified);
    assert!(rel_ver.image_inspect_svg_verified);

    let html = std::fs::read_to_string(&out_a["device.release_html"]).expect("html");
    assert!(html.contains("POLICY PASS (9/9)"));
    assert!(html.contains("FLASH-MANIFEST"));
    assert!(html.contains("FLASH-MAP: 4/7 parts"));
    assert!(html.contains("Flash Partition Utilization &amp; Visual Map"));
    assert!(html.contains("Gaia Espressif Flash Map"));
    assert!(html.contains("gcal-v1"));
    assert!(html.contains("CLIP: corridor-r8 (160x120 R8, 2f)"));
    assert!(html.contains("WEB-UI: 2 assets"));
    assert!(html.contains("Embedded Web UI Bundle"));
    assert!(!html.contains("<script"));
    assert!(!html.contains("http://"));
    assert!(!html.contains("https://"));
    assert!(!html.contains("MIN (us)"));
    assert!(!html.contains(&root.display().to_string()));

    // 3) Pure-Rust symbol-level `gaia.firmware.bloat-diff` -> `gaia.check.fleet-policy`
    //    comparing two RV32 ELFs across two fresh stores!
    let base_elf_p = root.join("bloat-base.elf");
    let cand_elf_p = root.join("bloat-cand.elf");
    std::fs::write(&base_elf_p, &rv_elf).expect("w bloat base");
    let cand_elf = build_sized_mcu_elf32(EM_RISCV, 0x4200_0000, 0x3FC8_0000, 1280, 128, 320);
    std::fs::write(&cand_elf_p, &cand_elf).expect("w bloat cand");

    let run_bloat = |sp: &Path| {
        let store = Store::open(sp).expect("open store");
        let s = sp.display().to_string();
        let b = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store.put_file(&base_elf_p).expect("put b").into(),
        };
        let c = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store.put_file(&cand_elf_p).expect("put c").into(),
        };
        let (rep, md, svg) =
            firmware_bloat_diff(&s, b, c, 512, 128, true, 20, &Ctx::new()).expect("bloat diff");
        let (pol, pol_md) = evaluate_fleet_policy(
            &s,
            "composed-edge-device",
            std::slice::from_ref(&rep),
            "gaia.bloat-diff",
            true,
            &Ctx::new(),
        )
        .expect("bloat policy");
        (rep, md, svg, pol, pol_md)
    };
    let (br_a, bmd_a, bsvg_a, bpol_a, bpol_md_a) = run_bloat(&root.join("bloat-a/store"));
    let (br_b, bmd_b, bsvg_b, bpol_b, _) = run_bloat(&root.join("bloat-b/store"));
    assert_eq!(br_a.object, br_b.object);
    assert_eq!(bmd_a.object, bmd_b.object);
    assert_eq!(bsvg_a.object, bsvg_b.object);
    assert_eq!(bpol_a.object, bpol_b.object);

    let bloat_store = Store::open(root.join("bloat-a/store")).expect("bloat store");
    let brep: BloatDiffReport = serde_json::from_slice(
        &std::fs::read(br_a.object.path_in(&bloat_store).expect("br")).expect("read br"),
    )
    .expect("parse br");
    assert_eq!(brep.format, BLOAT_DIFF_FORMAT);
    assert_eq!(brep.version, BLOAT_DIFF_VERSION);
    assert!(brep.passed);
    assert_eq!(brep.flash_delta, 256);
    assert_eq!(brep.ram_delta, 64);

    let bsvg = std::fs::read_to_string(bsvg_a.object.path_in(&bloat_store).expect("bsvg"))
        .expect("read bsvg");
    assert!(bsvg.contains("Gaia ELF Flash Bloat Waterfall"));
    assert!(bsvg.contains("#0d1117"));

    let bpol_md = std::fs::read_to_string(bpol_md_a.object.path_in(&bloat_store).expect("bpmd"))
        .expect("read bpmd");
    assert!(bpol_md.contains("gaia.bloat-diff"), "{bpol_md}");
    assert!(bpol_md.contains("flash +256 B, RAM +64 B"), "{bpol_md}");
}

#[test]
fn firmware_fleet_release_recipe_runs_offline_and_reproduces_every_output_across_stores() {
    use gaia_firmware_elf::{
        OTA_VERIFY_CHAIN_FORMAT, OTA_VERIFY_CHAIN_VERSION, Ofw1Location, OtaVerifyChainReport,
        VersionComparison, stamp_ofw1_image,
    };
    use gaia_size::{
        ELF_STRINGS_AUDIT_FORMAT, ELF_STRINGS_AUDIT_VERSION, ElfStringsAuditReport,
        STACK_BUDGET_FORMAT, STACK_BUDGET_VERSION, StackBudgetReport, StackBudgetStatus,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let recipes_dir = repo().join("recipes");

    // Two distinct MCU boards (ARM Cortex-M + RISC-V RV32) built with zero external tools
    // and aggregated by `recipes/firmware-fleet-release.toml` (16-gate zero-external-tool factory)!
    std::fs::create_dir_all(root.join("boards/arm-mcu")).expect("mkdir arm");
    std::fs::write(
        root.join("boards/arm-mcu/board.toml"),
        "version = 1\nname = \"arm-mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"thumbv7em-none-eabihf\"\n",
    )
    .expect("board arm");
    std::fs::create_dir_all(root.join("boards/rv-mcu")).expect("mkdir rv");
    std::fs::write(
        root.join("boards/rv-mcu/board.toml"),
        "version = 1\nname = \"rv-mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("board rv");

    // Build candidate RV32 ELF with .text, .rodata (clean strings), .data, .bss, .stack_sizes, .symtab
    let build_rich_rv_elf = |text_len: usize, data_len: usize, bss_size: u32| -> Vec<u8> {
        let flash_base: u32 = 0x4200_0000;
        let ram_base: u32 = 0x3FC8_0000;
        let text_bytes = vec![0xaa; text_len];
        let rodata_bytes = b"fleet-app-v3.0.0\0sensor_ready\0ok_status\0".to_vec();
        let data_bytes = vec![0x55; data_len];

        let mut strtab = vec![0u8];
        let sym_reset = push_strtab(&mut strtab, "Reset_Handler");
        let sym_dsp = push_strtab(&mut strtab, "_RNvCs1234_3dsp9fft_frame");
        let sym_data = push_strtab(&mut strtab, "STATE");
        let sym_bss = push_strtab(&mut strtab, "HEAP");

        let mut symtab = Vec::new();
        let mut add_sym = |name: u32, info: u8, shndx: u16, val: u32, size: u32| {
            symtab.extend_from_slice(&name.to_le_bytes());
            symtab.extend_from_slice(&val.to_le_bytes());
            symtab.extend_from_slice(&size.to_le_bytes());
            symtab.push(info);
            symtab.push(0);
            symtab.extend_from_slice(&shndx.to_le_bytes());
        };
        add_sym(0, 0, 0, 0, 0);
        add_sym(sym_reset, 0x12, 1, flash_base, 256);
        add_sym(sym_dsp, 0x12, 1, flash_base + 256, (text_len - 256) as u32);
        add_sym(sym_data, 0x11, 3, ram_base, data_len as u32);
        add_sym(sym_bss, 0x11, 4, ram_base + data_len as u32, bss_size);

        // .stack_sizes: Reset_Handler = 128 B (0x80 0x01), dsp::fft_frame = 1024 B (0x80 0x08)
        let mut stack_sizes = Vec::new();
        stack_sizes.extend_from_slice(&flash_base.to_le_bytes());
        stack_sizes.extend_from_slice(&[0x80, 0x01]);
        stack_sizes.extend_from_slice(&(flash_base + 256).to_le_bytes());
        stack_sizes.extend_from_slice(&[0x80, 0x08]);

        let mut shstrtab = vec![0u8];
        let s_text = push_strtab(&mut shstrtab, ".text");
        let s_rodata = push_strtab(&mut shstrtab, ".rodata");
        let s_data = push_strtab(&mut shstrtab, ".data");
        let s_bss = push_strtab(&mut shstrtab, ".bss");
        let s_stack = push_strtab(&mut shstrtab, ".stack_sizes");
        let s_symtab = push_strtab(&mut shstrtab, ".symtab");
        let s_strtab = push_strtab(&mut shstrtab, ".strtab");
        let s_shstrtab = push_strtab(&mut shstrtab, ".shstrtab");

        let phoff: u32 = 52;
        let phnum: u16 = 2;
        let mut out = vec![0u8; 52 + 2 * 32];

        let off_text = out.len() as u32;
        out.extend_from_slice(&text_bytes);
        let off_rodata = out.len() as u32;
        out.extend_from_slice(&rodata_bytes);
        let off_data = out.len() as u32;
        out.extend_from_slice(&data_bytes);
        let off_stack = out.len() as u32;
        out.extend_from_slice(&stack_sizes);
        let off_symtab = out.len() as u32;
        out.extend_from_slice(&symtab);
        let off_strtab = out.len() as u32;
        out.extend_from_slice(&strtab);
        let off_shstrtab = out.len() as u32;
        out.extend_from_slice(&shstrtab);

        let shoff = out.len() as u32;
        let ro_addr = flash_base + text_len as u32;
        let shdrs: [[u32; 8]; 9] = [
            [0, 0, 0, 0, 0, 0, 0, 0],
            [s_text, 1, 0x6, flash_base, off_text, text_len as u32, 0, 0],
            [
                s_rodata,
                1,
                0x2,
                ro_addr,
                off_rodata,
                rodata_bytes.len() as u32,
                0,
                0,
            ],
            [s_data, 1, 0x3, ram_base, off_data, data_len as u32, 0, 0],
            [s_bss, 8, 0x3, ram_base + data_len as u32, 0, bss_size, 0, 0],
            [s_stack, 1, 0, 0, off_stack, stack_sizes.len() as u32, 0, 0],
            [s_symtab, 2, 0, 0, off_symtab, symtab.len() as u32, 7, 16],
            [s_strtab, 3, 0, 0, off_strtab, strtab.len() as u32, 0, 0],
            [
                s_shstrtab,
                3,
                0,
                0,
                off_shstrtab,
                shstrtab.len() as u32,
                0,
                0,
            ],
        ];
        for [name, kind, flags, addr, off, size, link, entsize] in shdrs {
            out.extend_from_slice(&name.to_le_bytes());
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&addr.to_le_bytes());
            out.extend_from_slice(&off.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&link.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&4u32.to_le_bytes());
            out.extend_from_slice(&entsize.to_le_bytes());
        }

        let mut hdr = Vec::with_capacity(52);
        hdr.extend_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        hdr.extend_from_slice(&2u16.to_le_bytes());
        hdr.extend_from_slice(&EM_RISCV.to_le_bytes());
        hdr.extend_from_slice(&1u32.to_le_bytes());
        hdr.extend_from_slice(&flash_base.to_le_bytes());
        hdr.extend_from_slice(&phoff.to_le_bytes());
        hdr.extend_from_slice(&shoff.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&52u16.to_le_bytes());
        hdr.extend_from_slice(&32u16.to_le_bytes());
        hdr.extend_from_slice(&phnum.to_le_bytes());
        hdr.extend_from_slice(&40u16.to_le_bytes());
        hdr.extend_from_slice(&(shdrs.len() as u16).to_le_bytes());
        hdr.extend_from_slice(&8u16.to_le_bytes());
        out[..52].copy_from_slice(&hdr);

        let flash_filesz = (text_len + rodata_bytes.len()) as u32;
        let phdrs: [(u32, u32, u32, u32, u32, u32); 2] = [
            (
                off_text,
                flash_base,
                flash_base,
                flash_filesz,
                flash_filesz,
                5,
            ),
            (
                off_data,
                ram_base,
                flash_base + flash_filesz,
                data_len as u32,
                data_len as u32 + bss_size,
                6,
            ),
        ];
        for (i, (off, vaddr, paddr, filesz, memsz, flags)) in phdrs.into_iter().enumerate() {
            let p = 52 + i * 32;
            out[p..p + 4].copy_from_slice(&1u32.to_le_bytes());
            out[p + 4..p + 8].copy_from_slice(&off.to_le_bytes());
            out[p + 8..p + 12].copy_from_slice(&vaddr.to_le_bytes());
            out[p + 12..p + 16].copy_from_slice(&paddr.to_le_bytes());
            out[p + 16..p + 20].copy_from_slice(&filesz.to_le_bytes());
            out[p + 20..p + 24].copy_from_slice(&memsz.to_le_bytes());
            out[p + 24..p + 28].copy_from_slice(&flags.to_le_bytes());
            out[p + 28..p + 32].copy_from_slice(&4u32.to_le_bytes());
        }
        out
    };

    let arm_elf = build_sized_mcu_elf32(EM_ARM, 0x0800_0000, 0x2000_0000, 512, 64, 128);
    let rv_base_elf = build_rich_rv_elf(1024, 128, 256);
    let rv_cand_elf = build_rich_rv_elf(1280, 128, 320);

    std::fs::create_dir_all(root.join("components/arm-fw/files/bin")).expect("mkdir arm comp");
    std::fs::write(root.join("components/arm-fw/files/bin/app.elf"), &arm_elf).expect("w arm elf");
    std::fs::write(
        root.join("components/arm-fw/component.toml"),
        "version = 1\nname = \"arm-fw\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("arm comp");

    std::fs::create_dir_all(root.join("components/rv-fw/files/bin")).expect("mkdir rv comp");
    std::fs::write(
        root.join("components/rv-fw/files/bin/app.elf"),
        &rv_cand_elf,
    )
    .expect("w rv elf");
    std::fs::write(
        root.join("components/rv-fw/component.toml"),
        "version = 1\nname = \"rv-fw\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("rv comp");

    // Release fixture component: Cargo.lock, baseline & candidate ELFs, bootloader + app,
    // OFW1 OTA base/target binaries, and verified hardware proof bundle (`proof/`).
    std::fs::create_dir_all(root.join("components/release-fixtures/files/elf"))
        .expect("mkdir elf dir");
    std::fs::create_dir_all(root.join("components/release-fixtures/files/ota"))
        .expect("mkdir ota dir");
    let proof_dir = root.join("components/release-fixtures/files/proof");
    std::fs::create_dir_all(proof_dir.join("captures")).expect("mkdir proof cap");
    std::fs::write(
        root.join("components/release-fixtures/files/Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"fleet-app\"\nversion = \"3.0.0\"\ndependencies = [\n \"dsp-kernel\",\n]\n\n[[package]]\nname = \"dsp-kernel\"\nversion = \"1.2.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"3333333333333333333333333333333333333333333333333333333333333333\"\n",
    )
    .expect("w Cargo.lock");
    std::fs::write(
        root.join("components/release-fixtures/files/elf/baseline.elf"),
        &rv_base_elf,
    )
    .expect("w base elf");
    std::fs::write(
        root.join("components/release-fixtures/files/elf/candidate.elf"),
        &rv_cand_elf,
    )
    .expect("w cand elf");
    let boot_bin = build_standalone_esp_ota_app(9, "bootloader", "1.0.0");
    let app_bin = build_standalone_esp_ota_app(9, "fleet-app", "3.0.0");
    std::fs::write(
        root.join("components/release-fixtures/files/boot.bin"),
        &boot_bin,
    )
    .expect("w boot");
    std::fs::write(
        root.join("components/release-fixtures/files/app.bin"),
        &app_bin,
    )
    .expect("w app");
    let raw_ota_base = vec![0x42u8; 16384 - 40];
    let mut raw_ota_target = raw_ota_base.clone();
    for (i, b) in raw_ota_target[4096..8192].iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(13).wrapping_add(7);
    }
    let (ota_base, _) = stamp_ofw1_image(&raw_ota_base, "rv32-soc", 1, 2, 1, Ofw1Location::Trailer)
        .expect("ofw1 base");
    let (ota_target, _) =
        stamp_ofw1_image(&raw_ota_target, "rv32-soc", 1, 2, 2, Ofw1Location::Trailer)
            .expect("ofw1 target");
    std::fs::write(
        root.join("components/release-fixtures/files/ota/base.bin"),
        &ota_base,
    )
    .expect("w ota base");
    std::fs::write(
        root.join("components/release-fixtures/files/ota/target.bin"),
        &ota_target,
    )
    .expect("w ota target");

    // Populate verified hardware proof bundle inside `components/release-fixtures/files/proof/`.
    std::fs::write(proof_dir.join("captures/rv.log"), b"seq=1 boot ok\n").expect("w log");
    std::fs::write(
        proof_dir.join("soak-gate.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "passed": true,
            "boards": [{
                "board": "rv_node",
                "file": "captures/rv.log",
                "line_count": 200,
                "soak_duration_ms": 30000,
                "max_heartbeat_gap_ms": 200,
                "frame_count": 900,
                "fps": 30.0,
                "avg_us": 26500,
                "p50_us": 26100,
                "p90_us": 27200,
                "p99_us": 28000,
                "max_us": 29500,
                "faults": {"panics": 0, "backtraces": 0, "underruns": 0, "drops": 0, "csi_errors": 0, "seq_gaps": 0},
                "passed": true
            }]
        }))
        .expect("json"),
    )
    .expect("w soak");
    std::fs::write(
        proof_dir.join("bench-table.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "passed": true,
            "rows": [{
                "board": "rv_node",
                "width": 160,
                "height": 120,
                "fourcc": "R8",
                "baseline": {"fps_x10": 240, "avg_us": 36000, "p50_us": 35500, "p90_us": 37000, "p99_us": 38200, "max_us": 39500},
                "candidate": {"fps_x10": 300, "avg_us": 26500, "p50_us": 26100, "p90_us": 27200, "p99_us": 28000, "max_us": 29500},
                "fps_ratio": "1.25x",
                "passed": true
            }]
        }))
        .expect("json"),
    )
    .expect("w bench");
    let h_cap = gaia_store::file_digest(&proof_dir.join("captures/rv.log"))
        .expect("h cap")
        .hex();
    let h_soak = gaia_store::file_digest(&proof_dir.join("soak-gate.json"))
        .expect("h soak")
        .hex();
    let h_bench = gaia_store::file_digest(&proof_dir.join("bench-table.json"))
        .expect("h bench")
        .hex();
    std::fs::write(
        proof_dir.join("proof-summary.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "product": "multi-target-fleet-release",
            "passed": true,
            "files": [
                {"path": "captures/rv.log", "sha256": h_cap},
                {"path": "soak-gate.json", "sha256": h_soak},
                {"path": "bench-table.json", "sha256": h_bench}
            ]
        }))
        .expect("json"),
    )
    .expect("w proof sum");

    std::fs::write(
        root.join("components/release-fixtures/component.toml"),
        "version = 1\nname = \"release-fixtures\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("fixtures comp");

    let part_spec = r#"[{"name":"nvs","type":"data","subtype":"nvs","offset":"0x9000","size":"24K"},{"name":"otadata","type":"data","subtype":"ota","size":"8K"},{"name":"ota_0","type":"app","subtype":"ota_0","size":"128K"},{"name":"coredump","type":"data","subtype":"coredump","size":"64K"}]"#;
    let mem_regions = r#"[{"name":"flash","limit_bytes":"64K","warn_pct":75,"fail_pct":95},{"name":"dram","limit_bytes":"16K","warn_pct":75,"fail_pct":95}]"#;
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("gaia.lock");

    std::fs::write(
        root.join("product.toml"),
        format!(
            r#"version = 1
name = "multi-target-fleet-release"

[components]
arm_fw = "components/arm-fw/component.toml"
rv_fw = "components/rv-fw/component.toml"
release_fixtures = "components/release-fixtures/component.toml"

[[images]]
name = "arm_node"
board = "boards/arm-mcu/board.toml"
components = ["arm_fw"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
elf = "bin/app.elf"
target_triple = "thumbv7em-none-eabihf"
chip = "cortex-m4"

[[images]]
name = "rv_node"
board = "boards/rv-mcu/board.toml"
components = ["rv_fw"]
recipe = "mcu-firmware-prebuilt"

[images.settings]
elf = "bin/app.elf"
target_triple = "riscv32imac-unknown-none-elf"
chip = "rv32-soc"

[[images]]
name = "fleet"
board = "boards/rv-mcu/board.toml"
components = ["release_fixtures"]
recipe = "firmware-fleet-release"

[images.settings]
firmware_version = "3.0.0"
release_tag = "v3.0.0"
sbom_target_triple = "riscv32imac-unknown-none-elf"
sbom_chip = "rv32-soc"
sbom_forbid_git_sources = true
sbom_require_registry_checksums = true
sbom_require_symbol_audit_pass = true
flash_size_bytes = 524288
table_offset = 32768
partition_spec = '{part_spec}'
bootloader_offset = 0
expected_bootloader_offset = "0x0"
expected_chip_id = 9
memory_regions_json = '{mem_regions}'
stack_max_function_bytes = 2048
stack_warn_function_bytes = 1536
stack_require_section = true
strings_forbid_host_paths = true
strings_forbidden_substrings = "SECRET_KEY"
bloat_max_flash_growth_bytes = 512
bloat_max_ram_growth_bytes = 128
ota_base_version = "2.9.0"
ota_target_version = "3.0.0"
ota_require_version_bump = true
proof_subdir = "proof"
proof_strict_manifest = true
target_caps = "arm_node:flash=64K,ram=16K; rv_node:flash=1M,ram=256K"
"#
        ),
    )
    .expect("product.toml");

    let run_build = |store: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .output()
            .expect("gaia build");
        assert!(
            out.status.success(),
            "gaia build failed with PATH=\"\":\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let out_a = run_build(&root.join("a/store"));
    let out_b = run_build(&root.join("b/store"));

    // Verify EVERY single file output of the 16-gate `firmware-fleet-release` recipe is
    // byte-identical across fresh stores with PATH=""!
    for key in [
        "fleet.composed_image",
        "fleet.compose_manifest",
        "fleet.partitions_bin",
        "fleet.partitions_csv",
        "fleet.partition_plan",
        "fleet.partition_verify",
        "fleet.esp_merged_verify",
        "fleet.image_inspect",
        "fleet.image_inspect_md",
        "fleet.image_inspect_svg",
        "fleet.memory_budget",
        "fleet.memory_budget_md",
        "fleet.memory_budget_svg",
        "fleet.stack_budget",
        "fleet.stack_budget_md",
        "fleet.stack_budget_svg",
        "fleet.symbol_audit",
        "fleet.symbol_audit_md",
        "fleet.elf_strings_audit",
        "fleet.elf_strings_audit_md",
        "fleet.bloat_diff",
        "fleet.bloat_diff_md",
        "fleet.bloat_diff_svg",
        "fleet.firmware_sbom",
        "fleet.firmware_sbom_md",
        "fleet.sbom_verify",
        "fleet.ota_delta_manifest",
        "fleet.ota_delta_verify",
        "fleet.ota_verify_chain",
        "fleet.ota_verify_chain_md",
        "fleet.hardware_proof",
        "fleet.soak_summary",
        "fleet.bench_rows",
        "fleet.bundle",
        "fleet.summary",
        "fleet.bundle_verify",
        "fleet.fleet_budget",
        "fleet.fleet_budget_md",
        "fleet.flash_manifest",
        "fleet.ota_manifest",
        "fleet.sha256sums",
        "fleet.release_verify",
        "fleet.policy_report",
        "fleet.policy_summary",
        "fleet.fleet_matrix",
        "fleet.fleet_matrix_md",
        "fleet.changelog",
        "fleet.changelog_md",
        "fleet.release_html",
        "fleet.fleet_html",
    ] {
        let bytes_a = std::fs::read(&out_a[key]).unwrap_or_else(|e| panic!("read a {key}: {e}"));
        let bytes_b = std::fs::read(&out_b[key]).unwrap_or_else(|e| panic!("read b {key}: {e}"));
        assert_eq!(
            bytes_a, bytes_b,
            "{key} must be byte-identical across fresh stores with PATH=\"\""
        );
    }

    // Verify CycloneDX SBOM, memory-budget, stack-budget, elf-strings-audit, ota-verify-chain, changelog
    let cdx: FirmwareSbom =
        serde_json::from_slice(&std::fs::read(&out_a["fleet.firmware_sbom"]).expect("cdx"))
            .expect("parse cdx");
    assert_eq!(cdx.format, FIRMWARE_SBOM_FORMAT);
    assert_eq!(cdx.version, FIRMWARE_SBOM_VERSION);
    assert_eq!(cdx.bom_format, "CycloneDX");
    assert_eq!(cdx.spec_version, "1.5");
    assert_eq!(cdx.components.len(), 2);
    assert_eq!(cdx.gaia.symbol_audit_passed, Some(true));
    assert_eq!(
        std::fs::read(&out_a["fleet.firmware_sbom"]).expect("cdx a"),
        std::fs::read(out_a["fleet.release"].join("firmware-sbom.cdx.json")).expect("rel cdx")
    );

    let mb: MemoryBudgetReport =
        serde_json::from_slice(&std::fs::read(&out_a["fleet.memory_budget"]).expect("mb"))
            .expect("parse mb");
    assert_eq!(mb.format, MEMORY_BUDGET_FORMAT);
    assert_eq!(mb.version, MEMORY_BUDGET_VERSION);
    assert!(mb.passed);
    assert_eq!(mb.region_count, 2);

    let sb: StackBudgetReport =
        serde_json::from_slice(&std::fs::read(&out_a["fleet.stack_budget"]).expect("sb"))
            .expect("parse sb");
    assert_eq!(sb.format, STACK_BUDGET_FORMAT);
    assert_eq!(sb.version, STACK_BUDGET_VERSION);
    assert!(sb.passed);
    assert_eq!(sb.status, StackBudgetStatus::Ok);
    assert_eq!(sb.max_stack_bytes, 1024);

    let esa: ElfStringsAuditReport =
        serde_json::from_slice(&std::fs::read(&out_a["fleet.elf_strings_audit"]).expect("esa"))
            .expect("parse esa");
    assert_eq!(esa.format, ELF_STRINGS_AUDIT_FORMAT);
    assert_eq!(esa.version, ELF_STRINGS_AUDIT_VERSION);
    assert!(esa.passed);
    assert_eq!(esa.host_path_leak_count, 0);
    assert_eq!(esa.offending_count, 0);

    let ovc: OtaVerifyChainReport =
        serde_json::from_slice(&std::fs::read(&out_a["fleet.ota_verify_chain"]).expect("ovc"))
            .expect("parse ovc");
    assert_eq!(ovc.format, OTA_VERIFY_CHAIN_FORMAT);
    assert_eq!(ovc.version, OTA_VERIFY_CHAIN_VERSION);
    assert!(ovc.verified);
    assert!(ovc.bit_for_bit_match);
    assert!(ovc.crc32c_all_blocks_verified);
    assert_eq!(ovc.version_comparison, VersionComparison::Upgrade);

    let cl_parsed: ChangelogReport =
        serde_json::from_slice(&std::fs::read(&out_a["fleet.changelog"]).expect("cl"))
            .expect("parse cl");
    assert_eq!(cl_parsed.format, CHANGELOG_FORMAT);
    assert_eq!(cl_parsed.version, CHANGELOG_VERSION);
    assert_eq!(cl_parsed.release_tag.as_deref(), Some("v3.0.0"));
    assert!(cl_parsed.gates.overall_passed);
    assert_eq!(cl_parsed.benchmarks.len(), 1);
    assert_eq!(cl_parsed.benchmarks[0].fps_ratio.as_deref(), Some("1.25x"));

    let rel_ver: ReleaseVerifyReport =
        serde_json::from_slice(&std::fs::read(&out_a["fleet.release_verify"]).expect("rv"))
            .expect("parse rv");
    assert!(rel_ver.verified);
    assert!(rel_ver.image_inspect_verified);
    assert!(rel_ver.image_inspect_svg_verified);
    assert!(rel_ver.bloat_diff_verified);
    assert!(rel_ver.bloat_diff_svg_verified);
    assert!(rel_ver.symbol_audit_verified);
    assert_eq!(rel_ver.symbol_audit_offending_count, Some(0));
    assert!(rel_ver.firmware_sbom_verified);
    assert_eq!(rel_ver.firmware_sbom_component_count, Some(2));
    assert!(rel_ver.memory_budget_verified);
    assert!(rel_ver.memory_budget_svg_verified);
    assert!(rel_ver.stack_budget_verified);
    assert!(rel_ver.stack_budget_svg_verified);
    assert!(rel_ver.elf_strings_audit_verified);
    assert_eq!(rel_ver.elf_strings_audit_offending_count, Some(0));

    let pol: FleetPolicyReport =
        serde_json::from_slice(&std::fs::read(&out_a["fleet.policy_report"]).expect("pol"))
            .expect("parse pol");
    assert!(pol.passed);
    assert_eq!(pol.total_gates, 16);
    assert_eq!(pol.passed_gates, 16);

    let rel_html = std::fs::read_to_string(&out_a["fleet.release_html"]).expect("rel html");
    assert!(rel_html.contains("POLICY PASS (16/16)"), "{rel_html}");
    assert!(rel_html.contains("HW-PROOF: PASS"));
    assert!(rel_html.contains("SOAK: PASS (30000 ms, 0 faults)"));
    assert!(rel_html.contains("CDX-SBOM: 2 components"));
    assert!(rel_html.contains("MEM-BUDGET: PASS (2 regions, 0 warn)"));
    assert!(rel_html.contains("STACK: PASS (max 1024 B)"));
    assert!(rel_html.contains("STRINGS: PASS (0 leaks)"));
    assert!(rel_html.contains("Gaia ELF Memory Region Headroom"));
    assert!(rel_html.contains("Gaia ELF Stack Frame Budget"));
    assert!(rel_html.contains("ELF Strings &amp; Leak Audit"));
    assert!(rel_html.contains("Gaia ELF Flash Bloat Waterfall"));
    assert!(rel_html.contains("Gaia Espressif Flash Map"));
    assert!(!rel_html.contains("<script"));
    assert!(!rel_html.contains("http://"));
    assert!(!rel_html.contains("https://"));
    assert!(!rel_html.contains("MIN (us)"));
    assert!(!rel_html.contains(&root.display().to_string()));

    let fleet_html = std::fs::read_to_string(&out_a["fleet.fleet_html"]).expect("fleet html");
    assert!(fleet_html.contains("Gaia Fleet Executive Dossier"));
    assert!(fleet_html.contains("POLICY: PASS (16/16)"), "{fleet_html}");
    assert!(fleet_html.contains("HW-PROOF: PASS"));
    assert!(fleet_html.contains("SOAK: PASS (30000 ms, 0 faults)"));
    assert!(fleet_html.contains("RELEASE-VERIFY: PASS (1/1)"));
    assert!(fleet_html.contains("SYM-AUDIT: PASS (1/1)"));
    assert!(fleet_html.contains("BLOAT: PASS (1/1)"));
    assert!(fleet_html.contains("MEM-BUDGET: PASS (1/1)"));
    assert!(fleet_html.contains("STACK: PASS (1/1)"));
    assert!(fleet_html.contains("CHANGELOG: v3.0.0"));
    assert!(fleet_html.contains("FLASH-MAP: 1"));
    assert!(fleet_html.contains("arm_node"));
    assert!(fleet_html.contains("rv_node"));
    assert!(fleet_html.contains("1.25x"));
    assert!(fleet_html.contains("Gaia ELF Memory Region Headroom"));
    assert!(fleet_html.contains("Gaia ELF Stack Frame Budget"));
    assert!(fleet_html.contains("Gaia ELF Flash Bloat Waterfall"));
    assert!(fleet_html.contains("Gaia Espressif Flash Map"));
    assert!(fleet_html.contains("Release Changelog"));
    assert!(fleet_html.contains("firmware-sbom.cdx.json"));
    assert!(fleet_html.contains("mem-budget"));
    assert!(fleet_html.contains("stack-budget"));
    assert!(fleet_html.contains("strings-audit"));
    assert!(fleet_html.contains("cdx-sbom"));
    assert!(fleet_html.contains("gaia.ota-verify-chain"));
    assert!(fleet_html.contains("gaia.elf-strings-audit"));
    assert!(!fleet_html.contains("<script"));
    assert!(!fleet_html.contains("http://"));
    assert!(!fleet_html.contains("https://"));
    assert!(!fleet_html.contains("MIN (us)"));
    assert!(!fleet_html.contains("min (us)"));
    assert!(!fleet_html.contains(&root.display().to_string()));
}

#[test]
fn stack_budget_and_ota_verify_chain_end_to_end_reproduce_and_fail_closed() {
    use gaia_firmware_elf::{
        OTA_VERIFY_CHAIN_FORMAT, OTA_VERIFY_CHAIN_VERSION, Ofw1Location, OtaVerifyChainReport,
        VersionComparison, check_ota_verify_chain, firmware_ota_bundle, firmware_ota_delta,
        stamp_ofw1_image,
    };
    use gaia_report::{
        FleetHtmlArtifacts, FleetMatrixReport, ReleaseExtras, ReleaseVerifyReport,
        build_firmware_release_with_extras, build_fleet_html, bundle_manifests,
        check_release_verify, evaluate_fleet_policy, report_release_html, verify_firmware_bundle,
    };
    use gaia_size::{
        STACK_BUDGET_FORMAT, STACK_BUDGET_VERSION, StackBudgetReport, StackBudgetStatus,
        check_stack_budget,
    };

    // Build a minimal valid ELF32 LE RISC-V binary with .text, .symtab, .strtab, .stack_sizes.
    let encode_uleb128 = |mut v: u64| -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
        out
    };
    let build_stack_elf32 = |frames: &[(&str, u32, u64)]| -> Vec<u8> {
        let mut shstrtab = vec![0u8];
        let add_str = |buf: &mut Vec<u8>, s: &str| -> u32 {
            let off = buf.len() as u32;
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
            off
        };
        let n_text = add_str(&mut shstrtab, ".text");
        let n_stack = add_str(&mut shstrtab, ".stack_sizes");
        let n_symtab = add_str(&mut shstrtab, ".symtab");
        let n_strtab = add_str(&mut shstrtab, ".strtab");
        let n_shstr = add_str(&mut shstrtab, ".shstrtab");

        let mut strtab = vec![0u8];
        let mut symtab = vec![0u8; 16]; // STN_UNDEF
        let mut stack_sec = Vec::new();
        for &(name, addr, bytes) in frames {
            let off = add_str(&mut strtab, name);
            symtab.extend_from_slice(&off.to_le_bytes());
            symtab.extend_from_slice(&addr.to_le_bytes());
            symtab.extend_from_slice(&64u32.to_le_bytes());
            symtab.push((1u8 << 4) | 2u8); // STB_GLOBAL | STT_FUNC
            symtab.push(0);
            symtab.extend_from_slice(&1u16.to_le_bytes());

            stack_sec.extend_from_slice(&addr.to_le_bytes());
            stack_sec.extend_from_slice(&encode_uleb128(bytes));
        }
        let text = vec![0x13u8; 512];

        let mut buf = vec![0u8; 52];
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 1; // ELF32
        buf[5] = 1; // LE
        buf[6] = 1;
        buf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        buf[18..20].copy_from_slice(&243u16.to_le_bytes()); // EM_RISCV
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        buf[40..42].copy_from_slice(&52u16.to_le_bytes());
        buf[46..48].copy_from_slice(&40u16.to_le_bytes());
        buf[48..50].copy_from_slice(&6u16.to_le_bytes());
        buf[50..52].copy_from_slice(&5u16.to_le_bytes());

        let append = |b: &mut Vec<u8>, d: &[u8]| -> (u32, u32) {
            while !b.len().is_multiple_of(4) {
                b.push(0);
            }
            let off = b.len() as u32;
            b.extend_from_slice(d);
            (off, d.len() as u32)
        };
        let (o_text, l_text) = append(&mut buf, &text);
        let (o_stack, l_stack) = append(&mut buf, &stack_sec);
        let (o_sym, l_sym) = append(&mut buf, &symtab);
        let (o_str, l_str) = append(&mut buf, &strtab);
        let (o_shstr, l_shstr) = append(&mut buf, &shstrtab);

        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
        let shoff = buf.len() as u32;
        buf[32..36].copy_from_slice(&shoff.to_le_bytes());

        let push_sh = |b: &mut Vec<u8>,
                       name: u32,
                       ty: u32,
                       flags: u32,
                       addr: u32,
                       off: u32,
                       size: u32,
                       link: u32,
                       entsize: u32| {
            b.extend_from_slice(&name.to_le_bytes());
            b.extend_from_slice(&ty.to_le_bytes());
            b.extend_from_slice(&flags.to_le_bytes());
            b.extend_from_slice(&addr.to_le_bytes());
            b.extend_from_slice(&off.to_le_bytes());
            b.extend_from_slice(&size.to_le_bytes());
            b.extend_from_slice(&link.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&4u32.to_le_bytes());
            b.extend_from_slice(&entsize.to_le_bytes());
        };
        push_sh(&mut buf, 0, 0, 0, 0, 0, 0, 0, 0);
        push_sh(&mut buf, n_text, 1, 0x6, 0x4000_0000, o_text, l_text, 0, 0);
        push_sh(&mut buf, n_stack, 1, 0, 0, o_stack, l_stack, 0, 0);
        push_sh(&mut buf, n_symtab, 2, 0, 0, o_sym, l_sym, 4, 16);
        push_sh(&mut buf, n_strtab, 3, 0, 0, o_str, l_str, 0, 0);
        push_sh(&mut buf, n_shstr, 3, 0, 0, o_shstr, l_shstr, 0, 0);
        buf
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let elf_bytes = build_stack_elf32(&[
        (
            "_ZN6vision10decode_tag17h1111111111111111E",
            0x4000_0000,
            1536,
        ),
        ("_RNvCs1234_3dsp9fft_frame", 0x4000_0100, 768),
        ("isr_tick", 0x4000_0200, 96),
    ]);
    let elf_dir = root.join("elf-tree");
    std::fs::create_dir_all(elf_dir.join("bin")).expect("mkdir elf");
    let elf_path = elf_dir.join("bin/fw.elf");
    std::fs::write(&elf_path, &elf_bytes).expect("write elf");

    let raw_v1: Vec<u8> = (0..(20 * 1024 - 40))
        .map(|i| ((i * 19 + 5) & 0xFF) as u8)
        .collect();
    let mut raw_v2 = raw_v1.clone();
    for b in &mut raw_v2[4096..4160] {
        *b ^= 0xA5;
    }
    let (v1_bytes, _) =
        stamp_ofw1_image(&raw_v1, "mcu-rv32", 1, 2, 1, Ofw1Location::Trailer).expect("v1");
    let (v2_bytes, _) =
        stamp_ofw1_image(&raw_v2, "mcu-rv32", 1, 2, 2, Ofw1Location::Trailer).expect("v2");
    let v1_path = root.join("fw-v1.bin");
    let v2_path = root.join("fw-v2.bin");
    std::fs::write(&v1_path, &v1_bytes).expect("write v1");
    std::fs::write(&v2_path, &v2_bytes).expect("write v2");

    let run_pipeline = |store_dir: &Path| {
        let store = Store::open(store_dir).expect("store");
        let sp = store_dir.display().to_string();
        let elf_art = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store.put_file(&elf_path).expect("put elf").into(),
        };
        let a_v1 = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&v1_path).expect("put v1").into(),
        };
        let a_v2 = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&v2_path).expect("put v2").into(),
        };

        // 1) Stack budget gate
        let (sb_json, sb_md, sb_svg) =
            check_stack_budget(&sp, elf_art, 2048, 1024, true, 10, &Ctx::new())
                .expect("check stack budget");

        // 2) OTA delta + bundle + verify chain gate
        let (delta_tree, _) =
            firmware_ota_delta(&sp, a_v1.clone(), a_v2.clone(), 4096, &Ctx::new())
                .expect("ota delta");
        let (_, ota_bundle_man) = firmware_ota_bundle(
            &sp,
            a_v2.clone(),
            "mcu_rv",
            "riscv32imac-unknown-none-elf",
            "1.1.0",
            4096,
            &Ctx::new(),
        )
        .expect("ota bundle");
        let (chain_json, chain_md) = check_ota_verify_chain(
            &sp,
            a_v1,
            delta_tree,
            a_v2.clone(),
            Some(&ota_bundle_man),
            "1.0.0",
            "",
            true,
            &Ctx::new(),
        )
        .expect("ota verify chain");

        // 3) Release + verify + release-html + fleet-policy + fleet-html
        let fw_man_path = store_dir.join("fw-man.json");
        let elf_sha = gaia_store::Digest::of_bytes(&elf_bytes).hex();
        let img_sha = gaia_store::Digest::of_bytes(&v2_bytes).hex();
        std::fs::write(
            &fw_man_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "format": "gaia.firmware-manifest",
                "version": 1,
                "target_triple": "riscv32imac-unknown-none-elf",
                "chip": "rv32-soc",
                "elf": {
                    "path": "bin/fw.elf",
                    "size_bytes": elf_bytes.len() as u64,
                    "sha256": elf_sha,
                    "text_bytes": 512,
                    "rodata_bytes": 0,
                    "data_bytes": 0,
                    "bss_bytes": 0,
                    "flash_bytes": 512,
                    "ram_bytes": 0
                },
                "image": {
                    "kind": "bin",
                    "size_bytes": v2_bytes.len() as u64,
                    "sha256": img_sha
                }
            }))
            .expect("man json"),
        )
        .expect("w man");
        let fw_man = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store.put_file(&fw_man_path).expect("put fw man").into(),
        };
        let (bun, sum) = bundle_manifests(&sp, "stack-ota-demo", "mcu_rv", &[fw_man], &Ctx::new())
            .expect("bundle");
        let bun_ver = verify_firmware_bundle(
            &sp,
            &bun,
            "mcu_rv",
            std::slice::from_ref(&a_v2),
            0,
            0,
            &Ctx::new(),
        )
        .expect("bun ver");
        let (rel, sums_art) = build_firmware_release_with_extras(
            &sp,
            &bun,
            &sum,
            &bun_ver,
            "mcu_rv",
            &[a_v2],
            &ReleaseExtras {
                stack_budget: Some(&sb_json),
                stack_budget_svg: Some(&sb_svg),
                ..Default::default()
            },
            &Ctx::new(),
        )
        .expect("release");
        let rel_ver =
            check_release_verify(&sp, rel.clone(), None, None, &Ctx::new()).expect("rel ver");
        let (pol, _) = evaluate_fleet_policy(
            &sp,
            "stack-ota-demo",
            &[rel_ver.clone(), sb_json.clone(), chain_json.clone()],
            "gaia.release-verify,gaia.stack-budget,gaia.ota-verify-chain",
            true,
            &Ctx::new(),
        )
        .expect("policy");
        let rel_html = report_release_html(
            &sp,
            rel,
            Some(&pol),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &Ctx::new(),
        )
        .expect("release html");

        let matrix = FleetMatrixReport {
            format: "gaia.fleet-matrix".into(),
            version: 1,
            product: "stack-ota-demo".into(),
            target_count: 1,
            total_text_bytes: 512,
            total_rodata_bytes: 0,
            total_data_bytes: 0,
            total_bss_bytes: 0,
            total_flash_bytes: 512,
            total_ram_bytes: 0,
            total_image_bytes: v2_bytes.len() as u64,
            flash_manifest_present: false,
            ota_manifest_present: true,
            sbom_present: false,
            clip_manifest_present: false,
            elf_repro_reproducible: None,
            fleet_budget_passed: None,
            bench_passed: None,
            targets: Vec::new(),
        };
        let mat_path = store_dir.join("mat.json");
        std::fs::write(&mat_path, serde_json::to_vec(&matrix).expect("mat json")).expect("w mat");
        let mat_art = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store.put_file(&mat_path).expect("put mat").into(),
        };
        let fleet_html = build_fleet_html(
            &sp,
            &mat_art,
            &FleetHtmlArtifacts {
                policy_report: Some(&pol),
                target_reports: &[rel_ver.clone(), sb_json.clone(), sb_svg.clone()],
                sha256sums: Some(&sums_art),
                ..Default::default()
            },
            &Ctx::new(),
        )
        .expect("fleet html");

        (
            sb_json, sb_md, sb_svg, chain_json, chain_md, rel_ver, pol, rel_html, fleet_html,
        )
    };

    let a = run_pipeline(&root.join("store-a"));
    let b = run_pipeline(&root.join("store-b"));
    assert_eq!(a.0.object, b.0.object, "stack-budget JSON reproducible");
    assert_eq!(a.1.object, b.1.object, "stack-budget MD reproducible");
    assert_eq!(a.2.object, b.2.object, "stack-budget SVG reproducible");
    assert_eq!(a.3.object, b.3.object, "ota-verify-chain JSON reproducible");
    assert_eq!(a.4.object, b.4.object, "ota-verify-chain MD reproducible");
    assert_eq!(a.5.object, b.5.object, "release-verify reproducible");
    assert_eq!(a.6.object, b.6.object, "fleet-policy reproducible");
    assert_eq!(a.7.object, b.7.object, "release-html reproducible");
    assert_eq!(a.8.object, b.8.object, "fleet-html reproducible");

    let sa = Store::open(root.join("store-a")).expect("open a");
    let sb_rep: StackBudgetReport = serde_json::from_slice(
        &std::fs::read(a.0.object.path_in(&sa).expect("sb")).expect("read sb"),
    )
    .expect("parse sb");
    assert_eq!(sb_rep.format, STACK_BUDGET_FORMAT);
    assert_eq!(sb_rep.version, STACK_BUDGET_VERSION);
    assert!(sb_rep.passed);
    assert_eq!(sb_rep.status, StackBudgetStatus::Ok);
    assert_eq!(sb_rep.max_stack_bytes, 1536);
    assert_eq!(sb_rep.top_functions[0].crate_name, "vision");

    let ch_rep: OtaVerifyChainReport = serde_json::from_slice(
        &std::fs::read(a.3.object.path_in(&sa).expect("ch")).expect("read ch"),
    )
    .expect("parse ch");
    assert_eq!(ch_rep.format, OTA_VERIFY_CHAIN_FORMAT);
    assert_eq!(ch_rep.version, OTA_VERIFY_CHAIN_VERSION);
    assert!(ch_rep.verified);
    assert!(ch_rep.bit_for_bit_match);
    assert!(ch_rep.crc32c_all_blocks_verified);
    assert_eq!(ch_rep.version_comparison, VersionComparison::Upgrade);

    let rv_rep: ReleaseVerifyReport = serde_json::from_slice(
        &std::fs::read(a.5.object.path_in(&sa).expect("rv")).expect("read rv"),
    )
    .expect("parse rv");
    assert!(rv_rep.stack_budget_verified);
    assert!(rv_rep.stack_budget_svg_verified);

    let rhtml =
        std::fs::read_to_string(a.7.object.path_in(&sa).expect("rh")).expect("read rel html");
    assert!(rhtml.contains("STACK: PASS (max 1536 B)"));
    assert!(rhtml.contains("ELF Stack Frame Budget"));
    assert!(rhtml.contains("Gaia ELF Stack Frame Budget"));
    assert!(!rhtml.contains("<script"));
    assert!(!rhtml.contains("http://"));
    assert!(!rhtml.contains("https://"));

    let fhtml =
        std::fs::read_to_string(a.8.object.path_in(&sa).expect("fh")).expect("read fleet html");
    assert!(fhtml.contains("STACK: PASS (1/1)"));
    assert!(fhtml.contains("stack-budget"));
    assert!(fhtml.contains("ELF Stack Frame Budget Rollup"));
    assert!(fhtml.contains("gaia.ota-verify-chain"));
    assert!(!fhtml.contains("<script"));
    assert!(!fhtml.contains("http://"));
    assert!(!fhtml.contains("https://"));

    // Fail-closed checks: stack overrun & OTA anti-downgrade.
    let sp_a = root.join("store-a").display().to_string();
    let elf_art = Artifact {
        kind: ArtifactKind::parse("elf"),
        object: sa.put_file(&elf_path).expect("put elf").into(),
    };
    let err_stack = check_stack_budget(&sp_a, elf_art, 1024, 512, true, 10, &Ctx::new())
        .expect_err("1536 B frame > 1024 B cap must fail closed");
    assert!(err_stack.to_string().contains("1536 B"), "{err_stack}");

    let a_v1 = Artifact {
        kind: ArtifactKind::parse("bin"),
        object: sa.put_file(&v1_path).expect("put v1").into(),
    };
    let a_v2 = Artifact {
        kind: ArtifactKind::parse("bin"),
        object: sa.put_file(&v2_path).expect("put v2").into(),
    };
    let (delta_tree, _) =
        firmware_ota_delta(&sp_a, a_v1.clone(), a_v2.clone(), 4096, &Ctx::new()).expect("delta");
    let err_down = check_ota_verify_chain(
        &sp_a,
        a_v1,
        delta_tree,
        a_v2,
        None,
        "2.0.0",
        "1.9.9",
        true,
        &Ctx::new(),
    )
    .expect_err("downgrade must fail closed");
    assert!(
        err_down.to_string().contains("older than baseline"),
        "{err_down}"
    );
}

#[test]
fn proof_archive_ingest_to_fleet_html_closed_loop_reproduces_under_empty_path() {
    use gaia_report::{FleetMatrixReport, build_ustar_archive};

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    // Build a deterministic POSIX ustar `.tar` proof archive in pure Rust matching
    // the hardware proof-archive layout (proof-summary.json, soak-gate.json,
    // bench-table.json, captures/*.jsonl, proof-report.html, gaia-hardware-proof.json).
    let cap_a = b"seq=1 ts=1000 fps=50.0\nseq=2 ts=2000 fps=51.0\n".to_vec();
    let cap_b = b"seq=1 ts=1000 fps=25.0\nseq=2 ts=2000 fps=24.8\n".to_vec();
    let soak_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "capture_dir": "/var/synthetic-capture-must-not-leak",
        "board_count": 2,
        "total_lines": 72,
        "pass": true,
        "boards": [
            {
                "serial": "11:22:33:44:55:01",
                "port": "/dev/ttyACM0",
                "path": "11-01.jsonl",
                "lines": 50,
                "reconnects": 0,
                "duration_ms": 30040,
                "max_gap_ms": 610,
                "pass": true,
                "telemetry": {
                    "samples": 50,
                    "fps_avg": 51.5,
                    "fps_latest": 50.2,
                    "avg_ms": 20.1,
                    "p50_ms": 15.0,
                    "p90_ms": 34.5,
                    "p99_ms": 34.8,
                    "max_ms": 35.0
                }
            },
            {
                "serial": "11:22:33:44:55:02",
                "port": "/dev/ttyACM1",
                "path": "11-02.jsonl",
                "lines": 22,
                "reconnects": 0,
                "duration_ms": 30020,
                "max_gap_ms": 1350,
                "pass": true,
                "telemetry": {
                    "samples": 22,
                    "fps_avg": 24.7,
                    "fps_latest": 24.8,
                    "avg_ms": 37.5,
                    "p50_ms": 30.0,
                    "p90_ms": 58.0,
                    "p99_ms": 59.0,
                    "max_ms": 59.5
                }
            }
        ]
    }))
    .expect("soak json");
    let bench_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "format": "esp-bench-table",
        "version": 1,
        "capture_dir": "/var/synthetic-capture-must-not-leak",
        "board_count": 2,
        "total_lines": 72,
        "rows": [
            {
                "serial": "11:22:33:44:55:01",
                "port": "/dev/ttyACM0",
                "source": "heartbeat",
                "lines": 50,
                "fps_avg": 51.5,
                "fps_latest": 50.2,
                "avg_ms": 20.1,
                "p50_ms": 15.0,
                "p90_ms": 34.5,
                "p99_ms": 34.8,
                "max_ms": 35.0,
                "heap_bytes": 57344
            },
            {
                "serial": "11:22:33:44:55:02",
                "port": "/dev/ttyACM1",
                "source": "heartbeat",
                "lines": 22,
                "fps_avg": 24.7,
                "fps_latest": 24.8,
                "avg_ms": 37.5,
                "p50_ms": 30.0,
                "p90_ms": 58.0,
                "p99_ms": 59.0,
                "max_ms": 59.5
            }
        ]
    }))
    .expect("bench json");

    let h_cap_a = gaia_store::Digest::of_bytes(&cap_a).hex();
    let h_cap_b = gaia_store::Digest::of_bytes(&cap_b).hex();
    let h_soak = gaia_store::Digest::of_bytes(&soak_bytes).hex();
    let h_bench = gaia_store::Digest::of_bytes(&bench_bytes).hex();

    let summary_bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "format": "esp-proof-bundle",
        "version": 1,
        "pass": true,
        "board_count": 2,
        "total_lines": 72,
        "total_resets": 0,
        "max_resets_limit": 0,
        "files": [
            {"path": "bench-table.json", "size_bytes": bench_bytes.len(), "sha256": h_bench},
            {"path": "captures/11-01.jsonl", "size_bytes": cap_a.len(), "sha256": h_cap_a},
            {"path": "captures/11-02.jsonl", "size_bytes": cap_b.len(), "sha256": h_cap_b},
            {"path": "soak-gate.json", "size_bytes": soak_bytes.len(), "sha256": h_soak}
        ]
    }))
    .expect("summary json");
    let h_sum = gaia_store::Digest::of_bytes(&summary_bytes).hex();
    let companion_hw = serde_json::to_vec_pretty(&serde_json::json!({
        "format": "gaia.hardware-proof",
        "version": 1,
        "pass": true,
        "verified": true,
        "bundle_dir": "/var/synthetic-bundle-must-not-leak",
        "proof_summary_sha256": h_sum,
        "total_resets": 0,
        "sha256_checksums": {
            "bench-table.json": h_bench,
            "captures/11-01.jsonl": h_cap_a,
            "captures/11-02.jsonl": h_cap_b,
            "soak-gate.json": h_soak
        }
    }))
    .expect("companion hw");

    let mut entries = BTreeMap::new();
    entries.insert("bench-table.json".into(), bench_bytes);
    entries.insert("captures/11-01.jsonl".into(), cap_a);
    entries.insert("captures/11-02.jsonl".into(), cap_b);
    entries.insert("gaia-hardware-proof.json".into(), companion_hw);
    entries.insert(
        "proof-report.html".into(),
        b"<!DOCTYPE html><html><body>OK</body></html>".to_vec(),
    );
    entries.insert("proof-summary.json".into(), summary_bytes);
    entries.insert("soak-gate.json".into(), soak_bytes);
    let tar_bytes = build_ustar_archive(&entries).expect("build ustar archive");

    // Create a minimal board + component holding `live-proof.tar` + `fleet-matrix.json`
    // and a recipe wiring `proof-archive-ingest -> fleet-policy -> fleet-html`.
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");

    let matrix = FleetMatrixReport {
        format: "gaia.fleet-matrix".into(),
        version: 1,
        product: "closed-loop-proof".into(),
        target_count: 2,
        total_text_bytes: 2048,
        total_rodata_bytes: 256,
        total_data_bytes: 128,
        total_bss_bytes: 256,
        total_flash_bytes: 2432,
        total_ram_bytes: 384,
        total_image_bytes: 4096,
        flash_manifest_present: true,
        ota_manifest_present: true,
        sbom_present: true,
        clip_manifest_present: false,
        elf_repro_reproducible: Some(true),
        fleet_budget_passed: Some(true),
        bench_passed: Some(true),
        targets: Vec::new(),
    };
    std::fs::create_dir_all(root.join("components/proof-src/files")).expect("mkdir comp");
    std::fs::write(
        root.join("components/proof-src/files/live-proof.tar"),
        &tar_bytes,
    )
    .expect("w tar");
    std::fs::write(
        root.join("components/proof-src/files/fleet-matrix.json"),
        serde_json::to_vec_pretty(&matrix).expect("mat json"),
    )
    .expect("w mat");
    std::fs::write(
        root.join("components/proof-src/component.toml"),
        "version = 1\nname = \"proof-src\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("local-recipes/proof-archive-dossier.toml"),
        r#"version = 1
name = "proof-archive-dossier"
description = "Closed-loop proof-archive-ingest -> fleet-policy -> fleet-html pipeline."

[stages]
pick_tar = "gaia.tree.pick"
art_tar = "gaia.tree.artifact"
pick_mat = "gaia.tree.pick"
art_mat = "gaia.tree.artifact"
ingest = "gaia.firmware.proof-archive-ingest"
policy = "gaia.check.fleet-policy"
fleet_html = "gaia.report.fleet-html"

[consts]
"pick_tar.path" = "live-proof.tar"
"art_tar.kind" = "archive"
"pick_mat.path" = "fleet-matrix.json"
"art_mat.kind" = "report"
"ingest.product" = "closed-loop-proof"
"ingest.strict_manifest" = true
"policy.product" = "closed-loop-proof"
"policy.required_formats" = "gaia.hardware-proof,gaia.soak-summary,gaia.bench-compare"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_tar.tree"
to = "art_tar.tree"

[[connects]]
from = "pick_mat.tree"
to = "art_mat.tree"

[[connects]]
from = "art_tar.artifact"
to = "ingest.archive"

[[connects]]
from = "ingest.hardware_proof"
to = "policy.gates0"

[[connects]]
from = "ingest.soak_summary"
to = "policy.gates1"

[[connects]]
from = "ingest.bench_rows"
to = "policy.gates2"

[[connects]]
from = "art_mat.artifact"
to = "fleet_html.fleet_matrix"

[[connects]]
from = "policy.report"
to = "fleet_html.policy_report"

[[connects]]
from = "ingest.hardware_proof"
to = "fleet_html.hardware_proof"

[[connects]]
from = "ingest.soak_summary"
to = "fleet_html.soak_summary"

[[connects]]
from = "ingest.bench_rows"
to = "fleet_html.bench_compare"

[inputs]
source = ["pick_tar.tree", "pick_mat.tree"]

[outputs]
hardware_proof = "ingest.hardware_proof"
soak_summary = "ingest.soak_summary"
bench_rows = "ingest.bench_rows"
policy_report = "policy.report"
fleet_html = "fleet_html.html"
"#,
    )
    .expect("w recipe");

    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "closed-loop-proof"

[components]
proof_src = "components/proof-src/component.toml"

[[images]]
name = "dossier"
board = "boards/mcu/board.toml"
components = ["proof_src"]
recipe = "proof-archive-dossier"
"#,
    )
    .expect("w product");

    let run_build = |store: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .output()
            .expect("gaia build");
        assert!(
            out.status.success(),
            "gaia build failed with PATH=\"\":\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let out_a = run_build(&root.join("store-a"));
    let out_b = run_build(&root.join("store-b"));

    for key in [
        "dossier.hardware_proof",
        "dossier.soak_summary",
        "dossier.bench_rows",
        "dossier.policy_report",
        "dossier.fleet_html",
    ] {
        let a = std::fs::read(&out_a[key]).unwrap_or_else(|e| panic!("read a {key}: {e}"));
        let b = std::fs::read(&out_b[key]).unwrap_or_else(|e| panic!("read b {key}: {e}"));
        assert_eq!(a, b, "{key} must reproduce byte-for-byte under PATH=\"\"");
    }

    let html = std::fs::read_to_string(&out_a["dossier.fleet_html"]).expect("read html");
    assert!(html.contains("POLICY: PASS (3/3)"), "{html}");
    assert!(html.contains("HW-PROOF: PASS"));
    assert!(html.contains("SOAK: PASS (30020 ms, 0 faults)"));
    assert!(html.contains("11:22:33:44:55:01"));
    assert!(html.contains("11:22:33:44:55:02"));
    assert!(!html.contains("<script"));
    assert!(!html.contains("http://"));
    assert!(!html.contains("https://"));
    assert!(!html.contains("MIN (us)"));
    assert!(!html.contains("min (us)"));
    assert!(!html.contains("min_us"));
    assert!(!html.contains("/var/synthetic-capture-must-not-leak"));
    assert!(!html.contains("/var/synthetic-bundle-must-not-leak"));
    assert!(!html.contains(&root.display().to_string()));
}

#[test]
fn web_bundle_prefer_gzip_precompressed_spa_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let gz = |tag: &[u8]| -> Vec<u8> {
        let mut out = vec![0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03];
        out.extend_from_slice(tag);
        out
    };

    // Synthetic precompressed SPA build tree (raw + .gz + .br twins + fonts + .glb).
    let ui_dir = root.join("components/web-ui/files/dist");
    std::fs::create_dir_all(ui_dir.join("_app/immutable/entry")).expect("mkdir entry");
    std::fs::create_dir_all(ui_dir.join("_app/immutable/assets")).expect("mkdir assets");
    std::fs::create_dir_all(ui_dir.join("models")).expect("mkdir models");

    std::fs::write(
        ui_dir.join("index.html"),
        "<!doctype html><html><body>SPA</body></html>",
    )
    .expect("w html");
    std::fs::write(ui_dir.join("index.html.gz"), gz(b"index-gz")).expect("w html.gz");
    std::fs::write(ui_dir.join("index.html.br"), b"index-br-skip").expect("w html.br");

    std::fs::write(ui_dir.join("_app/version.json"), "{\"v\":\"1\"}").expect("w ver");
    std::fs::write(ui_dir.join("_app/version.json.gz"), gz(b"ver-gz")).expect("w ver.gz");
    std::fs::write(ui_dir.join("_app/version.json.br"), b"ver-br-skip").expect("w ver.br");

    std::fs::write(
        ui_dir.join("_app/immutable/entry/app.1a2b3c.js"),
        "export const boot = () => 1;\n",
    )
    .expect("w js");
    std::fs::write(
        ui_dir.join("_app/immutable/entry/app.1a2b3c.js.gz"),
        gz(b"app-js-gz"),
    )
    .expect("w js.gz");
    std::fs::write(
        ui_dir.join("_app/immutable/entry/app.1a2b3c.js.br"),
        b"app-js-br-skip",
    )
    .expect("w js.br");

    std::fs::write(
        ui_dir.join("_app/immutable/assets/0.4d5e6f.css"),
        "html,body{margin:0}\n",
    )
    .expect("w css");
    std::fs::write(
        ui_dir.join("_app/immutable/assets/0.4d5e6f.css.gz"),
        gz(b"css-gz"),
    )
    .expect("w css.gz");
    std::fs::write(
        ui_dir.join("_app/immutable/assets/0.4d5e6f.css.br"),
        b"css-br-skip",
    )
    .expect("w css.br");

    std::fs::write(ui_dir.join("_app/immutable/assets/font.woff2"), b"wOF2DATA").expect("w woff2");
    std::fs::write(ui_dir.join("_app/immutable/assets/font.woff"), b"wOFFDATA").expect("w woff");
    std::fs::write(ui_dir.join("models/unit.glb"), b"glTF\x02\x00\x00\x00").expect("w glb");

    std::fs::write(ui_dir.join("logo.svg"), "<svg/>").expect("w svg");
    std::fs::write(ui_dir.join("logo.svg.gz"), gz(b"svg-gz")).expect("w svg.gz");
    std::fs::write(ui_dir.join("logo.svg.br"), b"svg-br-skip").expect("w svg.br");

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/web-ui/component.toml"),
        "version = 1\nname = \"web-ui\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("local-recipes/spa-web-bundle.toml"),
        r#"version = 1
name = "spa-web-bundle"
description = "Precompressed .gz SPA web-bundle -> verify -> fleet-policy proof."

[stages]
web = "gaia.firmware.web-bundle"
verify = "gaia.check.web-bundle"
policy = "gaia.check.fleet-policy"

[consts]
"web.subdir" = "dist"
"policy.product" = "spa-web-bundle-proof"
"policy.required_formats" = "gaia.web-bundle-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "web.bundle"
to = "verify.bundle"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["web.assets"]

[outputs]
assets_bin = "web.assets_bin"
manifest = "web.manifest"
index_rs = "web.index_rs"
verify_report = "verify.report"
policy_report = "policy.report"

[parameters.max_total_bytes]
type = "int"
default = 65536
sets = ["web.max_total_bytes", "verify.max_total_bytes"]

[parameters.prefer_gzip]
type = "bool"
default = true
sets = ["web.prefer_gzip"]

[parameters.spa_fallback]
type = "string"
default = ""
sets = ["web.spa_fallback"]
"#,
    )
    .expect("w recipe");

    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "spa-web-bundle-proof"

[components]
web_ui = "components/web-ui/component.toml"

[[images]]
name = "spa"
board = "boards/mcu/board.toml"
components = ["web_ui"]
recipe = "spa-web-bundle"
"#,
    )
    .expect("w product");

    let run_build = |store_dir: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .output()
            .expect("run gaia build");
        assert!(
            out.status.success(),
            "gaia build failed under PATH=\"\":\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let out_a = run_build(&root.join("store-a"));
    let out_b = run_build(&root.join("store-b"));
    for key in [
        "spa.assets_bin",
        "spa.manifest",
        "spa.index_rs",
        "spa.verify_report",
        "spa.policy_report",
    ] {
        let a = std::fs::read(&out_a[key]).unwrap_or_else(|e| panic!("read a {key}: {e}"));
        let b = std::fs::read(&out_b[key]).unwrap_or_else(|e| panic!("read b {key}: {e}"));
        assert_eq!(a, b, "{key} must reproduce byte-for-byte under PATH=\"\"");
    }

    let manifest: WebBundleManifest =
        serde_json::from_slice(&std::fs::read(&out_a["spa.manifest"]).expect("read manifest"))
            .expect("parse manifest");
    assert!(manifest.prefer_gzip);
    assert_eq!(manifest.asset_count, 8);
    assert_eq!(manifest.gzip_asset_count, 5);
    assert_eq!(manifest.immutable_asset_count, 4);
    assert_eq!(manifest.skipped_duplicate_count, 10);
    assert_eq!(manifest.spa_fallback.as_deref(), Some("/index.html"));

    let verify: WebBundleVerifyReport =
        serde_json::from_slice(&std::fs::read(&out_a["spa.verify_report"]).expect("read verify"))
            .expect("parse verify");
    assert!(verify.verified);
    assert_eq!(verify.gzip_asset_count, 5);
    assert_eq!(verify.immutable_asset_count, 4);
    assert_eq!(verify.skipped_duplicate_count, 10);

    let idx_rs = std::fs::read_to_string(&out_a["spa.index_rs"]).expect("read index_rs");
    assert!(idx_rs.contains("pub struct AssetEntry"));
    assert!(idx_rs.contains("pub const ASSETS: &[AssetEntry]"));
    assert!(idx_rs.contains("content_encoding: Some(\"gzip\")"));
    assert!(idx_rs.contains("immutable: true"));
    assert!(idx_rs.contains("WEB_BUNDLE_SPA_FALLBACK: Option<&str> = Some(\"/index.html\")"));
    assert!(!idx_rs.contains("std::"));
    assert!(!idx_rs.contains("alloc::"));
    assert!(!idx_rs.contains("unsafe"));

    // Fail-closed: corrupting a .gz twin magic header causes gaia build to fail.
    std::fs::write(ui_dir.join("logo.svg.gz"), b"BAD_MAGIC").expect("w bad gz");
    let bad = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .current_dir(root)
        .env("GAIA_STORE", root.join("store-bad"))
        .env("PATH", "")
        .args([
            "build",
            "product.toml",
            "--recipes",
            &root.join("local-recipes").display().to_string(),
        ])
        .output()
        .expect("run bad gaia build");
    assert!(!bad.status.success(), "corrupt .gz twin must fail closed");
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        stderr.contains("RFC 1952 gzip header magic"),
        "expected gzip magic error, got:\n{stderr}"
    );
}

#[test]
fn mcu_image_pack_validates_budgets_symbol_hygiene_and_reproduces_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let gz = |tag: &[u8]| -> Vec<u8> {
        let mut out = vec![0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03];
        out.extend_from_slice(tag);
        out
    };

    // Helper to synthesize a valid little-endian ELF32 RISC-V binary with optional
    // PSRAM section and optional forbidden symbols.
    let make_elf = |text_sz: u32,
                    rodata_sz: u32,
                    data_sz: u32,
                    bss_sz: u32,
                    psram_sz: u32,
                    syms: &[(&str, u32)]|
     -> Vec<u8> {
        let mut secs: Vec<(&str, u32, u32, u32, u32)> = vec![
            (".text", 1, 0x6, 0x4200_0000, text_sz),
            (".rodata", 1, 0x2, 0x3c00_0000, rodata_sz),
            (".data", 1, 0x3, 0x3fc8_0000, data_sz),
            (".bss", 8, 0x3, 0x3fc8_4000, bss_sz),
        ];
        if psram_sz > 0 {
            secs.push((".psram.bss", 8, 0x3, 0x4800_0000, psram_sz));
        }
        let shstrtab_idx = (secs.len() + 1) as u16;
        let strtab_idx = (secs.len() + 2) as u16;
        let total_shnum = (secs.len() + 4) as u16;

        let mut shstrtab = vec![0u8];
        let mut sec_name_offs = Vec::with_capacity(secs.len());
        for s in &secs {
            sec_name_offs.push(shstrtab.len() as u32);
            shstrtab.extend_from_slice(s.0.as_bytes());
            shstrtab.push(0);
        }
        let shstrtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".shstrtab\0");
        let strtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".strtab\0");
        let symtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".symtab\0");

        let mut strtab = vec![0u8];
        let mut symtab = vec![0u8; 16];
        for (name, sz) in syms {
            let name_off = strtab.len() as u32;
            strtab.extend_from_slice(name.as_bytes());
            strtab.push(0);
            let mut ent = [0u8; 16];
            ent[0..4].copy_from_slice(&name_off.to_le_bytes());
            ent[4..8].copy_from_slice(&0x4200_0000u32.to_le_bytes());
            ent[8..12].copy_from_slice(&sz.to_le_bytes());
            ent[12] = (1 << 4) | 2;
            ent[14..16].copy_from_slice(&1u16.to_le_bytes());
            symtab.extend_from_slice(&ent);
        }

        let mut out = vec![0u8; 52];
        let mut sec_file_offs = Vec::with_capacity(secs.len());
        for s in &secs {
            if s.1 == 8 {
                sec_file_offs.push(52u32);
            } else {
                let off = out.len() as u32;
                sec_file_offs.push(off);
                out.resize(out.len() + s.4 as usize, 0x13);
            }
        }
        let shstrtab_off = out.len() as u32;
        out.extend_from_slice(&shstrtab);
        let strtab_off = out.len() as u32;
        out.extend_from_slice(&strtab);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let symtab_off = out.len() as u32;
        out.extend_from_slice(&symtab);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }

        let shoff = out.len() as u32;
        let push_shdr = |buf: &mut Vec<u8>,
                         name: u32,
                         kind: u32,
                         flags: u32,
                         addr: u32,
                         offset: u32,
                         size: u32,
                         link: u32,
                         entsize: u32| {
            buf.extend_from_slice(&name.to_le_bytes());
            buf.extend_from_slice(&kind.to_le_bytes());
            buf.extend_from_slice(&flags.to_le_bytes());
            buf.extend_from_slice(&addr.to_le_bytes());
            buf.extend_from_slice(&offset.to_le_bytes());
            buf.extend_from_slice(&size.to_le_bytes());
            buf.extend_from_slice(&link.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes());
            buf.extend_from_slice(&4u32.to_le_bytes());
            buf.extend_from_slice(&entsize.to_le_bytes());
        };
        push_shdr(&mut out, 0, 0, 0, 0, 0, 0, 0, 0);
        for (i, s) in secs.iter().enumerate() {
            push_shdr(
                &mut out,
                sec_name_offs[i],
                s.1,
                s.2,
                s.3,
                sec_file_offs[i],
                s.4,
                0,
                0,
            );
        }
        push_shdr(
            &mut out,
            shstrtab_name_off,
            3,
            0,
            0,
            shstrtab_off,
            shstrtab.len() as u32,
            0,
            0,
        );
        push_shdr(
            &mut out,
            strtab_name_off,
            3,
            0,
            0,
            strtab_off,
            strtab.len() as u32,
            0,
            0,
        );
        push_shdr(
            &mut out,
            symtab_name_off,
            2,
            0,
            0,
            symtab_off,
            symtab.len() as u32,
            u32::from(strtab_idx),
            16,
        );

        out[0..4].copy_from_slice(b"\x7fELF");
        out[4] = 1;
        out[5] = 1;
        out[6] = 1;
        out[16..18].copy_from_slice(&2u16.to_le_bytes());
        out[18..20].copy_from_slice(&243u16.to_le_bytes());
        out[20..24].copy_from_slice(&1u32.to_le_bytes());
        out[32..36].copy_from_slice(&shoff.to_le_bytes());
        out[40..42].copy_from_slice(&52u16.to_le_bytes());
        out[46..48].copy_from_slice(&40u16.to_le_bytes());
        out[48..50].copy_from_slice(&total_shnum.to_le_bytes());
        out[50..52].copy_from_slice(&shstrtab_idx.to_le_bytes());
        out
    };

    // Component layout: firmware ELF + precompressed SPA dist/.
    let files_dir = root.join("components/device/files");
    let dist_dir = files_dir.join("dist");
    std::fs::create_dir_all(dist_dir.join("_app/immutable/entry")).expect("mkdir dist");
    std::fs::write(
        files_dir.join("firmware.elf"),
        make_elf(65536, 16384, 2048, 8192, 0, &[("run_pipeline", 512)]),
    )
    .expect("w elf");
    std::fs::write(dist_dir.join("index.html"), "<!doctype html><html></html>").expect("w html");
    std::fs::write(dist_dir.join("index.html.gz"), gz(b"index-gz")).expect("w html.gz");
    std::fs::write(dist_dir.join("index.html.br"), b"skip-br").expect("w html.br");
    std::fs::write(
        dist_dir.join("_app/immutable/entry/app.js"),
        "export const ok = 1;\n",
    )
    .expect("w js");
    std::fs::write(
        dist_dir.join("_app/immutable/entry/app.js.gz"),
        gz(&vec![b'A'; 4096]),
    )
    .expect("w js.gz");
    std::fs::write(dist_dir.join("_app/immutable/entry/app.js.br"), b"skip-br").expect("w js.br");

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("local-recipes/mcu-pack-proof.toml"),
        r#"version = 1
name = "mcu-pack-proof"
description = "Zero-external-tool MCU ELF + web-bundle pack, verify, and fleet-policy gate."

[stages]
pick_elf = "gaia.tree.pick"
art_elf = "gaia.tree.artifact"
web = "gaia.firmware.web-bundle"
web_verify = "gaia.check.web-bundle"
pack = "gaia.firmware.mcu-image-pack"
pack_verify = "gaia.check.mcu-image-pack"
policy = "gaia.check.fleet-policy"

[consts]
"pick_elf.path" = "firmware.elf"
"art_elf.kind" = "elf"
"web.subdir" = "dist"
"web.max_total_bytes" = 65536
"web.prefer_gzip" = true
"web.spa_fallback" = ""
"web_verify.max_total_bytes" = 65536
"pack.profile" = "compact-4m"
"pack.web_mode" = "paired"
"pack.total_flash_budget_bytes" = 262144
"pack.app_flash_budget_bytes" = 196608
"pack.web_flash_budget_bytes" = 65536
"pack.sram_budget_bytes" = 65536
"pack.psram_budget_bytes" = 0
"pack.symbol_profiles" = "no-soft-f64,no-u64-div"
"pack.fail_on_violation" = true
"pack_verify.max_total_flash_bytes" = 262144
"pack_verify.max_sram_bytes" = 65536
"pack_verify.max_psram_bytes" = 0
"pack_verify.required_symbol_profiles" = "no-soft-f64,no-u64-div"
"policy.product" = "mcu-pack-proof"
"policy.required_formats" = "gaia.web-bundle-verify,gaia.mcu-image-pack-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_elf.tree"
to = "art_elf.tree"

[[connects]]
from = "web.bundle"
to = "web_verify.bundle"

[[connects]]
from = "art_elf.artifact"
to = "pack.elf"

[[connects]]
from = "web.bundle"
to = "pack.web_bundle"

[[connects]]
from = "pack.bundle"
to = "pack_verify.bundle"

[[connects]]
from = "web_verify.report"
to = "policy.gates0"

[[connects]]
from = "pack_verify.report"
to = "policy.gates1"

[inputs]
source = ["pick_elf.tree", "web.assets"]

[outputs]
ota_manifest = "pack.manifest"
ota_summary = "pack.summary"
pack_verify_report = "pack_verify.report"
policy_report = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-pack-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "mcu-pack-proof"
"#,
    )
    .expect("w product");

    let run_build = |store_dir: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .output()
            .expect("run gaia build");
        assert!(
            out.status.success(),
            "gaia build failed under PATH=\"\":\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let out_a = run_build(&root.join("store-a"));
    let out_b = run_build(&root.join("store-b"));
    for key in [
        "mcu.ota_manifest",
        "mcu.ota_summary",
        "mcu.pack_verify_report",
        "mcu.policy_report",
    ] {
        let a = std::fs::read(&out_a[key]).unwrap_or_else(|e| panic!("read a {key}: {e}"));
        let b = std::fs::read(&out_b[key]).unwrap_or_else(|e| panic!("read b {key}: {e}"));
        assert_eq!(a, b, "{key} must reproduce byte-for-byte under PATH=\"\"");
    }

    let man: McuOtaBundleManifest = serde_json::from_slice(
        &std::fs::read(&out_a["mcu.ota_manifest"]).expect("read ota_manifest"),
    )
    .expect("parse ota_manifest");
    assert_eq!(man.format, MCU_OTA_BUNDLE_FORMAT);
    assert!(man.passed);
    assert_eq!(man.profile, "compact-4m");
    assert_eq!(man.elf.flash_bytes, 65536 + 16384 + 2048);
    assert_eq!(man.web_bundle.total_bytes, (10 + 8) + (10 + 4096));
    assert_eq!(
        man.flash_total.used_bytes,
        man.elf.flash_bytes + man.web_bundle.total_bytes
    );
    assert_eq!(
        man.flash_total.headroom_bytes,
        Some(262144 - man.flash_total.used_bytes as i64)
    );
    assert!(man.symbol_hygiene.passed);

    let ver: McuImagePackVerifyReport = serde_json::from_slice(
        &std::fs::read(&out_a["mcu.pack_verify_report"]).expect("read verify"),
    )
    .expect("parse verify");
    assert_eq!(ver.format, MCU_IMAGE_PACK_VERIFY_FORMAT);
    assert!(ver.verified);
    assert!(ver.symbol_hygiene_passed);
    assert!(ver.web_bundle_verified);
    assert!(ver.summary_md_verified);

    let pol: FleetPolicyReport =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.policy_report"]).expect("read policy"))
            .expect("parse policy");
    assert!(pol.passed);
    assert_eq!(pol.passed_gates, 2);

    // Fail-closed: injecting a forbidden soft-f64 symbol (__adddf3) rejects the build.
    std::fs::write(
        files_dir.join("firmware.elf"),
        make_elf(
            65536,
            16384,
            2048,
            8192,
            0,
            &[("run_pipeline", 512), ("__adddf3", 128)],
        ),
    )
    .expect("w bad sym elf");
    let bad = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .current_dir(root)
        .env("GAIA_STORE", root.join("store-bad-sym"))
        .env("PATH", "")
        .args([
            "build",
            "product.toml",
            "--recipes",
            &root.join("local-recipes").display().to_string(),
        ])
        .output()
        .expect("run bad sym build");
    assert!(
        !bad.status.success(),
        "forbidden __adddf3 symbol must fail closed"
    );
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        stderr.contains("__adddf3"),
        "expected __adddf3 in failure output:\n{stderr}"
    );
}

#[test]
fn partition_table_4m_16m_32m_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("local-recipes/mcu-part-table.toml"),
        r#"version = 1
name = "mcu-part-table"
description = "Zero-external-tool MCU partition-table -> verify -> fleet-policy pipeline."

[stages]
pt = "gaia.firmware.partition-table"
verify = "gaia.check.partition-table"
policy = "gaia.check.fleet-policy"

[consts]
"pt.table_offset" = 32768
"verify.require_ab_ota" = true
"policy.product" = "mcu-part-table-proof"
"policy.required_formats" = "gaia.partition-table-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pt.bundle"
to = "verify.bundle"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[outputs]
partitions_bin = "pt.bin"
partitions_json = "pt.manifest"
partitions_md = "pt.summary"
verify_report = "verify.report"
policy_report = "policy.report"

[parameters.profile]
type = "string"
default = "flash-4m"
sets = ["pt.profile"]

[parameters.spec]
type = "string"
default = ""
sets = ["pt.spec"]

[parameters.flash_size_bytes]
type = "int"
default = 4194304
sets = ["pt.flash_size_bytes", "verify.expected_flash_size_bytes"]
"#,
    )
    .expect("w recipe");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    let profiles: &[(&str, u64, &str)] = &[
        (
            "flash-4m-core",
            4 * 1024 * 1024,
            r#"[{"name":"nvs","type":"data","subtype":"nvs","offset":"0x9000","size":"24K"},{"name":"otadata","type":"data","subtype":"ota","size":"8K"},{"name":"ota_0","type":"app","subtype":"ota_0","size":"1536K"},{"name":"ota_1","type":"app","subtype":"ota_1","size":"1536K"},{"name":"web_ui","type":"data","subtype":"0x40","size":"768K","flags":["readonly"]}]"#,
        ),
        (
            "flash-16m-full",
            16 * 1024 * 1024,
            r#"[{"name":"nvs","type":"data","subtype":"nvs","offset":"0x9000","size":"24K"},{"name":"otadata","type":"data","subtype":"ota","size":"8K"},{"name":"ota_0","type":"app","subtype":"ota_0","size":"4M"},{"name":"ota_1","type":"app","subtype":"ota_1","size":"4M"},{"name":"web_ui","type":"data","subtype":"0x40","size":"2M","flags":["readonly"]}]"#,
        ),
        (
            "flash-32m-full",
            32 * 1024 * 1024,
            r#"[{"name":"nvs","type":"data","subtype":"nvs","offset":"0x9000","size":"64K"},{"name":"otadata","type":"data","subtype":"ota","size":"8K"},{"name":"ota_0","type":"app","subtype":"ota_0","size":"8M"},{"name":"ota_1","type":"app","subtype":"ota_1","size":"8M"},{"name":"web_ui","type":"data","subtype":"0x40","size":"4M","flags":["readonly"]}]"#,
        ),
    ];

    for &(profile, flash_sz, spec) in profiles {
        let product_toml = format!(
            "version = 1\nname = \"part-table-{profile}\"\n\n[[images]]\nname = \"pt\"\nboard = \"boards/mcu/board.toml\"\nrecipe = \"mcu-part-table\"\n\n[images.settings]\nprofile = \"{profile}\"\nflash_size_bytes = {flash_sz}\nspec = '''{spec}'''\n"
        );
        std::fs::write(root.join("product.toml"), product_toml).expect("w product");

        let run_build = |store_dir: &Path| -> BTreeMap<String, PathBuf> {
            let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
                .current_dir(root)
                .env("GAIA_STORE", store_dir)
                .env("PATH", "")
                .args([
                    "build",
                    "product.toml",
                    "--recipes",
                    &root.join("local-recipes").display().to_string(),
                ])
                .output()
                .expect("run gaia build");
            assert!(
                out.status.success(),
                "gaia build failed for {profile} under PATH=\"\":\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let mut map = BTreeMap::new();
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut parts = line.split_whitespace();
                if let (Some(port), Some(path)) = (parts.next(), parts.next())
                    && port.contains('.')
                {
                    map.insert(port.to_string(), PathBuf::from(path));
                }
            }
            map
        };

        let out_a = run_build(&root.join(format!("store-a-{profile}")));
        let out_b = run_build(&root.join(format!("store-b-{profile}")));
        for key in [
            "pt.partitions_bin",
            "pt.partitions_json",
            "pt.partitions_md",
            "pt.verify_report",
            "pt.policy_report",
        ] {
            let a = std::fs::read(&out_a[key]).unwrap_or_else(|e| panic!("read a {key}: {e}"));
            let b = std::fs::read(&out_b[key]).unwrap_or_else(|e| panic!("read b {key}: {e}"));
            assert_eq!(
                a, b,
                "{profile} {key} must reproduce byte-for-byte under PATH=\"\""
            );
        }

        let bin = std::fs::read(&out_a["pt.partitions_bin"]).expect("read bin");
        assert_eq!(bin.len(), PARTITION_TABLE_BIN_BYTES);
        let (decoded, _) =
            verify_partition_table_bin(&bin, flash_sz, 0x8000, true).expect("verify raw bin");
        assert_eq!(decoded.len(), 5);

        // Flip 1 bit in entry label -> fail-closed MD5 mismatch.
        let mut flipped_md5 = bin.clone();
        flipped_md5[12] ^= 0x01;
        let err_md5 = verify_partition_table_bin(&flipped_md5, flash_sz, 0x8000, true)
            .expect_err("flipped label byte in partitions.bin must fail MD5");
        assert!(err_md5.contains("MD5 mismatch"), "{err_md5}");

        // Flip 1 bit in trailing 0xFF padding -> fail-closed padding check.
        let mut flipped_pad = bin.clone();
        flipped_pad[5 * 32 + 40] ^= 0x01;
        let err_pad = verify_partition_table_bin(&flipped_pad, flash_sz, 0x8000, true)
            .expect_err("flipped padding byte in partitions.bin must fail");
        assert!(err_pad.contains("non-0xFF trailing bytes"), "{err_pad}");

        let man: PartitionTableManifest =
            serde_json::from_slice(&std::fs::read(&out_a["pt.partitions_json"]).expect("read man"))
                .expect("parse man");
        assert_eq!(man.format, PARTITION_TABLE_FORMAT);
        assert_eq!(man.flash_size_bytes, flash_sz);
        assert!(man.ab_ota_enabled);
        assert!(man.has_otadata);

        let ver: PartitionTableVerifyReport =
            serde_json::from_slice(&std::fs::read(&out_a["pt.verify_report"]).expect("read ver"))
                .expect("parse ver");
        assert_eq!(ver.format, PARTITION_TABLE_VERIFY_FORMAT);
        assert!(ver.verified);
        assert!(ver.md5_verified);

        let pol: FleetPolicyReport = serde_json::from_slice(
            &std::fs::read(&out_a["pt.policy_report"]).expect("read policy"),
        )
        .expect("parse policy");
        assert!(pol.passed);
        assert_eq!(pol.passed_gates, 1);
    }

    // Fail-closed CLI check: A/B OTA slots without `otadata` MUST fail `gaia build`.
    let bad_spec = r#"[{"name":"nvs","type":"data","subtype":"nvs","offset":"0x9000","size":"24K"},{"name":"ota_0","type":"app","subtype":"ota_0","size":"1536K"},{"name":"ota_1","type":"app","subtype":"ota_1","size":"1536K"}]"#;
    let bad_product = format!(
        "version = 1\nname = \"part-table-bad\"\n\n[[images]]\nname = \"pt\"\nboard = \"boards/mcu/board.toml\"\nrecipe = \"mcu-part-table\"\n\n[images.settings]\nprofile = \"missing-otadata\"\nflash_size_bytes = 4194304\nspec = '''{bad_spec}'''\n"
    );
    std::fs::write(root.join("product.toml"), bad_product).expect("w bad product");
    let bad = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .current_dir(root)
        .env("GAIA_STORE", root.join("store-bad-ota"))
        .env("PATH", "")
        .args([
            "build",
            "product.toml",
            "--recipes",
            &root.join("local-recipes").display().to_string(),
        ])
        .output()
        .expect("run bad build");
    assert!(
        !bad.status.success(),
        "A/B OTA without otadata must fail closed"
    );
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        stderr.contains("mandatory 8 KiB `data/ota` (`otadata`)"),
        "expected otadata error, got:\n{stderr}"
    );
}

#[test]
fn closed_loop_mcu_factory_flash_image_reproduces_and_rejects_tamper_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let gz = |tag: &[u8]| -> Vec<u8> {
        let mut out = vec![0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03];
        out.extend_from_slice(tag);
        out
    };

    // Minimal valid ELF32 RISC-V binary with .text/.rodata/.data/.bss and clean symbol table.
    let make_clean_elf32 = || -> Vec<u8> {
        let secs: [(&str, u32, u32, u32, u32); 4] = [
            (".text", 1, 0x6, 0x4200_0000, 32768),
            (".rodata", 1, 0x2, 0x3c00_0000, 8192),
            (".data", 1, 0x3, 0x3fc8_0000, 1024),
            (".bss", 8, 0x3, 0x3fc8_1000, 4096),
        ];
        let shstrtab_idx = 5u16;
        let strtab_idx = 6u16;
        let total_shnum = 8u16;

        let mut shstrtab = vec![0u8];
        let mut sec_name_offs = Vec::new();
        for s in secs {
            sec_name_offs.push(shstrtab.len() as u32);
            shstrtab.extend_from_slice(s.0.as_bytes());
            shstrtab.push(0);
        }
        let shstrtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".shstrtab\0");
        let strtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".strtab\0");
        let symtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".symtab\0");

        let mut strtab = vec![0u8];
        let mut symtab = vec![0u8; 16];
        let name_off = strtab.len() as u32;
        strtab.extend_from_slice(b"app_main\0");
        let mut ent = [0u8; 16];
        ent[0..4].copy_from_slice(&name_off.to_le_bytes());
        ent[4..8].copy_from_slice(&0x4200_0000u32.to_le_bytes());
        ent[8..12].copy_from_slice(&512u32.to_le_bytes());
        ent[12] = (1 << 4) | 2;
        ent[14..16].copy_from_slice(&1u16.to_le_bytes());
        symtab.extend_from_slice(&ent);

        let mut out = vec![0u8; 52];
        let mut sec_file_offs = Vec::new();
        for s in secs {
            if s.1 == 8 {
                sec_file_offs.push(52u32);
            } else {
                let off = out.len() as u32;
                sec_file_offs.push(off);
                out.resize(out.len() + s.4 as usize, 0x13);
            }
        }
        let shstrtab_off = out.len() as u32;
        out.extend_from_slice(&shstrtab);
        let strtab_off = out.len() as u32;
        out.extend_from_slice(&strtab);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let symtab_off = out.len() as u32;
        out.extend_from_slice(&symtab);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let shoff = out.len() as u32;

        let push_shdr = |buf: &mut Vec<u8>,
                         name: u32,
                         kind: u32,
                         flags: u32,
                         addr: u32,
                         offset: u32,
                         size: u32,
                         link: u32,
                         entsize: u32| {
            buf.extend_from_slice(&name.to_le_bytes());
            buf.extend_from_slice(&kind.to_le_bytes());
            buf.extend_from_slice(&flags.to_le_bytes());
            buf.extend_from_slice(&addr.to_le_bytes());
            buf.extend_from_slice(&offset.to_le_bytes());
            buf.extend_from_slice(&size.to_le_bytes());
            buf.extend_from_slice(&link.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes());
            buf.extend_from_slice(&4u32.to_le_bytes());
            buf.extend_from_slice(&entsize.to_le_bytes());
        };
        push_shdr(&mut out, 0, 0, 0, 0, 0, 0, 0, 0);
        for (i, s) in secs.iter().enumerate() {
            push_shdr(
                &mut out,
                sec_name_offs[i],
                s.1,
                s.2,
                s.3,
                sec_file_offs[i],
                s.4,
                0,
                0,
            );
        }
        push_shdr(
            &mut out,
            shstrtab_name_off,
            3,
            0,
            0,
            shstrtab_off,
            shstrtab.len() as u32,
            0,
            0,
        );
        push_shdr(
            &mut out,
            strtab_name_off,
            3,
            0,
            0,
            strtab_off,
            strtab.len() as u32,
            0,
            0,
        );
        push_shdr(
            &mut out,
            symtab_name_off,
            2,
            0,
            0,
            symtab_off,
            symtab.len() as u32,
            u32::from(strtab_idx),
            16,
        );
        out[0..4].copy_from_slice(b"\x7fELF");
        out[4] = 1;
        out[5] = 1;
        out[6] = 1;
        out[16..18].copy_from_slice(&2u16.to_le_bytes());
        out[18..20].copy_from_slice(&243u16.to_le_bytes());
        out[20..24].copy_from_slice(&1u32.to_le_bytes());
        out[32..36].copy_from_slice(&shoff.to_le_bytes());
        out[40..42].copy_from_slice(&52u16.to_le_bytes());
        out[46..48].copy_from_slice(&40u16.to_le_bytes());
        out[48..50].copy_from_slice(&total_shnum.to_le_bytes());
        out[50..52].copy_from_slice(&shstrtab_idx.to_le_bytes());
        out
    };

    let files_dir = root.join("components/device/files");
    let dist_dir = files_dir.join("dist");
    std::fs::create_dir_all(dist_dir.join("_app/immutable/entry")).expect("mkdir dist");
    std::fs::write(files_dir.join("bootloader.bin"), vec![0xB0u8; 4096]).expect("w boot");
    std::fs::write(files_dir.join("app.bin"), vec![0xA5u8; 32768]).expect("w app");
    std::fs::write(files_dir.join("firmware.elf"), make_clean_elf32()).expect("w elf");
    std::fs::write(dist_dir.join("index.html"), "<!doctype html><html></html>").expect("w html");
    std::fs::write(dist_dir.join("index.html.gz"), gz(b"index-gz")).expect("w html.gz");
    std::fs::write(dist_dir.join("index.html.br"), b"skip").expect("w html.br");
    std::fs::write(
        dist_dir.join("_app/immutable/entry/app.js"),
        "export const v = 1;\n",
    )
    .expect("w js");
    std::fs::write(
        dist_dir.join("_app/immutable/entry/app.js.gz"),
        gz(&vec![b'W'; 8192]),
    )
    .expect("w js.gz");
    std::fs::write(dist_dir.join("_app/immutable/entry/app.js.br"), b"skip").expect("w js.br");

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("local-recipes/mcu-factory-closed-loop.toml"),
        r#"version = 1
name = "mcu-factory-closed-loop"
description = "Closed-loop partition-table + web-bundle + mcu-image-pack + flash-image-compose + fleet-policy pipeline."

[stages]
pick_boot = "gaia.tree.pick"
art_boot = "gaia.tree.artifact"
pick_app = "gaia.tree.pick"
art_app = "gaia.tree.artifact"
pick_elf = "gaia.tree.pick"
art_elf = "gaia.tree.artifact"
pt = "gaia.firmware.partition-table"
pt_verify = "gaia.check.partition-table"
web = "gaia.firmware.web-bundle"
web_verify = "gaia.check.web-bundle"
pack = "gaia.firmware.mcu-image-pack"
pack_verify = "gaia.check.mcu-image-pack"
compose = "gaia.firmware.flash-image-compose"
compose_verify = "gaia.check.flash-image-compose"
policy = "gaia.check.fleet-policy"

[consts]
"pick_boot.path" = "bootloader.bin"
"art_boot.kind" = "bin"
"pick_app.path" = "app.bin"
"art_app.kind" = "bin"
"pick_elf.path" = "firmware.elf"
"art_elf.kind" = "elf"
"pt.profile" = "flash-4m-core"
"pt.flash_size_bytes" = 4194304
"pt.table_offset" = 32768
"pt.spec" = '[{"name":"nvs","type":"data","subtype":"nvs","offset":"0x9000","size":"24K"},{"name":"otadata","type":"data","subtype":"ota","size":"8K"},{"name":"ota_0","type":"app","subtype":"ota_0","size":"1536K"},{"name":"ota_1","type":"app","subtype":"ota_1","size":"1536K"},{"name":"web_ui","type":"data","subtype":"0x40","size":"768K","flags":["readonly"]}]'
"pt_verify.expected_flash_size_bytes" = 4194304
"pt_verify.require_ab_ota" = true
"web.subdir" = "dist"
"web.max_total_bytes" = 786432
"web.prefer_gzip" = true
"web.spa_fallback" = ""
"web_verify.max_total_bytes" = 786432
"pack.profile" = "flash-4m-core"
"pack.web_mode" = "paired"
"pack.total_flash_budget_bytes" = 2359296
"pack.app_flash_budget_bytes" = 1572864
"pack.web_flash_budget_bytes" = 786432
"pack.sram_budget_bytes" = 327680
"pack.psram_budget_bytes" = 0
"pack.symbol_profiles" = "no-soft-f64,no-u64-div"
"pack.fail_on_violation" = true
"pack_verify.max_total_flash_bytes" = 2359296
"pack_verify.max_sram_bytes" = 327680
"pack_verify.max_psram_bytes" = 0
"pack_verify.required_symbol_profiles" = "no-soft-f64,no-u64-div"
"compose.profile" = "flash-4m-core"
"compose.bootloader_offset" = 0
"compose.table_offset" = 32768
"compose.app_partition" = "ota_0"
"compose.data_names" = "web_ui"
"compose.flash_size_bytes" = 4194304
"compose.pad_to_flash_size" = false
"compose_verify.expected_flash_size_bytes" = 4194304
"compose_verify.require_ab_ota" = true
"policy.product" = "mcu-factory-closed-loop"
"policy.required_formats" = "gaia.partition-table-verify,gaia.web-bundle-verify,gaia.mcu-image-pack-verify,gaia.flash-image-compose-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_boot.tree"
to = "art_boot.tree"
[[connects]]
from = "pick_app.tree"
to = "art_app.tree"
[[connects]]
from = "pick_elf.tree"
to = "art_elf.tree"
[[connects]]
from = "pt.bundle"
to = "pt_verify.bundle"
[[connects]]
from = "web.bundle"
to = "web_verify.bundle"
[[connects]]
from = "art_elf.artifact"
to = "pack.elf"
[[connects]]
from = "web.bundle"
to = "pack.web_bundle"
[[connects]]
from = "pack.bundle"
to = "pack_verify.bundle"
[[connects]]
from = "art_boot.artifact"
to = "compose.bootloader"
[[connects]]
from = "pt.bin"
to = "compose.partition_table"
[[connects]]
from = "art_app.artifact"
to = "compose.app"
[[connects]]
from = "web.assets_bin"
to = "compose.data_payloads0"
[[connects]]
from = "compose.bundle"
to = "compose_verify.bundle"
[[connects]]
from = "pt_verify.report"
to = "policy.gates0"
[[connects]]
from = "web_verify.report"
to = "policy.gates1"
[[connects]]
from = "pack_verify.report"
to = "policy.gates2"
[[connects]]
from = "compose_verify.report"
to = "policy.gates3"

[inputs]
source = ["pick_boot.tree", "pick_app.tree", "pick_elf.tree", "web.assets"]

[outputs]
flash_bundle = "compose.bundle"
flash_image = "compose.image"
flash_manifest = "compose.manifest"
flash_summary = "compose.summary"
compose_verify = "compose_verify.report"
ota_manifest = "pack.manifest"
partitions_bin = "pt.bin"
policy_report = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-factory-closed-loop"

[components]
device = "components/device/component.toml"

[[images]]
name = "factory"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "mcu-factory-closed-loop"
"#,
    )
    .expect("w product");

    let run_build = |store_dir: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .output()
            .expect("run gaia build");
        assert!(
            out.status.success(),
            "closed-loop gaia build failed under PATH=\"\":\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let out_a = run_build(&root.join("store-a"));
    let out_b = run_build(&root.join("store-b"));
    for key in [
        "factory.flash_image",
        "factory.flash_manifest",
        "factory.flash_summary",
        "factory.compose_verify",
        "factory.ota_manifest",
        "factory.partitions_bin",
        "factory.policy_report",
    ] {
        let a = std::fs::read(&out_a[key]).unwrap_or_else(|e| panic!("read a {key}: {e}"));
        let b = std::fs::read(&out_b[key]).unwrap_or_else(|e| panic!("read b {key}: {e}"));
        assert_eq!(a, b, "{key} must reproduce byte-for-byte under PATH=\"\"");
    }

    let man: FlashImageComposeManifest = serde_json::from_slice(
        &std::fs::read(&out_a["factory.flash_manifest"]).expect("read flash_manifest"),
    )
    .expect("parse flash_manifest");
    assert_eq!(man.format, FLASH_IMAGE_COMPOSE_FORMAT);
    assert_eq!(man.segment_count, 4);
    assert!(man.ab_ota_enabled);
    assert!(
        man.segments
            .iter()
            .any(|s| s.role == "data" && s.label == "web_ui")
    );

    let ver: FlashImageVerifyReport = serde_json::from_slice(
        &std::fs::read(&out_a["factory.compose_verify"]).expect("read compose_verify"),
    )
    .expect("parse compose_verify");
    assert_eq!(ver.format, FLASH_IMAGE_VERIFY_FORMAT);
    assert!(ver.verified);
    assert!(ver.partition_table_md5_verified);
    assert!(ver.gap_bytes_verified);
    assert!(ver.summary_md_verified);

    let pol: FleetPolicyReport = serde_json::from_slice(
        &std::fs::read(&out_a["factory.policy_report"]).expect("read policy_report"),
    )
    .expect("parse policy_report");
    assert!(pol.passed);
    assert_eq!(pol.passed_gates, 4);

    // Fail-closed tamper check: flipping 1 byte inside `flash-image.bin` in a copied bundle fails!
    let src_bun = &out_a["factory.flash_bundle"];
    let tam_bun = root.join("tampered-flash-bundle");
    std::fs::create_dir_all(&tam_bun).expect("mkdir tam");
    for f in ["flash-image.bin", "flash-image.json", "flash-image.md"] {
        gaia_store::copy_file(src_bun.join(f), tam_bun.join(f)).expect("cp");
    }
    let mut raw_img = std::fs::read(tam_bun.join("flash-image.bin")).expect("read img");
    raw_img[0x8000 + 12] ^= 0x01; // flip 1 bit in embedded partitions.bin
    std::fs::write(tam_bun.join("flash-image.bin"), raw_img).expect("w bad img");
    let err = verify_flash_image_compose_dir(&tam_bun, 4 * 1024 * 1024, true)
        .expect_err("flipped byte in flash-image.bin must fail closed");
    assert!(err.contains("SHA-256 mismatch"), "{err}");
}

#[test]
fn ota_sector_diff_reproduces_and_rejects_wrong_base_and_corrupt_crc_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    // 32 sectors (128 KiB + 512 B partial tail):
    // 26 unchanged, 3 modified (sectors 1, 14, and partial tail 32), 3 erased 0xFF (sectors 7, 19, 25).
    let mut base = vec![0x42u8; 32 * 4096 + 512];
    for s in 0..32 {
        base[s * 4096] = s as u8;
    }
    let mut target = base.clone();
    target[4096..2 * 4096].fill(0xC1);
    target[14 * 4096..15 * 4096].fill(0xD2);
    target[7 * 4096..8 * 4096].fill(0xFF);
    target[19 * 4096..20 * 4096].fill(0xFF);
    target[25 * 4096..26 * 4096].fill(0xFF);
    target[32 * 4096..].fill(0xE3);

    let files_dir = root.join("components/ota-images/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::write(files_dir.join("base.bin"), &base).expect("w base");
    std::fs::write(files_dir.join("target.bin"), &target).expect("w target");

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/ota-images/component.toml"),
        "version = 1\nname = \"ota-images\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("local-recipes/ota-sector-diff-proof.toml"),
        r#"version = 1
name = "ota-sector-diff-proof"
description = "Zero-external-tool 4 KiB OTA sector-diff -> check.ota-sector-diff -> fleet-policy pipeline."

[stages]
pick_base = "gaia.tree.pick"
art_base = "gaia.tree.artifact"
pick_target = "gaia.tree.pick"
art_target = "gaia.tree.artifact"
diff = "gaia.firmware.ota-sector-diff"
verify = "gaia.check.ota-sector-diff"
policy = "gaia.check.fleet-policy"

[consts]
"pick_base.path" = "base.bin"
"art_base.kind" = "bin"
"pick_target.path" = "target.bin"
"art_target.kind" = "bin"
"diff.sector_size" = 4096
"policy.product" = "ota-sector-diff-proof"
"policy.required_formats" = "gaia.ota-sector-diff-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_base.tree"
to = "art_base.tree"
[[connects]]
from = "pick_target.tree"
to = "art_target.tree"
[[connects]]
from = "art_base.artifact"
to = "diff.base"
[[connects]]
from = "art_target.artifact"
to = "diff.target"
[[connects]]
from = "diff.bundle"
to = "verify.bundle"
[[connects]]
from = "art_base.artifact"
to = "verify.base"
[[connects]]
from = "art_target.artifact"
to = "verify.target"
[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick_base.tree", "pick_target.tree"]

[outputs]
patch_bundle = "diff.bundle"
patch_bin = "diff.patch"
patch_json = "diff.manifest"
patch_md = "diff.summary"
verify_report = "verify.report"
policy_report = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "ota-sector-diff-proof"

[components]
ota_images = "components/ota-images/component.toml"

[[images]]
name = "ota"
board = "boards/mcu/board.toml"
components = ["ota_images"]
recipe = "ota-sector-diff-proof"
"#,
    )
    .expect("w product");

    let run_build = |store_dir: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .output()
            .expect("run gaia build");
        assert!(
            out.status.success(),
            "ota-sector-diff gaia build failed under PATH=\"\":\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let out_a = run_build(&root.join("store-a"));
    let out_b = run_build(&root.join("store-b"));
    for key in [
        "ota.patch_bin",
        "ota.patch_json",
        "ota.patch_md",
        "ota.verify_report",
        "ota.policy_report",
    ] {
        let a = std::fs::read(&out_a[key]).unwrap_or_else(|e| panic!("read a {key}: {e}"));
        let b = std::fs::read(&out_b[key]).unwrap_or_else(|e| panic!("read b {key}: {e}"));
        assert_eq!(a, b, "{key} must reproduce byte-for-byte under PATH=\"\"");
    }

    let man: OtaSectorDiffManifest =
        serde_json::from_slice(&std::fs::read(&out_a["ota.patch_json"]).expect("read patch_json"))
            .expect("parse patch_json");
    assert_eq!(man.format, OTA_SECTOR_DIFF_FORMAT);
    assert_eq!(man.sector_size, 4096);
    assert_eq!(man.total_sectors, 33);
    assert_eq!(man.unchanged_sectors, 27);
    assert_eq!(man.modified_sectors, 3);
    assert_eq!(man.erased_sectors, 3);
    assert!(
        man.wire_savings_pct_x10 > 900,
        "expected >90% wire savings, got {}",
        man.wire_savings_pct_x10
    );

    let ver: OtaSectorDiffVerifyReport = serde_json::from_slice(
        &std::fs::read(&out_a["ota.verify_report"]).expect("read verify_report"),
    )
    .expect("parse verify_report");
    assert_eq!(ver.format, OTA_SECTOR_DIFF_VERIFY_FORMAT);
    assert!(ver.verified);
    assert!(ver.applied_exact_match);
    assert!(ver.summary_md_verified);

    let pol: FleetPolicyReport = serde_json::from_slice(
        &std::fs::read(&out_a["ota.policy_report"]).expect("read policy_report"),
    )
    .expect("parse policy_report");
    assert!(pol.passed);
    assert_eq!(pol.passed_gates, 1);

    // Fail-closed 1: wrong base image refused by offline verifier.
    let src_bun = &out_a["ota.patch_bundle"];
    let mut wrong_base = base.clone();
    wrong_base[123] ^= 0x01;
    let err_base = verify_ota_sector_diff_dir(src_bun, &wrong_base, &target)
        .expect_err("wrong base image must fail closed");
    assert!(err_base.contains("wrong base image SHA-256"), "{err_base}");

    // Fail-closed 2: corrupted byte inside `ota-patch.bin` fails closed.
    let tam_bun = root.join("tampered-patch");
    std::fs::create_dir_all(&tam_bun).expect("mkdir tam");
    for f in ["ota-patch.bin", "ota-patch.json", "ota-patch.md"] {
        gaia_store::copy_file(src_bun.join(f), tam_bun.join(f)).expect("cp");
    }
    let mut bad_patch = std::fs::read(tam_bun.join("ota-patch.bin")).expect("read patch");
    let idx_last = bad_patch.len() - 8;
    bad_patch[idx_last] ^= 0x01;
    std::fs::write(tam_bun.join("ota-patch.bin"), bad_patch).expect("w bad patch");
    let err_corrupt = verify_ota_sector_diff_dir(&tam_bun, &base, &target)
        .expect_err("corrupted ota-patch.bin must fail closed");
    assert!(err_corrupt.contains("SHA-256 mismatch"), "{err_corrupt}");
}

#[test]
fn recipe_firmware_mcu_factory_ota_reproduces_and_renders_dark_html_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let gz = |tag: &[u8]| -> Vec<u8> {
        let mut out = vec![0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03];
        out.extend_from_slice(tag);
        out
    };

    // Valid ELF32 RISC-V with .text/.rodata/.data/.bss and zero forbidden symbols.
    let make_clean_elf32 = |text_size: u32, bss_size: u32| -> Vec<u8> {
        let secs: [(&str, u32, u32, u32, u32); 4] = [
            (".text", 1, 0x6, 0x4200_0000, text_size),
            (".rodata", 1, 0x2, 0x3c00_0000, 12288),
            (".data", 1, 0x3, 0x3fc8_0000, 1024),
            (".bss", 8, 0x3, 0x3fc8_1000, bss_size),
        ];
        let shstrtab_idx = 5u16;
        let strtab_idx = 6u16;
        let total_shnum = 8u16;

        let mut shstrtab = vec![0u8];
        let mut sec_name_offs = Vec::new();
        for s in secs {
            sec_name_offs.push(shstrtab.len() as u32);
            shstrtab.extend_from_slice(s.0.as_bytes());
            shstrtab.push(0);
        }
        let shstrtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".shstrtab\0");
        let strtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".strtab\0");
        let symtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".symtab\0");

        let mut strtab = vec![0u8];
        let mut symtab = vec![0u8; 16];
        let name_off = strtab.len() as u32;
        strtab.extend_from_slice(b"mcu_main\0");
        let mut ent = [0u8; 16];
        ent[0..4].copy_from_slice(&name_off.to_le_bytes());
        ent[4..8].copy_from_slice(&0x4200_0000u32.to_le_bytes());
        ent[8..12].copy_from_slice(&512u32.to_le_bytes());
        ent[12] = (1 << 4) | 2;
        ent[14..16].copy_from_slice(&1u16.to_le_bytes());
        symtab.extend_from_slice(&ent);

        let mut out = vec![0u8; 52];
        let mut sec_file_offs = Vec::new();
        for s in secs {
            if s.1 == 8 {
                sec_file_offs.push(52u32);
            } else {
                let off = out.len() as u32;
                sec_file_offs.push(off);
                out.resize(out.len() + s.4 as usize, 0x13);
            }
        }
        let shstrtab_off = out.len() as u32;
        out.extend_from_slice(&shstrtab);
        let strtab_off = out.len() as u32;
        out.extend_from_slice(&strtab);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let symtab_off = out.len() as u32;
        out.extend_from_slice(&symtab);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let shoff = out.len() as u32;

        let push_shdr = |buf: &mut Vec<u8>,
                         name: u32,
                         kind: u32,
                         flags: u32,
                         addr: u32,
                         offset: u32,
                         size: u32,
                         link: u32,
                         entsize: u32| {
            buf.extend_from_slice(&name.to_le_bytes());
            buf.extend_from_slice(&kind.to_le_bytes());
            buf.extend_from_slice(&flags.to_le_bytes());
            buf.extend_from_slice(&addr.to_le_bytes());
            buf.extend_from_slice(&offset.to_le_bytes());
            buf.extend_from_slice(&size.to_le_bytes());
            buf.extend_from_slice(&link.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes());
            buf.extend_from_slice(&4u32.to_le_bytes());
            buf.extend_from_slice(&entsize.to_le_bytes());
        };
        push_shdr(&mut out, 0, 0, 0, 0, 0, 0, 0, 0);
        for (i, s) in secs.iter().enumerate() {
            push_shdr(
                &mut out,
                sec_name_offs[i],
                s.1,
                s.2,
                s.3,
                sec_file_offs[i],
                s.4,
                0,
                0,
            );
        }
        push_shdr(
            &mut out,
            shstrtab_name_off,
            3,
            0,
            0,
            shstrtab_off,
            shstrtab.len() as u32,
            0,
            0,
        );
        push_shdr(
            &mut out,
            strtab_name_off,
            3,
            0,
            0,
            strtab_off,
            strtab.len() as u32,
            0,
            0,
        );
        push_shdr(
            &mut out,
            symtab_name_off,
            2,
            0,
            0,
            symtab_off,
            symtab.len() as u32,
            u32::from(strtab_idx),
            16,
        );
        out[0..4].copy_from_slice(b"\x7fELF");
        out[4] = 1;
        out[5] = 1;
        out[6] = 1;
        out[16..18].copy_from_slice(&2u16.to_le_bytes());
        out[18..20].copy_from_slice(&243u16.to_le_bytes());
        out[20..24].copy_from_slice(&1u32.to_le_bytes());
        out[32..36].copy_from_slice(&shoff.to_le_bytes());
        out[40..42].copy_from_slice(&52u16.to_le_bytes());
        out[46..48].copy_from_slice(&40u16.to_le_bytes());
        out[48..50].copy_from_slice(&total_shnum.to_le_bytes());
        out[50..52].copy_from_slice(&shstrtab_idx.to_le_bytes());
        out
    };

    // Device component with ELF, bootloader, baseline app, target app (2 modified + 2 erased sectors
    // out of 16 sectors = >85% OTA wire savings), and precompressed SPA web/ tree.
    let files_dir = root.join("components/device/files");
    let web_dir = files_dir.join("web");
    std::fs::create_dir_all(files_dir.join("bin")).expect("mkdir bin");
    std::fs::create_dir_all(web_dir.join("_app/immutable/entry")).expect("mkdir web");

    let mut base_app = vec![0x55u8; 16 * 4096];
    for s in 0..16 {
        base_app[s * 4096] = s as u8;
    }
    let mut target_app = base_app.clone();
    target_app[3 * 4096..4 * 4096].fill(0xAA);
    target_app[7 * 4096..8 * 4096].fill(0xFF);
    target_app[11 * 4096..12 * 4096].fill(0xFF);
    target_app[15 * 4096..16 * 4096].fill(0xCC);

    std::fs::write(
        files_dir.join("bin/base_app.elf"),
        make_clean_elf32(47104, 7680),
    )
    .expect("w base elf");
    std::fs::write(files_dir.join("bin/app.elf"), make_clean_elf32(49152, 8192)).expect("w elf");
    std::fs::write(files_dir.join("boot.bin"), vec![0xB0u8; 4096]).expect("w boot");
    std::fs::write(files_dir.join("base_app.bin"), &base_app).expect("w base");
    std::fs::write(files_dir.join("app.bin"), &target_app).expect("w app");
    std::fs::write(
        files_dir.join("bench.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "rows": [
                {
                    "label": "device-30fps",
                    "frame_count": 3000,
                    "avg_us": 16800,
                    "p50_us": 16200,
                    "p90_us": 20400,
                    "p99_us": 22900,
                    "max_us": 24800,
                    "max_det_us": 6400
                }
            ]
        }))
        .expect("bench json"),
    )
    .expect("w bench");
    std::fs::write(
        files_dir.join("calib.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "camera_id": 0,
            "seq": 1,
            "source": "factory",
            "width": 640,
            "height": 480,
            "fx": 620.0,
            "fy": 620.0,
            "cx": 320.0,
            "cy": 240.0,
            "k1": -0.05,
            "k2": 0.01,
            "p1": 0.0,
            "p2": 0.0,
            "k3": 0.0,
            "reproj_err_milli_px": 180,
            "tx_mm": 100,
            "ty_mm": 0,
            "tz_mm": 250,
            "qx": 0,
            "qy": 0,
            "qz": 0,
            "qw": 32767
        }))
        .expect("calib json"),
    )
    .expect("w calib");
    std::fs::write(
        files_dir.join("nvs.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "namespace": "factory",
            "calib_key": "calib_dmca",
            "device_role": "vision-mcu",
            "device_id": "unit-0001",
            "entries": [
                {"key": "hw_rev", "type": "u8", "value": 1},
                {"key": "fps_target", "type": "u32", "value": 30}
            ]
        }))
        .expect("nvs json"),
    )
    .expect("w nvs");
    std::fs::write(
        files_dir.join("quad-stability.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "targets": [{
                "label": "vision-cam-0",
                "frames_ok": 240,
                "tags_observed": 480,
                "corner_jitter_px": { "avg": 0.45, "p50": 0.40, "p90": 0.85, "p99": 1.15, "max": 1.42 },
                "opp_side_skew_pct": { "avg": 1.80, "p90": 3.40, "max": 4.90 },
                "pose_flip_count": 0,
                "drift_events": 0,
                "skew_rejects": 1
            }]
        }))
        .expect("quad json"),
    )
    .expect("w quad");
    std::fs::write(
        files_dir.join("link-health.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "targets": [
                {
                    "label": "device-ncm",
                    "transport": "usb_ncm",
                    "rtt_us": { "avg": 5400, "p50": 5100, "p90": 7200, "p99": 8900, "max": 9700 },
                    "crc_errors": 0,
                    "loss_permille": 0,
                    "browser_hdr_rtt_us": 9700,
                    "api_ok_count": 8,
                    "api_total": 8,
                    "concurrent_burst_ok": true,
                    "preview_jpeg_bytes": 18432
                },
                {
                    "label": "device-uart",
                    "transport": "usb_uart",
                    "rtt_us": { "avg": 3200, "p50": 3000, "p90": 4200, "p99": 5100, "max": 6400 },
                    "crc_errors": 0,
                    "loss_permille": 0,
                    "browser_hdr_rtt_us": 0,
                    "api_ok_count": 6,
                    "api_total": 6,
                    "concurrent_burst_ok": true,
                    "preview_jpeg_bytes": 14336
                }
            ]
        }))
        .expect("link json"),
    )
    .expect("w link");
    std::fs::write(
        files_dir.join("optics.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "targets": [{
                "label": "cam-front",
                "focus": {
                    "sharpness": { "avg": 1430, "p50": 1420, "p90": 1540, "p99": 1610, "max": 1680 },
                    "peaked": true
                },
                "ae": {
                    "exposure_us": 3800,
                    "gain_q8": 288,
                    "anti_flicker_hz": 60,
                    "motion_blur_capped": true,
                    "clipped_highlight_permille": 12
                },
                "awb": {
                    "gains_q8": [332, 256, 308],
                    "cct_kelvin_est": 5400,
                    "settled": true
                }
            }]
        }))
        .expect("optics json"),
    )
    .expect("w optics");
    std::fs::write(
        files_dir.join("clock-sync.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "targets": [
                {
                    "label": "node-a",
                    "lock_state": "locked",
                    "residual_us": { "avg": 60, "p50": 55, "p90": 95, "p99": 120, "max": 160 },
                    "rtt_us": { "avg": 2600, "p50": 2500, "p90": 3400, "p99": 4200, "max": 4800 },
                    "drift_ppm_q8": -384,
                    "trigger_skew_max_us": 180,
                    "triggers_armed": 240,
                    "triggers_missed": 0
                },
                {
                    "label": "node-b",
                    "lock_state": "locked",
                    "residual_us": { "avg": 50, "p50": 45, "p90": 80, "p99": 100, "max": 140 },
                    "rtt_us": { "avg": 2100, "p50": 2000, "p90": 2900, "p99": 3500, "max": 4100 },
                    "drift_ppm_q8": 256,
                    "trigger_skew_max_us": 140,
                    "triggers_armed": 240,
                    "triggers_missed": 0
                }
            ]
        }))
        .expect("clock sync json"),
    )
    .expect("w clock sync");
    std::fs::write(
        files_dir.join("frame-budget.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "targets": [
                {
                    "label": "cam-front",
                    "target_period_us": 33333,
                    "total_us": { "avg": 16800, "p50": 16200, "p90": 20400, "p99": 22900, "max": 24800 },
                    "detect_us": { "avg": 5100, "p50": 4900, "p90": 5800, "p99": 6200, "max": 6400 },
                    "deadline_overruns": 0,
                    "frames_total": 3000,
                    "shed_discovery_count": 0,
                    "shed_encode_count": 0,
                    "camera_fault_state": "healthy",
                    "active_fault_mask": 0,
                    "sticky_fault_mask": 0,
                    "recovery_attempts": 0
                },
                {
                    "label": "cam-rear",
                    "target_period_us": 33333,
                    "total_us": { "avg": 15200, "p50": 14800, "p90": 18200, "p99": 20100, "max": 22400 },
                    "detect_us": { "avg": 4800, "p50": 4600, "p90": 5400, "p99": 5900, "max": 6100 },
                    "deadline_overruns": 0,
                    "frames_total": 3000,
                    "shed_discovery_count": 0,
                    "shed_encode_count": 1,
                    "camera_fault_state": "healthy",
                    "active_fault_mask": "0x0000",
                    "sticky_fault_mask": "0x0000",
                    "recovery_attempts": 0
                }
            ]
        }))
        .expect("frame budget json"),
    )
    .expect("w frame budget");
    std::fs::write(
        files_dir.join("ota-rollout.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "targets": [
                {
                    "label": "node-a",
                    "phase": "commit",
                    "slot_state": "confirmed",
                    "boot_attempt": 1,
                    "max_trial_boots": 3,
                    "uptime_ms": 45000,
                    "required_uptime_ms": 30000,
                    "healthy_ticks": 30,
                    "required_healthy_ticks": 20,
                    "rollback_reason": "none",
                    "staged_image_crc32c": "89abcdef"
                },
                {
                    "label": "node-b",
                    "phase": "commit",
                    "slot_state": "confirmed",
                    "boot_attempt": 1,
                    "max_trial_boots": 3,
                    "uptime_ms": 48000,
                    "required_uptime_ms": 30000,
                    "healthy_ticks": 32,
                    "required_healthy_ticks": 20,
                    "rollback_reason": "none",
                    "staged_image_crc32c": "0x89ABCDEF"
                }
            ]
        }))
        .expect("ota rollout json"),
    )
    .expect("w ota rollout");
    std::fs::write(
        files_dir.join("watchdog.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "targets": [
                {
                    "label": "node-a",
                    "hung_critical_mask": 0,
                    "wdt_starvation_events": 0,
                    "soak_duration_ms": 90000,
                    "tasks": [
                        {
                            "name": "detect",
                            "critical": true,
                            "timeout_ms": 400,
                            "heartbeat_gap_ms": {
                                "avg_ms": 90,
                                "p50_ms": 85,
                                "p90_ms": 160,
                                "p99_ms": 210,
                                "max_ms": 260
                            },
                            "overdue_count": 0
                        },
                        {
                            "name": "link",
                            "critical": true,
                            "timeout_ms": 1000,
                            "heartbeat_gap_ms": {
                                "avg_ms": 200,
                                "p50_ms": 190,
                                "p90_ms": 320,
                                "p99_ms": 440,
                                "max_ms": 520
                            },
                            "overdue_count": 0
                        }
                    ]
                },
                {
                    "label": "node-b",
                    "hung_critical_mask": 0,
                    "wdt_starvation_events": 0,
                    "soak_duration_ms": 120000,
                    "tasks": [
                        {
                            "name": "capture",
                            "critical": true,
                            "timeout_ms": 500,
                            "heartbeat_gap_ms": {
                                "avg_ms": 110,
                                "p50_ms": 100,
                                "p90_ms": 180,
                                "p99_ms": 250,
                                "max_ms": 310
                            },
                            "overdue_count": 0
                        },
                        {
                            "name": "telemetry",
                            "critical": false,
                            "timeout_ms": 2000,
                            "heartbeat_gap_ms": {
                                "avg_ms": 480,
                                "p50_ms": 470,
                                "p90_ms": 620,
                                "p99_ms": 840,
                                "max_ms": 960
                            },
                            "overdue_count": 0
                        }
                    ]
                }
            ]
        }))
        .expect("watchdog json"),
    )
    .expect("w watchdog");
    std::fs::write(
        files_dir.join("thermal-power.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "targets": [
                {
                    "label": "node-a",
                    "zone": "nominal",
                    "temp_c_x10": { "avg": 510, "p50": 505, "p90": 530, "p99": 545, "max": 560 },
                    "power_mw": { "avg": 2100, "p50": 2050, "p90": 2300, "p99": 2400, "max": 2500 },
                    "ambient_c_x10": 235,
                    "time_in_throttle_ms": 0,
                    "soak_duration_ms": 90000,
                    "critical_entries": 0
                },
                {
                    "label": "node-b",
                    "zone": "warm",
                    "temp_c_x10": { "avg": 595, "p50": 590, "p90": 620, "p99": 635, "max": 645 },
                    "power_mw": { "avg": 2600, "p50": 2550, "p90": 2800, "p99": 2950, "max": 3100 },
                    "ambient_c_x10": 240,
                    "time_in_throttle_ms": 3000,
                    "soak_duration_ms": 120000,
                    "critical_entries": 0
                }
            ]
        }))
        .expect("thermal power json"),
    )
    .expect("w thermal power");
    std::fs::write(
        files_dir.join("nvram-health.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "targets": [
                {
                    "label": "node-a",
                    "slot_capacity": 32,
                    "valid_records": 12,
                    "corrupt_discarded": 0,
                    "wraps": 1,
                    "boot_events": 3,
                    "wdt_starve_events": 0,
                    "camera_fault_events": 1,
                    "thermal_critical_events": 0,
                    "ota_rollback_events": 0,
                    "link_failover_events": 0
                },
                {
                    "label": "node-b",
                    "capacity": 32,
                    "valid": 5,
                    "corrupt_discarded": 0,
                    "wrap_count": 0,
                    "events": [
                        { "seq": 1, "kind": "boot", "code": 0, "flags": 0, "uptime_ms": 40, "arg0": 0, "arg1": 0 },
                        { "seq": 2, "kind": "ota_confirm", "code": 0, "flags": 0, "uptime_ms": 100, "arg0": 0, "arg1": 0 },
                        { "seq": 3, "kind": "calib_saved", "code": 0, "flags": 0, "uptime_ms": 200, "arg0": 0, "arg1": 0 },
                        { "seq": 4, "kind": "link_failover", "code": 1, "flags": 0, "uptime_ms": 500, "arg0": 0, "arg1": 0 },
                        { "seq": 5, "kind": "custom", "code": 7, "flags": 0, "uptime_ms": 900, "arg0": 0, "arg1": 0 }
                    ]
                }
            ]
        }))
        .expect("nvram health json"),
    )
    .expect("w nvram health");
    std::fs::write(
        files_dir.join("alerts.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "targets": [
                {
                    "label": "node-a",
                    "healthy_for_production": true,
                    "highest_severity": "none",
                    "alert_bitmask": 0,
                    "fatal_count": 0,
                    "critical_count": 0,
                    "warning_count": 0,
                    "alerts": []
                },
                {
                    "label": "node-b",
                    "healthy_for_production": true,
                    "highest_severity": "warning",
                    "alert_bitmask": 2304,
                    "alerts": [
                        { "code": "clock_unlocked", "severity": "warning", "subsystem": "clock", "value": 1 },
                        { "code": "awb_unsettled", "severity": "info", "subsystem": "awb", "value": 5200 }
                    ]
                }
            ]
        }))
        .expect("alerts json"),
    )
    .expect("w alerts");
    std::fs::write(
        files_dir.join("calib-session.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "targets": [
                {
                    "label": "cam-a",
                    "grid_mask": 17592186044415_u64,
                    "cells_covered": 44,
                    "shots_accepted": 40,
                    "scale_mask": 7,
                    "tilt_mask": 15,
                    "reprojection_rms_mpx": 165,
                    "reprojection_max_mpx": 410,
                    "fx_x10": 6100,
                    "fy_x10": 6095,
                    "k1_x10000": -1980,
                    "k2_x10000": 380,
                    "converged": true
                },
                {
                    "label": "cam-b",
                    "grid_mask": "0x0000ffffffff",
                    "cells_covered": 32,
                    "shots_accepted": 30,
                    "scale_mask": "0x7",
                    "tilt_mask": "0xf",
                    "reprojection_rms_mpx": 210,
                    "reprojection_max_mpx": 540,
                    "fx_x10": 6125,
                    "fy_x10": 6118,
                    "k1_x10000": -2150,
                    "k2_x10000": 420,
                    "converged": true
                }
            ]
        }))
        .expect("calib session json"),
    )
    .expect("w calib session");
    std::fs::write(
        files_dir.join("power-rails.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "targets": [
                {
                    "label": "node-a",
                    "total_power_mw": 3450,
                    "poe_class_budget_mw": 12950,
                    "faulted_rail_mask": 0,
                    "brownout_imminent": false,
                    "brownout_events": 0,
                    "rails": [
                        {
                            "name": "5V_IN",
                            "critical": true,
                            "nominal_mv": 5000,
                            "lowest_mv": 4940,
                            "peak_mv": 5040,
                            "undervolt_floor_mv": 4750,
                            "overvolt_ceiling_mv": 5250,
                            "power_mw": { "avg": 3400, "p50": 3380, "p90": 3510, "p99": 3580, "max": 3620 },
                            "health": "nominal"
                        }
                    ]
                },
                {
                    "label": "node-b",
                    "total_power_mw": 4120,
                    "poe_class_budget_mw": 12950,
                    "faulted_rail_mask": "0x00000000",
                    "brownout_imminent": false,
                    "brownout_events": 0,
                    "rails": [
                        {
                            "name": "3V3_SOC",
                            "critical": true,
                            "nominal_mv": 3300,
                            "lowest_mv": 3240,
                            "peak_mv": 3330,
                            "undervolt_floor_mv": 3135,
                            "overvolt_ceiling_mv": 3465,
                            "power_mw": { "avg": 1720, "p50": 1700, "p90": 1820, "p99": 1890, "max": 1920 },
                            "health": "nominal"
                        },
                        {
                            "name": "5V_IN",
                            "critical": true,
                            "nominal_mv": 5000,
                            "lowest_mv": 4910,
                            "peak_mv": 5060,
                            "undervolt_floor_mv": 4750,
                            "overvolt_ceiling_mv": 5250,
                            "power_mw": { "avg": 2150, "p50": 2120, "p90": 2250, "p99": 2340, "max": 2400 },
                            "health": "nominal"
                        }
                    ]
                }
            ]
        }))
        .expect("power rails json"),
    )
    .expect("w power rails");
    std::fs::write(
        files_dir.join("fleet-peers.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "capacity": 8,
            "online_peers": 3,
            "degraded_peers": 0,
            "degraded_mask": 0,
            "stale_evicted": 0,
            "dropped_full": 0,
            "coordinator_id": 1,
            "rtt_us": { "samples": 3, "avg": 1850, "p50": 1700, "p90": 2600, "p99": 3400, "max": 4200 },
            "temp_c_x10": { "samples": 3, "avg": 540, "p50": 535, "p90": 570, "p99": 585, "max": 595 },
            "peers": [
                {
                    "slot": 0,
                    "peer_id": 1,
                    "name": "node-coord",
                    "ipv4": "10.0.0.10",
                    "transport": "ethernet",
                    "role": "coordinator",
                    "degraded": false,
                    "alert_bitmask": 0,
                    "highest_severity": 0,
                    "temp_c_x10": 535,
                    "fps_x10": 600,
                    "rtt_us": 1200,
                    "last_seen_ms": 90000,
                    "updates": 120
                },
                {
                    "slot": 1,
                    "peer_id": 2,
                    "name": "node-fol-1",
                    "ipv4": "10.0.0.11",
                    "transport": "usb_ncm",
                    "role": "follower",
                    "degraded": false,
                    "alert_bitmask": 0,
                    "highest_severity": 0,
                    "temp_c_x10": 540,
                    "fps_x10": 598,
                    "rtt_us": 1700,
                    "last_seen_ms": 90000,
                    "updates": 118
                },
                {
                    "slot": 2,
                    "peer_id": 3,
                    "name": "node-fol-2",
                    "ipv4": "10.0.0.12",
                    "transport": "wifi",
                    "role": "follower",
                    "degraded": false,
                    "alert_bitmask": 0,
                    "highest_severity": 0,
                    "temp_c_x10": 595,
                    "fps_x10": 595,
                    "rtt_us": 3400,
                    "last_seen_ms": 90000,
                    "updates": 115
                }
            ]
        }))
        .expect("fleet peers json"),
    )
    .expect("w fleet peers");
    std::fs::write(
        files_dir.join("stage-profiler.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "frames": 120,
            "window_samples": 120,
            "windows_completed": 1,
            "spike_threshold_us": 40000,
            "spike_count": 0,
            "lifetime_spike_count": 0,
            "total": {
                "samples": 120,
                "avg_us": 17400,
                "p50_us": 17100,
                "p90_us": 18000,
                "p99_us": 18500,
                "max_us": 21200,
                "lifetime_max_us": 22400
            },
            "worst_frame": {
                "valid": true,
                "frame_idx": 84,
                "total_us": 21200,
                "dominant_stage_idx": 2,
                "dominant_stage": "det",
                "dominant_stage_us": 13000,
                "dominant_share_permille": 613,
                "unaccounted_us": 600,
                "stages": [
                    { "idx": 0, "name": "wait", "us": 2200 },
                    { "idx": 1, "name": "ppa", "us": 1100 },
                    { "idx": 2, "name": "det", "us": 13000 },
                    { "idx": 3, "name": "ovl", "us": 700 },
                    { "idx": 4, "name": "jpeg", "us": 2100 },
                    { "idx": 5, "name": "eth", "us": 900 },
                    { "idx": 6, "name": "com", "us": 350 },
                    { "idx": 7, "name": "vs", "us": 250 }
                ]
            },
            "stages": [
                { "idx": 0, "name": "wait", "samples": 120, "avg_us": 1400, "p50_us": 1300, "p90_us": 1800, "p99_us": 2000, "max_us": 2400, "lifetime_max_us": 2600 },
                { "idx": 1, "name": "ppa", "samples": 120, "avg_us": 900, "p50_us": 900, "p90_us": 1000, "p99_us": 1050, "max_us": 1200, "lifetime_max_us": 1250 },
                { "idx": 2, "name": "det", "samples": 120, "avg_us": 11200, "p50_us": 11000, "p90_us": 12100, "p99_us": 12600, "max_us": 13200, "lifetime_max_us": 13800 },
                { "idx": 3, "name": "ovl", "samples": 120, "avg_us": 550, "p50_us": 540, "p90_us": 620, "p99_us": 680, "max_us": 750, "lifetime_max_us": 800 },
                { "idx": 4, "name": "jpeg", "samples": 120, "avg_us": 1800, "p50_us": 1750, "p90_us": 1950, "p99_us": 2050, "max_us": 2200, "lifetime_max_us": 2300 },
                { "idx": 5, "name": "eth", "samples": 120, "avg_us": 720, "p50_us": 700, "p90_us": 820, "p99_us": 880, "max_us": 950, "lifetime_max_us": 1000 },
                { "idx": 6, "name": "com", "samples": 120, "avg_us": 280, "p50_us": 270, "p90_us": 310, "p99_us": 340, "max_us": 380, "lifetime_max_us": 400 },
                { "idx": 7, "name": "vs", "samples": 120, "avg_us": 190, "p50_us": 185, "p90_us": 220, "p99_us": 240, "max_us": 260, "lifetime_max_us": 290 }
            ]
        }))
        .expect("stage profiler json"),
    )
    .expect("w stage profiler");
    std::fs::write(
        files_dir.join("frame-pacer.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "nominal_period_us": 33333,
            "margin_us": 2000,
            "pacing_verdict": "locked",
            "on_time_permille": 1000,
            "lifetime_on_time_permille": 1000,
            "window_samples": 120,
            "windows_completed": 1,
            "window": {
                "frames": 120,
                "on_time_frames": 120,
                "jitter_frames": 0,
                "single_slip_frames": 0,
                "double_slip_frames": 0,
                "severe_slip_frames": 0,
                "vsync_timeout_count": 0,
                "underrun_count": 0
            },
            "lifetime": {
                "frames": 120,
                "on_time_frames": 120,
                "jitter_frames": 0,
                "single_slip_frames": 0,
                "double_slip_frames": 0,
                "severe_slip_frames": 0,
                "vsync_timeout_count": 0,
                "underrun_count": 0
            },
            "frame_period_us": {
                "samples": 120,
                "avg_us": 33340,
                "p50_us": 33333,
                "p90_us": 33520,
                "p99_us": 33680,
                "max_us": 33800,
                "lifetime_max_us": 33950
            },
            "capture_wait_us": {
                "samples": 120,
                "avg_us": 1820,
                "p50_us": 1800,
                "p90_us": 2150,
                "p99_us": 2400,
                "max_us": 2600,
                "lifetime_max_us": 2800
            },
            "display_vsync_us": {
                "samples": 120,
                "avg_us": 1150,
                "p50_us": 1120,
                "p90_us": 1350,
                "p99_us": 1500,
                "max_us": 1600,
                "lifetime_max_us": 1750
            }
        }))
        .expect("frame pacer json"),
    )
    .expect("w frame pacer");
    std::fs::write(
        files_dir.join("memory-headroom.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "health": "nominal",
            "samples": 120,
            "window_samples": 120,
            "windows_completed": 1,
            "oom_events": 0,
            "lifetime_oom_events": 0,
            "sram": {
                "total_bytes": 524288,
                "used_bytes": 262144,
                "free_bytes": 262144,
                "largest_free_bytes": 204800,
                "util_permille": 500,
                "window_max_util_permille": 540,
                "frag_permille": 218,
                "window_max_frag_permille": 250,
                "used_kb": {
                    "samples": 120,
                    "avg": 248,
                    "p50": 246,
                    "p90": 262,
                    "p99": 270,
                    "max": 276,
                    "lifetime_max": 280
                }
            },
            "psram": {
                "present": true,
                "total_bytes": 16777216,
                "used_bytes": 4194304,
                "free_bytes": 12582912,
                "largest_free_bytes": 10485760,
                "util_permille": 250,
                "window_max_util_permille": 280,
                "frag_permille": 166,
                "window_max_frag_permille": 190,
                "used_kb": {
                    "samples": 120,
                    "avg": 3950,
                    "p50": 3900,
                    "p90": 4120,
                    "p99": 4300,
                    "max": 4500,
                    "lifetime_max": 4600
                }
            },
            "stack": {
                "util_permille": 468,
                "window_max_util_permille": 500,
                "cores": [
                    {
                        "core": 0,
                        "total_bytes": 32768,
                        "used_bytes": 15360,
                        "util_permille": 468,
                        "lifetime_peak_bytes": 16384
                    },
                    {
                        "core": 1,
                        "total_bytes": 16384,
                        "used_bytes": 6144,
                        "util_permille": 375,
                        "lifetime_peak_bytes": 6656
                    }
                ],
                "peak_bytes": {
                    "samples": 120,
                    "avg": 14800,
                    "p50": 14500,
                    "p90": 15600,
                    "p99": 16000,
                    "max": 16384,
                    "lifetime_max": 16384
                }
            }
        }))
        .expect("memory headroom json"),
    )
    .expect("w memory headroom");
    std::fs::write(
        files_dir.join("exposure-telemetry.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "health": "nominal",
            "driver_fault": false,
            "window_samples": 120,
            "windows_completed": 3,
            "last": {
                "exposure_us": 8500,
                "gain_q8": 512,
                "mean_luma": 124,
                "dark_permille": 45,
                "bright_permille": 18,
                "frame_budget_us": 33333
            },
            "window": {
                "frames": 120,
                "budget_exceeded_frames": 0,
                "clipped_frames": 0,
                "saturated_gain_frames": 0,
                "underexposed_frames": 0,
                "fault_frames": 0,
                "budget_exceeded_permille": 0,
                "clipped_permille": 0,
                "saturated_gain_permille": 0
            },
            "lifetime": {
                "frames": 360,
                "budget_exceeded_frames": 0,
                "clipped_frames": 0,
                "saturated_gain_frames": 0,
                "underexposed_frames": 0,
                "fault_frames": 0,
                "budget_exceeded_permille": 0,
                "clipped_permille": 0,
                "saturated_gain_permille": 0
            },
            "exposure_us": {
                "samples": 120,
                "avg": 8250,
                "p50": 8000,
                "p90": 9000,
                "p99": 9500,
                "max": 10000,
                "lifetime_max": 11000
            },
            "gain_q8": {
                "samples": 120,
                "avg": 512,
                "p50": 512,
                "p90": 576,
                "p99": 640,
                "max": 768,
                "lifetime_max": 768
            },
            "mean_luma": {
                "samples": 120,
                "avg": 122,
                "p50": 120,
                "p90": 130,
                "p99": 136,
                "max": 140,
                "lifetime_max": 145
            }
        }))
        .expect("exposure telemetry json"),
    )
    .expect("w exposure telemetry");
    std::fs::write(
        files_dir.join("max-latency-sla.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "verdict": "compliant",
            "action": "none",
            "loop_max_budget_us": 33333,
            "window_samples": 120,
            "windows_completed": 3,
            "compliance_permille": 1000,
            "lifetime_compliance_permille": 1000,
            "frames": 120,
            "breach_frames": 0,
            "lifetime_frames": 360,
            "lifetime_breach_frames": 0,
            "loop_window_max_us": 24800,
            "loop_lifetime_max_us": 26100,
            "loop_worst_excess_us": 0,
            "max_breach_streak": 0,
            "clean_streak": 120,
            "worst_offender_idx": null,
            "worst_offender_stage": "",
            "stages": [
                {
                    "idx": 0,
                    "name": "wait",
                    "max_budget_us": 4000,
                    "window_max_us": 1500,
                    "lifetime_max_us": 1800,
                    "breach_count": 0,
                    "lifetime_breach_count": 0,
                    "consecutive_breach_streak": 0,
                    "worst_breach_excess_us": 0
                },
                {
                    "idx": 1,
                    "name": "ppa",
                    "max_budget_us": 3000,
                    "window_max_us": 1100,
                    "lifetime_max_us": 1250,
                    "breach_count": 0,
                    "lifetime_breach_count": 0,
                    "consecutive_breach_streak": 0,
                    "worst_breach_excess_us": 0
                },
                {
                    "idx": 2,
                    "name": "det",
                    "max_budget_us": 20000,
                    "window_max_us": 14200,
                    "lifetime_max_us": 15000,
                    "breach_count": 0,
                    "lifetime_breach_count": 0,
                    "consecutive_breach_streak": 0,
                    "worst_breach_excess_us": 0
                },
                {
                    "idx": 3,
                    "name": "jpeg",
                    "max_budget_us": 4500,
                    "window_max_us": 2100,
                    "lifetime_max_us": 2300,
                    "breach_count": 0,
                    "lifetime_breach_count": 0,
                    "consecutive_breach_streak": 0,
                    "worst_breach_excess_us": 0
                }
            ]
        }))
        .expect("max latency sla json"),
    )
    .expect("w max latency sla");
    std::fs::write(
        files_dir.join("core-balance.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "health": "balanced",
            "window_samples": 120,
            "windows_completed": 3,
            "parallel_efficiency_permille": 960,
            "lifetime_parallel_efficiency_permille": 950,
            "last_core0_permille": 520,
            "last_core1_permille": 480,
            "last_imbalance_permille": 76,
            "last_parallel_efficiency_permille": 961,
            "window": {
                "frames": 120,
                "saturated_core0_frames": 0,
                "saturated_core1_frames": 0,
                "starved_peer_frames": 0,
                "skewed_frames": 0
            },
            "lifetime": {
                "frames": 360,
                "saturated_core0_frames": 0,
                "saturated_core1_frames": 0,
                "starved_peer_frames": 0,
                "skewed_frames": 0
            },
            "core0_permille": {
                "samples": 120,
                "avg": 510,
                "p50": 508,
                "p90": 535,
                "p99": 550,
                "max": 560,
                "lifetime_max": 580
            },
            "core1_permille": {
                "samples": 120,
                "avg": 490,
                "p50": 488,
                "p90": 515,
                "p99": 530,
                "max": 540,
                "lifetime_max": 560
            },
            "imbalance_permille": {
                "samples": 120,
                "avg": 42,
                "p50": 40,
                "p90": 72,
                "p99": 88,
                "max": 100,
                "lifetime_max": 120
            }
        }))
        .expect("core balance json"),
    )
    .expect("w core balance");
    std::fs::write(
        files_dir.join("dma-contention.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "health": "clear",
            "bus_budget_kib_per_s": 160000,
            "window_samples": 120,
            "windows_completed": 3,
            "frames": 120,
            "last_kib_per_s": 48000,
            "peak_kib_per_s": 56000,
            "lifetime_peak_kib_per_s": 60000,
            "last_util_permille": 300,
            "peak_util_permille": 350,
            "underruns": 0,
            "timeouts": 0,
            "lifetime_underruns": 0,
            "lifetime_timeouts": 0,
            "dominant_channel_idx": 0,
            "dominant_channel": "csi",
            "stall_us": {
                "samples": 120,
                "avg": 190,
                "p50": 180,
                "p90": 230,
                "p99": 260,
                "max": 300,
                "lifetime_max": 310
            },
            "bus_util_permille": {
                "samples": 120,
                "avg": 290,
                "p50": 280,
                "p90": 310,
                "p99": 320,
                "max": 350,
                "lifetime_max": 375
            },
            "channels": [
                { "idx": 0, "name": "csi", "window_kib": 18432, "window_peak_stall_us": 300, "lifetime_peak_stall_us": 310, "underruns": 0, "timeouts": 0, "lifetime_underruns": 0, "lifetime_timeouts": 0 },
                { "idx": 1, "name": "ppa", "window_kib": 9216, "window_peak_stall_us": 190, "lifetime_peak_stall_us": 210, "underruns": 0, "timeouts": 0, "lifetime_underruns": 0, "lifetime_timeouts": 0 },
                { "idx": 2, "name": "dsi", "window_kib": 6144, "window_peak_stall_us": 140, "lifetime_peak_stall_us": 150, "underruns": 0, "timeouts": 0, "lifetime_underruns": 0, "lifetime_timeouts": 0 },
                { "idx": 3, "name": "emac", "window_kib": 2048, "window_peak_stall_us": 80, "lifetime_peak_stall_us": 95, "underruns": 0, "timeouts": 0, "lifetime_underruns": 0, "lifetime_timeouts": 0 }
            ]
        }))
        .expect("dma contention json"),
    )
    .expect("w dma contention");
    std::fs::write(
        files_dir.join("health-rollup.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "overall": "ok",
            "health_score_permille": 1000,
            "active_count": 16,
            "ok_count": 16,
            "warn_count": 0,
            "degraded_count": 0,
            "critical_count": 0,
            "active_subsystem_mask": 65535,
            "worst_subsystem": "",
            "subsystems": [
                { "id": 0,  "name": "power",    "verdict": "ok", "detail": 308 },
                { "id": 1,  "name": "peers",    "verdict": "ok", "detail": 3 },
                { "id": 2,  "name": "stages",   "verdict": "ok", "detail": 18500 },
                { "id": 3,  "name": "net",      "verdict": "ok", "detail": 9700 },
                { "id": 4,  "name": "pacer",    "verdict": "ok", "detail": 1000 },
                { "id": 5,  "name": "memory",   "verdict": "ok", "detail": 540 },
                { "id": 6,  "name": "exposure", "verdict": "ok", "detail": 9500 },
                { "id": 7,  "name": "calib",    "verdict": "ok", "detail": 180 },
                { "id": 8,  "name": "serial",   "verdict": "ok", "detail": 0 },
                { "id": 9,  "name": "vision",   "verdict": "ok", "detail": 142 },
                { "id": 10, "name": "latency",  "verdict": "ok", "detail": 24800 },
                { "id": 11, "name": "cores",    "verdict": "ok", "detail": 960 },
                { "id": 12, "name": "dma",      "verdict": "ok", "detail": 320 },
                { "id": 13, "name": "boot",     "verdict": "ok", "detail": 1 },
                { "id": 14, "name": "optics",   "verdict": "ok", "detail": 5400 },
                { "id": 15, "name": "mode",     "verdict": "ok", "detail": 0 }
            ]
        }))
        .expect("health rollup json"),
    )
    .expect("w health rollup");
    std::fs::write(
        files_dir.join("work-scheduler.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "health": "balanced",
            "job_count": 4,
            "frames_planned": 120,
            "windows_completed": 1,
            "last_grant_mask": 5,
            "last_remaining_headroom_us": 3400,
            "total_grants": 144,
            "total_deferrals": 12,
            "total_deadline_overrides": 0,
            "heavy_collisions_avoided": 6,
            "window_deferrals": 12,
            "window_deadline_overrides": 0,
            "headroom_us": {
                "samples": 120,
                "avg": 3420,
                "p50": 3400,
                "p90": 4100,
                "p99": 4600,
                "max": 5200,
                "lifetime_max": 5200
            },
            "defer_age_frames": {
                "samples": 12,
                "avg": 1,
                "p50": 1,
                "p90": 1,
                "p99": 1,
                "max": 2,
                "lifetime_max": 2
            },
            "jobs": [
                { "id": 0, "tag": "ae",    "cadence_frames": 2, "max_defer_frames": 4, "priority": 220, "ewma_cost_us": 420,  "last_actual_us": 410,  "max_actual_us": 480,  "grants": 60, "deferrals": 0, "deadline_overrides": 0, "max_defer_age": 0 },
                { "id": 1, "tag": "touch", "cadence_frames": 3, "max_defer_frames": 6, "priority": 180, "ewma_cost_us": 310,  "last_actual_us": 300,  "max_actual_us": 360,  "grants": 36, "deferrals": 2, "deadline_overrides": 0, "max_defer_age": 1 },
                { "id": 2, "tag": "hud",   "cadence_frames": 4, "max_defer_frames": 6, "priority": 160, "ewma_cost_us": 1950, "last_actual_us": 1920, "max_actual_us": 2100, "grants": 28, "deferrals": 4, "deadline_overrides": 0, "max_defer_age": 2 },
                { "id": 3, "tag": "jpeg",  "cadence_frames": 6, "max_defer_frames": 8, "priority": 140, "ewma_cost_us": 2200, "last_actual_us": 2180, "max_actual_us": 2450, "grants": 20, "deferrals": 6, "deadline_overrides": 0, "max_defer_age": 2 }
            ]
        }))
        .expect("work scheduler json"),
    )
    .expect("w work scheduler");
    std::fs::write(
        files_dir.join("fleet-beacons.json"),
        r#"{
  "online_nodes": 3,
  "stale_nodes": 0,
  "ok_nodes": 3,
  "warn_nodes": 0,
  "degraded_nodes": 0,
  "critical_nodes": 0,
  "worst_overall": "ok",
  "worst_node_hash": 287454020,
  "worst_loop_max_us": 16800,
  "worst_det_max_us": 6200,
  "fleet_health_score_permille": 1000,
  "total_beacons_ingested": 360,
  "total_seq_gaps": 0,
  "total_out_of_order": 0,
  "decode_errors": 0,
  "stale_evictions": 0,
  "loop_max_us": {
    "samples": 3,
    "avg": 15200,
    "p50": 15200,
    "p90": 16800,
    "p99": 16800,
    "max": 16800
  },
  "temp_c_x10": {
    "samples": 3,
    "avg": 510,
    "p50": 510,
    "p90": 545,
    "p99": 545,
    "max": 545
  },
  "nodes": [
    {
      "node_id_hash": 287454020,
      "stale": false,
      "age_ms": 120,
      "seq": 120,
      "beacons_received": 120,
      "seq_gaps": 0,
      "out_of_order": 0,
      "overall_verdict": "ok",
      "health_score_permille": 1000,
      "active_subsystem_mask": 65535,
      "verdict_packed": 0,
      "fps_x10": 600,
      "det_p50_us": 4800,
      "det_max_us": 6200,
      "loop_p50_us": 14000,
      "loop_p99_us": 16200,
      "loop_max_us": 16800,
      "temp_c_x10": 545,
      "sram_util_permille": 520,
      "active_tags": 3
    },
    {
      "node_id_hash": 573785173,
      "stale": false,
      "age_ms": 90,
      "seq": 120,
      "beacons_received": 120,
      "seq_gaps": 0,
      "out_of_order": 0,
      "overall_verdict": "ok",
      "health_score_permille": 1000,
      "active_subsystem_mask": 65535,
      "verdict_packed": 0,
      "fps_x10": 600,
      "det_p50_us": 4500,
      "det_max_us": 5600,
      "loop_p50_us": 13500,
      "loop_p99_us": 14900,
      "loop_max_us": 15200,
      "temp_c_x10": 510,
      "sram_util_permille": 480,
      "active_tags": 2
    },
    {
      "node_id_hash": 860116326,
      "stale": false,
      "age_ms": 110,
      "seq": 120,
      "beacons_received": 120,
      "seq_gaps": 0,
      "out_of_order": 0,
      "overall_verdict": "ok",
      "health_score_permille": 1000,
      "active_subsystem_mask": 65535,
      "verdict_packed": 0,
      "fps_x10": 600,
      "det_p50_us": 4200,
      "det_max_us": 5100,
      "loop_p50_us": 12800,
      "loop_p99_us": 13400,
      "loop_max_us": 13600,
      "temp_c_x10": 475,
      "sram_util_permille": 450,
      "active_tags": 2
    }
  ]
}
"#,
    )
    .expect("w fleet beacons");
    std::fs::write(
        files_dir.join("vision-compliance.json"),
        r#"{
  "overall": "pass",
  "vision_score_permille": 1000,
  "active_count": 6,
  "pass_count": 6,
  "warn_count": 0,
  "fail_count": 0,
  "active_check_mask": 63,
  "worst_check": "",
  "checks": [
    { "id": 0, "name": "pose",     "verdict": "pass", "detail": 200 },
    { "id": 1, "name": "coplanar", "verdict": "pass", "detail": 1000 },
    { "id": 2, "name": "latency",  "verdict": "pass", "detail": 1000 },
    { "id": 3, "name": "pacer",    "verdict": "pass", "detail": 1000 },
    { "id": 4, "name": "ae",       "verdict": "pass", "detail": 8500 },
    { "id": 5, "name": "sync",     "verdict": "pass", "detail": 1000 }
  ]
}
"#,
    )
    .expect("w vision compliance");
    std::fs::write(
        files_dir.join("vision-budget.json"),
        r#"{
  "verdict": "on_budget",
  "dominant_stage": "detect",
  "target_period_us": 20000,
  "window_samples": 120,
  "windows_completed": 1,
  "overrun_frames": 0,
  "overrun_rate_permille": 0,
  "last": {
    "detect_us": 6500,
    "pose_us": 2000,
    "overlay_us": 800,
    "encode_us": 2200,
    "comms_us": 500,
    "total_us": 12000,
    "headroom_us": 8000,
    "overrun_us": 0,
    "utilization_permille": 600,
    "headroom_signed_us": 8000,
    "overrun": false,
    "dominant_stage": "detect"
  },
  "window": { "frames": 120, "overrun_frames": 0, "overrun_rate_permille": 0, "max_overrun_us": 0 },
  "lifetime": { "frames": 120, "overrun_frames": 0, "overrun_rate_permille": 0, "max_overrun_us": 0 },
  "total_us": { "samples": 120, "avg": 11800, "p50": 11700, "p90": 12000, "p99": 12400, "max": 12800, "lifetime_max": 13100 },
  "headroom_us": { "samples": 120, "avg": 8200, "p50": 8300, "p90": 8500, "p99": 8700, "max": 9000, "lifetime_max": 9200 },
  "stages": {
    "detect":  { "samples": 120, "avg": 6400, "p50": 6350, "p90": 6550, "p99": 6700, "max": 6900, "lifetime_max": 7000 },
    "pose":    { "samples": 120, "avg": 2000, "p50": 1950, "p90": 2100, "p99": 2200, "max": 2300, "lifetime_max": 2400 },
    "overlay": { "samples": 120, "avg": 800,  "p50": 780,  "p90": 850,  "p99": 900,  "max": 950,  "lifetime_max": 1000 },
    "encode":  { "samples": 120, "avg": 2100, "p50": 2050, "p90": 2200, "p99": 2300, "max": 2400, "lifetime_max": 2500 },
    "comms":   { "samples": 120, "avg": 500,  "p50": 480,  "p90": 540,  "p99": 580,  "max": 620,  "lifetime_max": 650 }
  }
}
"#,
    )
    .expect("w vision budget");
    std::fs::write(
        files_dir.join("camera-integrity.json"),
        r#"{
  "verdict": "clean",
  "target_period_us": 20000,
  "window_samples": 120,
  "windows_completed": 2,
  "total_frames": 120,
  "sof_skip_count": 0,
  "frame_drop_count": 0,
  "crc_err_count": 0,
  "dma_underrun_count": 0,
  "stale_frame_count": 0,
  "drop_rate_permille": 0,
  "crc_err_rate_permille": 0,
  "clean_streak": 240,
  "max_clean_streak": 240,
  "last": {
    "period_us": 20100,
    "jitter_us": 100,
    "clean": true,
    "sof_skip": false,
    "frame_drop": false,
    "crc_err": false,
    "dma_underrun": false,
    "stale_frame": false
  },
  "window": {
    "total_frames": 120,
    "sof_skip_count": 0,
    "frame_drop_count": 0,
    "crc_err_count": 0,
    "dma_underrun_count": 0,
    "stale_frame_count": 0,
    "drop_rate_permille": 0,
    "crc_err_rate_permille": 0
  },
  "lifetime": {
    "total_frames": 240,
    "sof_skip_count": 0,
    "frame_drop_count": 0,
    "crc_err_count": 0,
    "dma_underrun_count": 0,
    "stale_frame_count": 0,
    "drop_rate_permille": 0,
    "crc_err_rate_permille": 0
  },
  "jitter_us": {
    "samples": 120,
    "avg": 110,
    "p50": 100,
    "p90": 180,
    "p99": 250,
    "max": 320,
    "lifetime_max": 400
  }
}
"#,
    )
    .expect("w camera integrity");
    std::fs::write(
        files_dir.join("relay-link.json"),
        r#"{
  "verdict": "healthy",
  "window_samples": 120,
  "windows_completed": 2,
  "now_ms": 5000,
  "stale_timeout_ms": 1000,
  "enabled_sinks": 2,
  "stale_sinks": 0,
  "total_frames": 120,
  "total_acked": 120,
  "total_crc_errors": 0,
  "total_drops": 0,
  "total_bytes_sent": 240000,
  "crc_err_rate_permille": 0,
  "drop_rate_permille": 0,
  "tx_throughput_kbps": 1200,
  "lifetime": {
    "total_frames": 240,
    "total_acked": 240,
    "total_crc_errors": 0,
    "total_drops": 0,
    "total_bytes_sent": 480000,
    "crc_err_rate_permille": 0,
    "drop_rate_permille": 0
  },
  "latency_us": {
    "samples": 120,
    "avg": 850,
    "p50": 800,
    "p90": 1400,
    "p99": 1800,
    "max": 2100,
    "lifetime_max": 2400
  },
  "sinks": [
    {
      "index": 0,
      "tag": "link_a",
      "frames_sent": 60,
      "frames_acked": 60,
      "crc_err_count": 0,
      "drop_count": 0,
      "bytes_sent": 120000,
      "crc_err_rate_permille": 0,
      "drop_rate_permille": 0,
      "last_seen_ms": 4950,
      "stale": false
    },
    {
      "index": 1,
      "tag": "link_b",
      "frames_sent": 60,
      "frames_acked": 60,
      "crc_err_count": 0,
      "drop_count": 0,
      "bytes_sent": 120000,
      "crc_err_rate_permille": 0,
      "drop_rate_permille": 0,
      "last_seen_ms": 4960,
      "stale": false
    }
  ]
}
"#,
    )
    .expect("w relay link");
    std::fs::write(
        files_dir.join("display-health.json"),
        r#"{
  "verdict": "smooth",
  "target_period_us": 16667,
  "fb_pixels": 384000,
  "window_samples": 120,
  "windows_completed": 2,
  "frames_committed": 120,
  "underrun_count": 0,
  "vsync_timeout_count": 0,
  "skipped_commits": 0,
  "refresh_fps_x10": 600,
  "dirty_area_permille": 350,
  "last": {
    "vsync_wait_us": 900,
    "redraw_us": 4200,
    "dirty_area_permille": 350,
    "committed": true,
    "underrun": false,
    "vsync_timeout": false,
    "skipped": false
  },
  "window": {
    "events": 120,
    "frames_committed": 120,
    "underrun_count": 0,
    "vsync_timeout_count": 0,
    "skipped_commits": 0,
    "dirty_area_permille": 350
  },
  "lifetime": {
    "events": 240,
    "frames_committed": 240,
    "underrun_count": 0,
    "vsync_timeout_count": 0,
    "skipped_commits": 0,
    "dirty_area_permille": 350
  },
  "vsync_wait_us": {
    "samples": 120,
    "avg": 950,
    "p50": 900,
    "p90": 1400,
    "p99": 1800,
    "max": 2100,
    "lifetime_max": 2400
  },
  "redraw_us": {
    "samples": 120,
    "avg": 4500,
    "p50": 4200,
    "p90": 5800,
    "p99": 6800,
    "max": 7500,
    "lifetime_max": 8200
  }
}
"#,
    )
    .expect("w display health");
    std::fs::write(
        files_dir.join("media-receipt.json"),
        r#"{
  "overall": "nominal",
  "worst_stage": "none",
  "active_stage_mask": 15,
  "nominal_count": 4,
  "degraded_count": 0,
  "critical_count": 0,
  "media_score_permille": 1000,
  "worst_total_max_us": 12800,
  "total_crc_errors": 0,
  "total_underruns": 0,
  "stages": {
    "vision": { "present": true, "verdict": "nominal", "detail": 12800 },
    "camera": { "present": true, "verdict": "nominal", "detail": 0 },
    "relay": { "present": true, "verdict": "nominal", "detail": 0 },
    "display": { "present": true, "verdict": "nominal", "detail": 7500 }
  }
}
"#,
    )
    .expect("w media receipt");
    std::fs::write(
        files_dir.join("node-executive.json"),
        r#"{
  "overall": "ready",
  "worst_domain": "none",
  "worst_sub": "none",
  "active_domain_mask": 15,
  "ready_count": 4,
  "degraded_count": 0,
  "blocked_count": 0,
  "executive_score_permille": 1000,
  "worst_latency_us": 9500,
  "total_fault_events": 0,
  "domains": {
    "vision": { "present": true, "verdict": "ready", "score_permille": 1000, "worst_sub": "none" },
    "media": { "present": true, "verdict": "ready", "score_permille": 1000, "worst_sub": "none" },
    "runtime": { "present": true, "verdict": "ready", "score_permille": 1000, "worst_sub": "none" },
    "platform": { "present": true, "verdict": "ready", "score_permille": 1000, "worst_sub": "none" }
  }
}
"#,
    )
    .expect("w node executive");
    std::fs::write(
        files_dir.join("fleet-executive.json"),
        r#"{
  "verdict": "ready",
  "worst_node_id": "none",
  "now_ms": 1200,
  "stale_timeout_ms": 5000,
  "active_nodes": 2,
  "ready_nodes": 2,
  "degraded_nodes": 0,
  "blocked_nodes": 0,
  "stale_nodes": 0,
  "fleet_score_permille": 1000,
  "worst_latency_us": 5000,
  "total_fault_events": 0,
  "ingested_beacons": 4,
  "rejected_out_of_order": 0,
  "rejected_bad_beacons": 0,
  "rejected_table_full": 0,
  "latency_us": {
    "samples": 4,
    "avg": 4500,
    "p50": 4500,
    "p90": 5000,
    "p99": 5000,
    "max": 5000,
    "lifetime_max": 5000
  },
  "nodes": [
    {
      "node_id": "node_a",
      "overall": "ready",
      "worst_domain": "none",
      "worst_sub": "none",
      "stale": false,
      "seq": 2,
      "uptime_ms": 10100,
      "score_permille": 1000,
      "active_domain_mask": 15,
      "worst_latency_us": 4000,
      "total_fault_events": 0,
      "rx_count": 2
    },
    {
      "node_id": "node_b",
      "overall": "ready",
      "worst_domain": "none",
      "worst_sub": "none",
      "stale": false,
      "seq": 2,
      "uptime_ms": 10200,
      "score_permille": 1000,
      "active_domain_mask": 15,
      "worst_latency_us": 5000,
      "total_fault_events": 0,
      "rx_count": 2
    }
  ]
}
"#,
    )
    .expect("w fleet executive");
    std::fs::write(
        files_dir.join("ops-health.json"),
        r#"{
  "overall": "ready",
  "worst_monitor": "none",
  "active_monitor_mask": 15,
  "ready_count": 4,
  "degraded_count": 0,
  "critical_count": 0,
  "ops_score_permille": 1000,
  "max_throttle_level": 0,
  "total_brownouts": 0,
  "total_net_conflicts": 0,
  "monitors": [
    { "name": "calib", "present": true, "verdict": "ready", "detail": 4 },
    { "name": "timesync", "present": true, "verdict": "ready", "detail": 18 },
    { "name": "netstack", "present": true, "verdict": "ready", "detail": 42 },
    { "name": "pwrtherm", "present": true, "verdict": "ready", "detail": 2150 }
  ]
}
"#,
    )
    .expect("w ops health");
    std::fs::write(
        files_dir.join("reliability-health.json"),
        r#"{
  "overall": "healthy",
  "worst_monitor": "none",
  "active_monitor_mask": 7,
  "healthy_count": 3,
  "degraded_count": 0,
  "faulted_count": 0,
  "reliability_score_permille": 1000,
  "max_wear_permille": 120,
  "total_rollbacks": 0,
  "total_unexpected_resets": 0,
  "monitors": [
    { "name": "storage", "present": true, "verdict": "healthy", "detail": 120 },
    { "name": "ota", "present": true, "verdict": "healthy", "detail": 0 },
    { "name": "watchdog", "present": true, "verdict": "healthy", "detail": 45 }
  ]
}
"#,
    )
    .expect("w reliability health");
    std::fs::write(
        files_dir.join("peripherals-health.json"),
        r#"{
  "overall": "nominal",
  "worst_monitor": "none",
  "active_monitor_mask": 7,
  "nominal_count": 3,
  "degraded_count": 0,
  "faulted_count": 0,
  "peripherals_score_permille": 1000,
  "motion_blur_risk_permille": 35,
  "total_i2c_errors": 0,
  "worst_touch_p99_us": 4200,
  "monitors": [
    { "name": "imu", "present": true, "verdict": "nominal", "detail": 35 },
    { "name": "touch", "present": true, "verdict": "nominal", "detail": 4200 },
    { "name": "i2c", "present": true, "verdict": "nominal", "detail": 0 }
  ]
}
"#,
    )
    .expect("w peripherals health");
    std::fs::write(
        files_dir.join("full-node-health.json"),
        r#"{
  "overall": "nominal",
  "worst_domain": "none",
  "active_domain_mask": 127,
  "nominal_count": 7,
  "degraded_count": 0,
  "faulted_count": 0,
  "full_score_permille": 1000,
  "total_faults": 0,
  "domains": [
    { "name": "vision", "present": true, "verdict": "nominal", "score_permille": 1000 },
    { "name": "media", "present": true, "verdict": "nominal", "score_permille": 1000 },
    { "name": "runtime", "present": true, "verdict": "nominal", "score_permille": 1000 },
    { "name": "platform", "present": true, "verdict": "nominal", "score_permille": 980 },
    { "name": "ops", "present": true, "verdict": "nominal", "score_permille": 1000 },
    { "name": "reliability", "present": true, "verdict": "nominal", "score_permille": 990 },
    { "name": "peripherals", "present": true, "verdict": "nominal", "score_permille": 1000 }
  ]
}
"#,
    )
    .expect("w full node health");
    std::fs::write(
        files_dir.join("full-fleet-health.json"),
        r#"{
  "overall": "nominal",
  "worst_node_id": "none",
  "worst_domain": "none",
  "now_ms": 12000,
  "total_nodes": 3,
  "nominal_nodes": 3,
  "degraded_nodes": 0,
  "faulted_nodes": 0,
  "stale_nodes": 0,
  "fleet_full_score_permille": 1000,
  "total_fleet_faults": 0,
  "union_active_domain_mask": 127,
  "domain_capacity": 7
}
"#,
    )
    .expect("w full fleet health");
    std::fs::write(
        files_dir.join("vision-pacing.json"),
        r#"{
  "endpoint": "/v1/vision/pacing-receipt",
  "overall": "locked",
  "active_mask": 3,
  "current_vts": 1120,
  "current_period_us": 33333,
  "recommended_action": "hold",
  "recommended_vts": 1120,
  "dominant_stage_tag": "detect",
  "worst_spike_stage_tag": "",
  "loop_p99_us": 22500,
  "loop_max_us": 24800,
  "det_p99_us": 6200,
  "det_max_us": 6800,
  "headroom_us": 10833,
  "spike_frame_count": 0
}
"#,
    )
    .expect("w vision pacing");
    std::fs::write(
        files_dir.join("compute-efficiency.json"),
        r#"{
  "endpoint": "/v1/runtime/compute-efficiency",
  "overall": "optimal",
  "active_mask": 3,
  "compute_efficiency_score_permille": 1000,
  "actual_bus_mode": "quad",
  "actual_flash_mhz": 80,
  "xip_stall_p99_us": 180,
  "xip_stall_max_us": 240,
  "core0_util_p99_permille": 540,
  "core1_util_p99_permille": 500,
  "imbalance_max_permille": 85,
  "barrier_wait_p99_us": 220,
  "primary_bottleneck_tag": "none"
}
"#,
    )
    .expect("w compute efficiency");
    std::fs::write(
        files_dir.join("display-subsystem.json"),
        r#"{
  "endpoint": "/v1/display/health-receipt",
  "overall": "clean",
  "active_monitor_mask": 7,
  "clean_count": 3,
  "degraded_count": 0,
  "faulted_count": 0,
  "display_score_permille": 1000,
  "worst_monitor_tag": "none",
  "total_underruns": 0,
  "total_tear_events": 0,
  "worst_commit_or_wait_p99_us": 2400,
  "spi_overlap_permille": 920
}
"#,
    )
    .expect("w display subsystem");
    std::fs::write(
        files_dir.join("arch-audit.json"),
        r#"{
  "endpoint": "/v1/platform/arch-audit",
  "overall": "optimal",
  "active_monitor_mask": 7,
  "optimal_count": 3,
  "bottlenecked_count": 0,
  "faulted_count": 0,
  "arch_score_permille": 1000,
  "worst_monitor_tag": "none",
  "actual_bus_mode": "quad",
  "actual_flash_mhz": 80,
  "hot_iram_text_bytes": 16384,
  "total_ext_spills": 0,
  "max_abs_heap_delta_bytes": 0,
  "imbalance_max_permille": 85,
  "xip_stall_p99_us": 180
}
"#,
    )
    .expect("w arch audit");
    std::fs::write(web_dir.join("index.html"), "<!doctype html><html></html>").expect("w html");
    std::fs::write(web_dir.join("index.html.gz"), gz(b"index-gz")).expect("w html.gz");
    std::fs::write(web_dir.join("index.html.br"), b"skip-br").expect("w html.br");
    std::fs::write(
        web_dir.join("_app/immutable/entry/app.js"),
        "export const ready = true;\n",
    )
    .expect("w js");
    std::fs::write(
        web_dir.join("_app/immutable/entry/app.js.gz"),
        gz(&vec![b'J'; 8192]),
    )
    .expect("w js.gz");
    std::fs::write(web_dir.join("_app/immutable/entry/app.js.br"), b"skip-br").expect("w js.br");

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    let part_spec = r#"[{"name":"nvs","type":"data","subtype":"nvs","offset":"0x9000","size":"24K"},{"name":"otadata","type":"data","subtype":"ota","size":"8K"},{"name":"ota_0","type":"app","subtype":"ota_0","size":"1536K"},{"name":"ota_1","type":"app","subtype":"ota_1","size":"1536K"},{"name":"web_ui","type":"data","subtype":"0x40","size":"768K","flags":["readonly"]}]"#;
    std::fs::write(
        root.join("product.toml"),
        format!(
            r#"version = 1
name = "mcu-factory-ota-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "firmware-mcu-factory-ota"

[images.settings]
product_name = "mcu-factory-ota-proof"
image_name = "device"
profile = "flash-4m-core"
chip = "rv32-mcu"
target_triple = "riscv32imac-unknown-none-elf"
partition_spec = '''{part_spec}'''
"#
        ),
    )
    .expect("w product");

    let repo_recipes = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../recipes")
        .canonicalize()
        .expect("canonical repo recipes");

    let run_build = |store_dir: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &repo_recipes.display().to_string(),
            ])
            .output()
            .expect("run gaia build");
        assert!(
            out.status.success(),
            "firmware-mcu-factory-ota recipe failed under PATH=\"\":\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let out_a = run_build(&root.join("store-a"));
    let out_b = run_build(&root.join("store-b"));

    let repro_keys = [
        "mcu.flash_image",
        "mcu.flash_manifest",
        "mcu.flash_summary",
        "mcu.flash_verify",
        "mcu.partitions_bin",
        "mcu.partitions_json",
        "mcu.partitions_md",
        "mcu.partition_verify",
        "mcu.web_manifest",
        "mcu.web_index_rs",
        "mcu.web_verify",
        "mcu.ota_bundle_manifest",
        "mcu.ota_bundle_summary",
        "mcu.mcu_pack_verify",
        "mcu.mcu_budget_diff",
        "mcu.mcu_budget_diff_summary",
        "mcu.mcu_budget_diff_verify",
        "mcu.mcu_latency_gate",
        "mcu.mcu_latency_gate_summary",
        "mcu.mcu_latency_verify",
        "mcu.calib_gate_report",
        "mcu.calib_gate_summary",
        "mcu.calib_dmca_bin",
        "mcu.calib_gate_verify",
        "mcu.boot_dmbh_bin",
        "mcu.boot_health_manifest",
        "mcu.boot_health_summary",
        "mcu.boot_health_verify",
        "mcu.nvs_bin",
        "mcu.nvs_manifest",
        "mcu.nvs_summary",
        "mcu.nvs_verify",
        "mcu.ota_patch_bin",
        "mcu.ota_patch_json",
        "mcu.ota_patch_md",
        "mcu.ota_diff_verify",
        "mcu.ota_apply_receipt",
        "mcu.ota_apply_summary",
        "mcu.ota_apply_verify",
        "mcu.mcu_fleet_manifest",
        "mcu.mcu_fleet_summary",
        "mcu.mcu_fleet_verify",
        "mcu.release_merkle_seal",
        "mcu.release_merkle_summary",
        "mcu.release_merkle_verify",
        "mcu.quad_stability_report",
        "mcu.quad_stability_summary",
        "mcu.quad_stability_verify",
        "mcu.link_health_report",
        "mcu.link_health_summary",
        "mcu.link_health_verify",
        "mcu.optics_gate_report",
        "mcu.optics_gate_summary",
        "mcu.optics_gate_verify",
        "mcu.clock_sync_report",
        "mcu.clock_sync_summary",
        "mcu.clock_sync_verify",
        "mcu.frame_budget_report",
        "mcu.frame_budget_summary",
        "mcu.frame_budget_verify",
        "mcu.ota_rollout_report",
        "mcu.ota_rollout_summary",
        "mcu.ota_rollout_verify",
        "mcu.watchdog_report",
        "mcu.watchdog_summary",
        "mcu.watchdog_verify",
        "mcu.thermal_power_report",
        "mcu.thermal_power_summary",
        "mcu.thermal_power_verify",
        "mcu.nvram_health_report",
        "mcu.nvram_health_summary",
        "mcu.nvram_health_verify",
        "mcu.alert_gate_report",
        "mcu.alert_gate_summary",
        "mcu.alert_gate_verify",
        "mcu.calib_session_report",
        "mcu.calib_session_summary",
        "mcu.calib_session_verify",
        "mcu.power_rails_report",
        "mcu.power_rails_summary",
        "mcu.power_rails_verify",
        "mcu.fleet_peers_report",
        "mcu.fleet_peers_summary",
        "mcu.fleet_peers_verify",
        "mcu.stage_profiler_report",
        "mcu.stage_profiler_summary",
        "mcu.stage_profiler_verify",
        "mcu.frame_pacer_report",
        "mcu.frame_pacer_summary",
        "mcu.frame_pacer_verify",
        "mcu.memory_headroom_report",
        "mcu.memory_headroom_summary",
        "mcu.memory_headroom_verify",
        "mcu.exposure_report",
        "mcu.exposure_summary",
        "mcu.exposure_verify",
        "mcu.max_latency_sla_report",
        "mcu.max_latency_sla_summary",
        "mcu.max_latency_sla_verify",
        "mcu.core_balance_report",
        "mcu.core_balance_summary",
        "mcu.core_balance_verify",
        "mcu.dma_contention_report",
        "mcu.dma_contention_summary",
        "mcu.dma_contention_verify",
        "mcu.health_rollup_report",
        "mcu.health_rollup_summary",
        "mcu.health_rollup_verify",
        "mcu.work_scheduler_report",
        "mcu.work_scheduler_summary",
        "mcu.work_scheduler_verify",
        "mcu.fleet_beacons_report",
        "mcu.fleet_beacons_summary",
        "mcu.fleet_beacons_verify",
        "mcu.vision_compliance_report",
        "mcu.vision_compliance_summary",
        "mcu.vision_compliance_verify",
        "mcu.vision_budget_report",
        "mcu.vision_budget_summary",
        "mcu.vision_budget_verify",
        "mcu.camera_integrity_report",
        "mcu.camera_integrity_summary",
        "mcu.camera_integrity_verify",
        "mcu.relay_link_report",
        "mcu.relay_link_summary",
        "mcu.relay_link_verify",
        "mcu.display_health_report",
        "mcu.display_health_summary",
        "mcu.display_health_verify",
        "mcu.media_receipt_report",
        "mcu.media_receipt_summary",
        "mcu.media_receipt_verify",
        "mcu.node_executive_report",
        "mcu.node_executive_summary",
        "mcu.node_executive_verify",
        "mcu.fleet_executive_report",
        "mcu.fleet_executive_summary",
        "mcu.fleet_executive_verify",
        "mcu.ops_health_report",
        "mcu.ops_health_summary",
        "mcu.ops_health_verify",
        "mcu.reliability_report",
        "mcu.reliability_summary",
        "mcu.reliability_verify",
        "mcu.peripherals_health_report",
        "mcu.peripherals_health_summary",
        "mcu.peripherals_health_verify",
        "mcu.full_node_health_report",
        "mcu.full_node_health_summary",
        "mcu.full_node_health_verify",
        "mcu.full_fleet_health_report",
        "mcu.full_fleet_health_summary",
        "mcu.full_fleet_health_verify",
        "mcu.vision_pacing_report",
        "mcu.vision_pacing_summary",
        "mcu.vision_pacing_verify",
        "mcu.compute_efficiency_report",
        "mcu.compute_efficiency_summary",
        "mcu.compute_efficiency_verify",
        "mcu.display_subsystem_report",
        "mcu.display_subsystem_summary",
        "mcu.display_subsystem_verify",
        "mcu.arch_audit_report",
        "mcu.arch_audit_summary",
        "mcu.arch_audit_verify",
        "mcu.release_verify",
        "mcu.policy_report",
        "mcu.policy_summary",
        "mcu.release_html",
    ];
    assert_eq!(repro_keys.len(), 169);
    for key in repro_keys {
        let a = std::fs::read(&out_a[key]).unwrap_or_else(|e| panic!("read a {key}: {e}"));
        let b = std::fs::read(&out_b[key]).unwrap_or_else(|e| panic!("read b {key}: {e}"));
        assert_eq!(a, b, "{key} must reproduce byte-for-byte under PATH=\"\"");
    }

    let pol: FleetPolicyReport = serde_json::from_slice(
        &std::fs::read(&out_a["mcu.policy_report"]).expect("read policy_report"),
    )
    .expect("parse policy_report");
    assert!(pol.passed);
    assert_eq!(pol.passed_gates, 55);
    assert_eq!(pol.total_gates, 55);

    let seal_bytes =
        std::fs::read(&out_a["mcu.release_merkle_seal"]).expect("read release_merkle_seal");
    let seal_json: serde_json::Value =
        serde_json::from_slice(&seal_bytes).expect("parse release_merkle_seal");
    assert_eq!(seal_json["format"], "gaia.release-merkle-seal");
    assert_eq!(seal_json["version"], 1);
    assert_eq!(seal_json["pass"], true);
    assert_eq!(seal_json["verified"], true);
    assert_eq!(seal_json["leaf_count"], 7);
    assert_eq!(seal_json["tree_depth"], 3);
    let seal_root = seal_json["merkle_root_sha256"]
        .as_str()
        .expect("merkle_root_sha256");
    assert_eq!(seal_root.len(), 64);
    gaia_report::reject_forbidden_min_keys(&seal_json, "")
        .expect("seal must contain zero min keys");

    let mfm: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&out_a["mcu.mcu_fleet_manifest"]).expect("read mcu_fleet_manifest"),
    )
    .expect("parse mcu_fleet_manifest");
    assert_eq!(mfm["format"], "gaia.mcu-fleet-manifest");
    assert_eq!(mfm["version"], 1);
    assert_eq!(mfm["all_pass"], true);
    assert_eq!(mfm["target_count"], 1);
    assert_eq!(mfm["architecture_count"], 1);
    assert_eq!(
        mfm["targets"][0]["target_triple"],
        "riscv32imac-unknown-none-elf"
    );
    assert_eq!(mfm["targets"][0]["role"], "flash-4m-core");
    assert_eq!(mfm["fleet_worst_max_us"], 24800);
    assert_eq!(mfm["fleet_floor_fps_x10"], 403);
    gaia_report::reject_forbidden_min_keys(&mfm, "")
        .expect("fleet manifest must contain zero min keys");

    let dmca = std::fs::read(&out_a["mcu.calib_dmca_bin"]).expect("read calib_dmca_bin");
    assert_eq!(dmca.len(), 128);
    assert_eq!(&dmca[0..4], b"DMCA");
    assert_eq!(u16::from_le_bytes([dmca[4], dmca[5]]), 1);

    let dmbh = std::fs::read(&out_a["mcu.boot_dmbh_bin"]).expect("read boot_dmbh_bin");
    assert_eq!(dmbh.len(), 64);
    assert_eq!(&dmbh[0..4], b"DMBH");
    assert_eq!(u16::from_le_bytes([dmbh[4], dmbh[5]]), 1);
    let decoded_dmbh = gaia_firmware_elf::decode_dmbh_v1(&dmbh).expect("decode boot.dmbh.bin");
    assert_eq!(decoded_dmbh.active_slot, gaia_firmware_elf::BootSlot::A);
    assert_eq!(
        decoded_dmbh.state,
        gaia_firmware_elf::BootSlotState::Confirmed
    );
    assert_eq!(decoded_dmbh.max_boot_attempts, 3);
    assert_eq!(decoded_dmbh.stable_frames_required, 150);
    assert_eq!(
        decoded_dmbh.confirmed_image_crc32c,
        gaia_firmware_elf::crc32c(&target_app)
    );

    // Prove the 24 KiB ESP-IDF NVS v2 partition is stitched byte-for-byte at 0x9000
    // inside flash-image.bin and both its embedded 128 B DMCA and 64 B DMBH blobs extract cleanly!
    let nvs_bin = std::fs::read(&out_a["mcu.nvs_bin"]).expect("read nvs_bin");
    assert_eq!(nvs_bin.len(), 24576);
    let flash_img = std::fs::read(&out_a["mcu.flash_image"]).expect("read flash_image");
    assert_eq!(&flash_img[0x9000..0x9000 + 24576], nvs_bin.as_slice());
    let decoded_nvs =
        gaia_firmware_elf::parse_and_verify_nvs_v2(&flash_img[0x9000..0x9000 + 24576])
            .expect("parse embedded nvs");
    assert_eq!(
        decoded_nvs
            .entries
            .get(&("factory".into(), "calib_dmca".into())),
        Some(&gaia_firmware_elf::NvsValue::Blob(dmca))
    );
    assert_eq!(
        decoded_nvs
            .entries
            .get(&("factory".into(), "boot_dmbh".into())),
        Some(&gaia_firmware_elf::NvsValue::Blob(dmbh))
    );

    let oav: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&out_a["mcu.ota_apply_receipt"]).expect("read ota_apply_receipt"),
    )
    .expect("parse ota_apply_receipt");
    assert_eq!(oav["format"], "gaia.ota-apply-verify");
    assert_eq!(oav["pass"], true);
    assert_eq!(oav["byte_exact"], true);
    assert_eq!(oav["manifest_cross_checked"], true);
    assert_eq!(oav["copied_sectors"], 12);
    assert_eq!(oav["erased_sectors"], 2);
    assert_eq!(oav["written_sectors"], 2);
    assert_eq!(oav["reconstructed_sha256"], oav["expected_sha256"]);

    let html = std::fs::read_to_string(&out_a["mcu.release_html"]).expect("read release_html");
    assert!(html.contains("<!DOCTYPE html>"));
    assert!(html.contains("POLICY PASS (55/55)"), "{html}");
    assert!(html.contains("MCU-DIFF: PASS (flash +2048 B, SRAM +512 B, +0 bad sym)"));
    assert!(html.contains("LATENCY: PASS (MAX 24800 us, FLOOR 40.3 FPS)"));
    assert!(html.contains("OTA-APPLY: PASS (BYTE-EXACT, 12C/2E/2W)"));
    assert!(html.contains("CALIB: PASS (cam#0 640x480, 180 mpx, 128 B DMCA)"));
    assert!(html.contains("NVS: PASS (6 pages, 6 entries, 24576 (24.0 KiB))"));
    assert!(html.contains("FLEET: PASS (1 targets, 1 arch, MAX 24800 us, FLOOR 40.3 FPS)"));
    assert!(
        html.contains(&format!("SEAL: PASS (root {}, 7 leaves)", &seal_root[..12])),
        "{html}"
    );
    assert!(html.contains("QUAD: PASS (jitter 1.42px, skew 4.90%, 0 flips)"));
    assert!(html.contains("BOOT: PASS (slot A, 64 B DMBH)"));
    assert!(html.contains("LINK: PASS (usb_ncm, RTT 9.7ms, 0 CRC)"));
    assert!(html.contains("OPTICS: PASS (sharp 14.20, clip 1.2%, AWB 5400K)"));
    assert!(html.contains("CLOCK: PASS (locked, p99 120us, skew 180us, 0 miss)"));
    assert!(html.contains("BUDGET: PASS (total 24800us, det 6400us, 0 ovr, cam healthy)"));
    assert!(html.contains("ROLLOUT: PASS (2/2 confirmed, 0 rb, boot #1, 45000ms)"));
    assert!(html.contains("WATCHDOG: PASS (4 tasks, util 65.0%, 0 starve, soak 90000ms)"));
    assert!(html.contains("THERMAL: PASS (warm, 64.5C, 3100mW, thr 2.5%, 0 crit)"));
    assert!(html.contains("NVRAM: PASS (17/64 valid, 0 corrupt, 0 wdt, 0 therm, 0 rb)"));
    assert!(html.contains("ALERTS: PASS (warning, 0x00000900, 0F/0C/1W)"));
    assert!(html.contains("CALIB-SES: PASS (32/48 cells, 30 shots, RMS 0.210px, MAX 0.540px)"));
    assert!(html.contains("RAILS: PASS (4120mW, PoE 31.8%, 0 faulted, 0 bo)"));
    assert!(html.contains("PEERS: PASS (3 online, 0 deg, coord 1/1, RTT p99 3.4ms, 59.5C)"));
    assert!(html.contains("STAGES: PASS (p99 18.5ms, max 21.2ms, dom det 61.3%, 0 spikes)"));
    assert!(html.contains("PACER: PASS (locked, 100.0% on-time, max 33.8ms, 0 sev, 0 to, 0 ur)"));
    assert!(
        html.contains(
            "MEM: PASS (nominal, SRAM 54.0%, PSRAM 28.0%, stack 50.0%, frag 25.0%, 0 OOM)"
        )
    );
    assert!(
        html.contains("AE: PASS (nominal, p99 9.50 ms, max 10.00 ms, 0 budget, 0 clip, 0 faults)"),
        "{html}"
    );
    assert!(
        html.contains("SLA: PASS (compliant, 100.0% comp, 0 breach, streak 0, action none)"),
        "{html}"
    );
    assert!(
        html.contains("SMP: PASS (balanced, eff 96.0%, imb p99 8.8%, 0 starve, 0 sat)"),
        "{html}"
    );
    assert!(
        html.contains(
            "DMA: PASS (clear, util p99 32.0%, stall p99 260 us, max 300 us, 0 ur, 0 to)"
        ),
        "{html}"
    );
    assert!(
        html.contains("ROLLUP: PASS (ok, score 100.0%, 16/16 0xffff, 0W/0D/0C)"),
        "{html}"
    );
    assert!(
        html.contains("SCHED: PASS (balanced, 0 ovr, def p99 1f/max 2f, ewma 2200 us, 6 col)"),
        "{html}"
    );
    assert!(
        html.contains(
            "BEACONS: PASS (ok, 3 online/0 stale, score 100.0%, loop 16800 us, det 6200 us, 0 crit)"
        ),
        "{html}"
    );
    assert!(
        html.contains("VISION: PASS (pass, score 100.0%, 6/6 0x3f, 6P/0W/0F)"),
        "{html}"
    );
    assert!(
        html.contains(
            "BUDGET: PASS (on_budget, util 62.0%, p99 12400 us, max 12800 us, dom detect, ovr 0.0%)"
        ),
        "{html}"
    );
    assert!(
        html.contains("CAM-INT: PASS (clean, drop 0.0%, crc 0.0%, sof 0, dma 0, jP99 250 us)"),
        "{html}"
    );
    assert!(
        html.contains(
            "RELAY: PASS (healthy, 2s/0 stale, crc 0.0%, drop 0.0%, txP99 1800 us, 1200 kbps)"
        ),
        "{html}"
    );
    assert!(
        html.contains("DISP: PASS (smooth, 60.0 FPS, 0 ur, 0 to, vsP99 1800 us, rdP99 6800 us)"),
        "{html}"
    );
    assert!(
        html.contains(
            "MEDIA: PASS (nominal, score 100.0%, 4/4 0x0f, 4N/0D/0C, max 12800 us, 0 crc, 0 ur)"
        ),
        "{html}"
    );
    assert!(
        html.contains(
            "EXEC: PASS (ready, score 100.0%, 4/4 0x0f, 4R/0D/0B, lat 9500 us, 0 faults)"
        ),
        "{html}"
    );
    assert!(
        html.contains(
            "FLEET-EX: PASS (ready, score 100.0%, 2/2R 0D/0B/0S, lat 5000 us, life 5000 us)"
        ),
        "{html}"
    );
    assert!(
        html.contains("OPS: PASS (ready, score 100.0%, 4/4, 4R/0D/0C, thr 0, brn 0, conf 0)"),
        "{html}"
    );
    assert!(
        html.contains("REL: PASS (healthy, score 100.0%, 3/3, 3H/0D/0F, wear 12.0%, rb 0, rst 0)"),
        "{html}"
    );
    assert!(
        html.contains(
            "PERIPH: PASS (nominal, score 100.0%, 3/3, 3N/0D/0F, blur 3.5%, i2c 0, touch 4200 us)"
        ),
        "{html}"
    );
    assert!(
        html.contains(
            "FULL-NODE: PASS (nominal, score 100.0%, dom 98.0%, 7/7, 7N/0D/0F, 0 faults)"
        ),
        "{html}"
    );
    assert!(
        html.contains("FULL-FLEET: PASS (nominal, score 100.0%, 3N/0D/0F/0S, 7/7 dom, 0 faults)"),
        "{html}"
    );
    assert!(
        html.contains(
            "V-PACE: PASS (locked, hdrm 10833 us, loop 24800 us, det 6800 us, 0 spk, hold)"
        ),
        "{html}"
    );
    assert!(
        html.contains(
            "COMPUTE-EFF: PASS (optimal, score 100.0%, quad@80MHz, stall 240 us, core 54.0%, imb 8.5%, bar 220 us, none)"
        ),
        "{html}"
    );
    assert!(
        html.contains(
            "DISP-SUB: PASS (clean, score 100.0%, 3/3, 0 ur, 0 tear, p99 2400 us, spi 92.0%)"
        ),
        "{html}"
    );
    assert!(
        html.contains(
            "ARCH-AUDIT: PASS (optimal, score 100.0%, 3/3, quad@80MHz, iram 16384 B, 0 sp, 0 hd, imb 8.5%, xip 180 us)"
        ),
        "{html}"
    );
    assert!(
        html.contains("MCU 3-Monitor Architectural Audit Gate"),
        "{html}"
    );
    assert!(
        html.contains("MCU 3-Monitor Display Subsystem Health Gate"),
        "{html}"
    );
    assert!(
        html.contains("MCU Compute Efficiency Receipt Gate"),
        "{html}"
    );
    assert!(html.contains("MCU Vision Pacing Receipt Gate"), "{html}");
    assert!(
        html.contains("MCU 7-Domain Full-Fleet Health Gate"),
        "{html}"
    );
    assert!(
        html.contains("MCU 7-Domain Full-Node Health Gate"),
        "{html}"
    );
    assert!(
        html.contains("MCU 3-Monitor Peripherals Health Gate"),
        "{html}"
    );
    assert!(
        html.contains("MCU 3-Monitor Persistence &amp; Reliability Gate"),
        "{html}"
    );
    assert!(
        html.contains("MCU 4-Monitor Operations Health Gate"),
        "{html}"
    );
    assert!(
        html.contains("MCU Multi-Node Fleet Executive Rollup Gate"),
        "{html}"
    );
    assert!(
        html.contains("MCU 4-Domain Node Executive Receipt Gate"),
        "{html}"
    );
    assert!(
        html.contains("MCU 4-Stage Media Pipeline Receipt Gate"),
        "{html}"
    );
    assert!(
        html.contains("MCU Display Pipeline Commit &amp; VSYNC Health Gate"),
        "{html}"
    );
    assert!(
        html.contains("MCU Multi-Sink Relay Link Health Gate"),
        "{html}"
    );
    assert!(html.contains("MCU Camera Frame Integrity Gate"), "{html}");
    assert!(html.contains("MCU Vision Pipeline Budget Gate"), "{html}");
    assert!(html.contains("MCU Vision Compliance Gate"));
    assert!(html.contains("MCU Fleet Health Beacons Gate"));
    assert!(html.contains("MCU Anti-Collision Work Scheduler Gate"));
    assert!(html.contains("MCU 16-Subsystem Health Rollup Gate"));
    assert!(html.contains("MCU DMA Bus Contention &amp; Underrun Gate"));
    assert!(html.contains("MCU Dual-Core Load Balance &amp; Parallel Efficiency Gate"));
    assert!(html.contains("MCU Hard Worst-Case MAX Latency SLA Guard Gate"));
    assert!(html.contains("MCU AE/AWB Exposure Telemetry Gate"));
    assert!(html.contains("MCU SRAM/PSRAM &amp; Stack Memory Headroom Gate"));
    assert!(html.contains("Camera/Display Frame Pacer Discipline &amp; VSYNC Slip Gate"));
    assert!(html.contains("Multi-Stage Pipeline Latency Profiler &amp; Spike Attribution Gate"));
    assert!(html.contains("Multi-MCU Fleet Peer Health, Coordinator &amp; RTT Gate"));
    assert!(html.contains("Multi-Rail Power, Brownout &amp; PoE Budget Readiness Gate"));
    assert!(html.contains("Factory Camera Calibration Coverage &amp; Reprojection Readiness Gate"));
    assert!(html.contains("Active Diagnostic Alert Readiness Gate"));
    assert!(html.contains("Retention-RAM / NVRAM Crash &amp; Event Ring Readiness Gate"));
    assert!(html.contains("SoC Thermal &amp; Power-Envelope Readiness Gate"));
    assert!(html.contains("Multi-Task Cooperative Watchdog &amp; Soak Readiness Gate"));
    assert!(html.contains("Canary-to-Fleet A/B OTA Rollout Readiness Gate"));
    assert!(html.contains("VSYNC Frame-Budget &amp; Fault-Free Camera Readiness Gate"));
    assert!(html.contains("Multi-MCU Fleet Clock-Discipline &amp; Synchronized Trigger Gate"));
    assert!(html.contains("Factory Optics &amp; AE/AWB Readiness Gate"));
    assert!(html.contains("Multi-Transport Link &amp; Browser-Smoke Readiness Gate"));
    assert!(html.contains("Factory A/B OTA Boot-Health Blob"));
    assert!(html.contains("Quad Corner-Stability &amp; 3D Pose-Flip Quality Gate"));
    assert!(html.contains("SHA-256 Merkle Release Bundle Seal"));
    assert!(html.contains(seal_root));
    assert!(html.contains("Multi-Architecture MCU Fleet Release Matrix"));
    assert!(html.contains("riscv32imac-unknown-none-elf"));
    assert!(html.contains("GSPD v1 Offline OTA Round-Trip Apply Verification"));
    assert!(html.contains("Factory Camera Calibration &amp; 128 B DMCA v1 Blob"));
    assert!(html.contains("ESP-IDF NVS v2 Factory Provisioning Partition"));
    assert!(html.contains("BYTE-EXACT: true"));
    assert!(html.contains("MANIFEST CROSS-CHECKED"));
    assert!(html.contains("Flash Partition Layout"));
    assert!(html.contains("A/B OTA (2 slots)"));
    assert!(html.contains("class=\"bar-lg\""));
    assert!(html.contains("MCU Flash / SRAM / PSRAM Budget Headroom"));
    assert!(html.contains("SYMBOLS: 0 offending"));
    assert!(html.contains("MCU Budget &amp; Symbol-Hygiene Regression Diff"));
    assert!(html.contains("+2048 (2.0 KiB)"));
    assert!(html.contains("+512 B"));
    assert!(html.contains("Hard Worst-Case MAX Frame-Time &amp; Latency Gate"));
    assert!(html.contains("device-30fps"));
    assert!(html.contains("FLOOR 40.3 FPS"));
    assert!(html.contains("SPIKE 1.53x"));
    assert!(html.contains("MAX Det (us)"));
    assert!(html.contains("Factory Flash Image Composition"));
    assert!(html.contains("4 KiB OTA Sector Delta Wire Savings"));
    assert!(html.contains("SAVED"));
    assert!(html.contains("Embedded Web UI Bundle"));
    assert!(html.contains("gzip"));
    assert!(html.contains("immutable"));
    // Strict offline, zero-script, zero-host-path, zero-min guarantees:
    assert!(!html.contains("<script"));
    assert!(!html.contains("http://"));
    assert!(!html.contains("https://"));
    assert!(!html.contains("min_us"));
    assert!(!html.contains("MIN (us)"));
    assert!(!html.contains("min (us)"));
    assert!(!html.contains(&root.display().to_string()));
    assert!(!html.contains(&repo_recipes.display().to_string()));
}

#[test]
fn mcu_budget_diff_reproduces_and_rejects_growth_or_new_bad_symbols_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let gz = |tag: &[u8]| -> Vec<u8> {
        let mut out = vec![0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03];
        out.extend_from_slice(tag);
        out
    };

    let make_elf = |text_sz: u32,
                    rodata_sz: u32,
                    data_sz: u32,
                    bss_sz: u32,
                    psram_sz: u32,
                    syms: &[(&str, u32)]|
     -> Vec<u8> {
        let mut secs: Vec<(&str, u32, u32, u32, u32)> = vec![
            (".text", 1, 0x6, 0x4200_0000, text_sz),
            (".rodata", 1, 0x2, 0x3c00_0000, rodata_sz),
            (".data", 1, 0x3, 0x3fc8_0000, data_sz),
            (".bss", 8, 0x3, 0x3fc8_4000, bss_sz),
        ];
        if psram_sz > 0 {
            secs.push((".psram.bss", 8, 0x3, 0x4800_0000, psram_sz));
        }
        let shstrtab_idx = (secs.len() + 1) as u16;
        let strtab_idx = (secs.len() + 2) as u16;
        let total_shnum = (secs.len() + 4) as u16;

        let mut shstrtab = vec![0u8];
        let mut sec_name_offs = Vec::with_capacity(secs.len());
        for s in &secs {
            sec_name_offs.push(shstrtab.len() as u32);
            shstrtab.extend_from_slice(s.0.as_bytes());
            shstrtab.push(0);
        }
        let shstrtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".shstrtab\0");
        let strtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".strtab\0");
        let symtab_name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".symtab\0");

        let mut strtab = vec![0u8];
        let mut symtab = vec![0u8; 16];
        for (name, sz) in syms {
            let name_off = strtab.len() as u32;
            strtab.extend_from_slice(name.as_bytes());
            strtab.push(0);
            let mut ent = [0u8; 16];
            ent[0..4].copy_from_slice(&name_off.to_le_bytes());
            ent[4..8].copy_from_slice(&0x4200_0000u32.to_le_bytes());
            ent[8..12].copy_from_slice(&sz.to_le_bytes());
            ent[12] = (1 << 4) | 2;
            ent[14..16].copy_from_slice(&1u16.to_le_bytes());
            symtab.extend_from_slice(&ent);
        }

        let mut out = vec![0u8; 52];
        let mut sec_file_offs = Vec::with_capacity(secs.len());
        for s in &secs {
            if s.1 == 8 {
                sec_file_offs.push(52u32);
            } else {
                let off = out.len() as u32;
                sec_file_offs.push(off);
                out.resize(out.len() + s.4 as usize, 0x13);
            }
        }
        let shstrtab_off = out.len() as u32;
        out.extend_from_slice(&shstrtab);
        let strtab_off = out.len() as u32;
        out.extend_from_slice(&strtab);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let symtab_off = out.len() as u32;
        out.extend_from_slice(&symtab);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let shoff = out.len() as u32;

        let push_shdr = |buf: &mut Vec<u8>,
                         name: u32,
                         kind: u32,
                         flags: u32,
                         addr: u32,
                         offset: u32,
                         size: u32,
                         link: u32,
                         entsize: u32| {
            buf.extend_from_slice(&name.to_le_bytes());
            buf.extend_from_slice(&kind.to_le_bytes());
            buf.extend_from_slice(&flags.to_le_bytes());
            buf.extend_from_slice(&addr.to_le_bytes());
            buf.extend_from_slice(&offset.to_le_bytes());
            buf.extend_from_slice(&size.to_le_bytes());
            buf.extend_from_slice(&link.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes());
            buf.extend_from_slice(&4u32.to_le_bytes());
            buf.extend_from_slice(&entsize.to_le_bytes());
        };
        push_shdr(&mut out, 0, 0, 0, 0, 0, 0, 0, 0);
        for (i, s) in secs.iter().enumerate() {
            push_shdr(
                &mut out,
                sec_name_offs[i],
                s.1,
                s.2,
                s.3,
                sec_file_offs[i],
                s.4,
                0,
                0,
            );
        }
        push_shdr(
            &mut out,
            shstrtab_name_off,
            3,
            0,
            0,
            shstrtab_off,
            shstrtab.len() as u32,
            0,
            0,
        );
        push_shdr(
            &mut out,
            strtab_name_off,
            3,
            0,
            0,
            strtab_off,
            strtab.len() as u32,
            0,
            0,
        );
        push_shdr(
            &mut out,
            symtab_name_off,
            2,
            0,
            0,
            symtab_off,
            symtab.len() as u32,
            u32::from(strtab_idx),
            16,
        );
        out[0..4].copy_from_slice(b"\x7fELF");
        out[4] = 1;
        out[5] = 1;
        out[6] = 1;
        out[16..18].copy_from_slice(&2u16.to_le_bytes());
        out[18..20].copy_from_slice(&243u16.to_le_bytes());
        out[20..24].copy_from_slice(&1u32.to_le_bytes());
        out[32..36].copy_from_slice(&shoff.to_le_bytes());
        out[40..42].copy_from_slice(&52u16.to_le_bytes());
        out[46..48].copy_from_slice(&40u16.to_le_bytes());
        out[48..50].copy_from_slice(&total_shnum.to_le_bytes());
        out[50..52].copy_from_slice(&shstrtab_idx.to_le_bytes());
        out
    };

    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(files_dir.join("web_base/_app/immutable/entry")).expect("mkdir base");
    std::fs::create_dir_all(files_dir.join("web_cand/_app/immutable/entry")).expect("mkdir cand");

    // Baseline: app_flash = 40960, sram = 8192, psram = 0, web = 4124 B
    std::fs::write(
        files_dir.join("base.elf"),
        make_elf(32768, 7168, 1024, 7168, 0, &[("main_loop", 256)]),
    )
    .expect("w base elf");
    // Candidate: app_flash = +1024 B, sram = +512 B, psram = 0, web = -512 B => total_flash = +512 B (within cap 4096 B!)
    std::fs::write(
        files_dir.join("cand.elf"),
        make_elf(33792, 7168, 1024, 7680, 0, &[("main_loop", 256)]),
    )
    .expect("w cand elf");

    for (sub, js_len) in [("web_base", 4096usize), ("web_cand", 3584usize)] {
        let d = files_dir.join(sub);
        std::fs::write(d.join("index.html"), "<!doctype html><html></html>").expect("w html");
        std::fs::write(d.join("index.html.gz"), gz(b"index-gz")).expect("w html.gz");
        std::fs::write(
            d.join("_app/immutable/entry/app.js"),
            "export const ok = 1;\n",
        )
        .expect("w js");
        std::fs::write(
            d.join("_app/immutable/entry/app.js.gz"),
            gz(&vec![b'W'; js_len]),
        )
        .expect("w js.gz");
    }

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("local-recipes/mcu-budget-diff-proof.toml"),
        r#"version = 1
name = "mcu-budget-diff-proof"
description = "Baseline vs candidate mcu-image-pack -> mcu-budget-diff -> check.mcu-budget-diff -> fleet-policy."

[stages]
pick_base = "gaia.tree.pick"
art_base = "gaia.tree.artifact"
pick_cand = "gaia.tree.pick"
art_cand = "gaia.tree.artifact"
web_base = "gaia.firmware.web-bundle"
web_cand = "gaia.firmware.web-bundle"
pack_base = "gaia.firmware.mcu-image-pack"
pack_cand = "gaia.firmware.mcu-image-pack"
diff = "gaia.report.mcu-budget-diff"
verify = "gaia.check.mcu-budget-diff"
policy = "gaia.check.fleet-policy"

[consts]
"pick_base.path" = "base.elf"
"art_base.kind" = "elf"
"pick_cand.path" = "cand.elf"
"art_cand.kind" = "elf"
"web_base.subdir" = "web_base"
"web_base.max_total_bytes" = 65536
"web_base.prefer_gzip" = true
"web_base.spa_fallback" = ""
"web_cand.subdir" = "web_cand"
"web_cand.max_total_bytes" = 65536
"web_cand.prefer_gzip" = true
"web_cand.spa_fallback" = ""
"pack_base.profile" = "flash-4m-core"
"pack_base.web_mode" = "paired"
"pack_base.total_flash_budget_bytes" = 262144
"pack_base.app_flash_budget_bytes" = 196608
"pack_base.web_flash_budget_bytes" = 65536
"pack_base.sram_budget_bytes" = 65536
"pack_base.psram_budget_bytes" = 0
"pack_base.symbol_profiles" = "no-soft-f64,no-u64-div"
"pack_base.fail_on_violation" = false
"pack_cand.profile" = "flash-4m-core"
"pack_cand.web_mode" = "paired"
"pack_cand.total_flash_budget_bytes" = 262144
"pack_cand.app_flash_budget_bytes" = 196608
"pack_cand.web_flash_budget_bytes" = 65536
"pack_cand.sram_budget_bytes" = 65536
"pack_cand.psram_budget_bytes" = 0
"pack_cand.symbol_profiles" = "no-soft-f64,no-u64-div"
"pack_cand.fail_on_violation" = false
"verify.max_flash_growth_bytes" = 4096
"verify.max_sram_growth_bytes" = 2048
"verify.max_psram_growth_bytes" = 0
"verify.forbid_new_bad_symbols" = true
"policy.product" = "mcu-budget-diff-proof"
"policy.required_formats" = "gaia.mcu-budget-diff-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_base.tree"
to = "art_base.tree"
[[connects]]
from = "pick_cand.tree"
to = "art_cand.tree"
[[connects]]
from = "art_base.artifact"
to = "pack_base.elf"
[[connects]]
from = "web_base.bundle"
to = "pack_base.web_bundle"
[[connects]]
from = "art_cand.artifact"
to = "pack_cand.elf"
[[connects]]
from = "web_cand.bundle"
to = "pack_cand.web_bundle"
[[connects]]
from = "pack_base.manifest"
to = "diff.baseline"
[[connects]]
from = "pack_cand.manifest"
to = "diff.candidate"
[[connects]]
from = "diff.report"
to = "verify.diff_report"
[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick_base.tree", "pick_cand.tree", "web_base.assets", "web_cand.assets"]

[outputs]
diff_report = "diff.report"
diff_summary = "diff.summary"
verify_report = "verify.report"
policy_report = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-budget-diff-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "diff"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "mcu-budget-diff-proof"
"#,
    )
    .expect("w product");

    let run_build = |store_dir: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .output()
            .expect("run gaia build");
        assert!(
            out.status.success(),
            "mcu-budget-diff build failed under PATH=\"\":\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let out_a = run_build(&root.join("store-a"));
    let out_b = run_build(&root.join("store-b"));
    for key in [
        "diff.diff_report",
        "diff.diff_summary",
        "diff.verify_report",
        "diff.policy_report",
    ] {
        let a = std::fs::read(&out_a[key]).unwrap_or_else(|e| panic!("read a {key}: {e}"));
        let b = std::fs::read(&out_b[key]).unwrap_or_else(|e| panic!("read b {key}: {e}"));
        assert_eq!(a, b, "{key} must reproduce byte-for-byte under PATH=\"\"");
    }

    let rep: McuBudgetDiffReport = serde_json::from_slice(
        &std::fs::read(&out_a["diff.diff_report"]).expect("read diff_report"),
    )
    .expect("parse diff_report");
    assert_eq!(rep.format, MCU_BUDGET_DIFF_FORMAT);
    assert_eq!(rep.flash_app.delta_bytes, 1024);
    assert_eq!(rep.flash_web.delta_bytes, -512);
    assert_eq!(rep.flash_total.delta_bytes, 512);
    assert_eq!(rep.sram.delta_bytes, 512);
    assert_eq!(rep.psram.delta_bytes, 0);
    assert!(rep.added_forbidden_symbols.is_empty());

    let ver: McuBudgetDiffVerifyReport = serde_json::from_slice(
        &std::fs::read(&out_a["diff.verify_report"]).expect("read verify_report"),
    )
    .expect("parse verify_report");
    assert_eq!(ver.format, MCU_BUDGET_DIFF_VERIFY_FORMAT);
    assert!(ver.verified);

    let pol: FleetPolicyReport = serde_json::from_slice(
        &std::fs::read(&out_a["diff.policy_report"]).expect("read policy_report"),
    )
    .expect("parse policy_report");
    assert!(pol.passed);
    assert_eq!(pol.passed_gates, 1);

    // Fail-closed 1: candidate Flash grows by +16 KiB (> 4096 B cap) -> gaia build MUST fail!
    std::fs::write(
        files_dir.join("cand.elf"),
        make_elf(49152, 7168, 1024, 7168, 0, &[("main_loop", 256)]),
    )
    .expect("w bloated cand elf");
    let bad_flash = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .current_dir(root)
        .env("GAIA_STORE", root.join("store-bad-flash"))
        .env("PATH", "")
        .args([
            "build",
            "product.toml",
            "--recipes",
            &root.join("local-recipes").display().to_string(),
        ])
        .output()
        .expect("run bad flash build");
    assert!(
        !bad_flash.status.success(),
        "Flash regression must fail closed"
    );
    let err_f = String::from_utf8_lossy(&bad_flash.stderr);
    assert!(
        err_f.contains("max_flash_growth_bytes"),
        "expected max_flash_growth_bytes error:\n{err_f}"
    );

    // Fail-closed 2: candidate introduces forbidden `__adddf3` symbol -> gaia build MUST fail!
    std::fs::write(
        files_dir.join("cand.elf"),
        make_elf(
            32768,
            7168,
            1024,
            7168,
            0,
            &[("main_loop", 256), ("__adddf3", 128)],
        ),
    )
    .expect("w bad sym cand elf");
    let bad_sym = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .current_dir(root)
        .env("GAIA_STORE", root.join("store-bad-sym"))
        .env("PATH", "")
        .args([
            "build",
            "product.toml",
            "--recipes",
            &root.join("local-recipes").display().to_string(),
        ])
        .output()
        .expect("run bad sym build");
    assert!(
        !bad_sym.status.success(),
        "new __adddf3 symbol must fail closed"
    );
    let err_s = String::from_utf8_lossy(&bad_sym.stderr);
    assert!(
        err_s.contains("__adddf3"),
        "expected __adddf3 in failure output:\n{err_s}"
    );
}

#[test]
fn mcu_latency_gate_enforces_max_ceilings_forbids_min_and_reproduces_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let files_dir = root.join("components/bench/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::write(
        files_dir.join("bench.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "boards": [
                {
                    "board": "mcu-rv32",
                    "resolution": "320x240",
                    "frame_count": 600,
                    "avg_us": 14100,
                    "p50_us": 13900,
                    "p90_us": 15200,
                    "p99_us": 16400,
                    "max_us": 18500,
                    "max_det_us": 5100
                },
                {
                    "board": "mcu-dual",
                    "resolution": "640x480",
                    "frame_count": 600,
                    "avg_us": 22300,
                    "p50_us": 22000,
                    "p90_us": 24500,
                    "p99_us": 26800,
                    "max_us": 30200,
                    "max_det_us": 8900
                }
            ]
        }))
        .expect("json"),
    )
    .expect("w bench");

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/bench/component.toml"),
        "version = 1\nname = \"bench\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("local-recipes/mcu-latency-proof.toml"),
        r#"version = 1
name = "mcu-latency-proof"
description = "Worst-case MAX frame-time latency gate -> check -> fleet-policy pipeline."

[stages]
pick_bench = "gaia.tree.pick"
art_bench = "gaia.tree.artifact"
gate = "gaia.report.mcu-latency-gate"
verify = "gaia.check.mcu-latency-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick_bench.path" = "bench.json"
"art_bench.kind" = "report"
"gate.product" = "mcu-latency-proof"
"gate.max_frame_us" = 33333
"gate.p99_frame_us" = 30000
"gate.max_det_us" = 10000
"gate.max_spike_ratio_x100" = 160
"gate.fail_on_violation" = true
"verify.max_frame_us" = 33333
"verify.p99_frame_us" = 30000
"verify.max_det_us" = 10000
"verify.max_spike_ratio_x100" = 160
"policy.product" = "mcu-latency-proof"
"policy.required_formats" = "gaia.mcu-latency-gate,gaia.mcu-latency-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_bench.tree"
to = "art_bench.tree"
[[connects]]
from = "art_bench.artifact"
to = "gate.metrics_report"
[[connects]]
from = "gate.report"
to = "verify.latency_report"
[[connects]]
from = "gate.report"
to = "policy.gates0"
[[connects]]
from = "verify.report"
to = "policy.gates1"

[inputs]
source = ["pick_bench.tree"]

[outputs]
gate_report = "gate.report"
gate_summary = "gate.summary"
verify_report = "verify.report"
policy_report = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-latency-proof"

[components]
bench = "components/bench/component.toml"

[[images]]
name = "lat"
board = "boards/mcu/board.toml"
components = ["bench"]
recipe = "mcu-latency-proof"
"#,
    )
    .expect("w product");

    let run_build = |store_dir: &Path| -> BTreeMap<String, PathBuf> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .output()
            .expect("run gaia build");
        assert!(
            out.status.success(),
            "mcu-latency-gate build failed under PATH=\"\":\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    let out_a = run_build(&root.join("store-a"));
    let out_b = run_build(&root.join("store-b"));
    for key in [
        "lat.gate_report",
        "lat.gate_summary",
        "lat.verify_report",
        "lat.policy_report",
    ] {
        let a = std::fs::read(&out_a[key]).unwrap_or_else(|e| panic!("read a {key}: {e}"));
        let b = std::fs::read(&out_b[key]).unwrap_or_else(|e| panic!("read b {key}: {e}"));
        assert_eq!(a, b, "{key} must reproduce byte-for-byte under PATH=\"\"");
    }

    let rep_text = std::fs::read_to_string(&out_a["lat.gate_report"]).expect("read gate_report");
    let md_text = std::fs::read_to_string(&out_a["lat.gate_summary"]).expect("read gate_summary");
    assert!(!rep_text.to_ascii_lowercase().contains("min_us"));
    assert!(!md_text.to_ascii_lowercase().contains("min (us)"));

    let rep: McuLatencyGateReport = serde_json::from_str(&rep_text).expect("parse rep");
    assert_eq!(rep.format, MCU_LATENCY_GATE_FORMAT);
    assert!(rep.passed);
    assert_eq!(rep.worst_max_us, 30200);
    assert_eq!(rep.worst_det_us, Some(8900));

    let ver: McuLatencyGateVerifyReport = serde_json::from_slice(
        &std::fs::read(&out_a["lat.verify_report"]).expect("read verify_report"),
    )
    .expect("parse verify");
    assert_eq!(ver.format, MCU_LATENCY_GATE_VERIFY_FORMAT);
    assert!(ver.verified);

    let pol: FleetPolicyReport = serde_json::from_slice(
        &std::fs::read(&out_a["lat.policy_report"]).expect("read policy_report"),
    )
    .expect("parse policy");
    assert!(pol.passed);
    assert_eq!(pol.passed_gates, 2);

    // Fail-closed 1: Worst-case MAX spikes above 33333 us (even while AVG & P99 are well under!).
    std::fs::write(
        files_dir.join("bench.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "boards": [
                {
                    "board": "mcu-rv32",
                    "avg_us": 14000,
                    "p50_us": 13900,
                    "p90_us": 15000,
                    "p99_us": 16500,
                    "max_us": 42000,
                    "max_det_us": 5000
                }
            ]
        }))
        .expect("json"),
    )
    .expect("w spike bench");
    let bad_spike = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .current_dir(root)
        .env("GAIA_STORE", root.join("store-bad-spike"))
        .env("PATH", "")
        .args([
            "build",
            "product.toml",
            "--recipes",
            &root.join("local-recipes").display().to_string(),
        ])
        .output()
        .expect("run spike build");
    assert!(!bad_spike.status.success(), "MAX spike must fail closed");
    let err_sp = String::from_utf8_lossy(&bad_spike.stderr);
    assert!(
        err_sp.contains("MAX frame time 42000 us exceeds max_frame_us ceiling 33333 us"),
        "expected MAX ceiling failure:\n{err_sp}"
    );

    // Fail-closed 2: Any `min_us` field in the input JSON fails closed immediately.
    std::fs::write(
        files_dir.join("bench.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "boards": [
                {
                    "board": "mcu-rv32",
                    "min_us": 9000,
                    "avg_us": 14000,
                    "p50_us": 13900,
                    "p90_us": 15000,
                    "p99_us": 16500,
                    "max_us": 18000,
                    "max_det_us": 5000
                }
            ]
        }))
        .expect("json"),
    )
    .expect("w min bench");
    let bad_min = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .current_dir(root)
        .env("GAIA_STORE", root.join("store-bad-min"))
        .env("PATH", "")
        .args([
            "build",
            "product.toml",
            "--recipes",
            &root.join("local-recipes").display().to_string(),
        ])
        .output()
        .expect("run min build");
    assert!(
        !bad_min.status.success(),
        "forbidden min_us must fail closed"
    );
    let err_m = String::from_utf8_lossy(&bad_min.stderr);
    assert!(
        err_m.contains("forbidden `min` latency metric key"),
        "expected forbidden min key error:\n{err_m}"
    );
}

#[test]
fn ota_apply_verify_fails_closed_on_tampered_patch_or_expected_under_empty_path() {
    use gaia_firmware_elf::{DEFAULT_OTA_SECTOR_SIZE, build_ota_sector_diff};

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let mut base = vec![0x44u8; 6 * 4096];
    for s in 0..6 {
        base[s * 4096] = s as u8;
    }
    let mut target = base.clone();
    target[4096..2 * 4096].fill(0xAA);
    target[3 * 4096..4 * 4096].fill(0xFF);
    let (patch, manifest, _) =
        build_ota_sector_diff(&base, &target, DEFAULT_OTA_SECTOR_SIZE).expect("diff");

    let files_dir = root.join("components/ota/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::write(files_dir.join("base.bin"), &base).expect("w base");
    std::fs::write(files_dir.join("patch.bin"), &patch).expect("w patch");
    std::fs::write(files_dir.join("expected.bin"), &target).expect("w expected");
    std::fs::write(
        files_dir.join("patch.json"),
        serde_json::to_vec_pretty(&manifest).expect("ser man"),
    )
    .expect("w man");

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/ota/component.toml"),
        "version = 1\nname = \"ota\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("local-recipes/ota-apply-proof.toml"),
        r#"version = 1
name = "ota-apply-proof"
description = "Zero-external-tool GSPD v1 apply-verify -> check.ota-apply-verify -> fleet-policy proof."

[stages]
pick_base = "gaia.tree.pick"
art_base = "gaia.tree.artifact"
pick_patch = "gaia.tree.pick"
art_patch = "gaia.tree.artifact"
pick_expected = "gaia.tree.pick"
art_expected = "gaia.tree.artifact"
pick_man = "gaia.tree.pick"
art_man = "gaia.tree.artifact"
apply = "gaia.firmware.ota-apply-verify"
check = "gaia.check.ota-apply-verify"
policy = "gaia.check.fleet-policy"

[consts]
"pick_base.path" = "base.bin"
"art_base.kind" = "bin"
"pick_patch.path" = "patch.bin"
"art_patch.kind" = "bin"
"pick_expected.path" = "expected.bin"
"art_expected.kind" = "bin"
"pick_man.path" = "patch.json"
"art_man.kind" = "report"
"policy.product" = "ota-apply-proof"
"policy.required_formats" = "gaia.ota-apply-verify,gaia.ota-apply-verify-check"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_base.tree"
to = "art_base.tree"

[[connects]]
from = "pick_patch.tree"
to = "art_patch.tree"

[[connects]]
from = "pick_expected.tree"
to = "art_expected.tree"

[[connects]]
from = "pick_man.tree"
to = "art_man.tree"

[[connects]]
from = "art_base.artifact"
to = "apply.base_image"

[[connects]]
from = "art_patch.artifact"
to = "apply.delta_patch"

[[connects]]
from = "art_expected.artifact"
to = "apply.expected_image"

[[connects]]
from = "art_man.artifact"
to = "apply.delta_manifest"

[[connects]]
from = "apply.report"
to = "check.receipt"

[[connects]]
from = "art_base.artifact"
to = "check.base_image"

[[connects]]
from = "art_patch.artifact"
to = "check.delta_patch"

[[connects]]
from = "art_expected.artifact"
to = "check.expected_image"

[[connects]]
from = "art_man.artifact"
to = "check.delta_manifest"

[[connects]]
from = "apply.report"
to = "policy.gates0"

[[connects]]
from = "check.report"
to = "policy.gates1"

[inputs]
source = ["pick_base.tree", "pick_patch.tree", "pick_expected.tree", "pick_man.tree"]

[outputs]
receipt = "apply.report"
summary = "apply.summary"
check = "check.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "ota-apply-proof"

[components]
ota = "components/ota/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["ota"]
recipe = "ota-apply-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .output()
            .expect("run gaia build")
    };

    // 1. Clean pass + cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean ota-apply-verify failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.receipt", "mcu.summary", "mcu.check", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on 1-bit-corrupted GSPD patch.
    let mut bad_patch = patch.clone();
    let tail = bad_patch.len() - 4;
    bad_patch[tail] ^= 0x01;
    std::fs::write(files_dir.join("patch.bin"), &bad_patch).expect("w bad patch");
    let res_corrupt = run(&root.join("store-corrupt"));
    assert!(
        !res_corrupt.status.success(),
        "corrupted GSPD patch must fail closed"
    );
    let err_c = String::from_utf8_lossy(&res_corrupt.stderr);
    assert!(
        err_c.contains("CRC-32C mismatch"),
        "expected CRC-32C mismatch error:\n{err_c}"
    );

    // 3. Restore valid patch, flip 1 bit in expected_image -> SHA-256 mismatch fail-closed.
    std::fs::write(files_dir.join("patch.bin"), &patch).expect("restore patch");
    let mut bad_exp = target.clone();
    bad_exp[42] ^= 0x01;
    std::fs::write(files_dir.join("expected.bin"), &bad_exp).expect("w bad exp");
    let res_sha = run(&root.join("store-bad-sha"));
    assert!(
        !res_sha.status.success(),
        "mismatched expected_image SHA-256 must fail closed"
    );
    let err_s = String::from_utf8_lossy(&res_sha.stderr);
    assert!(
        err_s.contains("does not match expected_image SHA-256"),
        "expected SHA-256 mismatch error:\n{err_s}"
    );
}

#[test]
fn mcu_calib_gate_emits_128b_dmca_blob_and_fails_closed_under_empty_path() {
    use gaia_report::{DMCA_BLOB_LEN, decode_dmca_v1_blob};

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let files_dir = root.join("components/cam/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    let good_calib = serde_json::json!({
        "camera_id": 3,
        "seq": 9,
        "source": "factory",
        "width": 640,
        "height": 480,
        "fx": 615.5,
        "fy": 614.0,
        "cx": 318.0,
        "cy": 241.5,
        "k1": -0.08,
        "k2": 0.02,
        "p1": 0.0005,
        "p2": -0.0005,
        "k3": 0.0,
        "reproj_err_milli_px": 210,
        "tx_mm": 150,
        "ty_mm": -20,
        "tz_mm": 320,
        "qx": 0,
        "qy": 0,
        "qz": 0,
        "qw": 32767
    });
    std::fs::write(
        files_dir.join("calib.json"),
        serde_json::to_vec_pretty(&good_calib).expect("ser"),
    )
    .expect("w calib");

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/cam/component.toml"),
        "version = 1\nname = \"cam\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("local-recipes/mcu-calib-proof.toml"),
        r#"version = 1
name = "mcu-calib-proof"
description = "Zero-external-tool mcu-calib-gate -> check.mcu-calib-gate -> fleet-policy proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
calib = "gaia.report.mcu-calib-gate"
verify = "gaia.check.mcu-calib-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "calib.json"
"art.kind" = "report"
"calib.max_reproj_err_milli_px" = 500
"calib.max_fov_deg" = 160
"calib.max_focal_ratio_x100" = 110
"verify.max_reproj_err_milli_px" = 500
"verify.max_fov_deg" = 160
"verify.max_focal_ratio_x100" = 110
"policy.product" = "mcu-calib-proof"
"policy.required_formats" = "gaia.mcu-calib-gate,gaia.mcu-calib-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "calib.calibration_json"

[[connects]]
from = "calib.report"
to = "verify.receipt"

[[connects]]
from = "calib.blob"
to = "verify.blob"

[[connects]]
from = "calib.report"
to = "policy.gates0"

[[connects]]
from = "verify.report"
to = "policy.gates1"

[inputs]
source = ["pick.tree"]

[outputs]
report = "calib.report"
summary = "calib.summary"
blob = "calib.blob"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-calib-proof"

[components]
cam = "components/cam/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["cam"]
recipe = "mcu-calib-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .output()
            .expect("run gaia build")
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean mcu-calib-gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in [
        "mcu.report",
        "mcu.summary",
        "mcu.blob",
        "mcu.verify",
        "mcu.policy",
    ] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    let blob_bytes = std::fs::read(&ma["mcu.blob"]).expect("read dmca blob");
    assert_eq!(blob_bytes.len(), DMCA_BLOB_LEN);
    let decoded = decode_dmca_v1_blob(&blob_bytes).expect("decode dmca");
    assert_eq!(decoded.camera_id, 3);
    assert_eq!(decoded.seq, 9);
    assert_eq!(decoded.reproj_err_milli_px, 210);

    // 2. Fail-closed on non-unit Q15 quaternion.
    let mut bad_q = good_calib.clone();
    bad_q["qw"] = serde_json::json!(1000);
    std::fs::write(
        files_dir.join("calib.json"),
        serde_json::to_vec_pretty(&bad_q).expect("ser"),
    )
    .expect("w bad q");
    let res_q = run(&root.join("store-bad-q"));
    assert!(!res_q.status.success(), "non-unit quat must fail closed");
    let err_q = String::from_utf8_lossy(&res_q.stderr);
    assert!(err_q.contains("norm-squared"), "{err_q}");

    // 3. Fail-closed on forbidden min key.
    let mut bad_min = good_calib;
    bad_min["min_err"] = serde_json::json!(10);
    std::fs::write(
        files_dir.join("calib.json"),
        serde_json::to_vec_pretty(&bad_min).expect("ser"),
    )
    .expect("w bad min");
    let res_m = run(&root.join("store-bad-min"));
    assert!(
        !res_m.status.success(),
        "forbidden min key must fail closed"
    );
    let err_m = String::from_utf8_lossy(&res_m.stderr);
    assert!(err_m.contains("forbidden `min`"), "{err_m}");
}

#[test]
fn nvs_pack_embeds_dmca_blob_and_fails_closed_on_tampering_under_empty_path() {
    use gaia_firmware_elf::{NvsValue, parse_and_verify_nvs_v2};
    use gaia_report::{McuCalibThresholds, evaluate_mcu_calib_gate_json};

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let cal_json = serde_json::to_vec(&serde_json::json!({
        "camera_id": 1,
        "seq": 4,
        "source": "factory",
        "width": 640,
        "height": 480,
        "fx": 620.0,
        "fy": 620.0,
        "cx": 320.0,
        "cy": 240.0,
        "reproj_err_milli_px": 120
    }))
    .expect("cal");
    let (_, dmca_blob, _) =
        evaluate_mcu_calib_gate_json(&cal_json, McuCalibThresholds::default()).expect("dmca");

    let files_dir = root.join("components/nvs/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::write(files_dir.join("calib.dmca.bin"), dmca_blob).expect("w dmca");
    let good_kv = serde_json::json!({
        "namespace": "factory",
        "calib_key": "calib_dmca",
        "device_role": "cam-node",
        "device_id": "sn-007",
        "entries": [
            {"key": "hw_rev", "type": "u8", "value": 3},
            {"key": "cfg_ver", "type": "u32", "value": 1}
        ]
    });
    std::fs::write(
        files_dir.join("nvs.json"),
        serde_json::to_vec_pretty(&good_kv).expect("kv"),
    )
    .expect("w kv");

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/nvs/component.toml"),
        "version = 1\nname = \"nvs\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("local-recipes/nvs-pack-proof.toml"),
        r#"version = 1
name = "nvs-pack-proof"
description = "Zero-external-tool ESP-IDF NVS v2 pack -> check.nvs-pack -> fleet-policy proof."

[stages]
pick_calib = "gaia.tree.pick"
art_calib = "gaia.tree.artifact"
pick_kv = "gaia.tree.pick"
art_kv = "gaia.tree.artifact"
pack = "gaia.firmware.nvs-pack"
verify = "gaia.check.nvs-pack"
policy = "gaia.check.fleet-policy"

[consts]
"pick_calib.path" = "calib.dmca.bin"
"art_calib.kind" = "bin"
"pick_kv.path" = "nvs.json"
"art_kv.kind" = "report"
"pack.partition_size_bytes" = 24576
"policy.product" = "nvs-pack-proof"
"policy.required_formats" = "gaia.nvs-pack,gaia.nvs-pack-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_calib.tree"
to = "art_calib.tree"

[[connects]]
from = "pick_kv.tree"
to = "art_kv.tree"

[[connects]]
from = "art_calib.artifact"
to = "pack.calib_dmca_bin"

[[connects]]
from = "art_kv.artifact"
to = "pack.kv_manifest"

[[connects]]
from = "pack.bin"
to = "verify.nvs_bin"

[[connects]]
from = "pack.report"
to = "verify.manifest"

[[connects]]
from = "art_calib.artifact"
to = "verify.calib_dmca_bin"

[[connects]]
from = "pack.report"
to = "policy.gates0"

[[connects]]
from = "verify.report"
to = "policy.gates1"

[inputs]
source = ["pick_calib.tree", "pick_kv.tree"]

[outputs]
bin = "pack.bin"
report = "pack.report"
summary = "pack.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "nvs-pack-proof"

[components]
nvs = "components/nvs/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["nvs"]
recipe = "nvs-pack-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .output()
            .expect("run gaia build")
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean nvs-pack failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in [
        "mcu.bin",
        "mcu.report",
        "mcu.summary",
        "mcu.verify",
        "mcu.policy",
    ] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    let nvs_bytes = std::fs::read(&ma["mcu.bin"]).expect("read nvs");
    let decoded = parse_and_verify_nvs_v2(&nvs_bytes).expect("decode nvs");
    assert_eq!(
        decoded
            .entries
            .get(&("factory".into(), "calib_dmca".into())),
        Some(&NvsValue::Blob(dmca_blob.to_vec()))
    );

    // 2. Fail-closed on forbidden min key in nvs.json.
    let mut bad_min = good_kv;
    bad_min["min_delay_ms"] = serde_json::json!(5);
    std::fs::write(
        files_dir.join("nvs.json"),
        serde_json::to_vec_pretty(&bad_min).expect("kv"),
    )
    .expect("w bad min");
    let res_m = run(&root.join("store-bad-min"));
    assert!(!res_m.status.success(), "min key must fail closed");
    let err_m = String::from_utf8_lossy(&res_m.stderr);
    assert!(err_m.contains("forbidden `min`"), "{err_m}");
}

#[test]
fn mcu_fleet_manifest_aggregates_four_mcu_architectures_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/fleet/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");

    let hex64 = |b: u8| format!("{b:02x}").repeat(32);
    let write_target = |dir: &Path,
                        prefix: &str,
                        arch: &str,
                        isa: &str,
                        profile: &str,
                        seed: u8,
                        worst_max_us: u64,
                        worst_det_us: u64| {
        let elf_sha = hex64(seed);
        let app_sha = hex64(seed.wrapping_add(1));
        let fac_sha = hex64(seed.wrapping_add(2));
        let nvs_sha = hex64(seed.wrapping_add(3));
        let pat_sha = hex64(seed.wrapping_add(4));
        let dmca_sha = hex64(seed.wrapping_add(5));
        let dmca_crc = format!("{:08x}", 0xC0DE_0000u32 + u32::from(seed));
        let floor_fps = 10_000_000u64 / worst_max_us;

        std::fs::write(
            dir.join(format!("{prefix}_pack.json")),
            serde_json::to_vec_pretty(&serde_json::json!({
                "format": "gaia.mcu-ota-bundle",
                "version": 1,
                "profile": profile,
                "web_mode": "paired",
                "passed": true,
                "elf": { "sha256": elf_sha, "arch": arch, "isa": isa },
                "flash_total": { "budget_bytes": 2359296, "used_bytes": 524288, "headroom_bytes": 1835008, "headroom_pct_x10": 778, "passed": true },
                "sram": { "budget_bytes": 327680, "used_bytes": 65536, "headroom_bytes": 262144, "headroom_pct_x10": 800, "passed": true },
                "psram": { "budget_bytes": 0, "used_bytes": 0, "headroom_bytes": 0, "passed": true },
                "symbol_hygiene": { "passed": true }
            }))
            .expect("pack"),
        )
        .expect("w pack");
        std::fs::write(
            dir.join(format!("{prefix}_flash.json")),
            serde_json::to_vec_pretty(&serde_json::json!({
                "format": "gaia.flash-image-compose",
                "version": 1,
                "profile": profile,
                "flash_size_bytes": 4194304,
                "image_size_bytes": 1048576,
                "image_sha256": fac_sha,
                "ab_ota_enabled": true,
                "segments": [
                    { "role": "app", "label": "ota_0", "sha256": app_sha },
                    { "role": "data", "label": "nvs", "sha256": nvs_sha }
                ]
            }))
            .expect("flash"),
        )
        .expect("w flash");
        std::fs::write(
            dir.join(format!("{prefix}_ota.json")),
            serde_json::to_vec_pretty(&serde_json::json!({
                "format": "gaia.ota-sector-diff",
                "version": 1,
                "target_sha256": app_sha,
                "patch_sha256": pat_sha,
                "patch_size_bytes": 16384,
                "wire_savings_pct_x10": 750
            }))
            .expect("ota"),
        )
        .expect("w ota");
        std::fs::write(
            dir.join(format!("{prefix}_calib.json")),
            serde_json::to_vec_pretty(&serde_json::json!({
                "format": "gaia.mcu-calib-gate",
                "version": 1,
                "pass": true,
                "verified": true,
                "blob_sha256": dmca_sha,
                "blob_crc32c": dmca_crc
            }))
            .expect("calib"),
        )
        .expect("w calib");
        std::fs::write(
            dir.join(format!("{prefix}_nvs.json")),
            serde_json::to_vec_pretty(&serde_json::json!({
                "format": "gaia.nvs-pack",
                "version": 1,
                "pass": true,
                "verified": true,
                "partition_size_bytes": 24576,
                "entry_count": 5,
                "nvs_sha256": nvs_sha,
                "calib_dmca_sha256": dmca_sha,
                "calib_dmca_crc32c": dmca_crc
            }))
            .expect("nvs"),
        )
        .expect("w nvs");
        std::fs::write(
            dir.join(format!("{prefix}_lat.json")),
            serde_json::to_vec_pretty(&serde_json::json!({
                "format": "gaia.mcu-latency-gate",
                "version": 1,
                "passed": true,
                "worst_p99_us": worst_max_us - 1000,
                "worst_max_us": worst_max_us,
                "worst_det_us": worst_det_us,
                "worst_spike_ratio_x100": 130,
                "worst_guaranteed_fps_x10": floor_fps
            }))
            .expect("lat"),
        )
        .expect("w lat");
    };

    write_target(
        &files_dir,
        "t0",
        "riscv32",
        "riscv32imafc",
        "flash-4m-fpu",
        0x10,
        12500,
        4200,
    );
    write_target(
        &files_dir,
        "t1",
        "xtensa",
        "xtensa",
        "flash-8m-dual",
        0x20,
        16600,
        5400,
    );
    write_target(
        &files_dir,
        "t2",
        "riscv32",
        "riscv32imac",
        "flash-4m-core",
        0x30,
        20000,
        6100,
    );
    write_target(
        &files_dir,
        "t3",
        "riscv32",
        "riscv32imc",
        "flash-4m-lean",
        0x40,
        25000,
        8000,
    );

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/fleet/component.toml"),
        "version = 1\nname = \"fleet\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    let build_recipe = |order: [usize; 4], targets_str: &str, max_frame_us: u64| -> String {
        let mut s = String::from(
            "version = 1\nname = \"fleet-4arch-proof\"\ndescription = \"4-architecture MCU fleet manifest proof\"\n\n[stages]\n",
        );
        let kinds = ["pack", "flash", "ota", "calib", "nvs", "lat"];
        for i in 0..4 {
            for k in kinds {
                s.push_str(&format!("p_{i}_{k} = \"gaia.tree.pick\"\n"));
                s.push_str(&format!("a_{i}_{k} = \"gaia.tree.artifact\"\n"));
            }
        }
        s.push_str(
            "fleet = \"gaia.report.mcu-fleet-manifest\"\nverify = \"gaia.check.mcu-fleet-manifest\"\npolicy = \"gaia.check.fleet-policy\"\n\n[consts]\n",
        );
        for i in 0..4 {
            for k in kinds {
                s.push_str(&format!("\"p_{i}_{k}.path\" = \"t{i}_{k}.json\"\n"));
                s.push_str(&format!("\"a_{i}_{k}.kind\" = \"report\"\n"));
            }
        }
        s.push_str(&format!(
            "\"fleet.product\" = \"multi-arch-fleet\"\n\"fleet.release_version\" = \"2.5.0\"\n\"fleet.git_rev\" = \"cafebabe1234\"\n\"fleet.targets\" = \"{targets_str}\"\n\"fleet.max_frame_us\" = {max_frame_us}\n\"fleet.max_det_us\" = 10000\n\"fleet.fail_on_violation\" = true\n\"verify.max_frame_us\" = {max_frame_us}\n\"verify.max_det_us\" = 10000\n\"policy.product\" = \"multi-arch-fleet\"\n\"policy.required_formats\" = \"gaia.mcu-fleet-manifest,gaia.mcu-fleet-manifest-verify\"\n\"policy.fail_on_policy_violation\" = true\n\n"
        ));
        for i in 0..4 {
            for k in kinds {
                s.push_str(&format!(
                    "[[connects]]\nfrom = \"p_{i}_{k}.tree\"\nto = \"a_{i}_{k}.tree\"\n\n"
                ));
            }
        }
        for (slot, &idx) in order.iter().enumerate() {
            // Also vary per-target receipt order on reversed runs to prove
            // schema-dispatched FanIn order independence!
            let ordered_kinds: Vec<&str> = if order[0] == 0 {
                kinds.to_vec()
            } else {
                kinds.iter().rev().copied().collect()
            };
            for (k_off, k) in ordered_kinds.iter().enumerate() {
                let art_slot = slot * 6 + k_off;
                s.push_str(&format!(
                    "[[connects]]\nfrom = \"a_{idx}_{k}.artifact\"\nto = \"fleet.artifacts{art_slot}\"\n\n"
                ));
            }
        }
        s.push_str(
            "[[connects]]\nfrom = \"fleet.report\"\nto = \"verify.manifest\"\n\n[[connects]]\nfrom = \"fleet.report\"\nto = \"policy.gates0\"\n\n[[connects]]\nfrom = \"verify.report\"\nto = \"policy.gates1\"\n\n[inputs]\nsource = [",
        );
        let mut src_ports = Vec::new();
        for i in 0..4 {
            for k in kinds {
                src_ports.push(format!("\"p_{i}_{k}.tree\""));
            }
        }
        s.push_str(&src_ports.join(", "));
        s.push_str(
            "]\n\n[outputs]\nmanifest = \"fleet.report\"\nsummary = \"fleet.summary\"\nverify = \"verify.report\"\npolicy = \"policy.report\"\n",
        );
        s
    };

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "fleet-4arch-proof"

[components]
fleet = "components/fleet/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["fleet"]
recipe = "fleet-4arch-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .output()
            .expect("run gaia build")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    let fwd_targets = "riscv32imafc-unknown-none-elf:vision-node,xtensa-esp32s3-none-elf:edge-hub,riscv32imac-unknown-none-elf:io-bridge,riscv32imc-unknown-none-elf:beacon";
    let rev_targets = "riscv32imc-unknown-none-elf:beacon,riscv32imac-unknown-none-elf:io-bridge,xtensa-esp32s3-none-elf:edge-hub,riscv32imafc-unknown-none-elf:vision-node";

    // 1. Forward order on store-a vs reversed FanIn order on store-b -> byte-identical!
    std::fs::write(
        root.join("local-recipes/fleet-4arch-proof.toml"),
        build_recipe([0, 1, 2, 3], fwd_targets, 33333),
    )
    .expect("w fwd");
    let out_a = run(&root.join("store-a"));
    assert!(
        out_a.status.success(),
        "4-arch forward failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    std::fs::write(
        root.join("local-recipes/fleet-4arch-proof.toml"),
        build_recipe([3, 2, 1, 0], rev_targets, 33333),
    )
    .expect("w rev");
    let out_b = run(&root.join("store-b"));
    assert!(
        out_b.status.success(),
        "4-arch reversed failed:\n{}",
        String::from_utf8_lossy(&out_b.stderr)
    );
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.manifest", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte across fresh stores and permuted FanIn order"
        );
    }
    let mfm: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&ma["mcu.manifest"]).expect("read")).expect("json");
    assert_eq!(mfm["all_pass"], true);
    assert_eq!(mfm["target_count"], 4);
    assert_eq!(mfm["architecture_count"], 4);
    assert_eq!(mfm["fleet_worst_max_us"], 25000);
    assert_eq!(mfm["fleet_floor_fps_x10"], 400);
    gaia_report::reject_forbidden_min_keys(&mfm, "").expect("zero min keys");

    // 2. Fail-closed on duplicate (target_triple, role).
    let dup_targets = "riscv32imafc-unknown-none-elf:vision-node,riscv32imafc-unknown-none-elf:vision-node,riscv32imac-unknown-none-elf:io-bridge,riscv32imc-unknown-none-elf:beacon";
    std::fs::write(
        root.join("local-recipes/fleet-4arch-proof.toml"),
        build_recipe([0, 1, 2, 3], dup_targets, 33333),
    )
    .expect("w dup");
    let res_dup = run(&root.join("store-dup"));
    assert!(!res_dup.status.success(), "duplicate target must fail");
    assert!(
        String::from_utf8_lossy(&res_dup.stderr).contains("duplicate"),
        "{}",
        String::from_utf8_lossy(&res_dup.stderr)
    );

    // 3. Fail-closed on MAX latency ceiling overrun.
    std::fs::write(
        root.join("local-recipes/fleet-4arch-proof.toml"),
        build_recipe([0, 1, 2, 3], fwd_targets, 20000),
    )
    .expect("w tight");
    let res_ceil = run(&root.join("store-ceil"));
    assert!(!res_ceil.status.success(), "ceiling overrun must fail");
    assert!(
        String::from_utf8_lossy(&res_ceil.stderr).contains("exceeds fleet ceiling"),
        "{}",
        String::from_utf8_lossy(&res_ceil.stderr)
    );

    // 4. Fail-closed on forbidden `min` key inside an input receipt.
    std::fs::write(
        root.join("local-recipes/fleet-4arch-proof.toml"),
        build_recipe([0, 1, 2, 3], fwd_targets, 33333),
    )
    .expect("w fwd again");
    let mut bad_lat: serde_json::Value =
        serde_json::from_slice(&std::fs::read(files_dir.join("t1_lat.json")).expect("r"))
            .expect("j");
    bad_lat["min_us"] = serde_json::json!(900);
    std::fs::write(
        files_dir.join("t1_lat.json"),
        serde_json::to_vec_pretty(&bad_lat).expect("w"),
    )
    .expect("w bad lat");
    let res_min = run(&root.join("store-min"));
    assert!(!res_min.status.success(), "min key must fail closed");
    assert!(
        String::from_utf8_lossy(&res_min.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res_min.stderr)
    );
}

#[test]
fn release_merkle_seal_seals_all_artifacts_and_fails_closed_on_tampering_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/rel/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");

    let artifacts: [(&str, &[u8]); 7] = [
        (
            "fleet-manifest.json",
            br#"{"format":"gaia.mcu-fleet-manifest","version":1,"all_pass":true}"#,
        ),
        (
            "flash-image.bin",
            b"\xE9\x04\x02\x20factory-flash-image-bytes",
        ),
        ("ota-delta.gspd", b"GSPD\x01\x00sector-delta-patch-bytes"),
        ("nvs.bin", b"\xFE\xFF\xFF\xFFnvs-v2-partition-bytes"),
        ("calib.dmca.bin", b"DMCA\x01\x00calibration-blob-bytes"),
        ("partitions.bin", b"\xAA\x50partition-table-bin-bytes"),
        (
            "release.html",
            b"<!DOCTYPE html><html lang=\"en\"><body>ok</body></html>",
        ),
    ];
    for (name, data) in artifacts {
        std::fs::write(files_dir.join(name), data).expect("write artifact");
    }

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/rel/component.toml"),
        "version = 1\nname = \"rel\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    let write_recipe = |order: &[usize]| {
        let mut s = String::from(
            "version = 1\nname = \"merkle-seal-proof\"\ndescription = \"SHA-256 Merkle release seal proof\"\n\n[stages]\n",
        );
        for i in 0..7 {
            s.push_str(&format!(
                "p{i} = \"gaia.tree.pick\"\na{i} = \"gaia.tree.artifact\"\n"
            ));
        }
        s.push_str(
            "seal = \"gaia.firmware.release-merkle-seal\"\nverify = \"gaia.check.release-merkle-seal\"\npolicy = \"gaia.check.fleet-policy\"\n\n[consts]\n",
        );
        for (i, (name, _)) in artifacts.iter().enumerate() {
            s.push_str(&format!(
                "\"p{i}.path\" = \"{name}\"\n\"a{i}.kind\" = \"bin\"\n"
            ));
        }
        let ordered_names: Vec<&str> = order.iter().map(|&i| artifacts[i].0).collect();
        let names_csv = ordered_names.join(",");
        s.push_str(&format!(
            "\"seal.release_version\" = \"2.6.0\"\n\"seal.git_rev\" = \"deadbeef5678\"\n\"seal.names\" = \"{names_csv}\"\n\"verify.names\" = \"{names_csv}\"\n\"policy.product\" = \"merkle-seal-proof\"\n\"policy.required_formats\" = \"gaia.release-merkle-seal,gaia.release-merkle-seal-verify\"\n\"policy.fail_on_policy_violation\" = true\n\n"
        ));
        for i in 0..7 {
            s.push_str(&format!(
                "[[connects]]\nfrom = \"p{i}.tree\"\nto = \"a{i}.tree\"\n\n"
            ));
        }
        for (slot, &idx) in order.iter().enumerate() {
            s.push_str(&format!(
                "[[connects]]\nfrom = \"a{idx}.artifact\"\nto = \"seal.artifacts{slot}\"\n\n[[connects]]\nfrom = \"a{idx}.artifact\"\nto = \"verify.artifacts{slot}\"\n\n"
            ));
        }
        s.push_str(
            "[[connects]]\nfrom = \"seal.report\"\nto = \"verify.seal\"\n\n[[connects]]\nfrom = \"seal.report\"\nto = \"policy.gates0\"\n\n[[connects]]\nfrom = \"verify.report\"\nto = \"policy.gates1\"\n\n[inputs]\nsource = [\"p0.tree\", \"p1.tree\", \"p2.tree\", \"p3.tree\", \"p4.tree\", \"p5.tree\", \"p6.tree\"]\n\n[outputs]\nseal = \"seal.report\"\nsummary = \"seal.summary\"\nverify = \"verify.report\"\npolicy = \"policy.report\"\n",
        );
        std::fs::write(root.join("local-recipes/merkle-seal-proof.toml"), s).expect("w recipe");
    };

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "merkle-seal-proof"

[components]
rel = "components/rel/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["rel"]
recipe = "merkle-seal-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .output()
            .expect("run gaia build")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Forward vs reversed FanIn order across 2 fresh stores under PATH="" -> byte-identical!
    write_recipe(&[0, 1, 2, 3, 4, 5, 6]);
    let out_a = run(&root.join("store-a"));
    assert!(
        out_a.status.success(),
        "merkle seal forward failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    write_recipe(&[6, 5, 4, 3, 2, 1, 0]);
    let out_b = run(&root.join("store-b"));
    assert!(
        out_b.status.success(),
        "merkle seal reversed failed:\n{}",
        String::from_utf8_lossy(&out_b.stderr)
    );
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.seal", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte across stores and FanIn permutations"
        );
    }

    // Independently verify the emitted seal with flipped byte / tampered proof / missing leaf.
    let seal_raw = std::fs::read(&ma["mcu.seal"]).expect("read seal");
    let ver = gaia_firmware_elf::verify_release_merkle_seal_bytes(&seal_raw, &artifacts)
        .expect("offline verify");
    assert!(ver.verified && ver.all_proofs_verified);
    assert_eq!(ver.leaf_count, 7);
    assert_eq!(ver.tree_depth, 3);

    // 2. Fail-closed on forbidden `min` key inside a sealed JSON artifact.
    std::fs::write(
        files_dir.join("fleet-manifest.json"),
        br#"{"format":"gaia.mcu-fleet-manifest","version":1,"min_us":100}"#,
    )
    .expect("w min");
    let res_min = run(&root.join("store-min"));
    assert!(
        !res_min.status.success(),
        "min key in JSON artifact must fail"
    );
    assert!(
        String::from_utf8_lossy(&res_min.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res_min.stderr)
    );
}

#[test]
fn mcu_quad_stability_gate_reproduces_and_rejects_drift_skew_flips_and_min_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/quad/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");

    let good_quad = serde_json::json!({
        "targets": [
            {
                "label": "cam-b",
                "frames_ok": 200,
                "tags_observed": 400,
                "corner_jitter_px": { "avg": 0.50, "p50": 0.45, "p90": 0.90, "p99": 1.20, "max": 1.45 },
                "opp_side_skew_pct": { "avg": 1.90, "p90": 3.50, "max": 5.10 },
                "pose_flip_count": 0,
                "drift_events": 0,
                "skew_rejects": 1
            },
            {
                "label": "cam-a",
                "frames_ok": 300,
                "tags_observed": 600,
                "corner_jitter_px": { "avg": 0.30, "p50": 0.25, "p90": 0.60, "p99": 0.80, "max": 1.05 },
                "opp_side_skew_pct": { "avg": 1.10, "p90": 2.10, "max": 3.20 },
                "pose_flip_count": 0,
                "drift_events": 0,
                "skew_rejects": 0
            }
        ]
    });
    std::fs::write(
        files_dir.join("quad-stability.json"),
        serde_json::to_vec_pretty(&good_quad).expect("json"),
    )
    .expect("w good");

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/quad/component.toml"),
        "version = 1\nname = \"quad\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::create_dir_all(root.join("local-recipes")).expect("mkdir recipes");
    std::fs::write(
        root.join("local-recipes/quad-gate-proof.toml"),
        r#"version = 1
name = "quad-gate-proof"
description = "Quad corner-stability & 3D pose-flip factory quality gate proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-quad-stability-gate"
verify = "gaia.check.mcu-quad-stability-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "quad-stability.json"
"art.kind" = "report"
"gate.product" = "quad-gate-proof"
"gate.max_jitter_px" = 3.0
"gate.max_skew_pct" = 12.0
"gate.max_pose_flips" = 0
"gate.max_drift_events" = 0
"gate.fail_on_violation" = true
"verify.max_jitter_px" = 3.0
"verify.max_skew_pct" = 12.0
"verify.max_pose_flips" = 0
"verify.max_drift_events" = 0
"policy.product" = "quad-gate-proof"
"policy.required_formats" = "gaia.mcu-quad-stability-gate,gaia.mcu-quad-stability-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.stability_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "gate.report"
to = "policy.gates0"

[[connects]]
from = "verify.report"
to = "policy.gates1"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "quad-gate-proof"

[components]
quad = "components/quad/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["quad"]
recipe = "quad-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args([
                "build",
                "product.toml",
                "--recipes",
                &root.join("local-recipes").display().to_string(),
            ])
            .output()
            .expect("run gaia build")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean quad gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on ±77 px corner-drift regression.
    let mut bad_drift = good_quad.clone();
    bad_drift["targets"][0]["corner_jitter_px"]["max"] = serde_json::json!(77.0);
    std::fs::write(
        files_dir.join("quad-stability.json"),
        serde_json::to_vec_pretty(&bad_drift).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-77px"));
    assert!(!res.status.success(), "77px jitter must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("77.00px exceeds ceiling 3.00px"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 3. Fail-closed on 3D pose flip.
    let mut bad_flip = good_quad.clone();
    bad_flip["targets"][1]["pose_flip_count"] = serde_json::json!(1);
    std::fs::write(
        files_dir.join("quad-stability.json"),
        serde_json::to_vec_pretty(&bad_flip).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-flip"));
    assert!(!res.status.success(), "pose flip must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("pose_flip_count 1 exceeds ceiling 0"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on forbidden `min` key.
    let mut bad_min = good_quad;
    bad_min["targets"][0]["corner_jitter_px"]["min"] = serde_json::json!(0.1);
    std::fs::write(
        files_dir.join("quad-stability.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn boot_health_pack_embeds_in_nvs_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let app_bytes: Vec<u8> = (0..16384u32)
        .map(|i| ((i.wrapping_mul(37) ^ (i >> 5)) & 0xFF) as u8)
        .collect();
    std::fs::write(files_dir.join("app.bin"), &app_bytes).expect("w app");
    std::fs::write(
        files_dir.join("calib.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "camera_id": 0,
            "seq": 2,
            "source": "factory",
            "width": 640,
            "height": 480,
            "fx": 620.0,
            "fy": 620.0,
            "cx": 320.0,
            "cy": 240.0,
            "k1": -0.02,
            "k2": 0.005,
            "p1": 0.0001,
            "p2": -0.0001,
            "k3": 0.0,
            "reproj_err_px": 0.14
        }))
        .expect("calib json"),
    )
    .expect("w calib");
    std::fs::write(
        files_dir.join("nvs.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "namespace": "factory",
            "entries": [
                { "key": "device_role", "type": "str", "value": "vision-node" },
                { "key": "hw_rev", "type": "u8", "value": 2 }
            ]
        }))
        .expect("nvs json"),
    )
    .expect("w nvs");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/boot-nvs-proof.toml"),
        r#"version = 1
name = "boot-nvs-proof"
description = "Standalone boot-health-pack + nvs-pack + fleet-policy proof."

[stages]
pick_app = "gaia.tree.pick"
art_app = "gaia.tree.artifact"
pick_calib = "gaia.tree.pick"
art_calib = "gaia.tree.artifact"
pick_nvs = "gaia.tree.pick"
art_nvs = "gaia.tree.artifact"
calib = "gaia.report.mcu-calib-gate"
boot_pack = "gaia.firmware.boot-health-pack"
boot_verify = "gaia.check.boot-health-pack"
nvs_pack = "gaia.firmware.nvs-pack"
nvs_verify = "gaia.check.nvs-pack"
policy = "gaia.check.fleet-policy"

[consts]
"pick_app.path" = "app.bin"
"art_app.kind" = "bin"
"pick_calib.path" = "calib.json"
"art_calib.kind" = "report"
"pick_nvs.path" = "nvs.json"
"art_nvs.kind" = "report"
"calib.max_reproj_err_milli_px" = 500
"calib.max_fov_deg" = 160
"calib.max_focal_ratio_x100" = 110
"nvs_pack.partition_size_bytes" = 24576
"policy.product" = "boot-nvs-proof"
"policy.required_formats" = "gaia.boot-health-pack-verify,gaia.nvs-pack-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_app.tree"
to = "art_app.tree"

[[connects]]
from = "pick_calib.tree"
to = "art_calib.tree"

[[connects]]
from = "pick_nvs.tree"
to = "art_nvs.tree"

[[connects]]
from = "art_calib.artifact"
to = "calib.calibration_json"

[[connects]]
from = "art_app.artifact"
to = "boot_pack.app_image"

[[connects]]
from = "boot_pack.blob"
to = "boot_verify.blob"

[[connects]]
from = "boot_pack.report"
to = "boot_verify.manifest"

[[connects]]
from = "art_app.artifact"
to = "boot_verify.app_image"

[[connects]]
from = "calib.blob"
to = "nvs_pack.calib_dmca_bin"

[[connects]]
from = "boot_pack.blob"
to = "nvs_pack.boot_dmbh_bin"

[[connects]]
from = "art_nvs.artifact"
to = "nvs_pack.kv_manifest"

[[connects]]
from = "nvs_pack.bin"
to = "nvs_verify.nvs_bin"

[[connects]]
from = "nvs_pack.report"
to = "nvs_verify.manifest"

[[connects]]
from = "calib.blob"
to = "nvs_verify.calib_dmca_bin"

[[connects]]
from = "boot_pack.blob"
to = "nvs_verify.boot_dmbh_bin"

[[connects]]
from = "boot_verify.report"
to = "policy.gates0"

[[connects]]
from = "nvs_verify.report"
to = "policy.gates1"

[inputs]
source = ["pick_app.tree", "pick_calib.tree", "pick_nvs.tree"]

[outputs]
calib_blob = "calib.blob"
boot_blob = "boot_pack.blob"
boot_report = "boot_pack.report"
boot_summary = "boot_pack.summary"
boot_verify = "boot_verify.report"
nvs_bin = "nvs_pack.bin"
nvs_report = "nvs_pack.report"
nvs_verify = "nvs_verify.report"
policy = "policy.report"

[parameters.initial_slot]
type = "string"
default = "B"
sets = ["boot_pack.initial_slot"]

[parameters.max_boot_attempts]
type = "int"
default = 4
sets = ["boot_pack.max_boot_attempts"]

[parameters.stable_frames_required]
type = "int"
default = 240
sets = ["boot_pack.stable_frames_required"]
"#,
    )
    .expect("w recipe");

    let write_product = |slot: &str, max_att: i64, stable_frames: i64| {
        std::fs::write(
            root.join("product.toml"),
            format!(
                r#"version = 1
name = "boot-nvs-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "boot-nvs-proof"

[images.settings]
initial_slot = "{slot}"
max_boot_attempts = {max_att}
stable_frames_required = {stable_frames}
"#
            ),
        )
        .expect("w product");
    };

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Cross-store reproducibility with non-default slot B, 4 attempts, 240 frames under PATH="".
    write_product("B", 4, 240);
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "boot-nvs-proof failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in [
        "mcu.boot_blob",
        "mcu.boot_report",
        "mcu.boot_summary",
        "mcu.boot_verify",
        "mcu.nvs_bin",
        "mcu.nvs_report",
        "mcu.nvs_verify",
        "mcu.policy",
    ] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    let dmca = std::fs::read(&ma["mcu.calib_blob"]).expect("read calib_blob");
    let dmbh = std::fs::read(&ma["mcu.boot_blob"]).expect("read boot_blob");
    let nvs = std::fs::read(&ma["mcu.nvs_bin"]).expect("read nvs_bin");
    assert_eq!(dmbh.len(), 64);
    let rec = gaia_firmware_elf::decode_dmbh_v1(&dmbh).expect("decode dmbh");
    assert_eq!(rec.active_slot, gaia_firmware_elf::BootSlot::B);
    assert_eq!(rec.state, gaia_firmware_elf::BootSlotState::Confirmed);
    assert_eq!(rec.max_boot_attempts, 4);
    assert_eq!(rec.stable_frames_required, 240);
    assert_eq!(
        rec.confirmed_image_crc32c,
        gaia_firmware_elf::crc32c(&app_bytes)
    );

    let parsed_nvs = gaia_firmware_elf::parse_and_verify_nvs_v2(&nvs).expect("parse nvs");
    assert_eq!(
        parsed_nvs
            .entries
            .get(&("factory".into(), "calib_dmca".into())),
        Some(&gaia_firmware_elf::NvsValue::Blob(dmca))
    );
    assert_eq!(
        parsed_nvs
            .entries
            .get(&("factory".into(), "boot_dmbh".into())),
        Some(&gaia_firmware_elf::NvsValue::Blob(dmbh.clone()))
    );

    let boot_manifest_bytes = std::fs::read(&ma["mcu.boot_report"]).expect("read boot_report");
    let boot_manifest_json: serde_json::Value =
        serde_json::from_slice(&boot_manifest_bytes).expect("parse boot_report");
    gaia_report::reject_forbidden_min_keys(&boot_manifest_json, "")
        .expect("boot-health-pack manifest must have zero min keys");

    // 2. Fail-closed on invalid slot (`C`).
    write_product("C", 3, 150);
    let res = run(&root.join("store-bad-slot"));
    assert!(!res.status.success(), "invalid slot C must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("invalid `initial_slot`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 3. Fail-closed on zero max_boot_attempts.
    write_product("A", 0, 150);
    let res = run(&root.join("store-zero-att"));
    assert!(!res.status.success(), "max_boot_attempts=0 must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("`max_boot_attempts` must be >= 1"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed offline verifier proofs: 1-bit flip, wrong app image, forbidden `min` key.
    let mut flipped = dmbh.clone();
    flipped[15] ^= 0x01;
    let err = gaia_firmware_elf::verify_boot_health_pack_bytes(
        &flipped,
        &boot_manifest_bytes,
        &app_bytes,
    )
    .expect_err("1-bit flip must fail CRC-32C");
    assert!(err.contains("CRC-32C mismatch"), "{err}");

    let mut wrong_app = app_bytes.clone();
    wrong_app[42] ^= 0x80;
    let err =
        gaia_firmware_elf::verify_boot_health_pack_bytes(&dmbh, &boot_manifest_bytes, &wrong_app)
            .expect_err("mismatched app image must fail");
    assert!(err.contains("confirmed_image_crc32c"), "{err}");

    let mut bad_min = boot_manifest_json;
    bad_min["min_boot_attempts"] = serde_json::json!(1);
    let err = gaia_firmware_elf::verify_boot_health_pack_bytes(
        &dmbh,
        &serde_json::to_vec(&bad_min).expect("s"),
        &app_bytes,
    )
    .expect_err("forbidden min key must fail");
    assert!(err.contains("forbidden `min`"), "{err}");
}

#[test]
fn mcu_link_health_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_link = serde_json::json!({
        "targets": [
            {
                "label": "node-ncm",
                "transport": "usb_ncm",
                "rtt_us": { "avg": 5400, "p50": 5100, "p90": 7200, "p99": 8900, "max": 9700 },
                "crc_errors": 0,
                "loss_permille": 0,
                "browser_hdr_rtt_us": 9700,
                "api_ok_count": 8,
                "api_total": 8,
                "concurrent_burst_ok": true,
                "preview_jpeg_bytes": 18432
            },
            {
                "label": "node-uart",
                "transport": "usb_uart",
                "rtt_us": { "avg": 3200, "p50": 3000, "p90": 4200, "p99": 5100, "max": 6400 },
                "crc_errors": 0,
                "loss_permille": 2,
                "browser_hdr_rtt_us": 0,
                "api_ok_count": 6,
                "api_total": 6,
                "concurrent_burst_ok": true,
                "preview_jpeg_bytes": 14336
            }
        ]
    });
    std::fs::write(
        files_dir.join("link-health.json"),
        serde_json::to_vec_pretty(&good_link).expect("link json"),
    )
    .expect("w link");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/link-gate-proof.toml"),
        r#"version = 1
name = "link-gate-proof"
description = "Standalone multi-transport link health & browser-smoke gate proof."

[stages]
pick_link = "gaia.tree.pick"
art_link = "gaia.tree.artifact"
gate = "gaia.report.mcu-link-health-gate"
verify = "gaia.check.mcu-link-health-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick_link.path" = "link-health.json"
"art_link.kind" = "report"
"gate.product" = "link-gate-proof"
"gate.max_rtt_us" = 50000
"gate.max_loss_permille" = 10
"gate.require_zero_crc_errors" = true
"gate.require_burst_ok" = true
"gate.fail_on_violation" = true
"verify.max_rtt_us" = 50000
"verify.max_loss_permille" = 10
"verify.require_zero_crc_errors" = true
"verify.require_burst_ok" = true
"policy.product" = "link-gate-proof"
"policy.required_formats" = "gaia.mcu-link-health-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_link.tree"
to = "art_link.tree"

[[connects]]
from = "art_link.artifact"
to = "gate.link_health_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick_link.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "link-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "link-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean link gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on CRC error.
    let mut bad_crc = good_link.clone();
    bad_crc["targets"][1]["crc_errors"] = serde_json::json!(1);
    std::fs::write(
        files_dir.join("link-health.json"),
        serde_json::to_vec_pretty(&bad_crc).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-crc"));
    assert!(!res.status.success(), "CRC error must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("require_zero_crc_errors"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 3. Fail-closed on RTT ceiling violation.
    let mut bad_rtt = good_link.clone();
    bad_rtt["targets"][0]["rtt_us"]["max"] = serde_json::json!(72_000);
    std::fs::write(
        files_dir.join("link-health.json"),
        serde_json::to_vec_pretty(&bad_rtt).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-rtt"));
    assert!(!res.status.success(), "excess RTT must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("exceeds ceiling 50000us"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on concurrent burst failure.
    let mut bad_burst = good_link.clone();
    bad_burst["targets"][0]["concurrent_burst_ok"] = serde_json::json!(false);
    std::fs::write(
        files_dir.join("link-health.json"),
        serde_json::to_vec_pretty(&bad_burst).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-burst"));
    assert!(!res.status.success(), "concurrent_burst_ok=false must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("concurrent_burst_ok is false"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_link;
    bad_min["targets"][0]["rtt_us"]["min"] = serde_json::json!(900);
    std::fs::write(
        files_dir.join("link-health.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_optics_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_optics = serde_json::json!({
        "targets": [
            {
                "label": "cam-front",
                "focus": {
                    "sharpness": { "avg": 1430, "p50": 1420, "p90": 1540, "p99": 1610, "max": 1680 },
                    "peaked": true
                },
                "ae": {
                    "exposure_us": 3800,
                    "gain_q8": 288,
                    "anti_flicker_hz": 60,
                    "motion_blur_capped": true,
                    "clipped_highlight_permille": 12
                },
                "awb": {
                    "gains_q8": [332, 256, 308],
                    "cct_kelvin_est": 5400,
                    "settled": true
                }
            },
            {
                "label": "cam-rear",
                "focus": {
                    "sharpness": { "avg": 1510, "p50": 1500, "p90": 1620, "p99": 1700, "max": 1750 },
                    "peaked": true
                },
                "ae": {
                    "exposure_us": 4000,
                    "gain_q8": 320,
                    "anti_flicker_hz": 50,
                    "motion_blur_capped": true,
                    "clipped_highlight_permille": 8
                },
                "awb": {
                    "gains_q8": [328, 256, 312],
                    "cct_kelvin_est": 5300,
                    "settled": true
                }
            }
        ]
    });
    std::fs::write(
        files_dir.join("optics.json"),
        serde_json::to_vec_pretty(&good_optics).expect("optics json"),
    )
    .expect("w optics");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/optics-gate-proof.toml"),
        r#"version = 1
name = "optics-gate-proof"
description = "Standalone factory optics & AE/AWB gate proof."

[stages]
pick_optics = "gaia.tree.pick"
art_optics = "gaia.tree.artifact"
gate = "gaia.report.mcu-optics-gate"
verify = "gaia.check.mcu-optics-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick_optics.path" = "optics.json"
"art_optics.kind" = "report"
"gate.product" = "optics-gate-proof"
"gate.sharpness_floor_x100" = 600
"gate.max_highlight_clip_permille" = 30
"gate.awb_gain_floor_q8" = 160
"gate.awb_gain_ceiling_q8" = 768
"gate.require_peaked" = true
"gate.require_awb_settled" = true
"gate.fail_on_violation" = true
"verify.sharpness_floor_x100" = 600
"verify.max_highlight_clip_permille" = 30
"verify.awb_gain_floor_q8" = 160
"verify.awb_gain_ceiling_q8" = 768
"verify.require_peaked" = true
"verify.require_awb_settled" = true
"policy.product" = "optics-gate-proof"
"policy.required_formats" = "gaia.mcu-optics-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_optics.tree"
to = "art_optics.tree"

[[connects]]
from = "art_optics.artifact"
to = "gate.optics_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick_optics.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "optics-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "optics-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean optics gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on defocused lens (sharpness below floor).
    let mut bad_focus = good_optics.clone();
    bad_focus["targets"][0]["focus"]["sharpness"] =
        serde_json::json!({ "avg": 320, "p50": 310, "p90": 380, "p99": 410, "max": 440 });
    std::fs::write(
        files_dir.join("optics.json"),
        serde_json::to_vec_pretty(&bad_focus).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-defocus"));
    assert!(!res.status.success(), "defocused lens must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("below floor 6.00"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 3. Fail-closed on excessive highlight clipping.
    let mut bad_clip = good_optics.clone();
    bad_clip["targets"][1]["ae"]["clipped_highlight_permille"] = serde_json::json!(85);
    std::fs::write(
        files_dir.join("optics.json"),
        serde_json::to_vec_pretty(&bad_clip).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-clip"));
    assert!(!res.status.success(), "excess highlight clipping must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr)
            .contains("clipped_highlight_permille 85 exceeds ceiling 30"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on out-of-bounds AWB gain.
    let mut bad_awb = good_optics.clone();
    bad_awb["targets"][0]["awb"]["gains_q8"] = serde_json::json!([912, 256, 308]);
    std::fs::write(
        files_dir.join("optics.json"),
        serde_json::to_vec_pretty(&bad_awb).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-awb"));
    assert!(!res.status.success(), "out-of-bounds AWB gain must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("awb.gains_q8[R] 912 outside 160..=768"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_optics;
    bad_min["targets"][0]["focus"]["sharpness"]["min"] = serde_json::json!(900);
    std::fs::write(
        files_dir.join("optics.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_clock_sync_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_clock = serde_json::json!({
        "targets": [
            {
                "label": "node-a",
                "lock_state": "locked",
                "residual_us": { "avg": 60, "p50": 55, "p90": 95, "p99": 120, "max": 160 },
                "rtt_us": { "avg": 2600, "p50": 2500, "p90": 3400, "p99": 4200, "max": 4800 },
                "drift_ppm_q8": -384,
                "trigger_skew_max_us": 180,
                "triggers_armed": 240,
                "triggers_missed": 0
            },
            {
                "label": "node-b",
                "lock_state": "locked",
                "residual_us": { "avg": 50, "p50": 45, "p90": 80, "p99": 100, "max": 140 },
                "rtt_us": { "avg": 2100, "p50": 2000, "p90": 2900, "p99": 3500, "max": 4100 },
                "drift_ppm_q8": 256,
                "trigger_skew_max_us": 140,
                "triggers_armed": 240,
                "triggers_missed": 0
            }
        ]
    });
    std::fs::write(
        files_dir.join("clock-sync.json"),
        serde_json::to_vec_pretty(&good_clock).expect("clock json"),
    )
    .expect("w clock");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/clock-sync-gate-proof.toml"),
        r#"version = 1
name = "clock-sync-gate-proof"
description = "Standalone multi-MCU clock-discipline & synchronized trigger gate proof."

[stages]
pick_clock = "gaia.tree.pick"
art_clock = "gaia.tree.artifact"
gate = "gaia.report.mcu-clock-sync-gate"
verify = "gaia.check.mcu-clock-sync-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick_clock.path" = "clock-sync.json"
"art_clock.kind" = "report"
"gate.product" = "clock-sync-gate-proof"
"gate.require_locked" = true
"gate.max_residual_p99_us" = 500
"gate.max_residual_us" = 1000
"gate.max_rtt_p99_us" = 25000
"gate.max_abs_drift_ppm_q8" = 25600
"gate.max_trigger_skew_us" = 500
"gate.max_triggers_missed" = 0
"gate.fail_on_violation" = true
"verify.require_locked" = true
"verify.max_residual_p99_us" = 500
"verify.max_residual_us" = 1000
"verify.max_rtt_p99_us" = 25000
"verify.max_abs_drift_ppm_q8" = 25600
"verify.max_trigger_skew_us" = 500
"verify.max_triggers_missed" = 0
"policy.product" = "clock-sync-gate-proof"
"policy.required_formats" = "gaia.mcu-clock-sync-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_clock.tree"
to = "art_clock.tree"

[[connects]]
from = "art_clock.artifact"
to = "gate.clock_sync_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick_clock.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "clock-sync-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "clock-sync-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean clock sync gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on holdover lock state.
    let mut bad_lock = good_clock.clone();
    bad_lock["targets"][0]["lock_state"] = serde_json::json!("holdover");
    std::fs::write(
        files_dir.join("clock-sync.json"),
        serde_json::to_vec_pretty(&bad_lock).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-holdover"));
    assert!(!res.status.success(), "holdover lock state must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("lock_state `holdover` is not `locked`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 3. Fail-closed on excess residual P99.
    let mut bad_res = good_clock.clone();
    bad_res["targets"][1]["residual_us"] =
        serde_json::json!({ "avg": 200, "p50": 180, "p90": 420, "p99": 620, "max": 780 });
    std::fs::write(
        files_dir.join("clock-sync.json"),
        serde_json::to_vec_pretty(&bad_res).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-res"));
    assert!(!res.status.success(), "excess residual p99 must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr)
            .contains("residual_us.p99 620us exceeds ceiling 500us"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on excess Q8.8 crystal drift magnitude.
    let mut bad_drift = good_clock.clone();
    bad_drift["targets"][0]["drift_ppm_q8"] = serde_json::json!(-32000);
    std::fs::write(
        files_dir.join("clock-sync.json"),
        serde_json::to_vec_pretty(&bad_drift).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-drift"));
    assert!(!res.status.success(), "excess drift must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("|drift_ppm_q8| 32000"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on excess trigger skew and missed trigger.
    let mut bad_trig = good_clock.clone();
    bad_trig["targets"][0]["trigger_skew_max_us"] = serde_json::json!(750);
    bad_trig["targets"][1]["triggers_missed"] = serde_json::json!(2);
    std::fs::write(
        files_dir.join("clock-sync.json"),
        serde_json::to_vec_pretty(&bad_trig).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-trig"));
    assert!(
        !res.status.success(),
        "excess trigger skew/missed must fail"
    );
    let trig_err = String::from_utf8_lossy(&res.stderr);
    assert!(
        trig_err.contains("trigger_skew_max_us 750us exceeds ceiling 500us"),
        "{trig_err}"
    );
    assert!(
        trig_err.contains("triggers_missed 2 exceeds ceiling 0"),
        "{trig_err}"
    );

    // 6. Fail-closed on forbidden `min` key.
    let mut bad_min = good_clock;
    bad_min["targets"][0]["residual_us"]["min"] = serde_json::json!(10);
    std::fs::write(
        files_dir.join("clock-sync.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_frame_budget_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_budget = serde_json::json!({
        "targets": [
            {
                "label": "cam-front",
                "target_period_us": 33333,
                "total_us": { "avg": 16800, "p50": 16200, "p90": 20400, "p99": 22900, "max": 24800 },
                "detect_us": { "avg": 5100, "p50": 4900, "p90": 5800, "p99": 6200, "max": 6400 },
                "deadline_overruns": 0,
                "frames_total": 3000,
                "shed_discovery_count": 0,
                "shed_encode_count": 0,
                "camera_fault_state": "healthy",
                "active_fault_mask": 0,
                "sticky_fault_mask": 0,
                "recovery_attempts": 0
            },
            {
                "label": "cam-rear",
                "target_period_us": 33333,
                "total_us": { "avg": 15200, "p50": 14800, "p90": 18200, "p99": 20100, "max": 22400 },
                "detect_us": { "avg": 4800, "p50": 4600, "p90": 5400, "p99": 5900, "max": 6100 },
                "deadline_overruns": 0,
                "frames_total": 3000,
                "shed_discovery_count": 0,
                "shed_encode_count": 1,
                "camera_fault_state": "healthy",
                "active_fault_mask": "0x0000",
                "sticky_fault_mask": "0x0000",
                "recovery_attempts": 0
            }
        ]
    });
    std::fs::write(
        files_dir.join("frame-budget.json"),
        serde_json::to_vec_pretty(&good_budget).expect("budget json"),
    )
    .expect("w budget");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/frame-budget-gate-proof.toml"),
        r#"version = 1
name = "frame-budget-gate-proof"
description = "Standalone VSYNC frame-budget & fault-free camera gate proof."

[stages]
pick_budget = "gaia.tree.pick"
art_budget = "gaia.tree.artifact"
gate = "gaia.report.mcu-frame-budget-gate"
verify = "gaia.check.mcu-frame-budget-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick_budget.path" = "frame-budget.json"
"art_budget.kind" = "report"
"gate.product" = "frame-budget-gate-proof"
"gate.max_detect_us" = 12000
"gate.max_total_us" = 33333
"gate.max_overrun_permille" = 5
"gate.require_healthy_camera" = true
"gate.require_zero_active_faults" = true
"gate.max_recovery_attempts" = 0
"gate.fail_on_violation" = true
"verify.max_detect_us" = 12000
"verify.max_total_us" = 33333
"verify.max_overrun_permille" = 5
"verify.require_healthy_camera" = true
"verify.require_zero_active_faults" = true
"verify.max_recovery_attempts" = 0
"policy.product" = "frame-budget-gate-proof"
"policy.required_formats" = "gaia.mcu-frame-budget-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_budget.tree"
to = "art_budget.tree"

[[connects]]
from = "art_budget.artifact"
to = "gate.frame_budget_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick_budget.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "frame-budget-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "frame-budget-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean frame-budget gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on detect_us.max / total_us.max overrun.
    let mut bad_lat = good_budget.clone();
    bad_lat["targets"][0]["total_us"]["max"] = serde_json::json!(36000);
    bad_lat["targets"][0]["detect_us"]["max"] = serde_json::json!(14500);
    std::fs::write(
        files_dir.join("frame-budget.json"),
        serde_json::to_vec_pretty(&bad_lat).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-lat"));
    assert!(!res.status.success(), "excess total/detect must fail");
    let err_lat = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_lat.contains("detect_us.max 14500us exceeds ceiling 12000us"),
        "{err_lat}"
    );
    assert!(
        err_lat.contains("total_us.max 36000us exceeds ceiling 33333us"),
        "{err_lat}"
    );

    // 3. Fail-closed on deadline overrun permille.
    let mut bad_ovr = good_budget.clone();
    bad_ovr["targets"][1]["deadline_overruns"] = serde_json::json!(30);
    std::fs::write(
        files_dir.join("frame-budget.json"),
        serde_json::to_vec_pretty(&bad_ovr).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-ovr"));
    assert!(!res.status.success(), "excess overrun permille must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr)
            .contains("overrun_permille 10 (1.0%) exceeds ceiling 5 (0.5%)"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on camera fault state, active fault bitmask, and recovery attempts.
    let mut bad_cam = good_budget.clone();
    bad_cam["targets"][0]["camera_fault_state"] = serde_json::json!("latched_fault");
    bad_cam["targets"][0]["active_fault_mask"] = serde_json::json!(0x0005);
    bad_cam["targets"][0]["recovery_attempts"] = serde_json::json!(3);
    std::fs::write(
        files_dir.join("frame-budget.json"),
        serde_json::to_vec_pretty(&bad_cam).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-cam"));
    assert!(!res.status.success(), "faulted camera must fail");
    let err_cam = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_cam.contains("camera_fault_state `latched_fault` is not `healthy`"),
        "{err_cam}"
    );
    assert!(
        err_cam.contains("active_fault_mask 0x0005 (csi_timeout,green_stall) is non-zero"),
        "{err_cam}"
    );
    assert!(
        err_cam.contains("recovery_attempts 3 exceeds ceiling 0"),
        "{err_cam}"
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_budget;
    bad_min["targets"][0]["detect_us"]["min"] = serde_json::json!(1200);
    std::fs::write(
        files_dir.join("frame-budget.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_ota_rollout_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_rollout = serde_json::json!({
        "targets": [
            {
                "label": "node-a",
                "phase": "commit",
                "slot_state": "confirmed",
                "boot_attempt": 1,
                "max_trial_boots": 3,
                "uptime_ms": 45000,
                "required_uptime_ms": 30000,
                "healthy_ticks": 30,
                "required_healthy_ticks": 20,
                "rollback_reason": "none",
                "staged_image_crc32c": "89abcdef"
            },
            {
                "label": "node-b",
                "phase": "commit",
                "slot_state": "confirmed",
                "boot_attempt": 1,
                "max_trial_boots": 3,
                "uptime_ms": 48000,
                "required_uptime_ms": 30000,
                "healthy_ticks": 32,
                "required_healthy_ticks": 20,
                "rollback_reason": "none",
                "staged_image_crc32c": "0x89ABCDEF"
            }
        ]
    });
    std::fs::write(
        files_dir.join("ota-rollout.json"),
        serde_json::to_vec_pretty(&good_rollout).expect("rollout json"),
    )
    .expect("w rollout");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/ota-rollout-gate-proof.toml"),
        r#"version = 1
name = "ota-rollout-gate-proof"
description = "Standalone Canary-to-Fleet A/B OTA rollout readiness gate proof."

[stages]
pick_rollout = "gaia.tree.pick"
art_rollout = "gaia.tree.artifact"
gate = "gaia.report.mcu-ota-rollout-gate"
verify = "gaia.check.mcu-ota-rollout-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick_rollout.path" = "ota-rollout.json"
"art_rollout.kind" = "report"
"gate.product" = "ota-rollout-gate-proof"
"gate.require_confirmed" = true
"gate.require_zero_rollbacks" = true
"gate.max_boot_attempts" = 3
"gate.fail_on_violation" = true
"verify.require_confirmed" = true
"verify.require_zero_rollbacks" = true
"verify.max_boot_attempts" = 3
"policy.product" = "ota-rollout-gate-proof"
"policy.required_formats" = "gaia.mcu-ota-rollout-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick_rollout.tree"
to = "art_rollout.tree"

[[connects]]
from = "art_rollout.artifact"
to = "gate.ota_rollout_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick_rollout.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "ota-rollout-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "ota-rollout-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean OTA rollout gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on rolled_back + camera_latched_fault + boot loop exhaustion.
    let mut bad_rb = good_rollout.clone();
    bad_rb["targets"][0]["phase"] = serde_json::json!("abort_rollback");
    bad_rb["targets"][0]["slot_state"] = serde_json::json!("rolled_back");
    bad_rb["targets"][0]["boot_attempt"] = serde_json::json!(4);
    bad_rb["targets"][0]["rollback_reason"] = serde_json::json!("camera_latched_fault");
    std::fs::write(
        files_dir.join("ota-rollout.json"),
        serde_json::to_vec_pretty(&bad_rb).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-rb"));
    assert!(!res.status.success(), "rollback must fail");
    let err_rb = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_rb.contains("slot_state `rolled_back` is not `confirmed`"),
        "{err_rb}"
    );
    assert!(err_rb.contains("camera_latched_fault"), "{err_rb}");
    assert!(
        err_rb.contains("boot_attempt 4 exceeds max_trial_boots 3"),
        "{err_rb}"
    );

    // 3. Fail-closed on insufficient soak uptime and healthy ticks.
    let mut bad_soak = good_rollout.clone();
    bad_soak["targets"][1]["uptime_ms"] = serde_json::json!(12000);
    bad_soak["targets"][1]["healthy_ticks"] = serde_json::json!(8);
    std::fs::write(
        files_dir.join("ota-rollout.json"),
        serde_json::to_vec_pretty(&bad_soak).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-soak"));
    assert!(!res.status.success(), "short soak must fail");
    let err_soak = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_soak.contains("uptime_ms 12000ms below required_uptime_ms 30000ms"),
        "{err_soak}"
    );
    assert!(
        err_soak.contains("healthy_ticks 8 below required_healthy_ticks 20"),
        "{err_soak}"
    );

    // 4. Fail-closed on zero staged_image_crc32c.
    let mut bad_crc = good_rollout.clone();
    bad_crc["targets"][0]["staged_image_crc32c"] = serde_json::json!("00000000");
    std::fs::write(
        files_dir.join("ota-rollout.json"),
        serde_json::to_vec_pretty(&bad_crc).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-crc"));
    assert!(!res.status.success(), "zero crc must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("staged_image_crc32c must be non-zero"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_rollout;
    bad_min["targets"][0]["min_uptime_ms"] = serde_json::json!(5000);
    std::fs::write(
        files_dir.join("ota-rollout.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_watchdog_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_wdt = serde_json::json!({
        "targets": [
            {
                "label": "node-b",
                "hung_critical_mask": 0,
                "wdt_starvation_events": 0,
                "soak_duration_ms": 120000,
                "tasks": [
                    {
                        "name": "telemetry",
                        "critical": false,
                        "timeout_ms": 2000,
                        "heartbeat_gap_ms": { "avg_ms": 480, "p50_ms": 470, "p90_ms": 620, "p99_ms": 840, "max_ms": 960 },
                        "overdue_count": 0
                    },
                    {
                        "name": "capture",
                        "critical": true,
                        "timeout_ms": 500,
                        "heartbeat_gap_ms": { "avg_ms": 110, "p50_ms": 100, "p90_ms": 180, "p99_ms": 250, "max_ms": 310 },
                        "overdue_count": 0
                    }
                ]
            },
            {
                "label": "node-a",
                "hung_critical_mask": 0,
                "wdt_starvation_events": 0,
                "soak_duration_ms": 90000,
                "tasks": [
                    {
                        "name": "detect",
                        "critical": true,
                        "timeout_ms": 400,
                        "heartbeat_gap_ms": { "avg_ms": 90, "p50_ms": 85, "p90_ms": 160, "p99_ms": 210, "max_ms": 260 },
                        "overdue_count": 0
                    }
                ]
            }
        ]
    });
    std::fs::write(
        files_dir.join("watchdog.json"),
        serde_json::to_vec_pretty(&good_wdt).expect("wdt json"),
    )
    .expect("w watchdog.json");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/watchdog-gate-proof.toml"),
        r#"version = 1
name = "watchdog-gate-proof"
description = "Standalone multi-task cooperative watchdog & soak readiness gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-watchdog-gate"
verify = "gaia.check.mcu-watchdog-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "watchdog.json"
"art.kind" = "report"
"gate.product" = "wdt-proof"
"gate.require_zero_starvations" = true
"gate.require_zero_hung_critical" = true
"gate.max_critical_utilization_permille" = 800
"gate.required_soak_duration_ms" = 60000
"gate.fail_on_violation" = true
"verify.require_zero_starvations" = true
"verify.require_zero_hung_critical" = true
"verify.max_critical_utilization_permille" = 800
"verify.required_soak_duration_ms" = 60000
"policy.product" = "wdt-proof"
"policy.required_formats" = "gaia.mcu-watchdog-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.watchdog_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "watchdog-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "watchdog-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean watchdog gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on WDT starvation + hung critical task mask.
    let mut bad_hung = good_wdt.clone();
    bad_hung["targets"][0]["wdt_starvation_events"] = serde_json::json!(1);
    bad_hung["targets"][0]["hung_critical_mask"] = serde_json::json!(4);
    std::fs::write(
        files_dir.join("watchdog.json"),
        serde_json::to_vec_pretty(&bad_hung).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-hung"));
    assert!(!res.status.success(), "starvation/hung must fail");
    let err_hung = String::from_utf8_lossy(&res.stderr);
    assert!(err_hung.contains("WDT starvation event"), "{err_hung}");
    assert!(
        err_hung.contains("hung_critical_mask 0x00000004"),
        "{err_hung}"
    );

    // 3. Fail-closed on critical utilization > ceiling + short soak duration.
    let mut bad_util = good_wdt.clone();
    bad_util["targets"][1]["soak_duration_ms"] = serde_json::json!(30000);
    bad_util["targets"][1]["tasks"][0]["heartbeat_gap_ms"]["max_ms"] = serde_json::json!(360);
    std::fs::write(
        files_dir.join("watchdog.json"),
        serde_json::to_vec_pretty(&bad_util).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-util"));
    assert!(!res.status.success(), "util/soak must fail");
    let err_util = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_util.contains("utilization 90.0% (360/400 ms) exceeds ceiling 80.0%"),
        "{err_util}"
    );
    assert!(
        err_util.contains("soak_duration_ms 30000ms below required_soak_duration_ms 60000ms"),
        "{err_util}"
    );

    // 4. Fail-closed on non-monotonic heartbeat_gap_ms.
    let mut bad_mono = good_wdt.clone();
    bad_mono["targets"][0]["tasks"][1]["heartbeat_gap_ms"]["p99_ms"] = serde_json::json!(400);
    std::fs::write(
        files_dir.join("watchdog.json"),
        serde_json::to_vec_pretty(&bad_mono).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mono"));
    assert!(!res.status.success(), "non-monotonic gap must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("non-monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_wdt;
    bad_min["targets"][0]["tasks"][0]["heartbeat_gap_ms"]["min_ms"] = serde_json::json!(5);
    std::fs::write(
        files_dir.join("watchdog.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_thermal_power_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_thm = serde_json::json!({
        "targets": [
            {
                "label": "node-b",
                "zone": "warm",
                "temp_c_x10": { "avg": 595, "p50": 590, "p90": 620, "p99": 635, "max": 645 },
                "power_mw": { "avg": 2600, "p50": 2550, "p90": 2800, "p99": 2950, "max": 3100 },
                "ambient_c_x10": 240,
                "time_in_throttle_ms": 3000,
                "soak_duration_ms": 120000,
                "critical_entries": 0
            },
            {
                "label": "node-a",
                "zone": "nominal",
                "temp_c_x10": { "avg": 510, "p50": 505, "p90": 530, "p99": 545, "max": 560 },
                "power_mw": { "avg": 2100, "p50": 2050, "p90": 2300, "p99": 2400, "max": 2500 },
                "ambient_c_x10": 235,
                "time_in_throttle_ms": 0,
                "soak_duration_ms": 90000,
                "critical_entries": 0
            }
        ]
    });
    std::fs::write(
        files_dir.join("thermal-power.json"),
        serde_json::to_vec_pretty(&good_thm).expect("thm json"),
    )
    .expect("w thermal-power.json");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/thermal-power-gate-proof.toml"),
        r#"version = 1
name = "thermal-power-gate-proof"
description = "Standalone SoC thermal & power-envelope readiness gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-thermal-power-gate"
verify = "gaia.check.mcu-thermal-power-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "thermal-power.json"
"art.kind" = "report"
"gate.product" = "thermal-proof"
"gate.max_temp_c_x10" = 780
"gate.max_power_mw" = 4500
"gate.max_throttle_permille" = 100
"gate.require_zero_critical_entries" = true
"gate.required_soak_duration_ms" = 60000
"gate.fail_on_violation" = true
"verify.max_temp_c_x10" = 780
"verify.max_power_mw" = 4500
"verify.max_throttle_permille" = 100
"verify.require_zero_critical_entries" = true
"verify.required_soak_duration_ms" = 60000
"policy.product" = "thermal-proof"
"policy.required_formats" = "gaia.mcu-thermal-power-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.thermal_power_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "thermal-power-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "thermal-power-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean thermal/power gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on over-temp + over-power + critical entry.
    let mut bad_crit = good_thm.clone();
    bad_crit["targets"][0]["zone"] = serde_json::json!("critical");
    bad_crit["targets"][0]["temp_c_x10"]["max"] = serde_json::json!(835);
    bad_crit["targets"][0]["power_mw"]["max"] = serde_json::json!(5200);
    bad_crit["targets"][0]["critical_entries"] = serde_json::json!(1);
    std::fs::write(
        files_dir.join("thermal-power.json"),
        serde_json::to_vec_pretty(&bad_crit).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-crit"));
    assert!(!res.status.success(), "critical thermal/power must fail");
    let err_crit = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_crit.contains("max temp 83.5C exceeds ceiling 78.0C"),
        "{err_crit}"
    );
    assert!(
        err_crit.contains("max power 5200mW exceeds ceiling 4500mW"),
        "{err_crit}"
    );
    assert!(
        err_crit.contains("entered critical thermal zone"),
        "{err_crit}"
    );

    // 3. Fail-closed on excessive throttle ratio + short soak duration.
    let mut bad_thr = good_thm.clone();
    bad_thr["targets"][0]["time_in_throttle_ms"] = serde_json::json!(15000);
    bad_thr["targets"][0]["soak_duration_ms"] = serde_json::json!(30000);
    std::fs::write(
        files_dir.join("thermal-power.json"),
        serde_json::to_vec_pretty(&bad_thr).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-thr"));
    assert!(!res.status.success(), "throttle/soak must fail");
    let err_thr = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_thr.contains("throttle ratio 50.0% (15000/30000 ms) exceeds ceiling 10.0%"),
        "{err_thr}"
    );
    assert!(
        err_thr.contains("soak_duration_ms 30000ms below required_soak_duration_ms 60000ms"),
        "{err_thr}"
    );

    // 4. Fail-closed on non-monotonic signed temp_c_x10.
    let mut bad_mono = good_thm.clone();
    bad_mono["targets"][0]["temp_c_x10"]["p99"] = serde_json::json!(680);
    std::fs::write(
        files_dir.join("thermal-power.json"),
        serde_json::to_vec_pretty(&bad_mono).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mono"));
    assert!(!res.status.success(), "non-monotonic temp must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("temp_c_x10 is non-monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_thm;
    bad_min["targets"][0]["temp_c_x10"]["min_c_x10"] = serde_json::json!(350);
    std::fs::write(
        files_dir.join("thermal-power.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_nvram_health_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_nv = serde_json::json!({
        "targets": [
            {
                "label": "node-a",
                "slot_capacity": 32,
                "valid_records": 12,
                "corrupt_discarded": 0,
                "wraps": 1,
                "boot_events": 3,
                "wdt_starve_events": 0,
                "camera_fault_events": 1,
                "thermal_critical_events": 0,
                "ota_rollback_events": 0,
                "link_failover_events": 0
            },
            {
                "label": "node-b",
                "capacity": 32,
                "valid": 5,
                "corrupt_discarded": 0,
                "wrap_count": 0,
                "events": [
                    { "seq": 1, "kind": "boot", "code": 0, "flags": 0, "uptime_ms": 40, "arg0": 0, "arg1": 0 },
                    { "seq": 2, "kind": "ota_confirm", "code": 0, "flags": 0, "uptime_ms": 100, "arg0": 0, "arg1": 0 },
                    { "seq": 3, "kind": "calib_saved", "code": 0, "flags": 0, "uptime_ms": 200, "arg0": 0, "arg1": 0 },
                    { "seq": 4, "kind": "link_failover", "code": 1, "flags": 0, "uptime_ms": 500, "arg0": 0, "arg1": 0 },
                    { "seq": 5, "kind": "custom", "code": 7, "flags": 0, "uptime_ms": 900, "arg0": 0, "arg1": 0 }
                ]
            }
        ]
    });
    std::fs::write(
        files_dir.join("nvram-health.json"),
        serde_json::to_vec_pretty(&good_nv).expect("nv json"),
    )
    .expect("w nv");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w component");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/nvram-health-gate-proof.toml"),
        r#"version = 1
name = "nvram-health-gate-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-nvram-health-gate"
verify = "gaia.check.mcu-nvram-health-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "nvram-health.json"
"art.kind" = "report"
"gate.product" = "nvram-demo"
"gate.require_zero_corrupt" = true
"gate.require_zero_wdt_starves" = true
"gate.require_zero_thermal_critical" = true
"gate.require_zero_ota_rollbacks" = true
"gate.max_camera_fault_events" = 1
"gate.max_link_failover_events" = 2
"gate.fail_on_violation" = true
"verify.require_zero_corrupt" = true
"verify.require_zero_wdt_starves" = true
"verify.require_zero_thermal_critical" = true
"verify.require_zero_ota_rollbacks" = true
"verify.max_camera_fault_events" = 1
"verify.max_link_failover_events" = 2
"policy.product" = "nvram-demo"
"policy.required_formats" = "gaia.mcu-nvram-health-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.nvram_health_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "nvram-health-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "nvram-health-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean NVRAM health gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on corrupt slot, WDT starve, thermal critical, and OTA rollback.
    let mut bad_zero = good_nv.clone();
    bad_zero["targets"][0]["corrupt_discarded"] = serde_json::json!(1);
    bad_zero["targets"][0]["wdt_starve_events"] = serde_json::json!(1);
    bad_zero["targets"][0]["thermal_critical_events"] = serde_json::json!(2);
    bad_zero["targets"][0]["ota_rollback_events"] = serde_json::json!(1);
    std::fs::write(
        files_dir.join("nvram-health.json"),
        serde_json::to_vec_pretty(&bad_zero).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-zero"));
    assert!(!res.status.success(), "critical NVRAM events must fail");
    let err_zero = String::from_utf8_lossy(&res.stderr);
    assert!(err_zero.contains("corrupt_discarded"), "{err_zero}");
    assert!(err_zero.contains("wdt_starve_events"), "{err_zero}");
    assert!(err_zero.contains("thermal_critical_events"), "{err_zero}");
    assert!(err_zero.contains("ota_rollback_events"), "{err_zero}");

    // 3. Fail-closed on camera_fault_events and link_failover_events exceeding ceilings.
    let mut bad_ceil = good_nv.clone();
    bad_ceil["targets"][0]["camera_fault_events"] = serde_json::json!(2);
    bad_ceil["targets"][0]["link_failover_events"] = serde_json::json!(3);
    std::fs::write(
        files_dir.join("nvram-health.json"),
        serde_json::to_vec_pretty(&bad_ceil).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-ceil"));
    assert!(!res.status.success(), "ceiling violations must fail");
    let err_ceil = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_ceil.contains("camera_fault_events (2) exceeds ceiling (1)"),
        "{err_ceil}"
    );
    assert!(
        err_ceil.contains("link_failover_events (3) exceeds ceiling (2)"),
        "{err_ceil}"
    );

    // 4. Fail-closed on valid_records > slot_capacity.
    let mut bad_cap = good_nv.clone();
    bad_cap["targets"][0]["valid_records"] = serde_json::json!(33);
    std::fs::write(
        files_dir.join("nvram-health.json"),
        serde_json::to_vec_pretty(&bad_cap).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-cap"));
    assert!(
        !res.status.success(),
        "valid_records > slot_capacity must fail"
    );
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("exceeds slot_capacity"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_nv;
    bad_min["targets"][0]["min_slot"] = serde_json::json!(0);
    std::fs::write(
        files_dir.join("nvram-health.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_alert_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_alerts = serde_json::json!({
        "targets": [
            {
                "label": "node-a",
                "healthy_for_production": true,
                "highest_severity": "none",
                "alert_bitmask": 0,
                "fatal_count": 0,
                "critical_count": 0,
                "warning_count": 0,
                "alerts": []
            },
            {
                "label": "node-b",
                "healthy_for_production": true,
                "highest_severity": "warning",
                "alert_bitmask": 2304,
                "alerts": [
                    { "code": "clock_unlocked", "severity": "warning", "subsystem": "clock", "value": 1 },
                    { "code": "awb_unsettled", "severity": "info", "subsystem": "awb", "value": 5200 }
                ]
            }
        ]
    });
    std::fs::write(
        files_dir.join("alerts.json"),
        serde_json::to_vec_pretty(&good_alerts).expect("alerts json"),
    )
    .expect("w alerts");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w component");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/alert-gate-proof.toml"),
        r#"version = 1
name = "alert-gate-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-alert-gate"
verify = "gaia.check.mcu-alert-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "alerts.json"
"art.kind" = "report"
"gate.product" = "alert-demo"
"gate.require_healthy_for_production" = true
"gate.require_zero_fatal" = true
"gate.require_zero_critical" = true
"gate.max_warning_count" = 1
"gate.forbidden_alert_mask" = 15
"gate.fail_on_violation" = true
"verify.require_healthy_for_production" = true
"verify.require_zero_fatal" = true
"verify.require_zero_critical" = true
"verify.max_warning_count" = 1
"verify.forbidden_alert_mask" = 15
"policy.product" = "alert-demo"
"policy.required_formats" = "gaia.mcu-alert-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.alerts_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "alert-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "alert-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean alert gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on unhealthy + fatal + critical + forbidden_alert_mask overlap.
    let mut bad_sev = good_alerts.clone();
    bad_sev["targets"][0]["healthy_for_production"] = serde_json::json!(false);
    bad_sev["targets"][0]["highest_severity"] = serde_json::json!("fatal");
    bad_sev["targets"][0]["alert_bitmask"] = serde_json::json!(9);
    bad_sev["targets"][0]["fatal_count"] = serde_json::json!(1);
    bad_sev["targets"][0]["critical_count"] = serde_json::json!(1);
    std::fs::write(
        files_dir.join("alerts.json"),
        serde_json::to_vec_pretty(&bad_sev).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-sev"));
    assert!(
        !res.status.success(),
        "fatal/critical/mask alerts must fail"
    );
    let err_sev = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_sev.contains("healthy_for_production is false"),
        "{err_sev}"
    );
    assert!(err_sev.contains("fatal diagnostic alert"), "{err_sev}");
    assert!(err_sev.contains("critical diagnostic alert"), "{err_sev}");
    assert!(err_sev.contains("forbidden_alert_mask"), "{err_sev}");

    // 3. Fail-closed on warning_count exceeding ceiling.
    let mut bad_warn = good_alerts.clone();
    bad_warn["targets"][0]["highest_severity"] = serde_json::json!("warning");
    bad_warn["targets"][0]["warning_count"] = serde_json::json!(2);
    std::fs::write(
        files_dir.join("alerts.json"),
        serde_json::to_vec_pretty(&bad_warn).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-warn"));
    assert!(!res.status.success(), "excess warning_count must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("warning_count (2) exceeds ceiling (1)"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on forbidden `min` key.
    let mut bad_min = good_alerts;
    bad_min["targets"][0]["min_severity"] = serde_json::json!("info");
    std::fs::write(
        files_dir.join("alerts.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_calib_session_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_calib = serde_json::json!({
        "targets": [
            {
                "label": "cam-a",
                "grid_mask": 17592186044415_u64,
                "cells_covered": 44,
                "shots_accepted": 40,
                "scale_mask": 7,
                "tilt_mask": 15,
                "reprojection_rms_mpx": 165,
                "reprojection_max_mpx": 410,
                "fx_x10": 6100,
                "fy_x10": 6095,
                "k1_x10000": -1980,
                "k2_x10000": 380,
                "converged": true
            },
            {
                "label": "cam-b",
                "grid_mask": "0x0000ffffffff",
                "cells_covered": 32,
                "shots_accepted": 30,
                "scale_mask": "0x7",
                "tilt_mask": "0xf",
                "reprojection_rms_mpx": 210,
                "reprojection_max_mpx": 540,
                "fx_x10": 6125,
                "fy_x10": 6118,
                "k1_x10000": -2150,
                "k2_x10000": 420,
                "converged": true
            }
        ]
    });
    std::fs::write(
        files_dir.join("calib-session.json"),
        serde_json::to_vec_pretty(&good_calib).expect("calib json"),
    )
    .expect("w calib");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w component");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/calib-session-gate-proof.toml"),
        r#"version = 1
name = "calib-session-gate-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-calib-session-gate"
verify = "gaia.check.mcu-calib-session-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "calib-session.json"
"art.kind" = "report"
"gate.product" = "calib-demo"
"gate.required_cells_covered" = 24
"gate.required_shots" = 24
"gate.require_all_scales" = true
"gate.require_all_tilts" = true
"gate.max_reprojection_rms_mpx" = 350
"gate.max_reprojection_max_mpx" = 900
"gate.require_converged" = true
"gate.fail_on_violation" = true
"verify.required_cells_covered" = 24
"verify.required_shots" = 24
"verify.require_all_scales" = true
"verify.require_all_tilts" = true
"verify.max_reprojection_rms_mpx" = 350
"verify.max_reprojection_max_mpx" = 900
"verify.require_converged" = true
"policy.product" = "calib-demo"
"policy.required_formats" = "gaia.mcu-calib-session-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.calib_session_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "calib-session-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "calib-session-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean calib-session gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on insufficient cells/shots, missing scale/tilt diversity, and unconverged solve.
    let mut bad_cov = good_calib.clone();
    bad_cov["targets"][0]["grid_mask"] = serde_json::json!(0xffff_u64);
    bad_cov["targets"][0]["cells_covered"] = serde_json::json!(16);
    bad_cov["targets"][0]["shots_accepted"] = serde_json::json!(12);
    bad_cov["targets"][0]["scale_mask"] = serde_json::json!(3);
    bad_cov["targets"][0]["tilt_mask"] = serde_json::json!(5);
    bad_cov["targets"][0]["converged"] = serde_json::json!(false);
    std::fs::write(
        files_dir.join("calib-session.json"),
        serde_json::to_vec_pretty(&bad_cov).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-cov"));
    assert!(
        !res.status.success(),
        "insufficient coverage/diversity/unconverged must fail"
    );
    let err_cov = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_cov.contains("below required_cells_covered"),
        "{err_cov}"
    );
    assert!(err_cov.contains("below required_shots"), "{err_cov}");
    assert!(
        err_cov.contains("missing required scale buckets"),
        "{err_cov}"
    );
    assert!(
        err_cov.contains("missing required tilt quadrants"),
        "{err_cov}"
    );
    assert!(err_cov.contains("did not converge"), "{err_cov}");

    // 3. Fail-closed on excessive reprojection RMS and MAX errors.
    let mut bad_reproj = good_calib.clone();
    bad_reproj["targets"][0]["reprojection_rms_mpx"] = serde_json::json!(420);
    bad_reproj["targets"][0]["reprojection_max_mpx"] = serde_json::json!(1120);
    std::fs::write(
        files_dir.join("calib-session.json"),
        serde_json::to_vec_pretty(&bad_reproj).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-reproj"));
    assert!(!res.status.success(), "excessive reprojection must fail");
    let err_reproj = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_reproj.contains("reprojection_rms 0.420px exceeds ceiling 0.350px"),
        "{err_reproj}"
    );
    assert!(
        err_reproj.contains("reprojection_max 1.120px exceeds ceiling 0.900px"),
        "{err_reproj}"
    );

    // 4. Fail-closed on popcount mismatch and 48-bit mask overflow.
    let mut bad_pop = good_calib.clone();
    bad_pop["targets"][0]["cells_covered"] = serde_json::json!(40);
    std::fs::write(
        files_dir.join("calib-session.json"),
        serde_json::to_vec_pretty(&bad_pop).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pop"));
    assert!(!res.status.success(), "popcount mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("does not match grid_mask popcount"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    let mut bad_mask = good_calib.clone();
    bad_mask["targets"][0]["grid_mask"] = serde_json::json!("0x0001000000000000");
    bad_mask["targets"][0]["cells_covered"] = serde_json::json!(1);
    std::fs::write(
        files_dir.join("calib-session.json"),
        serde_json::to_vec_pretty(&bad_mask).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mask"));
    assert!(!res.status.success(), "48-bit mask overflow must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("exceeds 48-bit 8x6 mask ceiling"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_calib;
    bad_min["targets"][0]["min_shots"] = serde_json::json!(10);
    std::fs::write(
        files_dir.join("calib-session.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_power_rails_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_rails = serde_json::json!({
        "targets": [
            {
                "label": "node-a",
                "total_power_mw": 3450,
                "poe_class_budget_mw": 12950,
                "faulted_rail_mask": 0,
                "brownout_imminent": false,
                "brownout_events": 0,
                "rails": [
                    {
                        "name": "5V_IN",
                        "critical": true,
                        "nominal_mv": 5000,
                        "lowest_mv": 4940,
                        "peak_mv": 5040,
                        "undervolt_floor_mv": 4750,
                        "overvolt_ceiling_mv": 5250,
                        "power_mw": { "avg": 3400, "p50": 3380, "p90": 3510, "p99": 3580, "max": 3620 },
                        "health": "nominal"
                    }
                ]
            },
            {
                "label": "node-b",
                "total_power_mw": 4120,
                "poe_class_budget_mw": 12950,
                "faulted_rail_mask": "0x00000000",
                "brownout_imminent": false,
                "brownout_events": 0,
                "rails": [
                    {
                        "name": "3V3_SOC",
                        "critical": true,
                        "nominal_mv": 3300,
                        "lowest_mv": 3240,
                        "peak_mv": 3330,
                        "undervolt_floor_mv": 3135,
                        "overvolt_ceiling_mv": 3465,
                        "power_mw": { "avg": 1720, "p50": 1700, "p90": 1820, "p99": 1890, "max": 1920 },
                        "health": "nominal"
                    },
                    {
                        "name": "5V_IN",
                        "critical": true,
                        "nominal_mv": 5000,
                        "lowest_mv": 4910,
                        "peak_mv": 5060,
                        "undervolt_floor_mv": 4750,
                        "overvolt_ceiling_mv": 5250,
                        "power_mw": { "avg": 2150, "p50": 2120, "p90": 2250, "p99": 2340, "max": 2400 },
                        "health": "nominal"
                    }
                ]
            }
        ]
    });
    std::fs::write(
        files_dir.join("power-rails.json"),
        serde_json::to_vec_pretty(&good_rails).expect("rails json"),
    )
    .expect("w rails");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w component");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/power-rails-gate-proof.toml"),
        r#"version = 1
name = "power-rails-gate-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-power-rails-gate"
verify = "gaia.check.mcu-power-rails-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "power-rails.json"
"art.kind" = "report"
"gate.product" = "rails-demo"
"gate.max_poe_utilization_permille" = 850
"gate.require_zero_faulted_rails" = true
"gate.require_zero_brownouts" = true
"gate.fail_on_violation" = true
"verify.max_poe_utilization_permille" = 850
"verify.require_zero_faulted_rails" = true
"verify.require_zero_brownouts" = true
"policy.product" = "rails-demo"
"policy.required_formats" = "gaia.mcu-power-rails-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.power_rails_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "power-rails-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "power-rails-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean power-rails gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on PoE budget overrun, non-zero faulted mask, brownout events, and faulted health.
    let mut bad_poe = good_rails.clone();
    bad_poe["targets"][0]["total_power_mw"] = serde_json::json!(11500);
    bad_poe["targets"][0]["faulted_rail_mask"] = serde_json::json!("0x00000001");
    bad_poe["targets"][0]["brownout_events"] = serde_json::json!(1);
    bad_poe["targets"][0]["brownout_imminent"] = serde_json::json!(true);
    bad_poe["targets"][0]["rails"][0]["health"] = serde_json::json!("brownout");
    std::fs::write(
        files_dir.join("power-rails.json"),
        serde_json::to_vec_pretty(&bad_poe).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-poe"));
    assert!(!res.status.success(), "PoE/fault/brownout must fail");
    let err_poe = String::from_utf8_lossy(&res.stderr);
    assert!(err_poe.contains("PoE utilization"), "{err_poe}");
    assert!(err_poe.contains("faulted_rail_mask"), "{err_poe}");
    assert!(err_poe.contains("brownout event"), "{err_poe}");
    assert!(err_poe.contains("brownout_imminent=true"), "{err_poe}");
    assert!(err_poe.contains("health is `brownout`"), "{err_poe}");

    // 3. Fail-closed on per-rail undervolt droop & overvolt spike.
    let mut bad_v = good_rails.clone();
    bad_v["targets"][1]["rails"][0]["lowest_mv"] = serde_json::json!(3020);
    bad_v["targets"][1]["rails"][1]["peak_mv"] = serde_json::json!(5340);
    std::fs::write(
        files_dir.join("power-rails.json"),
        serde_json::to_vec_pretty(&bad_v).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-v"));
    assert!(!res.status.success(), "undervolt/overvolt must fail");
    let err_v = String::from_utf8_lossy(&res.stderr);
    assert!(err_v.contains("below undervolt_floor_mv"), "{err_v}");
    assert!(err_v.contains("exceeds overvolt_ceiling_mv"), "{err_v}");

    // 4. Fail-closed on non-monotonic power_mw window.
    let mut bad_win = good_rails.clone();
    bad_win["targets"][0]["rails"][0]["power_mw"]["p99"] = serde_json::json!(3700);
    std::fs::write(
        files_dir.join("power-rails.json"),
        serde_json::to_vec_pretty(&bad_win).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-win"));
    assert!(!res.status.success(), "non-monotonic power_mw must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("not monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_rails;
    bad_min["targets"][0]["rails"][0]["min_mv"] = serde_json::json!(4900);
    std::fs::write(
        files_dir.join("power-rails.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_fleet_peers_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_peers = serde_json::json!({
        "capacity": 8,
        "online_peers": 3,
        "degraded_peers": 0,
        "degraded_mask": 0,
        "stale_evicted": 0,
        "dropped_full": 0,
        "coordinator_id": 1,
        "rtt_us": { "samples": 3, "avg": 1850, "p50": 1700, "p90": 2600, "p99": 3400, "max": 4200 },
        "temp_c_x10": { "samples": 3, "avg": 540, "p50": 535, "p90": 570, "p99": 585, "max": 595 },
        "peers": [
            {
                "slot": 0,
                "peer_id": 1,
                "name": "node-coord",
                "ipv4": "10.0.0.10",
                "transport": "ethernet",
                "role": "coordinator",
                "degraded": false,
                "alert_bitmask": 0,
                "highest_severity": 0,
                "temp_c_x10": 535,
                "fps_x10": 600,
                "rtt_us": 1200,
                "last_seen_ms": 90000,
                "updates": 120
            },
            {
                "slot": 1,
                "peer_id": 2,
                "name": "node-fol-1",
                "ipv4": "10.0.0.11",
                "transport": "usb_ncm",
                "role": "follower",
                "degraded": false,
                "alert_bitmask": 0,
                "highest_severity": 0,
                "temp_c_x10": 540,
                "fps_x10": 598,
                "rtt_us": 1700,
                "last_seen_ms": 90000,
                "updates": 118
            },
            {
                "slot": 2,
                "peer_id": 3,
                "name": "node-fol-2",
                "ipv4": "10.0.0.12",
                "transport": "wifi",
                "role": "follower",
                "degraded": false,
                "alert_bitmask": 0,
                "highest_severity": 0,
                "temp_c_x10": 595,
                "fps_x10": 595,
                "rtt_us": 3400,
                "last_seen_ms": 90000,
                "updates": 115
            }
        ]
    });
    std::fs::write(
        files_dir.join("fleet-peers.json"),
        serde_json::to_vec_pretty(&good_peers).expect("peers json"),
    )
    .expect("w peers");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w component");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/fleet-peers-gate-proof.toml"),
        r#"version = 1
name = "fleet-peers-gate-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-fleet-peers-gate"
verify = "gaia.check.mcu-fleet-peers-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "fleet-peers.json"
"art.kind" = "report"
"gate.product" = "peers-demo"
"gate.required_online_peers" = 2
"gate.max_degraded_peers" = 0
"gate.require_coordinator" = true
"gate.max_rtt_p99_us" = 15000
"gate.max_rtt_max_us" = 25000
"gate.max_temp_c_x10" = 780
"gate.fail_on_violation" = true
"verify.required_online_peers" = 2
"verify.max_degraded_peers" = 0
"verify.require_coordinator" = true
"verify.max_rtt_p99_us" = 15000
"verify.max_rtt_max_us" = 25000
"verify.max_temp_c_x10" = 780
"policy.product" = "peers-demo"
"policy.required_formats" = "gaia.mcu-fleet-peers-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.fleet_peers_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "fleet-peers-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "fleet-peers-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean fleet-peers gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on degraded peer, missing coordinator, low online peers, high RTT, and high temp.
    let mut bad_pol = good_peers.clone();
    bad_pol["online_peers"] = serde_json::json!(1);
    bad_pol["degraded_peers"] = serde_json::json!(1);
    bad_pol["coordinator_id"] = serde_json::Value::Null;
    bad_pol["rtt_us"]["p99"] = serde_json::json!(19500);
    bad_pol["rtt_us"]["max"] = serde_json::json!(29000);
    bad_pol["temp_c_x10"]["max"] = serde_json::json!(825);
    bad_pol["peers"] = serde_json::json!([
        {
            "peer_id": 2,
            "name_tag": "node-fol-1",
            "ipv4": "10.0.0.11",
            "transport": "usb_ncm",
            "role": "follower",
            "alert_bitmask": "0x00000100",
            "highest_severity": "warning",
            "temp_c_x10": 825,
            "fps_x10": 598,
            "rtt_us": 19500,
            "stale": false
        }
    ]);
    std::fs::write(
        files_dir.join("fleet-peers.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy violations must fail");
    let err_pol = String::from_utf8_lossy(&res.stderr);
    assert!(err_pol.contains("online_peers"), "{err_pol}");
    assert!(err_pol.contains("degraded_peers"), "{err_pol}");
    assert!(
        err_pol.contains("has no active fleet coordinator"),
        "{err_pol}"
    );
    assert!(err_pol.contains("rtt_us.p99"), "{err_pol}");
    assert!(err_pol.contains("rtt_us.max"), "{err_pol}");
    assert!(err_pol.contains("temp_c_x10.max"), "{err_pol}");

    // 3. Fail-closed on online_peers mismatch against non-stale peers count.
    let mut bad_cnt = good_peers.clone();
    bad_cnt["online_peers"] = serde_json::json!(4);
    std::fs::write(
        files_dir.join("fleet-peers.json"),
        serde_json::to_vec_pretty(&bad_cnt).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-cnt"));
    assert!(!res.status.success(), "online_peers mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("online_peers (4) does not match"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on non-monotonic rtt_us window.
    let mut bad_win = good_peers.clone();
    bad_win["rtt_us"]["p99"] = serde_json::json!(4800);
    std::fs::write(
        files_dir.join("fleet-peers.json"),
        serde_json::to_vec_pretty(&bad_win).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-win"));
    assert!(!res.status.success(), "non-monotonic rtt_us must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("not monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_peers;
    bad_min["rtt_us"]["min"] = serde_json::json!(900);
    std::fs::write(
        files_dir.join("fleet-peers.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_stage_profiler_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_prof = serde_json::json!({
        "frames": 120,
        "window_samples": 120,
        "windows_completed": 1,
        "spike_threshold_us": 40000,
        "spike_count": 0,
        "lifetime_spike_count": 0,
        "total": {
            "samples": 120,
            "avg_us": 17400,
            "p50_us": 17100,
            "p90_us": 18000,
            "p99_us": 18500,
            "max_us": 21200,
            "lifetime_max_us": 22400
        },
        "worst_frame": {
            "valid": true,
            "frame_idx": 84,
            "total_us": 21200,
            "dominant_stage_idx": 2,
            "dominant_stage": "det",
            "dominant_stage_us": 13000,
            "dominant_share_permille": 613,
            "unaccounted_us": 600,
            "stages": [
                { "idx": 0, "name": "wait", "us": 2200 },
                { "idx": 1, "name": "ppa", "us": 1100 },
                { "idx": 2, "name": "det", "us": 13000 },
                { "idx": 3, "name": "ovl", "us": 700 },
                { "idx": 4, "name": "jpeg", "us": 2100 },
                { "idx": 5, "name": "eth", "us": 900 },
                { "idx": 6, "name": "com", "us": 350 },
                { "idx": 7, "name": "vs", "us": 250 }
            ]
        },
        "stages": [
            { "idx": 0, "name": "wait", "samples": 120, "avg_us": 1400, "p50_us": 1300, "p90_us": 1800, "p99_us": 2000, "max_us": 2400, "lifetime_max_us": 2600 },
            { "idx": 1, "name": "ppa", "samples": 120, "avg_us": 900, "p50_us": 900, "p90_us": 1000, "p99_us": 1050, "max_us": 1200, "lifetime_max_us": 1250 },
            { "idx": 2, "name": "det", "samples": 120, "avg_us": 11200, "p50_us": 11000, "p90_us": 12100, "p99_us": 12600, "max_us": 13200, "lifetime_max_us": 13800 },
            { "idx": 3, "name": "ovl", "samples": 120, "avg_us": 550, "p50_us": 540, "p90_us": 620, "p99_us": 680, "max_us": 750, "lifetime_max_us": 800 },
            { "idx": 4, "name": "jpeg", "samples": 120, "avg_us": 1800, "p50_us": 1750, "p90_us": 1950, "p99_us": 2050, "max_us": 2200, "lifetime_max_us": 2300 },
            { "idx": 5, "name": "eth", "samples": 120, "avg_us": 720, "p50_us": 700, "p90_us": 820, "p99_us": 880, "max_us": 950, "lifetime_max_us": 1000 },
            { "idx": 6, "name": "com", "samples": 120, "avg_us": 280, "p50_us": 270, "p90_us": 310, "p99_us": 340, "max_us": 380, "lifetime_max_us": 400 },
            { "idx": 7, "name": "vs", "samples": 120, "avg_us": 190, "p50_us": 185, "p90_us": 220, "p99_us": 240, "max_us": 260, "lifetime_max_us": 290 }
        ]
    });
    std::fs::write(
        files_dir.join("stage-profiler.json"),
        serde_json::to_vec_pretty(&good_prof).expect("prof json"),
    )
    .expect("w prof");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w component");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/stage-profiler-gate-proof.toml"),
        r#"version = 1
name = "stage-profiler-gate-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-stage-profiler-gate"
verify = "gaia.check.mcu-stage-profiler-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "stage-profiler.json"
"art.kind" = "report"
"gate.product" = "stages-demo"
"gate.max_total_p99_us" = 28000
"gate.max_total_max_us" = 33333
"gate.max_spike_count" = 0
"gate.max_unaccounted_us" = 2000
"gate.fail_on_violation" = true
"verify.max_total_p99_us" = 28000
"verify.max_total_max_us" = 33333
"verify.max_spike_count" = 0
"verify.max_unaccounted_us" = 2000
"policy.product" = "stages-demo"
"policy.required_formats" = "gaia.mcu-stage-profiler-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.stage_profiler_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "stage-profiler-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "stage-profiler-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean stage-profiler gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on hidden `wait` stall spike (p99, max, spike_count, unaccounted_us).
    let mut bad_spike = good_prof.clone();
    bad_spike["spike_count"] = serde_json::json!(1);
    bad_spike["total"]["p99_us"] = serde_json::json!(35000);
    bad_spike["total"]["max_us"] = serde_json::json!(150000);
    bad_spike["total"]["lifetime_max_us"] = serde_json::json!(150000);
    bad_spike["stages"][0]["max_us"] = serde_json::json!(124000);
    bad_spike["stages"][0]["lifetime_max_us"] = serde_json::json!(124000);
    bad_spike["stages"][2]["max_us"] = serde_json::json!(20000);
    bad_spike["stages"][2]["lifetime_max_us"] = serde_json::json!(20000);
    bad_spike["worst_frame"] = serde_json::json!({
        "valid": true,
        "frame_idx": 5,
        "total_us": 150000,
        "dominant_stage_idx": 0,
        "dominant_stage": "wait",
        "dominant_stage_us": 124000,
        "dominant_share_permille": 826,
        "unaccounted_us": 2500,
        "stages": [
            { "idx": 0, "name": "wait", "us": 124000 },
            { "idx": 1, "name": "ppa", "us": 1000 },
            { "idx": 2, "name": "det", "us": 19500 },
            { "idx": 3, "name": "ovl", "us": 500 },
            { "idx": 4, "name": "jpeg", "us": 1200 },
            { "idx": 5, "name": "eth", "us": 700 },
            { "idx": 6, "name": "com", "us": 350 },
            { "idx": 7, "name": "vs", "us": 250 }
        ]
    });
    std::fs::write(
        files_dir.join("stage-profiler.json"),
        serde_json::to_vec_pretty(&bad_spike).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-spike"));
    assert!(!res.status.success(), "spike violations must fail");
    let err_spike = String::from_utf8_lossy(&res.stderr);
    assert!(err_spike.contains("total.p99_us"), "{err_spike}");
    assert!(err_spike.contains("dominant `wait`"), "{err_spike}");
    assert!(err_spike.contains("spike_count"), "{err_spike}");
    assert!(
        err_spike.contains("worst_frame.unaccounted_us"),
        "{err_spike}"
    );

    // 3. Fail-closed on non-monotonic latency window.
    let mut bad_win = good_prof.clone();
    bad_win["total"]["p99_us"] = serde_json::json!(25000);
    std::fs::write(
        files_dir.join("stage-profiler.json"),
        serde_json::to_vec_pretty(&bad_win).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-win"));
    assert!(!res.status.success(), "non-monotonic window must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("not monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on forbidden `min` key.
    let mut bad_min = good_prof;
    bad_min["total"]["min_us"] = serde_json::json!(9000);
    std::fs::write(
        files_dir.join("stage-profiler.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_frame_pacer_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_pacer = serde_json::json!({
        "nominal_period_us": 33333,
        "margin_us": 2000,
        "pacing_verdict": "locked",
        "on_time_permille": 1000,
        "lifetime_on_time_permille": 1000,
        "window_samples": 120,
        "windows_completed": 1,
        "window": {
            "frames": 120,
            "on_time_frames": 120,
            "jitter_frames": 0,
            "single_slip_frames": 0,
            "double_slip_frames": 0,
            "severe_slip_frames": 0,
            "vsync_timeout_count": 0,
            "underrun_count": 0
        },
        "lifetime": {
            "frames": 120,
            "on_time_frames": 120,
            "jitter_frames": 0,
            "single_slip_frames": 0,
            "double_slip_frames": 0,
            "severe_slip_frames": 0,
            "vsync_timeout_count": 0,
            "underrun_count": 0
        },
        "frame_period_us": {
            "samples": 120,
            "avg_us": 33340,
            "p50_us": 33333,
            "p90_us": 33520,
            "p99_us": 33680,
            "max_us": 33800,
            "lifetime_max_us": 33950
        },
        "capture_wait_us": {
            "samples": 120,
            "avg_us": 1820,
            "p50_us": 1800,
            "p90_us": 2150,
            "p99_us": 2400,
            "max_us": 2600,
            "lifetime_max_us": 2800
        },
        "display_vsync_us": {
            "samples": 120,
            "avg_us": 1150,
            "p50_us": 1120,
            "p90_us": 1350,
            "p99_us": 1500,
            "max_us": 1600,
            "lifetime_max_us": 1750
        }
    });
    std::fs::write(
        files_dir.join("frame-pacer.json"),
        serde_json::to_vec_pretty(&good_pacer).expect("pacer json"),
    )
    .expect("w pacer");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w component");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/frame-pacer-gate-proof.toml"),
        r#"version = 1
name = "frame-pacer-gate-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-frame-pacer-gate"
verify = "gaia.check.mcu-frame-pacer-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "frame-pacer.json"
"art.kind" = "report"
"gate.product" = "pacer-demo"
"gate.required_on_time_permille" = 980
"gate.max_severe_slip_frames" = 0
"gate.max_vsync_timeout_count" = 0
"gate.max_underrun_count" = 0
"gate.max_frame_period_max_us" = 40000
"gate.fail_on_violation" = true
"verify.required_on_time_permille" = 980
"verify.max_severe_slip_frames" = 0
"verify.max_vsync_timeout_count" = 0
"verify.max_underrun_count" = 0
"verify.max_frame_period_max_us" = 40000
"policy.product" = "pacer-demo"
"policy.required_formats" = "gaia.mcu-frame-pacer-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.frame_pacer_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "frame-pacer-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "frame-pacer-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean frame-pacer gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Fail-closed on severe VSYNC slip, timeout, underrun, period MAX, low on-time, and stalled verdict.
    let mut bad_slip = good_pacer.clone();
    bad_slip["pacing_verdict"] = serde_json::json!("stalled");
    bad_slip["on_time_permille"] = serde_json::json!(900);
    bad_slip["window"]["on_time_frames"] = serde_json::json!(108);
    bad_slip["window"]["single_slip_frames"] = serde_json::json!(8);
    bad_slip["window"]["double_slip_frames"] = serde_json::json!(2);
    bad_slip["window"]["severe_slip_frames"] = serde_json::json!(2);
    bad_slip["window"]["vsync_timeout_count"] = serde_json::json!(1);
    bad_slip["window"]["underrun_count"] = serde_json::json!(3);
    bad_slip["frame_period_us"]["max_us"] = serde_json::json!(112000);
    bad_slip["frame_period_us"]["lifetime_max_us"] = serde_json::json!(112000);
    std::fs::write(
        files_dir.join("frame-pacer.json"),
        serde_json::to_vec_pretty(&bad_slip).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-slip"));
    assert!(!res.status.success(), "pacer violations must fail");
    let err_slip = String::from_utf8_lossy(&res.stderr);
    assert!(err_slip.contains("on_time_permille"), "{err_slip}");
    assert!(err_slip.contains("severe_slip_frames"), "{err_slip}");
    assert!(err_slip.contains("vsync_timeout_count"), "{err_slip}");
    assert!(err_slip.contains("underrun_count"), "{err_slip}");
    assert!(err_slip.contains("frame_period_us.max_us"), "{err_slip}");
    assert!(err_slip.contains("stalled"), "{err_slip}");

    // 3. Fail-closed on non-monotonic latency window.
    let mut bad_win = good_pacer.clone();
    bad_win["frame_period_us"]["p99_us"] = serde_json::json!(39000);
    std::fs::write(
        files_dir.join("frame-pacer.json"),
        serde_json::to_vec_pretty(&bad_win).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-win"));
    assert!(!res.status.success(), "non-monotonic window must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("not monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on forbidden `min` key.
    let mut bad_min = good_pacer;
    bad_min["capture_wait_us"]["min_us"] = serde_json::json!(900);
    std::fs::write(
        files_dir.join("frame-pacer.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_memory_headroom_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_mem = serde_json::json!({
        "health": "nominal",
        "samples": 120,
        "window_samples": 120,
        "windows_completed": 1,
        "oom_events": 0,
        "lifetime_oom_events": 0,
        "sram": {
            "total_bytes": 524288,
            "used_bytes": 262144,
            "free_bytes": 262144,
            "largest_free_bytes": 204800,
            "util_permille": 500,
            "window_max_util_permille": 540,
            "frag_permille": 218,
            "window_max_frag_permille": 250,
            "used_kb": {
                "samples": 120,
                "avg": 248,
                "p50": 246,
                "p90": 262,
                "p99": 270,
                "max": 276,
                "lifetime_max": 280
            }
        },
        "psram": {
            "present": true,
            "total_bytes": 16777216,
            "used_bytes": 4194304,
            "free_bytes": 12582912,
            "largest_free_bytes": 10485760,
            "util_permille": 250,
            "window_max_util_permille": 280,
            "frag_permille": 166,
            "window_max_frag_permille": 190,
            "used_kb": {
                "samples": 120,
                "avg": 3950,
                "p50": 3900,
                "p90": 4120,
                "p99": 4300,
                "max": 4500,
                "lifetime_max": 4600
            }
        },
        "stack": {
            "util_permille": 468,
            "window_max_util_permille": 500,
            "cores": [
                {
                    "core": 0,
                    "total_bytes": 32768,
                    "used_bytes": 15360,
                    "util_permille": 468,
                    "lifetime_peak_bytes": 16384
                },
                {
                    "core": 1,
                    "total_bytes": 16384,
                    "used_bytes": 6144,
                    "util_permille": 375,
                    "lifetime_peak_bytes": 6656
                }
            ],
            "peak_bytes": {
                "samples": 120,
                "avg": 14800,
                "p50": 14500,
                "p90": 15600,
                "p99": 16000,
                "max": 16384,
                "lifetime_max": 16384
            }
        }
    });
    std::fs::write(
        files_dir.join("memory-headroom.json"),
        serde_json::to_vec_pretty(&good_mem).expect("mem json"),
    )
    .expect("w mem");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w component");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/memory-headroom-gate-proof.toml"),
        r#"version = 1
name = "memory-headroom-gate-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-memory-headroom-gate"
verify = "gaia.check.mcu-memory-headroom-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "memory-headroom.json"
"art.kind" = "report"
"gate.product" = "mem-demo"
"gate.max_sram_util_permille" = 850
"gate.max_psram_util_permille" = 850
"gate.max_stack_util_permille" = 800
"gate.max_heap_frag_permille" = 350
"gate.require_zero_oom_events" = true
"gate.fail_on_violation" = true
"verify.max_sram_util_permille" = 850
"verify.max_psram_util_permille" = 850
"verify.max_stack_util_permille" = 800
"verify.max_heap_frag_permille" = 350
"verify.require_zero_oom_events" = true
"policy.product" = "mem-demo"
"policy.required_formats" = "gaia.mcu-memory-headroom-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.memory_headroom_json"

[[connects]]
from = "gate.report"
to = "verify.receipt"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "memory-headroom-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "memory-headroom-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean dual-core PSRAM cross-store byte reproducibility under PATH="".
    let out_a = run(&root.join("store-a"));
    let out_b = run(&root.join("store-b"));
    assert!(
        out_a.status.success(),
        "clean memory-headroom gate failed:\n{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(out_b.status.success());
    let ma = parse_map(&out_a.stdout);
    let mb = parse_map(&out_b.stdout);
    for k in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&ma[k]).expect("a"),
            std::fs::read(&mb[k]).expect("b"),
            "{k} must reproduce byte-for-byte"
        );
    }

    // 2. Clean 0-PSRAM single-core chip passes and reproduces byte-for-byte under PATH="".
    let zero_psram = serde_json::json!({
        "health": "nominal",
        "samples": 120,
        "window_samples": 120,
        "windows_completed": 1,
        "oom_events": 0,
        "lifetime_oom_events": 0,
        "sram": {
            "total_bytes": 524288,
            "used_bytes": 262144,
            "free_bytes": 262144,
            "largest_free_bytes": 229376,
            "util_permille": 500,
            "window_max_util_permille": 520,
            "frag_permille": 125,
            "window_max_frag_permille": 150,
            "used_kb": {
                "samples": 120,
                "avg": 250,
                "p50": 248,
                "p90": 260,
                "p99": 264,
                "max": 266,
                "lifetime_max": 270
            }
        },
        "psram": {
            "present": false,
            "total_bytes": 0,
            "used_bytes": 0,
            "free_bytes": 0,
            "largest_free_bytes": 0,
            "util_permille": 0,
            "window_max_util_permille": 0,
            "frag_permille": 0,
            "window_max_frag_permille": 0,
            "used_kb": {
                "samples": 120,
                "avg": 0,
                "p50": 0,
                "p90": 0,
                "p99": 0,
                "max": 0,
                "lifetime_max": 0
            }
        },
        "stack": {
            "util_permille": 437,
            "window_max_util_permille": 468,
            "cores": [
                {
                    "core": 0,
                    "total_bytes": 16384,
                    "used_bytes": 7168,
                    "util_permille": 437,
                    "lifetime_peak_bytes": 7680
                },
                {
                    "core": 1,
                    "total_bytes": 0,
                    "used_bytes": 0,
                    "util_permille": 0,
                    "lifetime_peak_bytes": 0
                }
            ],
            "peak_bytes": {
                "samples": 120,
                "avg": 6900,
                "p50": 6800,
                "p90": 7168,
                "p99": 7400,
                "max": 7680,
                "lifetime_max": 7680
            }
        }
    });
    std::fs::write(
        files_dir.join("memory-headroom.json"),
        serde_json::to_vec_pretty(&zero_psram).expect("s"),
    )
    .expect("w");
    let out_z1 = run(&root.join("store-z1"));
    let out_z2 = run(&root.join("store-z2"));
    assert!(
        out_z1.status.success(),
        "0-PSRAM memory-headroom gate failed:\n{}",
        String::from_utf8_lossy(&out_z1.stderr)
    );
    assert!(out_z2.status.success());
    let mz1 = parse_map(&out_z1.stdout);
    let mz2 = parse_map(&out_z2.stdout);
    assert_eq!(
        std::fs::read(&mz1["mcu.report"]).expect("z1"),
        std::fs::read(&mz2["mcu.report"]).expect("z2")
    );

    // 3. Fail-closed on SRAM/PSRAM/stack utilization, fragmentation, OOM, and exhausted health.
    let mut bad_pol = good_mem.clone();
    bad_pol["health"] = serde_json::json!("exhausted");
    bad_pol["oom_events"] = serde_json::json!(1);
    bad_pol["lifetime_oom_events"] = serde_json::json!(1);
    bad_pol["sram"]["window_max_util_permille"] = serde_json::json!(920);
    bad_pol["sram"]["window_max_frag_permille"] = serde_json::json!(420);
    bad_pol["psram"]["window_max_util_permille"] = serde_json::json!(910);
    bad_pol["stack"]["window_max_util_permille"] = serde_json::json!(880);
    std::fs::write(
        files_dir.join("memory-headroom.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "memory violations must fail");
    let err_pol = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_pol.contains("sram.window_max_util_permille"),
        "{err_pol}"
    );
    assert!(
        err_pol.contains("psram.window_max_util_permille"),
        "{err_pol}"
    );
    assert!(
        err_pol.contains("stack.window_max_util_permille"),
        "{err_pol}"
    );
    assert!(
        err_pol.contains("sram.window_max_frag_permille"),
        "{err_pol}"
    );
    assert!(err_pol.contains("OOM events"), "{err_pol}");
    assert!(err_pol.contains("exhausted"), "{err_pol}");

    // 4. Fail-closed on non-monotonic window.
    let mut bad_win = good_mem.clone();
    bad_win["sram"]["used_kb"]["p90"] = serde_json::json!(310);
    std::fs::write(
        files_dir.join("memory-headroom.json"),
        serde_json::to_vec_pretty(&bad_win).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-win"));
    assert!(!res.status.success(), "non-monotonic window must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("not monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_mem;
    bad_min["stack"]["peak_bytes"]["min_bytes"] = serde_json::json!(1024);
    std::fs::write(
        files_dir.join("memory-headroom.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_exposure_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_ae = serde_json::json!({
        "health": "nominal",
        "driver_fault": false,
        "window_samples": 120,
        "windows_completed": 3,
        "last": {
            "exposure_us": 8500,
            "gain_q8": 512,
            "mean_luma": 124,
            "dark_permille": 45,
            "bright_permille": 18,
            "frame_budget_us": 33333
        },
        "window": {
            "frames": 120,
            "budget_exceeded_frames": 0,
            "clipped_frames": 0,
            "saturated_gain_frames": 0,
            "underexposed_frames": 0,
            "fault_frames": 0,
            "budget_exceeded_permille": 0,
            "clipped_permille": 0,
            "saturated_gain_permille": 0
        },
        "lifetime": {
            "frames": 360,
            "budget_exceeded_frames": 0,
            "clipped_frames": 0,
            "saturated_gain_frames": 0,
            "underexposed_frames": 0,
            "fault_frames": 0,
            "budget_exceeded_permille": 0,
            "clipped_permille": 0,
            "saturated_gain_permille": 0
        },
        "exposure_us": {
            "samples": 120,
            "avg": 8250,
            "p50": 8000,
            "p90": 9000,
            "p99": 9500,
            "max": 10000,
            "lifetime_max": 11000
        },
        "gain_q8": {
            "samples": 120,
            "avg": 512,
            "p50": 512,
            "p90": 576,
            "p99": 640,
            "max": 768,
            "lifetime_max": 768
        },
        "mean_luma": {
            "samples": 120,
            "avg": 122,
            "p50": 120,
            "p90": 130,
            "p99": 136,
            "max": 140,
            "lifetime_max": 145
        }
    });
    std::fs::write(
        files_dir.join("exposure-telemetry.json"),
        serde_json::to_vec_pretty(&good_ae).expect("ser good ae"),
    )
    .expect("w good ae");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/exposure-gate-proof.toml"),
        r#"version = 1
name = "exposure-gate-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-exposure-gate"
verify = "gaia.check.mcu-exposure-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "exposure-telemetry.json"
"art.kind" = "report"
"gate.product" = "ae-unit"
"gate.max_exposure_p99_us" = 20000
"gate.max_exposure_max_us" = 30000
"gate.max_budget_exceeded_frames" = 0
"gate.max_clipped_frames" = 0
"gate.require_zero_fault_frames" = true
"gate.fail_on_violation" = true
"verify.max_exposure_p99_us" = 20000
"verify.max_exposure_max_us" = 30000
"verify.max_budget_exceeded_frames" = 0
"verify.max_clipped_frames" = 0
"verify.require_zero_fault_frames" = true
"policy.product" = "ae-unit"
"policy.required_formats" = "gaia.mcu-exposure-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "exposure-gate-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "ae"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "exposure-gate-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean Daedalus exposure telemetry reproduces byte-for-byte across fresh stores under PATH="".
    let s1 = root.join("store-a");
    let s2 = root.join("store-b");
    let r1 = run(&s1);
    assert!(
        r1.status.success(),
        "clean exposure gate failed:\n{}",
        String::from_utf8_lossy(&r1.stderr)
    );
    let r2 = run(&s2);
    assert!(
        r2.status.success(),
        "second exposure gate failed:\n{}",
        String::from_utf8_lossy(&r2.stderr)
    );
    let out1 = parse_map(&r1.stdout);
    let out2 = parse_map(&r2.stdout);
    for key in ["ae.report", "ae.summary", "ae.verify", "ae.policy"] {
        assert_eq!(
            std::fs::read(&out1[key]).expect("ra"),
            std::fs::read(&out2[key]).expect("rb"),
            "{key} must reproduce byte-for-byte under PATH=\"\""
        );
    }
    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out1["ae.verify"]).expect("rv")).expect("pv");
    assert_eq!(ver_json["format"], "gaia.mcu-exposure-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_health"], "nominal");
    assert_eq!(ver_json["worst_exposure_p99_us"], 9500);
    assert_eq!(ver_json["worst_exposure_max_us"], 10000);

    // 2. Fail-closed on exposure P99/MAX + budget_exceeded + clipped + fault policy violations.
    let mut bad_pol = good_ae.clone();
    bad_pol["health"] = serde_json::json!("budget_limited");
    bad_pol["window"]["budget_exceeded_frames"] = serde_json::json!(6);
    bad_pol["window"]["budget_exceeded_permille"] = serde_json::json!(50);
    bad_pol["window"]["clipped_frames"] = serde_json::json!(3);
    bad_pol["window"]["clipped_permille"] = serde_json::json!(25);
    bad_pol["lifetime"]["budget_exceeded_frames"] = serde_json::json!(6);
    bad_pol["lifetime"]["budget_exceeded_permille"] = serde_json::json!(16);
    bad_pol["lifetime"]["clipped_frames"] = serde_json::json!(3);
    bad_pol["lifetime"]["clipped_permille"] = serde_json::json!(8);
    bad_pol["lifetime"]["fault_frames"] = serde_json::json!(1);
    bad_pol["exposure_us"]["p99"] = serde_json::json!(25000);
    bad_pol["exposure_us"]["max"] = serde_json::json!(35000);
    bad_pol["exposure_us"]["lifetime_max"] = serde_json::json!(35000);
    std::fs::write(
        files_dir.join("exposure-telemetry.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy violation must fail");
    let err_pol = String::from_utf8_lossy(&res.stderr);
    assert!(err_pol.contains("max_exposure_p99_us"), "{err_pol}");
    assert!(err_pol.contains("max_exposure_max_us"), "{err_pol}");
    assert!(err_pol.contains("max_budget_exceeded_frames"), "{err_pol}");
    assert!(err_pol.contains("max_clipped_frames"), "{err_pol}");
    assert!(err_pol.contains("require_zero_fault_frames"), "{err_pol}");

    // 3. Fail-closed on non-monotonic distribution window.
    let mut bad_win = good_ae.clone();
    bad_win["gain_q8"]["p90"] = serde_json::json!(900);
    std::fs::write(
        files_dir.join("exposure-telemetry.json"),
        serde_json::to_vec_pretty(&bad_win).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-win"));
    assert!(!res.status.success(), "non-monotonic window must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("not monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on forbidden `min` key.
    let mut bad_min = good_ae;
    bad_min["mean_luma"]["min"] = serde_json::json!(12);
    std::fs::write(
        files_dir.join("exposure-telemetry.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_max_latency_sla_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_sla = serde_json::json!({
        "verdict": "compliant",
        "action": "none",
        "loop_max_budget_us": 33333,
        "window_samples": 120,
        "windows_completed": 3,
        "compliance_permille": 1000,
        "lifetime_compliance_permille": 1000,
        "frames": 120,
        "breach_frames": 0,
        "lifetime_frames": 360,
        "lifetime_breach_frames": 0,
        "loop_window_max_us": 24800,
        "loop_lifetime_max_us": 26100,
        "loop_worst_excess_us": 0,
        "max_breach_streak": 0,
        "clean_streak": 120,
        "worst_offender_idx": null,
        "worst_offender_stage": "",
        "stages": [
            {
                "idx": 0,
                "name": "wait",
                "max_budget_us": 4000,
                "window_max_us": 1500,
                "lifetime_max_us": 1800,
                "breach_count": 0,
                "lifetime_breach_count": 0,
                "consecutive_breach_streak": 0,
                "worst_breach_excess_us": 0
            },
            {
                "idx": 1,
                "name": "det",
                "max_budget_us": 20000,
                "window_max_us": 14200,
                "lifetime_max_us": 15000,
                "breach_count": 0,
                "lifetime_breach_count": 0,
                "consecutive_breach_streak": 0,
                "worst_breach_excess_us": 0
            }
        ]
    });
    std::fs::write(
        files_dir.join("max-latency-sla.json"),
        serde_json::to_vec_pretty(&good_sla).expect("ser good sla"),
    )
    .expect("w good sla");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/max-latency-sla-proof.toml"),
        r#"version = 1
name = "max-latency-sla-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-max-latency-sla-gate"
verify = "gaia.check.mcu-max-latency-sla-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "max-latency-sla.json"
"art.kind" = "report"
"gate.product" = "sla-unit"
"gate.required_compliance_permille" = 1000
"gate.max_breach_count" = 0
"gate.max_consecutive_breach_streak" = 0
"gate.require_no_chronic_breach" = true
"gate.fail_on_violation" = true
"verify.required_compliance_permille" = 1000
"verify.max_breach_count" = 0
"verify.max_consecutive_breach_streak" = 0
"verify.require_no_chronic_breach" = true
"policy.product" = "sla-unit"
"policy.required_formats" = "gaia.mcu-max-latency-sla-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "max-latency-sla-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "sla"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "max-latency-sla-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean Daedalus latency-guard JSON reproduces byte-for-byte across fresh stores under PATH="".
    let s1 = root.join("store-a");
    let s2 = root.join("store-b");
    let r1 = run(&s1);
    assert!(
        r1.status.success(),
        "clean max-latency SLA gate failed:\n{}",
        String::from_utf8_lossy(&r1.stderr)
    );
    let r2 = run(&s2);
    assert!(
        r2.status.success(),
        "second max-latency SLA gate failed:\n{}",
        String::from_utf8_lossy(&r2.stderr)
    );
    let out1 = parse_map(&r1.stdout);
    let out2 = parse_map(&r2.stdout);
    for key in ["sla.report", "sla.summary", "sla.verify", "sla.policy"] {
        assert_eq!(
            std::fs::read(&out1[key]).expect("ra"),
            std::fs::read(&out2[key]).expect("rb"),
            "{key} must reproduce byte-for-byte under PATH=\"\""
        );
    }
    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out1["sla.verify"]).expect("rv")).expect("pv");
    assert_eq!(ver_json["format"], "gaia.mcu-max-latency-sla-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_verdict"], "compliant");
    assert_eq!(ver_json["worst_recommended_action"], "none");
    assert_eq!(ver_json["floor_compliance_permille"], 1000);
    assert_eq!(ver_json["worst_loop_window_max_us"], 24800);

    // 2. Fail-closed on compliance, breach count, consecutive breach streak, and chronic_breach.
    let mut bad_pol = good_sla.clone();
    bad_pol["verdict"] = serde_json::json!("chronic_breach");
    bad_pol["action"] = serde_json::json!("step_down_mode");
    bad_pol["compliance_permille"] = serde_json::json!(950);
    bad_pol["lifetime_compliance_permille"] = serde_json::json!(983);
    bad_pol["breach_frames"] = serde_json::json!(6);
    bad_pol["lifetime_breach_frames"] = serde_json::json!(6);
    bad_pol["loop_window_max_us"] = serde_json::json!(38333);
    bad_pol["loop_lifetime_max_us"] = serde_json::json!(38333);
    bad_pol["loop_worst_excess_us"] = serde_json::json!(5000);
    bad_pol["max_breach_streak"] = serde_json::json!(4);
    bad_pol["clean_streak"] = serde_json::json!(0);
    bad_pol["worst_offender_idx"] = serde_json::json!(1);
    bad_pol["worst_offender_stage"] = serde_json::json!("det");
    bad_pol["stages"][1]["window_max_us"] = serde_json::json!(25000);
    bad_pol["stages"][1]["lifetime_max_us"] = serde_json::json!(25000);
    bad_pol["stages"][1]["breach_count"] = serde_json::json!(6);
    bad_pol["stages"][1]["lifetime_breach_count"] = serde_json::json!(6);
    bad_pol["stages"][1]["consecutive_breach_streak"] = serde_json::json!(4);
    bad_pol["stages"][1]["worst_breach_excess_us"] = serde_json::json!(5000);
    std::fs::write(
        files_dir.join("max-latency-sla.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy violation must fail");
    let err_pol = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_pol.contains("required_compliance_permille"),
        "{err_pol}"
    );
    assert!(err_pol.contains("max_breach_count"), "{err_pol}");
    assert!(
        err_pol.contains("max_consecutive_breach_streak"),
        "{err_pol}"
    );
    assert!(err_pol.contains("require_no_chronic_breach"), "{err_pol}");

    // 3. Fail-closed on inconsistent per-stage worst_breach_excess_us.
    let mut bad_excess = good_sla.clone();
    bad_excess["stages"][1]["window_max_us"] = serde_json::json!(23500);
    bad_excess["stages"][1]["lifetime_max_us"] = serde_json::json!(23500);
    bad_excess["stages"][1]["breach_count"] = serde_json::json!(1);
    bad_excess["stages"][1]["lifetime_breach_count"] = serde_json::json!(1);
    bad_excess["stages"][1]["worst_breach_excess_us"] = serde_json::json!(999);
    std::fs::write(
        files_dir.join("max-latency-sla.json"),
        serde_json::to_vec_pretty(&bad_excess).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-excess"));
    assert!(!res.status.success(), "inconsistent excess must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("worst_breach_excess_us"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on forbidden `min` key.
    let mut bad_min = good_sla;
    bad_min["stages"][0]["min_us"] = serde_json::json!(120);
    std::fs::write(
        files_dir.join("max-latency-sla.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_core_balance_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_smp = serde_json::json!({
        "health": "balanced",
        "window_samples": 120,
        "windows_completed": 3,
        "parallel_efficiency_permille": 960,
        "lifetime_parallel_efficiency_permille": 950,
        "last_core0_permille": 520,
        "last_core1_permille": 480,
        "last_imbalance_permille": 76,
        "last_parallel_efficiency_permille": 961,
        "window": {
            "frames": 120,
            "saturated_core0_frames": 0,
            "saturated_core1_frames": 0,
            "starved_peer_frames": 0,
            "skewed_frames": 0
        },
        "lifetime": {
            "frames": 360,
            "saturated_core0_frames": 0,
            "saturated_core1_frames": 0,
            "starved_peer_frames": 0,
            "skewed_frames": 0
        },
        "core0_permille": {
            "samples": 120,
            "avg": 510,
            "p50": 508,
            "p90": 535,
            "p99": 550,
            "max": 560,
            "lifetime_max": 580
        },
        "core1_permille": {
            "samples": 120,
            "avg": 490,
            "p50": 488,
            "p90": 515,
            "p99": 530,
            "max": 540,
            "lifetime_max": 560
        },
        "imbalance_permille": {
            "samples": 120,
            "avg": 42,
            "p50": 40,
            "p90": 72,
            "p99": 88,
            "max": 100,
            "lifetime_max": 120
        }
    });
    std::fs::write(
        files_dir.join("core-balance.json"),
        serde_json::to_vec_pretty(&good_smp).expect("ser good smp"),
    )
    .expect("w good smp");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/core-balance-proof.toml"),
        r#"version = 1
name = "core-balance-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-core-balance-gate"
verify = "gaia.check.mcu-core-balance-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "core-balance.json"
"art.kind" = "report"
"gate.product" = "smp-unit"
"gate.max_imbalance_p99_permille" = 350
"gate.required_parallel_efficiency_permille" = 750
"gate.max_starved_peer_frames" = 0
"gate.max_saturated_frames" = 0
"gate.fail_on_violation" = true
"verify.max_imbalance_p99_permille" = 350
"verify.required_parallel_efficiency_permille" = 750
"verify.max_starved_peer_frames" = 0
"verify.max_saturated_frames" = 0
"policy.product" = "smp-unit"
"policy.required_formats" = "gaia.mcu-core-balance-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "core-balance-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "smp"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "core-balance-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean Daedalus core-balance JSON reproduces byte-for-byte across fresh stores under PATH="".
    let s1 = root.join("store-a");
    let s2 = root.join("store-b");
    let r1 = run(&s1);
    assert!(
        r1.status.success(),
        "clean core-balance gate failed:\n{}",
        String::from_utf8_lossy(&r1.stderr)
    );
    let r2 = run(&s2);
    assert!(
        r2.status.success(),
        "second core-balance gate failed:\n{}",
        String::from_utf8_lossy(&r2.stderr)
    );
    let out1 = parse_map(&r1.stdout);
    let out2 = parse_map(&r2.stdout);
    for key in ["smp.report", "smp.summary", "smp.verify", "smp.policy"] {
        assert_eq!(
            std::fs::read(&out1[key]).expect("ra"),
            std::fs::read(&out2[key]).expect("rb"),
            "{key} must reproduce byte-for-byte under PATH=\"\""
        );
    }
    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out1["smp.verify"]).expect("rv")).expect("pv");
    assert_eq!(ver_json["format"], "gaia.mcu-core-balance-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_health"], "balanced");
    assert_eq!(ver_json["floor_parallel_efficiency_permille"], 960);
    assert_eq!(ver_json["worst_imbalance_p99_permille"], 88);

    // 2. Fail-closed on imbalance p99, parallel efficiency floor, starved peer, and saturated frames.
    let mut bad_pol = good_smp.clone();
    bad_pol["health"] = serde_json::json!("saturated");
    bad_pol["parallel_efficiency_permille"] = serde_json::json!(700);
    bad_pol["lifetime_parallel_efficiency_permille"] = serde_json::json!(700);
    bad_pol["window"]["saturated_core0_frames"] = serde_json::json!(15);
    bad_pol["window"]["starved_peer_frames"] = serde_json::json!(30);
    bad_pol["window"]["skewed_frames"] = serde_json::json!(40);
    bad_pol["lifetime"]["saturated_core0_frames"] = serde_json::json!(15);
    bad_pol["lifetime"]["starved_peer_frames"] = serde_json::json!(30);
    bad_pol["lifetime"]["skewed_frames"] = serde_json::json!(40);
    bad_pol["imbalance_permille"]["p99"] = serde_json::json!(600);
    bad_pol["imbalance_permille"]["max"] = serde_json::json!(620);
    bad_pol["imbalance_permille"]["lifetime_max"] = serde_json::json!(620);
    std::fs::write(
        files_dir.join("core-balance.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy violation must fail");
    let err_pol = String::from_utf8_lossy(&res.stderr);
    assert!(err_pol.contains("max_imbalance_p99_permille"), "{err_pol}");
    assert!(
        err_pol.contains("required_parallel_efficiency_permille"),
        "{err_pol}"
    );
    assert!(err_pol.contains("max_starved_peer_frames"), "{err_pol}");
    assert!(err_pol.contains("max_saturated_frames"), "{err_pol}");

    // 3. Fail-closed on non-monotonic distribution window.
    let mut bad_win = good_smp.clone();
    bad_win["core0_permille"]["p90"] = serde_json::json!(590);
    std::fs::write(
        files_dir.join("core-balance.json"),
        serde_json::to_vec_pretty(&bad_win).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-win"));
    assert!(!res.status.success(), "non-monotonic window must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("not monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on forbidden `min` key.
    let mut bad_min = good_smp;
    bad_min["imbalance_permille"]["min"] = serde_json::json!(5);
    std::fs::write(
        files_dir.join("core-balance.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_dma_contention_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_dma = serde_json::json!({
        "health": "clear",
        "bus_budget_kib_per_s": 160000,
        "window_samples": 120,
        "windows_completed": 3,
        "frames": 120,
        "last_kib_per_s": 48000,
        "peak_kib_per_s": 56000,
        "lifetime_peak_kib_per_s": 60000,
        "last_util_permille": 300,
        "peak_util_permille": 350,
        "underruns": 0,
        "timeouts": 0,
        "lifetime_underruns": 0,
        "lifetime_timeouts": 0,
        "dominant_channel_idx": 0,
        "dominant_channel": "csi",
        "stall_us": {
            "samples": 120,
            "avg": 190,
            "p50": 180,
            "p90": 230,
            "p99": 260,
            "max": 300,
            "lifetime_max": 310
        },
        "bus_util_permille": {
            "samples": 120,
            "avg": 290,
            "p50": 280,
            "p90": 310,
            "p99": 320,
            "max": 350,
            "lifetime_max": 375
        },
        "channels": [
            { "idx": 0, "name": "csi", "window_kib": 18432, "window_peak_stall_us": 300, "lifetime_peak_stall_us": 310, "underruns": 0, "timeouts": 0, "lifetime_underruns": 0, "lifetime_timeouts": 0 },
            { "idx": 1, "name": "ppa", "window_kib": 9216, "window_peak_stall_us": 190, "lifetime_peak_stall_us": 210, "underruns": 0, "timeouts": 0, "lifetime_underruns": 0, "lifetime_timeouts": 0 },
            { "idx": 2, "name": "dsi", "window_kib": 6144, "window_peak_stall_us": 140, "lifetime_peak_stall_us": 150, "underruns": 0, "timeouts": 0, "lifetime_underruns": 0, "lifetime_timeouts": 0 },
            { "idx": 3, "name": "emac", "window_kib": 2048, "window_peak_stall_us": 80, "lifetime_peak_stall_us": 95, "underruns": 0, "timeouts": 0, "lifetime_underruns": 0, "lifetime_timeouts": 0 }
        ]
    });
    std::fs::write(
        files_dir.join("dma-contention.json"),
        serde_json::to_vec_pretty(&good_dma).expect("ser good dma"),
    )
    .expect("w good dma");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/dma-contention-proof.toml"),
        r#"version = 1
name = "dma-contention-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-dma-contention-gate"
verify = "gaia.check.mcu-dma-contention-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "dma-contention.json"
"art.kind" = "report"
"gate.product" = "dma-unit"
"gate.max_bus_util_p99_permille" = 750
"gate.max_stall_p99_us" = 2000
"gate.max_stall_max_us" = 5000
"gate.require_zero_underruns" = true
"gate.require_zero_timeouts" = true
"gate.fail_on_violation" = true
"verify.max_bus_util_p99_permille" = 750
"verify.max_stall_p99_us" = 2000
"verify.max_stall_max_us" = 5000
"verify.require_zero_underruns" = true
"verify.require_zero_timeouts" = true
"policy.product" = "dma-unit"
"policy.required_formats" = "gaia.mcu-dma-contention-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "dma-contention-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "dma"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "dma-contention-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Clean Daedalus DMA contention JSON reproduces byte-for-byte across fresh stores under PATH="".
    let s1 = root.join("store-a");
    let s2 = root.join("store-b");
    let r1 = run(&s1);
    assert!(
        r1.status.success(),
        "clean dma-contention gate failed:\n{}",
        String::from_utf8_lossy(&r1.stderr)
    );
    let r2 = run(&s2);
    assert!(
        r2.status.success(),
        "second dma-contention gate failed:\n{}",
        String::from_utf8_lossy(&r2.stderr)
    );
    let out1 = parse_map(&r1.stdout);
    let out2 = parse_map(&r2.stdout);
    for key in ["dma.report", "dma.summary", "dma.verify", "dma.policy"] {
        assert_eq!(
            std::fs::read(&out1[key]).expect("ra"),
            std::fs::read(&out2[key]).expect("rb"),
            "{key} must reproduce byte-for-byte under PATH=\"\""
        );
    }
    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out1["dma.verify"]).expect("rv")).expect("pv");
    assert_eq!(ver_json["format"], "gaia.mcu-dma-contention-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_health"], "clear");
    assert_eq!(ver_json["worst_bus_util_p99_permille"], 320);
    assert_eq!(ver_json["worst_stall_p99_us"], 260);
    assert_eq!(ver_json["worst_stall_max_us"], 300);
    assert_eq!(ver_json["total_underruns"], 0);
    assert_eq!(ver_json["total_timeouts"], 0);

    // 2. Fail-closed on all 5 DMA policy thresholds (util p99, stall p99, stall max, underruns, timeouts).
    let mut bad_pol = good_dma.clone();
    bad_pol["health"] = serde_json::json!("underrun");
    bad_pol["peak_kib_per_s"] = serde_json::json!(150000);
    bad_pol["lifetime_peak_kib_per_s"] = serde_json::json!(150000);
    bad_pol["peak_util_permille"] = serde_json::json!(937);
    bad_pol["underruns"] = serde_json::json!(2);
    bad_pol["lifetime_underruns"] = serde_json::json!(2);
    bad_pol["timeouts"] = serde_json::json!(1);
    bad_pol["lifetime_timeouts"] = serde_json::json!(1);
    bad_pol["bus_util_permille"] = serde_json::json!({
        "samples": 120,
        "avg": 780,
        "p50": 790,
        "p90": 860,
        "p99": 910,
        "max": 937,
        "lifetime_max": 937
    });
    bad_pol["stall_us"] = serde_json::json!({
        "samples": 120,
        "avg": 1800,
        "p50": 1700,
        "p90": 2400,
        "p99": 3200,
        "max": 6400,
        "lifetime_max": 6400
    });
    bad_pol["channels"][0]["window_peak_stall_us"] = serde_json::json!(6400);
    bad_pol["channels"][0]["lifetime_peak_stall_us"] = serde_json::json!(6400);
    bad_pol["channels"][0]["underruns"] = serde_json::json!(2);
    bad_pol["channels"][0]["lifetime_underruns"] = serde_json::json!(2);
    bad_pol["channels"][0]["timeouts"] = serde_json::json!(1);
    bad_pol["channels"][0]["lifetime_timeouts"] = serde_json::json!(1);
    std::fs::write(
        files_dir.join("dma-contention.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy violation must fail");
    let err_pol = String::from_utf8_lossy(&res.stderr);
    assert!(err_pol.contains("max_bus_util_p99_permille"), "{err_pol}");
    assert!(err_pol.contains("max_stall_p99_us"), "{err_pol}");
    assert!(err_pol.contains("max_stall_max_us"), "{err_pol}");
    assert!(err_pol.contains("require_zero_underruns"), "{err_pol}");
    assert!(err_pol.contains("require_zero_timeouts"), "{err_pol}");

    // 3. Fail-closed on non-monotonic distribution window.
    let mut bad_win = good_dma.clone();
    bad_win["stall_us"]["p90"] = serde_json::json!(290);
    std::fs::write(
        files_dir.join("dma-contention.json"),
        serde_json::to_vec_pretty(&bad_win).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-win"));
    assert!(!res.status.success(), "non-monotonic window must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("not monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on forbidden `min` key.
    let mut bad_min = good_dma;
    bad_min["stall_us"]["min"] = serde_json::json!(10);
    std::fs::write(
        files_dir.join("dma-contention.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_health_rollup_gate_reproduces_and_fails_closed_under_empty_path() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let root = dir.path();

    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_rollup = serde_json::json!({
        "overall": "ok",
        "health_score_permille": 1000,
        "active_count": 16,
        "ok_count": 16,
        "warn_count": 0,
        "degraded_count": 0,
        "critical_count": 0,
        "active_subsystem_mask": 65535,
        "worst_subsystem": "",
        "subsystems": [
            { "id": 0,  "name": "power",    "verdict": "ok", "detail": 308 },
            { "id": 1,  "name": "peers",    "verdict": "ok", "detail": 3 },
            { "id": 2,  "name": "stages",   "verdict": "ok", "detail": 18500 },
            { "id": 3,  "name": "net",      "verdict": "ok", "detail": 9700 },
            { "id": 4,  "name": "pacer",    "verdict": "ok", "detail": 1000 },
            { "id": 5,  "name": "memory",   "verdict": "ok", "detail": 540 },
            { "id": 6,  "name": "exposure", "verdict": "ok", "detail": 9500 },
            { "id": 7,  "name": "calib",    "verdict": "ok", "detail": 180 },
            { "id": 8,  "name": "serial",   "verdict": "ok", "detail": 0 },
            { "id": 9,  "name": "vision",   "verdict": "ok", "detail": 142 },
            { "id": 10, "name": "latency",  "verdict": "ok", "detail": 24800 },
            { "id": 11, "name": "cores",    "verdict": "ok", "detail": 960 },
            { "id": 12, "name": "dma",      "verdict": "ok", "detail": 320 },
            { "id": 13, "name": "boot",     "verdict": "ok", "detail": 1 },
            { "id": 14, "name": "optics",   "verdict": "ok", "detail": 5400 },
            { "id": 15, "name": "mode",     "verdict": "ok", "detail": 0 }
        ]
    });
    std::fs::write(
        files_dir.join("health-rollup.json"),
        serde_json::to_vec_pretty(&good_rollup).expect("ser good rollup"),
    )
    .expect("w good rollup");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/health-rollup-proof.toml"),
        r#"version = 1
name = "health-rollup-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-health-rollup-gate"
verify = "gaia.check.mcu-health-rollup-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "health-rollup.json"
"art.kind" = "report"
"gate.product" = "rollup-unit"
"gate.required_health_score_permille" = 900
"gate.max_degraded_count" = 0
"gate.require_zero_critical" = true
"gate.required_active_subsystems" = 16
"gate.fail_on_violation" = true
"verify.required_health_score_permille" = 900
"verify.max_degraded_count" = 0
"verify.require_zero_critical" = true
"verify.required_active_subsystems" = 16
"policy.product" = "rollup-unit"
"policy.required_formats" = "gaia.mcu-health-rollup-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "health-rollup-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "rollup"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "health-rollup-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Verbatim 16-subsystem 0xFFFF Daedalus /v1/health/rollup JSON reproduces byte-for-byte under PATH="".
    let s1 = root.join("store-a");
    let s2 = root.join("store-b");
    let r1 = run(&s1);
    assert!(
        r1.status.success(),
        "clean health-rollup gate failed:\n{}",
        String::from_utf8_lossy(&r1.stderr)
    );
    let r2 = run(&s2);
    assert!(
        r2.status.success(),
        "second health-rollup gate failed:\n{}",
        String::from_utf8_lossy(&r2.stderr)
    );
    let out1 = parse_map(&r1.stdout);
    let out2 = parse_map(&r2.stdout);
    for key in [
        "rollup.report",
        "rollup.summary",
        "rollup.verify",
        "rollup.policy",
    ] {
        assert_eq!(
            std::fs::read(&out1[key]).expect("ra"),
            std::fs::read(&out2[key]).expect("rb"),
            "{key} must reproduce byte-for-byte under PATH=\"\""
        );
    }
    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out1["rollup.verify"]).expect("rv")).expect("pv");
    assert_eq!(ver_json["format"], "gaia.mcu-health-rollup-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_overall"], "ok");
    assert_eq!(ver_json["floor_health_score_permille"], 1000);
    assert_eq!(ver_json["floor_active_subsystems"], 16);
    assert_eq!(ver_json["common_active_subsystem_mask"], 65535);
    assert_eq!(ver_json["common_active_subsystem_mask_hex"], "0xffff");
    assert_eq!(ver_json["total_ok_count"], 16);
    assert_eq!(ver_json["total_warn_count"], 0);
    assert_eq!(ver_json["total_degraded_count"], 0);
    assert_eq!(ver_json["total_critical_count"], 0);
    assert_eq!(ver_json["worst_subsystem"], "");

    // 2. Fail-closed on all 4 health-rollup policy thresholds (score, degraded, critical, active_subsystems).
    let mut bad_pol = good_rollup.clone();
    bad_pol["overall"] = serde_json::json!("critical");
    bad_pol["health_score_permille"] = serde_json::json!(400);
    bad_pol["active_count"] = serde_json::json!(15);
    bad_pol["ok_count"] = serde_json::json!(13);
    bad_pol["warn_count"] = serde_json::json!(0);
    bad_pol["degraded_count"] = serde_json::json!(1);
    bad_pol["critical_count"] = serde_json::json!(1);
    bad_pol["active_subsystem_mask"] = serde_json::json!("0x7fff");
    bad_pol["worst_subsystem"] = serde_json::json!("dma");
    if let Some(subs) = bad_pol["subsystems"].as_array_mut() {
        subs.pop(); // drop bit 15 (`mode`) so active_count == 15 < 16
        subs[10]["verdict"] = serde_json::json!("degraded");
        subs[12]["verdict"] = serde_json::json!("critical");
    }
    std::fs::write(
        files_dir.join("health-rollup.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy violation must fail");
    let err_pol = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_pol.contains("required_health_score_permille"),
        "{err_pol}"
    );
    assert!(err_pol.contains("max_degraded_count"), "{err_pol}");
    assert!(err_pol.contains("require_zero_critical"), "{err_pol}");
    assert!(err_pol.contains("required_active_subsystems"), "{err_pol}");

    // 3. Fail-closed on subsystem mask contradiction.
    let mut bad_mask = good_rollup.clone();
    bad_mask["active_subsystem_mask"] = serde_json::json!(65534);
    std::fs::write(
        files_dir.join("health-rollup.json"),
        serde_json::to_vec_pretty(&bad_mask).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mask"));
    assert!(!res.status.success(), "mask contradiction must fail");
    let err_mask = String::from_utf8_lossy(&res.stderr);
    assert!(err_mask.contains("active_subsystem_mask"), "{err_mask}");

    // 4. Fail-closed on forbidden `min` key.
    let mut bad_min = good_rollup;
    bad_min["min_score"] = serde_json::json!(900);
    std::fs::write(
        files_dir.join("health-rollup.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_work_scheduler_gate_reproduces_and_fails_closed_under_empty_path() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let root = dir.path();

    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_sched = serde_json::json!({
        "health": "balanced",
        "job_count": 4,
        "frames_planned": 120,
        "windows_completed": 1,
        "last_grant_mask": 5,
        "last_remaining_headroom_us": 3400,
        "total_grants": 144,
        "total_deferrals": 12,
        "total_deadline_overrides": 0,
        "heavy_collisions_avoided": 6,
        "window_deferrals": 12,
        "window_deadline_overrides": 0,
        "headroom_us": {
            "samples": 120,
            "avg": 3420,
            "p50": 3400,
            "p90": 4100,
            "p99": 4600,
            "max": 5200,
            "lifetime_max": 5200
        },
        "defer_age_frames": {
            "samples": 12,
            "avg": 1,
            "p50": 1,
            "p90": 1,
            "p99": 1,
            "max": 2,
            "lifetime_max": 2
        },
        "jobs": [
            { "id": 0, "tag": "ae",    "cadence_frames": 2, "max_defer_frames": 4, "priority": 220, "ewma_cost_us": 420,  "last_actual_us": 410,  "max_actual_us": 480,  "grants": 60, "deferrals": 0, "deadline_overrides": 0, "max_defer_age": 0 },
            { "id": 1, "tag": "touch", "cadence_frames": 3, "max_defer_frames": 6, "priority": 180, "ewma_cost_us": 310,  "last_actual_us": 300,  "max_actual_us": 360,  "grants": 36, "deferrals": 2, "deadline_overrides": 0, "max_defer_age": 1 },
            { "id": 2, "tag": "hud",   "cadence_frames": 4, "max_defer_frames": 6, "priority": 160, "ewma_cost_us": 1950, "last_actual_us": 1920, "max_actual_us": 2100, "grants": 28, "deferrals": 4, "deadline_overrides": 0, "max_defer_age": 2 },
            { "id": 3, "tag": "jpeg",  "cadence_frames": 6, "max_defer_frames": 8, "priority": 140, "ewma_cost_us": 2200, "last_actual_us": 2180, "max_actual_us": 2450, "grants": 20, "deferrals": 6, "deadline_overrides": 0, "max_defer_age": 2 }
        ]
    });
    std::fs::write(
        files_dir.join("work-scheduler.json"),
        serde_json::to_vec_pretty(&good_sched).expect("ser good sched"),
    )
    .expect("w good sched");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/work-scheduler-proof.toml"),
        r#"version = 1
name = "work-scheduler-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-work-scheduler-gate"
verify = "gaia.check.mcu-work-scheduler-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "work-scheduler.json"
"art.kind" = "report"
"gate.product" = "sched-unit"
"gate.max_deadline_overrides" = 0
"gate.max_deferral_p99_frames" = 2
"gate.max_deferral_max_frames" = 4
"gate.max_job_ewma_cost_us" = 4000
"gate.fail_on_violation" = true
"verify.max_deadline_overrides" = 0
"verify.max_deferral_p99_frames" = 2
"verify.max_deferral_max_frames" = 4
"verify.max_job_ewma_cost_us" = 4000
"policy.product" = "sched-unit"
"policy.required_formats" = "gaia.mcu-work-scheduler-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "work-scheduler-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "sched"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "work-scheduler-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Verbatim Daedalus work-scheduler JSON reproduces byte-for-byte across fresh stores under PATH="".
    let s1 = root.join("store-a");
    let s2 = root.join("store-b");
    let r1 = run(&s1);
    assert!(
        r1.status.success(),
        "clean work-scheduler gate failed:\n{}",
        String::from_utf8_lossy(&r1.stderr)
    );
    let r2 = run(&s2);
    assert!(
        r2.status.success(),
        "second work-scheduler gate failed:\n{}",
        String::from_utf8_lossy(&r2.stderr)
    );
    let out1 = parse_map(&r1.stdout);
    let out2 = parse_map(&r2.stdout);
    for key in [
        "sched.report",
        "sched.summary",
        "sched.verify",
        "sched.policy",
    ] {
        assert_eq!(
            std::fs::read(&out1[key]).expect("ra"),
            std::fs::read(&out2[key]).expect("rb"),
            "{key} must reproduce byte-for-byte under PATH=\"\""
        );
    }
    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out1["sched.verify"]).expect("rv")).expect("pv");
    assert_eq!(ver_json["format"], "gaia.mcu-work-scheduler-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_health"], "balanced");
    assert_eq!(ver_json["total_frames_planned"], 120);
    assert_eq!(ver_json["total_grants"], 144);
    assert_eq!(ver_json["total_deferrals"], 12);
    assert_eq!(ver_json["worst_deadline_overrides"], 0);
    assert_eq!(ver_json["worst_deferral_p99_frames"], 1);
    assert_eq!(ver_json["worst_deferral_max_frames"], 2);
    assert_eq!(ver_json["worst_job_ewma_cost_us"], 2200);
    assert_eq!(ver_json["total_heavy_collisions_avoided"], 6);

    // 2. Fail-closed on all 4 work-scheduler policy thresholds.
    let mut bad_pol = good_sched.clone();
    bad_pol["health"] = serde_json::json!("overloaded");
    bad_pol["total_deadline_overrides"] = serde_json::json!(2);
    bad_pol["window_deadline_overrides"] = serde_json::json!(2);
    bad_pol["defer_age_frames"] = serde_json::json!({
        "samples": 12,
        "avg": 3,
        "p50": 3,
        "p90": 4,
        "p99": 5,
        "max": 6,
        "lifetime_max": 6
    });
    bad_pol["jobs"][3]["ewma_cost_us"] = serde_json::json!(5500);
    bad_pol["jobs"][3]["deadline_overrides"] = serde_json::json!(2);
    bad_pol["jobs"][3]["max_defer_age"] = serde_json::json!(6);
    std::fs::write(
        files_dir.join("work-scheduler.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy violation must fail");
    let err_pol = String::from_utf8_lossy(&res.stderr);
    assert!(err_pol.contains("max_deadline_overrides"), "{err_pol}");
    assert!(err_pol.contains("max_deferral_p99_frames"), "{err_pol}");
    assert!(err_pol.contains("max_deferral_max_frames"), "{err_pol}");
    assert!(err_pol.contains("max_job_ewma_cost_us"), "{err_pol}");

    // 3. Fail-closed on non-monotonic headroom window.
    let mut bad_win = good_sched.clone();
    bad_win["headroom_us"]["p90"] = serde_json::json!(4900);
    std::fs::write(
        files_dir.join("work-scheduler.json"),
        serde_json::to_vec_pretty(&bad_win).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-win"));
    assert!(!res.status.success(), "non-monotonic window must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("not monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on forbidden `min` key.
    let mut bad_min = good_sched;
    bad_min["headroom_us"]["min"] = serde_json::json!(1000);
    std::fs::write(
        files_dir.join("work-scheduler.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_fleet_beacons_gate_reproduces_and_fails_closed_under_empty_path() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let root = dir.path();

    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_beacons: serde_json::Value = serde_json::from_str(
        r#"{
        "online_nodes": 3,
        "stale_nodes": 0,
        "ok_nodes": 3,
        "warn_nodes": 0,
        "degraded_nodes": 0,
        "critical_nodes": 0,
        "worst_overall": "ok",
        "worst_node_hash": 287454020,
        "worst_loop_max_us": 16800,
        "worst_det_max_us": 6200,
        "fleet_health_score_permille": 1000,
        "total_beacons_ingested": 360,
        "total_seq_gaps": 0,
        "total_out_of_order": 0,
        "decode_errors": 0,
        "stale_evictions": 0,
        "loop_max_us": {
            "samples": 3,
            "avg": 15200,
            "p50": 15200,
            "p90": 16800,
            "p99": 16800,
            "max": 16800
        },
        "temp_c_x10": {
            "samples": 3,
            "avg": 510,
            "p50": 510,
            "p90": 545,
            "p99": 545,
            "max": 545
        },
        "nodes": [
            {
                "node_id_hash": 287454020,
                "stale": false,
                "age_ms": 120,
                "seq": 120,
                "beacons_received": 120,
                "seq_gaps": 0,
                "out_of_order": 0,
                "overall_verdict": "ok",
                "health_score_permille": 1000,
                "active_subsystem_mask": 65535,
                "verdict_packed": 0,
                "fps_x10": 600,
                "det_p50_us": 4800,
                "det_max_us": 6200,
                "loop_p50_us": 14000,
                "loop_p99_us": 16200,
                "loop_max_us": 16800,
                "temp_c_x10": 545,
                "sram_util_permille": 520,
                "active_tags": 3
            },
            {
                "node_id_hash": 573785173,
                "stale": false,
                "age_ms": 90,
                "seq": 120,
                "beacons_received": 120,
                "seq_gaps": 0,
                "out_of_order": 0,
                "overall_verdict": "ok",
                "health_score_permille": 1000,
                "active_subsystem_mask": 65535,
                "verdict_packed": 0,
                "fps_x10": 600,
                "det_p50_us": 4500,
                "det_max_us": 5600,
                "loop_p50_us": 13500,
                "loop_p99_us": 14900,
                "loop_max_us": 15200,
                "temp_c_x10": 510,
                "sram_util_permille": 480,
                "active_tags": 2
            },
            {
                "node_id_hash": 860116326,
                "stale": false,
                "age_ms": 110,
                "seq": 120,
                "beacons_received": 120,
                "seq_gaps": 0,
                "out_of_order": 0,
                "overall_verdict": "ok",
                "health_score_permille": 1000,
                "active_subsystem_mask": 65535,
                "verdict_packed": 0,
                "fps_x10": 600,
                "det_p50_us": 4200,
                "det_max_us": 5100,
                "loop_p50_us": 12800,
                "loop_p99_us": 13400,
                "loop_max_us": 13600,
                "temp_c_x10": 475,
                "sram_util_permille": 450,
                "active_tags": 2
            }
        ]
    }"#,
    )
    .expect("good_beacons json");
    std::fs::write(
        files_dir.join("fleet-beacons.json"),
        serde_json::to_vec_pretty(&good_beacons).expect("ser good beacons"),
    )
    .expect("w good beacons");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/fleet-beacons-proof.toml"),
        r#"version = 1
name = "fleet-beacons-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-fleet-beacons-gate"
verify = "gaia.check.mcu-fleet-beacons-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "fleet-beacons.json"
"art.kind" = "report"
"gate.product" = "beacons-unit"
"gate.required_online_nodes" = 2
"gate.required_fleet_health_score_permille" = 900
"gate.max_worst_loop_max_us" = 33333
"gate.max_worst_det_max_us" = 12000
"gate.require_zero_critical_nodes" = true
"gate.fail_on_violation" = true
"verify.required_online_nodes" = 2
"verify.required_fleet_health_score_permille" = 900
"verify.max_worst_loop_max_us" = 33333
"verify.max_worst_det_max_us" = 12000
"verify.require_zero_critical_nodes" = true
"policy.product" = "beacons-unit"
"policy.required_formats" = "gaia.mcu-fleet-beacons-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "fleet-beacons-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "beacons"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "fleet-beacons-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Verbatim Daedalus /v1/fleet/beacons JSON reproduces byte-for-byte across fresh stores under PATH="".
    let s1 = root.join("store-a");
    let s2 = root.join("store-b");
    let r1 = run(&s1);
    assert!(
        r1.status.success(),
        "clean fleet-beacons gate failed:\n{}",
        String::from_utf8_lossy(&r1.stderr)
    );
    let r2 = run(&s2);
    assert!(
        r2.status.success(),
        "second fleet-beacons gate failed:\n{}",
        String::from_utf8_lossy(&r2.stderr)
    );
    let out1 = parse_map(&r1.stdout);
    let out2 = parse_map(&r2.stdout);
    for key in [
        "beacons.report",
        "beacons.summary",
        "beacons.verify",
        "beacons.policy",
    ] {
        assert_eq!(
            std::fs::read(&out1[key]).expect("ra"),
            std::fs::read(&out2[key]).expect("rb"),
            "{key} must reproduce byte-for-byte under PATH=\"\""
        );
    }
    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out1["beacons.verify"]).expect("rv")).expect("pv");
    assert_eq!(ver_json["format"], "gaia.mcu-fleet-beacons-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_overall"], "ok");
    assert_eq!(ver_json["floor_online_nodes"], 3);
    assert_eq!(ver_json["total_online_nodes"], 3);
    assert_eq!(ver_json["total_stale_nodes"], 0);
    assert_eq!(ver_json["total_critical_nodes"], 0);
    assert_eq!(ver_json["floor_fleet_health_score_permille"], 1000);
    assert_eq!(ver_json["worst_loop_max_us"], 16800);
    assert_eq!(ver_json["worst_det_max_us"], 6200);
    assert_eq!(ver_json["worst_temp_max_c_x10"], 545);

    // 2. Fail-closed on all 5 fleet-beacons policy thresholds.
    let bad_pol: serde_json::Value = serde_json::from_str(
        r#"{
        "online_nodes": 1,
        "stale_nodes": 1,
        "ok_nodes": 0,
        "warn_nodes": 0,
        "degraded_nodes": 0,
        "critical_nodes": 1,
        "worst_overall": "critical",
        "worst_node_hash": 287454020,
        "worst_loop_max_us": 42000,
        "worst_det_max_us": 15500,
        "fleet_health_score_permille": 450,
        "total_beacons_ingested": 20,
        "total_seq_gaps": 0,
        "total_out_of_order": 0,
        "decode_errors": 0,
        "stale_evictions": 0,
        "loop_max_us": {
            "samples": 1,
            "avg": 42000,
            "p50": 42000,
            "p90": 42000,
            "p99": 42000,
            "max": 42000
        },
        "temp_c_x10": {
            "samples": 1,
            "avg": 815,
            "p50": 815,
            "p90": 815,
            "p99": 815,
            "max": 815
        },
        "nodes": [
            {
                "node_id_hash": 287454020,
                "stale": false,
                "age_ms": 120,
                "seq": 10,
                "beacons_received": 10,
                "seq_gaps": 0,
                "out_of_order": 0,
                "overall_verdict": "critical",
                "health_score_permille": 450,
                "active_subsystem_mask": 65535,
                "verdict_packed": 3,
                "fps_x10": 238,
                "det_p50_us": 11000,
                "det_max_us": 15500,
                "loop_p50_us": 36000,
                "loop_p99_us": 41000,
                "loop_max_us": 42000,
                "temp_c_x10": 815,
                "sram_util_permille": 910,
                "active_tags": 1
            },
            {
                "node_id_hash": 573785173,
                "stale": true,
                "age_ms": 9500,
                "seq": 10,
                "beacons_received": 10,
                "seq_gaps": 0,
                "out_of_order": 0,
                "overall_verdict": "ok",
                "health_score_permille": 1000,
                "active_subsystem_mask": 65535,
                "verdict_packed": 0,
                "fps_x10": 600,
                "det_p50_us": 4500,
                "det_max_us": 5600,
                "loop_p50_us": 13500,
                "loop_p99_us": 14900,
                "loop_max_us": 15200,
                "temp_c_x10": 510,
                "sram_util_permille": 480,
                "active_tags": 2
            }
        ]
    }"#,
    )
    .expect("bad_pol json");
    std::fs::write(
        files_dir.join("fleet-beacons.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy violation must fail");
    let err_pol = String::from_utf8_lossy(&res.stderr);
    assert!(err_pol.contains("required_online_nodes"), "{err_pol}");
    assert!(
        err_pol.contains("required_fleet_health_score_permille"),
        "{err_pol}"
    );
    assert!(err_pol.contains("max_worst_loop_max_us"), "{err_pol}");
    assert!(err_pol.contains("max_worst_det_max_us"), "{err_pol}");
    assert!(err_pol.contains("require_zero_critical_nodes"), "{err_pol}");

    // 3. Fail-closed on non-monotonic signed temp_c_x10 window.
    let mut bad_win = good_beacons.clone();
    bad_win["temp_c_x10"]["p90"] = serde_json::json!(600);
    std::fs::write(
        files_dir.join("fleet-beacons.json"),
        serde_json::to_vec_pretty(&bad_win).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-win"));
    assert!(!res.status.success(), "non-monotonic window must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("not monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on count invariant contradiction (reported verdict counts != online nodes).
    let mut bad_cnt = good_beacons.clone();
    bad_cnt["ok_nodes"] = serde_json::json!(2);
    std::fs::write(
        files_dir.join("fleet-beacons.json"),
        serde_json::to_vec_pretty(&bad_cnt).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-cnt"));
    assert!(!res.status.success(), "count contradiction must fail");
    let err_cnt = String::from_utf8_lossy(&res.stderr);
    assert!(err_cnt.contains("contradict online nodes"), "{err_cnt}");

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_beacons;
    bad_min["loop_max_us"]["min"] = serde_json::json!(12000);
    std::fs::write(
        files_dir.join("fleet-beacons.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_vision_compliance_gate_reproduces_and_fails_closed_under_empty_path() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let root = dir.path();

    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_vision: serde_json::Value = serde_json::from_str(
        r#"{
        "overall": "pass",
        "vision_score_permille": 1000,
        "active_count": 6,
        "pass_count": 6,
        "warn_count": 0,
        "fail_count": 0,
        "active_check_mask": 63,
        "worst_check": "",
        "checks": [
            { "id": 0, "name": "pose",     "verdict": "pass", "detail": 200 },
            { "id": 1, "name": "coplanar", "verdict": "pass", "detail": 1000 },
            { "id": 2, "name": "latency",  "verdict": "pass", "detail": 1000 },
            { "id": 3, "name": "pacer",    "verdict": "pass", "detail": 1000 },
            { "id": 4, "name": "ae",       "verdict": "pass", "detail": 8500 },
            { "id": 5, "name": "sync",     "verdict": "pass", "detail": 1000 }
        ]
    }"#,
    )
    .expect("good_vision json");
    std::fs::write(
        files_dir.join("vision-compliance.json"),
        serde_json::to_vec_pretty(&good_vision).expect("ser good vision"),
    )
    .expect("w good vision");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/vision-compliance-proof.toml"),
        r#"version = 1
name = "vision-compliance-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-vision-compliance-gate"
verify = "gaia.check.mcu-vision-compliance-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "vision-compliance.json"
"art.kind" = "report"
"gate.product" = "vision-unit"
"gate.required_vision_score_permille" = 900
"gate.required_active_checks" = 6
"gate.max_warn_count" = 0
"gate.require_zero_fail_count" = true
"gate.fail_on_violation" = true
"verify.required_vision_score_permille" = 900
"verify.required_active_checks" = 6
"verify.max_warn_count" = 0
"verify.require_zero_fail_count" = true
"policy.product" = "vision-unit"
"policy.required_formats" = "gaia.mcu-vision-compliance-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "vision-compliance-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "vision"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "vision-compliance-proof"
"#,
    )
    .expect("w product");

    let run = |store_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store_dir)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia")
    };
    let parse_map = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && k.contains('.')
            {
                m.insert(k.to_string(), PathBuf::from(v));
            }
        }
        m
    };

    // 1. Verbatim Daedalus /v1/vision/compliance JSON reproduces byte-for-byte across fresh stores under PATH="".
    let s1 = root.join("store-a");
    let s2 = root.join("store-b");
    let r1 = run(&s1);
    assert!(
        r1.status.success(),
        "clean vision-compliance gate failed:\n{}",
        String::from_utf8_lossy(&r1.stderr)
    );
    let r2 = run(&s2);
    assert!(
        r2.status.success(),
        "second vision-compliance gate failed:\n{}",
        String::from_utf8_lossy(&r2.stderr)
    );
    let out1 = parse_map(&r1.stdout);
    let out2 = parse_map(&r2.stdout);
    for key in [
        "vision.report",
        "vision.summary",
        "vision.verify",
        "vision.policy",
    ] {
        assert_eq!(
            std::fs::read(&out1[key]).expect("ra"),
            std::fs::read(&out2[key]).expect("rb"),
            "{key} must reproduce byte-for-byte under PATH=\"\""
        );
    }
    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out1["vision.verify"]).expect("rv")).expect("pv");
    assert_eq!(ver_json["format"], "gaia.mcu-vision-compliance-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_overall"], "pass");
    assert_eq!(ver_json["floor_vision_score_permille"], 1000);
    assert_eq!(ver_json["floor_active_count"], 6);
    assert_eq!(ver_json["common_active_mask"], 63);
    assert_eq!(ver_json["common_active_mask_hex"], "0x3f");
    assert_eq!(ver_json["total_pass_count"], 6);
    assert_eq!(ver_json["total_warn_count"], 0);
    assert_eq!(ver_json["total_fail_count"], 0);

    // 2. Fail-closed on all 4 vision-compliance policy thresholds.
    let bad_pol: serde_json::Value = serde_json::from_str(
        r#"{
        "overall": "fail",
        "vision_score_permille": 525,
        "active_count": 4,
        "pass_count": 2,
        "warn_count": 1,
        "fail_count": 1,
        "active_check_mask": 15,
        "worst_check": "latency",
        "checks": [
            { "id": 0, "name": "pose",     "verdict": "pass", "detail": 200 },
            { "id": 1, "name": "coplanar", "verdict": "warn", "detail": 750 },
            { "id": 2, "name": "latency",  "verdict": "fail", "detail": 600 },
            { "id": 3, "name": "pacer",    "verdict": "pass", "detail": 995 }
        ]
    }"#,
    )
    .expect("bad_pol json");
    std::fs::write(
        files_dir.join("vision-compliance.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy violation must fail");
    let err_pol = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_pol.contains("required_vision_score_permille"),
        "{err_pol}"
    );
    assert!(err_pol.contains("required_active_checks"), "{err_pol}");
    assert!(err_pol.contains("max_warn_count"), "{err_pol}");
    assert!(err_pol.contains("require_zero_fail_count"), "{err_pol}");

    // 3. Fail-closed on pass_count + warn_count + fail_count != active_check_mask.count_ones().
    let mut bad_sum = good_vision.clone();
    bad_sum["pass_count"] = serde_json::json!(5);
    std::fs::write(
        files_dir.join("vision-compliance.json"),
        serde_json::to_vec_pretty(&bad_sum).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-sum"));
    assert!(!res.status.success(), "count sum mismatch must fail");
    let err_sum = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_sum.contains("active_check_mask.count_ones()"),
        "{err_sum}"
    );

    // 4. Fail-closed on verdict contradiction (overall=pass with fail_count=1).
    let bad_verdict: serde_json::Value = serde_json::from_str(
        r#"{
        "overall": "pass",
        "vision_score_permille": 650,
        "active_count": 2,
        "pass_count": 1,
        "warn_count": 0,
        "fail_count": 1,
        "active_check_mask": 3,
        "worst_check": "",
        "checks": [
            { "id": 0, "name": "pose",     "verdict": "pass", "detail": 200 },
            { "id": 1, "name": "coplanar", "verdict": "fail", "detail": 400 }
        ]
    }"#,
    )
    .expect("bad_verdict json");
    std::fs::write(
        files_dir.join("vision-compliance.json"),
        serde_json::to_vec_pretty(&bad_verdict).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-verdict"));
    assert!(!res.status.success(), "verdict contradiction must fail");
    let err_verdict = String::from_utf8_lossy(&res.stderr);
    assert!(
        err_verdict.contains("contradicts verdict counts"),
        "{err_verdict}"
    );

    // 5. Fail-closed on forbidden `min_*` key.
    let mut bad_min = good_vision;
    bad_min["min_score"] = serde_json::json!(900);
    std::fs::write(
        files_dir.join("vision-compliance.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_vision_budget_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_budget: serde_json::Value = serde_json::from_str(
        r#"{
  "verdict": "on_budget",
  "dominant_stage": "detect",
  "target_period_us": 20000,
  "window_samples": 120,
  "windows_completed": 1,
  "overrun_frames": 0,
  "overrun_rate_permille": 0,
  "last": {
    "detect_us": 6500,
    "pose_us": 2000,
    "overlay_us": 800,
    "encode_us": 2200,
    "comms_us": 500,
    "total_us": 12000,
    "headroom_us": 8000,
    "overrun_us": 0,
    "utilization_permille": 600,
    "headroom_signed_us": 8000,
    "overrun": false,
    "dominant_stage": "detect"
  },
  "window": { "frames": 120, "overrun_frames": 0, "overrun_rate_permille": 0, "max_overrun_us": 0 },
  "lifetime": { "frames": 120, "overrun_frames": 0, "overrun_rate_permille": 0, "max_overrun_us": 0 },
  "total_us": { "samples": 120, "avg": 11800, "p50": 11700, "p90": 12000, "p99": 12400, "max": 12800, "lifetime_max": 13100 },
  "headroom_us": { "samples": 120, "avg": 8200, "p50": 8300, "p90": 8500, "p99": 8700, "max": 9000, "lifetime_max": 9200 },
  "stages": {
    "detect":  { "samples": 120, "avg": 6400, "p50": 6350, "p90": 6550, "p99": 6700, "max": 6900, "lifetime_max": 7000 },
    "pose":    { "samples": 120, "avg": 2000, "p50": 1950, "p90": 2100, "p99": 2200, "max": 2300, "lifetime_max": 2400 },
    "overlay": { "samples": 120, "avg": 800,  "p50": 780,  "p90": 850,  "p99": 900,  "max": 950,  "lifetime_max": 1000 },
    "encode":  { "samples": 120, "avg": 2100, "p50": 2050, "p90": 2200, "p99": 2300, "max": 2400, "lifetime_max": 2500 },
    "comms":   { "samples": 120, "avg": 500,  "p50": 480,  "p90": 540,  "p99": 580,  "max": 620,  "lifetime_max": 650 }
  }
}"#,
    )
    .expect("parse good budget");
    std::fs::write(
        files_dir.join("vision-budget.json"),
        serde_json::to_vec_pretty(&good_budget).expect("ser good"),
    )
    .expect("w good budget");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/vision-budget-proof.toml"),
        r#"version = 1
name = "vision-budget-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-vision-budget-gate"
verify = "gaia.check.mcu-vision-budget-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "vision-budget.json"
"art.kind" = "report"
"gate.product" = "vision-budget-proof"
"gate.max_overrun_rate_permille" = 0
"gate.max_loop_utilization_permille" = 850
"gate.max_total_p99_us" = 18000
"gate.max_total_max_us" = 20000
"gate.require_on_budget_or_tight" = true
"gate.fail_on_violation" = true
"verify.max_overrun_rate_permille" = 0
"verify.max_loop_utilization_permille" = 850
"verify.max_total_p99_us" = 18000
"verify.max_total_max_us" = 20000
"verify.require_on_budget_or_tight" = true
"policy.product" = "vision-budget-proof"
"policy.required_formats" = "gaia.mcu-vision-budget-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "vision-budget-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "vision-budget-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia build")
    };

    let parse_out = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Clean pass + cross-store byte reproducibility under PATH="".
    let res_a = run(&root.join("store-a"));
    assert!(
        res_a.status.success(),
        "clean vision-budget gate failed:\n{}",
        String::from_utf8_lossy(&res_a.stderr)
    );
    let res_b = run(&root.join("store-b"));
    assert!(
        res_b.status.success(),
        "second vision-budget gate failed:\n{}",
        String::from_utf8_lossy(&res_b.stderr)
    );
    let out_a = parse_out(&res_a.stdout);
    let out_b = parse_out(&res_b.stdout);
    for key in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must reproduce byte-for-byte"
        );
    }

    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.verify"]).expect("read ver"))
            .expect("parse ver");
    assert_eq!(ver_json["format"], "gaia.mcu-vision-budget-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_verdict"], "on_budget");
    assert_eq!(ver_json["dominant_stage"], "detect");
    assert_eq!(ver_json["worst_loop_utilization_permille"], 620);
    assert_eq!(ver_json["worst_total_p99_us"], 12400);
    assert_eq!(ver_json["worst_total_max_us"], 12800);
    gaia_report::reject_vision_budget_forbidden_min_keys(&ver_json, "")
        .expect("verify receipt must have zero min keys");

    // 2. Fail-closed on loop utilization / total P99 violation.
    let mut bad_p99 = good_budget.clone();
    bad_p99["verdict"] = serde_json::json!("tight");
    bad_p99["total_us"]["avg"] = serde_json::json!(17500);
    bad_p99["total_us"]["p50"] = serde_json::json!(17500);
    bad_p99["total_us"]["p90"] = serde_json::json!(18000);
    bad_p99["total_us"]["p99"] = serde_json::json!(18500);
    bad_p99["total_us"]["max"] = serde_json::json!(19000);
    bad_p99["total_us"]["lifetime_max"] = serde_json::json!(19000);
    std::fs::write(
        files_dir.join("vision-budget.json"),
        serde_json::to_vec_pretty(&bad_p99).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-p99"));
    assert!(!res.status.success(), "p99/util breach must fail");
    let stderr = String::from_utf8_lossy(&res.stderr);
    assert!(
        stderr.contains("max_loop_utilization_permille") && stderr.contains("max_total_p99_us"),
        "{stderr}"
    );

    // 3. Fail-closed on overrun rate + total max + require_on_budget_or_tight.
    let mut bad_ovr = good_budget.clone();
    bad_ovr["verdict"] = serde_json::json!("overrun");
    bad_ovr["overrun_frames"] = serde_json::json!(6);
    bad_ovr["overrun_rate_permille"] = serde_json::json!(50);
    bad_ovr["window"]["overrun_frames"] = serde_json::json!(6);
    bad_ovr["window"]["overrun_rate_permille"] = serde_json::json!(50);
    bad_ovr["window"]["max_overrun_us"] = serde_json::json!(1500);
    bad_ovr["lifetime"]["overrun_frames"] = serde_json::json!(6);
    bad_ovr["lifetime"]["overrun_rate_permille"] = serde_json::json!(50);
    bad_ovr["lifetime"]["max_overrun_us"] = serde_json::json!(1500);
    bad_ovr["total_us"]["max"] = serde_json::json!(21500);
    bad_ovr["total_us"]["lifetime_max"] = serde_json::json!(21500);
    std::fs::write(
        files_dir.join("vision-budget.json"),
        serde_json::to_vec_pretty(&bad_ovr).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-ovr"));
    assert!(!res.status.success(), "overrun must fail");
    let stderr = String::from_utf8_lossy(&res.stderr);
    assert!(
        stderr.contains("max_overrun_rate_permille")
            && stderr.contains("max_total_max_us")
            && stderr.contains("require_on_budget_or_tight"),
        "{stderr}"
    );

    // 4. Fail-closed on non-monotonic stage distribution (`p90 > p99`).
    let mut bad_mono = good_budget.clone();
    bad_mono["stages"]["detect"]["p90"] = serde_json::json!(6800);
    std::fs::write(
        files_dir.join("vision-budget.json"),
        serde_json::to_vec_pretty(&bad_mono).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mono"));
    assert!(!res.status.success(), "non-monotonic stage must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("monotonic percentile"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on `lifetime_max < max`.
    let mut bad_lmax = good_budget.clone();
    bad_lmax["total_us"]["lifetime_max"] = serde_json::json!(12000);
    std::fs::write(
        files_dir.join("vision-budget.json"),
        serde_json::to_vec_pretty(&bad_lmax).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-lmax"));
    assert!(!res.status.success(), "lifetime_max < max must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("lifetime_max"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 6. Fail-closed on forbidden `min` key.
    let mut bad_min = good_budget;
    bad_min["stages"]["pose"]["min"] = serde_json::json!(1500);
    std::fs::write(
        files_dir.join("vision-budget.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_camera_integrity_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_integrity: serde_json::Value = serde_json::from_str(
        r#"{
  "verdict": "clean",
  "target_period_us": 20000,
  "window_samples": 120,
  "windows_completed": 2,
  "total_frames": 120,
  "sof_skip_count": 0,
  "frame_drop_count": 0,
  "crc_err_count": 0,
  "dma_underrun_count": 0,
  "stale_frame_count": 0,
  "drop_rate_permille": 0,
  "crc_err_rate_permille": 0,
  "clean_streak": 240,
  "max_clean_streak": 240,
  "last": {
    "period_us": 20100,
    "jitter_us": 100,
    "clean": true,
    "sof_skip": false,
    "frame_drop": false,
    "crc_err": false,
    "dma_underrun": false,
    "stale_frame": false
  },
  "window": {
    "total_frames": 120,
    "sof_skip_count": 0,
    "frame_drop_count": 0,
    "crc_err_count": 0,
    "dma_underrun_count": 0,
    "stale_frame_count": 0,
    "drop_rate_permille": 0,
    "crc_err_rate_permille": 0
  },
  "lifetime": {
    "total_frames": 240,
    "sof_skip_count": 0,
    "frame_drop_count": 0,
    "crc_err_count": 0,
    "dma_underrun_count": 0,
    "stale_frame_count": 0,
    "drop_rate_permille": 0,
    "crc_err_rate_permille": 0
  },
  "jitter_us": {
    "samples": 120,
    "avg": 110,
    "p50": 100,
    "p90": 180,
    "p99": 250,
    "max": 320,
    "lifetime_max": 400
  }
}"#,
    )
    .expect("parse good integrity");
    std::fs::write(
        files_dir.join("camera-integrity.json"),
        serde_json::to_vec_pretty(&good_integrity).expect("ser good"),
    )
    .expect("w good integrity");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/camera-integrity-proof.toml"),
        r#"version = 1
name = "camera-integrity-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-camera-integrity-gate"
verify = "gaia.check.mcu-camera-integrity-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "camera-integrity.json"
"art.kind" = "report"
"gate.product" = "camera-integrity-proof"
"gate.max_drop_rate_permille" = 0
"gate.max_crc_err_rate_permille" = 0
"gate.max_sof_skip_count" = 0
"gate.max_dma_underrun_count" = 0
"gate.max_jitter_p99_us" = 2000
"gate.require_clean_or_degraded" = true
"gate.fail_on_violation" = true
"verify.max_drop_rate_permille" = 0
"verify.max_crc_err_rate_permille" = 0
"verify.max_sof_skip_count" = 0
"verify.max_dma_underrun_count" = 0
"verify.max_jitter_p99_us" = 2000
"verify.require_clean_or_degraded" = true
"policy.product" = "camera-integrity-proof"
"policy.required_formats" = "gaia.mcu-camera-integrity-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "camera-integrity-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "camera-integrity-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia build")
    };

    let parse_out = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Clean pass + cross-store byte reproducibility under PATH="".
    let res_a = run(&root.join("store-a"));
    assert!(
        res_a.status.success(),
        "clean camera-integrity gate failed:\n{}",
        String::from_utf8_lossy(&res_a.stderr)
    );
    let res_b = run(&root.join("store-b"));
    assert!(
        res_b.status.success(),
        "second camera-integrity gate failed:\n{}",
        String::from_utf8_lossy(&res_b.stderr)
    );
    let out_a = parse_out(&res_a.stdout);
    let out_b = parse_out(&res_b.stdout);
    for key in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must reproduce byte-for-byte"
        );
    }

    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.verify"]).expect("read ver"))
            .expect("parse ver");
    assert_eq!(ver_json["format"], "gaia.mcu-camera-integrity-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_verdict"], "clean");
    assert_eq!(ver_json["worst_jitter_p99_us"], 250);
    assert_eq!(ver_json["worst_jitter_lifetime_max_us"], 400);
    gaia_report::reject_camera_integrity_forbidden_min_keys(&ver_json, "")
        .expect("verify receipt must have zero min keys");

    // 2. Fail-closed on policy breach (faulted verdict, drops, CRC errs, SOF skips, DMA underruns, P99 jitter).
    let mut bad_pol = good_integrity.clone();
    bad_pol["verdict"] = serde_json::json!("faulted");
    bad_pol["sof_skip_count"] = serde_json::json!(2);
    bad_pol["frame_drop_count"] = serde_json::json!(6);
    bad_pol["crc_err_count"] = serde_json::json!(6);
    bad_pol["dma_underrun_count"] = serde_json::json!(1);
    bad_pol["drop_rate_permille"] = serde_json::json!(50);
    bad_pol["crc_err_rate_permille"] = serde_json::json!(50);
    bad_pol["window"]["sof_skip_count"] = serde_json::json!(2);
    bad_pol["window"]["frame_drop_count"] = serde_json::json!(6);
    bad_pol["window"]["crc_err_count"] = serde_json::json!(6);
    bad_pol["window"]["dma_underrun_count"] = serde_json::json!(1);
    bad_pol["window"]["drop_rate_permille"] = serde_json::json!(50);
    bad_pol["window"]["crc_err_rate_permille"] = serde_json::json!(50);
    bad_pol["lifetime"]["sof_skip_count"] = serde_json::json!(2);
    bad_pol["lifetime"]["frame_drop_count"] = serde_json::json!(6);
    bad_pol["lifetime"]["crc_err_count"] = serde_json::json!(6);
    bad_pol["lifetime"]["dma_underrun_count"] = serde_json::json!(1);
    bad_pol["lifetime"]["drop_rate_permille"] = serde_json::json!(25);
    bad_pol["lifetime"]["crc_err_rate_permille"] = serde_json::json!(25);
    bad_pol["jitter_us"]["p99"] = serde_json::json!(3000);
    bad_pol["jitter_us"]["max"] = serde_json::json!(3500);
    bad_pol["jitter_us"]["lifetime_max"] = serde_json::json!(3500);
    std::fs::write(
        files_dir.join("camera-integrity.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy breach must fail");
    let stderr = String::from_utf8_lossy(&res.stderr);
    for expected in [
        "require_clean_or_degraded",
        "max_drop_rate_permille",
        "max_crc_err_rate_permille",
        "max_sof_skip_count",
        "max_dma_underrun_count",
        "max_jitter_p99_us",
    ] {
        assert!(
            stderr.contains(expected),
            "missing `{expected}` in {stderr}"
        );
    }

    // 3. Fail-closed on non-monotonic jitter percentiles (`p90 > p99`).
    let mut bad_mono = good_integrity.clone();
    bad_mono["jitter_us"]["p90"] = serde_json::json!(300);
    bad_mono["jitter_us"]["p99"] = serde_json::json!(250);
    std::fs::write(
        files_dir.join("camera-integrity.json"),
        serde_json::to_vec_pretty(&bad_mono).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mono"));
    assert!(!res.status.success(), "non-monotonic jitter must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("non-monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on permille rate parity mismatch.
    let mut bad_rate = good_integrity.clone();
    bad_rate["frame_drop_count"] = serde_json::json!(12);
    bad_rate["window"]["frame_drop_count"] = serde_json::json!(12);
    bad_rate["lifetime"]["frame_drop_count"] = serde_json::json!(12);
    std::fs::write(
        files_dir.join("camera-integrity.json"),
        serde_json::to_vec_pretty(&bad_rate).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-rate"));
    assert!(!res.status.success(), "rate mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("drop_rate_permille"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_integrity;
    bad_min["jitter_us"]["min"] = serde_json::json!(10);
    std::fs::write(
        files_dir.join("camera-integrity.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_relay_link_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_relay: serde_json::Value = serde_json::from_str(
        r#"{
  "verdict": "healthy",
  "window_samples": 120,
  "windows_completed": 2,
  "now_ms": 5000,
  "stale_timeout_ms": 1000,
  "enabled_sinks": 2,
  "stale_sinks": 0,
  "total_frames": 120,
  "total_acked": 120,
  "total_crc_errors": 0,
  "total_drops": 0,
  "total_bytes_sent": 240000,
  "crc_err_rate_permille": 0,
  "drop_rate_permille": 0,
  "tx_throughput_kbps": 1200,
  "lifetime": {
    "total_frames": 240,
    "total_acked": 240,
    "total_crc_errors": 0,
    "total_drops": 0,
    "total_bytes_sent": 480000,
    "crc_err_rate_permille": 0,
    "drop_rate_permille": 0
  },
  "latency_us": {
    "samples": 120,
    "avg": 850,
    "p50": 800,
    "p90": 1400,
    "p99": 1800,
    "max": 2100,
    "lifetime_max": 2400
  },
  "sinks": [
    {
      "index": 0,
      "tag": "link_a",
      "frames_sent": 60,
      "frames_acked": 60,
      "crc_err_count": 0,
      "drop_count": 0,
      "bytes_sent": 120000,
      "crc_err_rate_permille": 0,
      "drop_rate_permille": 0,
      "last_seen_ms": 4950,
      "stale": false
    },
    {
      "index": 1,
      "tag": "link_b",
      "frames_sent": 60,
      "frames_acked": 60,
      "crc_err_count": 0,
      "drop_count": 0,
      "bytes_sent": 120000,
      "crc_err_rate_permille": 0,
      "drop_rate_permille": 0,
      "last_seen_ms": 4960,
      "stale": false
    }
  ]
}"#,
    )
    .expect("parse good relay");
    std::fs::write(
        files_dir.join("relay-link.json"),
        serde_json::to_vec_pretty(&good_relay).expect("ser good"),
    )
    .expect("w good relay");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/relay-link-proof.toml"),
        r#"version = 1
name = "relay-link-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-relay-link-gate"
verify = "gaia.check.mcu-relay-link-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "relay-link.json"
"art.kind" = "report"
"gate.product" = "relay-link-proof"
"gate.max_crc_err_rate_permille" = 0
"gate.max_drop_rate_permille" = 0
"gate.max_stale_sinks" = 0
"gate.max_tx_p99_us" = 5000
"gate.require_healthy_or_lossy" = true
"gate.fail_on_violation" = true
"verify.max_crc_err_rate_permille" = 0
"verify.max_drop_rate_permille" = 0
"verify.max_stale_sinks" = 0
"verify.max_tx_p99_us" = 5000
"verify.require_healthy_or_lossy" = true
"policy.product" = "relay-link-proof"
"policy.required_formats" = "gaia.mcu-relay-link-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "relay-link-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "relay-link-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia build")
    };

    let parse_out = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Clean pass + cross-store byte reproducibility under PATH="".
    let res_a = run(&root.join("store-a"));
    assert!(
        res_a.status.success(),
        "clean relay-link gate failed:\n{}",
        String::from_utf8_lossy(&res_a.stderr)
    );
    let res_b = run(&root.join("store-b"));
    assert!(
        res_b.status.success(),
        "second relay-link gate failed:\n{}",
        String::from_utf8_lossy(&res_b.stderr)
    );
    let out_a = parse_out(&res_a.stdout);
    let out_b = parse_out(&res_b.stdout);
    for key in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must reproduce byte-for-byte"
        );
    }

    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.verify"]).expect("read ver"))
            .expect("parse ver");
    assert_eq!(ver_json["format"], "gaia.mcu-relay-link-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_verdict"], "healthy");
    assert_eq!(ver_json["worst_tx_p99_us"], 1800);
    assert_eq!(ver_json["worst_tx_lifetime_max_us"], 2400);
    assert_eq!(ver_json["total_tx_throughput_kbps"], 1200);
    gaia_report::reject_relay_link_forbidden_min_keys(&ver_json, "")
        .expect("verify receipt must have zero min keys");

    // 2. Fail-closed on all 5 policy breaches (stalled verdict, CRC errs, drops, stale sinks, TX P99).
    let mut bad_pol = good_relay.clone();
    bad_pol["verdict"] = serde_json::json!("stalled");
    bad_pol["stale_sinks"] = serde_json::json!(2);
    bad_pol["total_crc_errors"] = serde_json::json!(6);
    bad_pol["total_drops"] = serde_json::json!(6);
    bad_pol["crc_err_rate_permille"] = serde_json::json!(50);
    bad_pol["drop_rate_permille"] = serde_json::json!(50);
    bad_pol["lifetime"]["total_crc_errors"] = serde_json::json!(6);
    bad_pol["lifetime"]["total_drops"] = serde_json::json!(6);
    bad_pol["lifetime"]["crc_err_rate_permille"] = serde_json::json!(25);
    bad_pol["lifetime"]["drop_rate_permille"] = serde_json::json!(25);
    bad_pol["latency_us"]["p99"] = serde_json::json!(7500);
    bad_pol["latency_us"]["max"] = serde_json::json!(8000);
    bad_pol["latency_us"]["lifetime_max"] = serde_json::json!(8000);
    bad_pol["sinks"][0]["crc_err_count"] = serde_json::json!(3);
    bad_pol["sinks"][0]["drop_count"] = serde_json::json!(3);
    bad_pol["sinks"][0]["crc_err_rate_permille"] = serde_json::json!(50);
    bad_pol["sinks"][0]["drop_rate_permille"] = serde_json::json!(50);
    bad_pol["sinks"][0]["last_seen_ms"] = serde_json::json!(1000);
    bad_pol["sinks"][0]["stale"] = serde_json::json!(true);
    bad_pol["sinks"][1]["crc_err_count"] = serde_json::json!(3);
    bad_pol["sinks"][1]["drop_count"] = serde_json::json!(3);
    bad_pol["sinks"][1]["crc_err_rate_permille"] = serde_json::json!(50);
    bad_pol["sinks"][1]["drop_rate_permille"] = serde_json::json!(50);
    bad_pol["sinks"][1]["last_seen_ms"] = serde_json::json!(1000);
    bad_pol["sinks"][1]["stale"] = serde_json::json!(true);
    std::fs::write(
        files_dir.join("relay-link.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy breach must fail");
    let stderr = String::from_utf8_lossy(&res.stderr);
    for expected in [
        "require_healthy_or_lossy",
        "max_crc_err_rate_permille",
        "max_drop_rate_permille",
        "max_stale_sinks",
        "max_tx_p99_us",
    ] {
        assert!(
            stderr.contains(expected),
            "missing `{expected}` in {stderr}"
        );
    }

    // 3. Fail-closed on non-monotonic latency percentiles (`p90 > p99`).
    let mut bad_mono = good_relay.clone();
    bad_mono["latency_us"]["p90"] = serde_json::json!(2000);
    bad_mono["latency_us"]["p99"] = serde_json::json!(1800);
    std::fs::write(
        files_dir.join("relay-link.json"),
        serde_json::to_vec_pretty(&bad_mono).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mono"));
    assert!(!res.status.success(), "non-monotonic latency must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("non-monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on per-sink / aggregate frame count mismatch.
    let mut bad_sum = good_relay.clone();
    bad_sum["sinks"][0]["frames_sent"] = serde_json::json!(61);
    std::fs::write(
        files_dir.join("relay-link.json"),
        serde_json::to_vec_pretty(&bad_sum).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-sum"));
    assert!(!res.status.success(), "sink/aggregate mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("total_frames"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_relay;
    bad_min["latency_us"]["min"] = serde_json::json!(100);
    std::fs::write(
        files_dir.join("relay-link.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_display_health_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_display: serde_json::Value = serde_json::from_str(
        r#"{
  "verdict": "smooth",
  "target_period_us": 16667,
  "fb_pixels": 384000,
  "window_samples": 120,
  "windows_completed": 2,
  "frames_committed": 120,
  "underrun_count": 0,
  "vsync_timeout_count": 0,
  "skipped_commits": 0,
  "refresh_fps_x10": 600,
  "dirty_area_permille": 350,
  "last": {
    "vsync_wait_us": 900,
    "redraw_us": 4200,
    "dirty_area_permille": 350,
    "committed": true,
    "underrun": false,
    "vsync_timeout": false,
    "skipped": false
  },
  "window": {
    "events": 120,
    "frames_committed": 120,
    "underrun_count": 0,
    "vsync_timeout_count": 0,
    "skipped_commits": 0,
    "dirty_area_permille": 350
  },
  "lifetime": {
    "events": 240,
    "frames_committed": 240,
    "underrun_count": 0,
    "vsync_timeout_count": 0,
    "skipped_commits": 0,
    "dirty_area_permille": 350
  },
  "vsync_wait_us": {
    "samples": 120,
    "avg": 950,
    "p50": 900,
    "p90": 1400,
    "p99": 1800,
    "max": 2100,
    "lifetime_max": 2400
  },
  "redraw_us": {
    "samples": 120,
    "avg": 4500,
    "p50": 4200,
    "p90": 5800,
    "p99": 6800,
    "max": 7500,
    "lifetime_max": 8200
  }
}"#,
    )
    .expect("parse good display");
    std::fs::write(
        files_dir.join("display-health.json"),
        serde_json::to_vec_pretty(&good_display).expect("ser good"),
    )
    .expect("w good display");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/display-health-proof.toml"),
        r#"version = 1
name = "display-health-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-display-health-gate"
verify = "gaia.check.mcu-display-health-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "display-health.json"
"art.kind" = "report"
"gate.product" = "display-health-proof"
"gate.max_underrun_count" = 0
"gate.max_vsync_timeout_count" = 0
"gate.max_vsync_wait_p99_us" = 5000
"gate.max_redraw_p99_us" = 14000
"gate.required_refresh_fps_x10" = 450
"gate.require_smooth_or_tearing_risk" = true
"gate.fail_on_violation" = true
"verify.max_underrun_count" = 0
"verify.max_vsync_timeout_count" = 0
"verify.max_vsync_wait_p99_us" = 5000
"verify.max_redraw_p99_us" = 14000
"verify.required_refresh_fps_x10" = 450
"verify.require_smooth_or_tearing_risk" = true
"policy.product" = "display-health-proof"
"policy.required_formats" = "gaia.mcu-display-health-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "display-health-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "display-health-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia build")
    };

    let parse_out = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Clean pass + cross-store byte reproducibility under PATH="".
    let res_a = run(&root.join("store-a"));
    assert!(
        res_a.status.success(),
        "clean display-health gate failed:\n{}",
        String::from_utf8_lossy(&res_a.stderr)
    );
    let res_b = run(&root.join("store-b"));
    assert!(
        res_b.status.success(),
        "second display-health gate failed:\n{}",
        String::from_utf8_lossy(&res_b.stderr)
    );
    let out_a = parse_out(&res_a.stdout);
    let out_b = parse_out(&res_b.stdout);
    for key in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must reproduce byte-for-byte"
        );
    }

    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.verify"]).expect("read ver"))
            .expect("parse ver");
    assert_eq!(ver_json["format"], "gaia.mcu-display-health-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_verdict"], "smooth");
    assert_eq!(ver_json["floor_refresh_fps_x10"], 600);
    assert_eq!(ver_json["worst_vsync_wait_p99_us"], 1800);
    assert_eq!(ver_json["worst_redraw_p99_us"], 6800);
    assert_eq!(ver_json["worst_redraw_lifetime_max_us"], 8200);
    gaia_report::reject_display_health_forbidden_min_keys(&ver_json, "")
        .expect("verify receipt must have zero min keys");

    // 2. Fail-closed on all 6 policy breaches (underrun verdict, underrun count,
    //    VSYNC timeout count, VSYNC wait P99, redraw P99, and refresh FPS floor).
    let mut bad_pol = good_display.clone();
    bad_pol["verdict"] = serde_json::json!("underrun");
    bad_pol["underrun_count"] = serde_json::json!(2);
    bad_pol["vsync_timeout_count"] = serde_json::json!(1);
    bad_pol["refresh_fps_x10"] = serde_json::json!(300);
    bad_pol["window"]["underrun_count"] = serde_json::json!(2);
    bad_pol["window"]["vsync_timeout_count"] = serde_json::json!(1);
    bad_pol["lifetime"]["underrun_count"] = serde_json::json!(2);
    bad_pol["lifetime"]["vsync_timeout_count"] = serde_json::json!(1);
    bad_pol["vsync_wait_us"]["p99"] = serde_json::json!(6500);
    bad_pol["vsync_wait_us"]["max"] = serde_json::json!(7000);
    bad_pol["vsync_wait_us"]["lifetime_max"] = serde_json::json!(7000);
    bad_pol["redraw_us"]["p99"] = serde_json::json!(15500);
    bad_pol["redraw_us"]["max"] = serde_json::json!(16200);
    bad_pol["redraw_us"]["lifetime_max"] = serde_json::json!(16500);
    std::fs::write(
        files_dir.join("display-health.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy breach must fail");
    let stderr = String::from_utf8_lossy(&res.stderr);
    for expected in [
        "require_smooth_or_tearing_risk",
        "max_underrun_count",
        "max_vsync_timeout_count",
        "max_vsync_wait_p99_us",
        "max_redraw_p99_us",
        "required_refresh_fps_x10",
    ] {
        assert!(
            stderr.contains(expected),
            "missing `{expected}` in {stderr}"
        );
    }

    // 3. Fail-closed on non-monotonic redraw percentiles (`p90 > p99`).
    let mut bad_mono = good_display.clone();
    bad_mono["redraw_us"]["p90"] = serde_json::json!(7000);
    bad_mono["redraw_us"]["p99"] = serde_json::json!(6800);
    std::fs::write(
        files_dir.join("display-health.json"),
        serde_json::to_vec_pretty(&bad_mono).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mono"));
    assert!(!res.status.success(), "non-monotonic redraw must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("non-monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on top-level/window parity mismatch.
    let mut bad_par = good_display.clone();
    bad_par["window"]["frames_committed"] = serde_json::json!(119);
    std::fs::write(
        files_dir.join("display-health.json"),
        serde_json::to_vec_pretty(&bad_par).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-par"));
    assert!(!res.status.success(), "window parity mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("frames_committed"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_display;
    bad_min["vsync_wait_us"]["min"] = serde_json::json!(100);
    std::fs::write(
        files_dir.join("display-health.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_media_receipt_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_media: serde_json::Value = serde_json::from_str(
        r#"{
  "overall": "nominal",
  "worst_stage": "none",
  "active_stage_mask": 15,
  "nominal_count": 4,
  "degraded_count": 0,
  "critical_count": 0,
  "media_score_permille": 1000,
  "worst_total_max_us": 12800,
  "total_crc_errors": 0,
  "total_underruns": 0,
  "stages": {
    "vision": { "present": true, "verdict": "nominal", "detail": 12800 },
    "camera": { "present": true, "verdict": "nominal", "detail": 0 },
    "relay": { "present": true, "verdict": "nominal", "detail": 0 },
    "display": { "present": true, "verdict": "nominal", "detail": 7500 }
  }
}"#,
    )
    .expect("parse good media");
    std::fs::write(
        files_dir.join("media-receipt.json"),
        serde_json::to_vec_pretty(&good_media).expect("ser good"),
    )
    .expect("w good media");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");

    std::fs::write(
        root.join("recipes/media-receipt-proof.toml"),
        r#"version = 1
name = "media-receipt-proof"

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-media-receipt-gate"
verify = "gaia.check.mcu-media-receipt-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "media-receipt.json"
"art.kind" = "report"
"gate.product" = "media-receipt-proof"
"gate.required_media_score_permille" = 900
"gate.required_active_stages" = 4
"gate.max_degraded_count" = 0
"gate.require_zero_critical_count" = true
"gate.max_worst_total_max_us" = 20000
"gate.max_total_crc_errors" = 0
"gate.max_total_underruns" = 0
"gate.fail_on_violation" = true
"verify.required_media_score_permille" = 900
"verify.required_active_stages" = 4
"verify.max_degraded_count" = 0
"verify.require_zero_critical_count" = true
"verify.max_worst_total_max_us" = 20000
"verify.max_total_crc_errors" = 0
"verify.max_total_underruns" = 0
"policy.product" = "media-receipt-proof"
"policy.required_formats" = "gaia.mcu-media-receipt-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "media-receipt-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "media-receipt-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia build")
    };

    let parse_out = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Clean pass + cross-store byte reproducibility under PATH="".
    let res_a = run(&root.join("store-a"));
    assert!(
        res_a.status.success(),
        "clean media-receipt gate failed:\n{}",
        String::from_utf8_lossy(&res_a.stderr)
    );
    let res_b = run(&root.join("store-b"));
    assert!(
        res_b.status.success(),
        "second media-receipt gate failed:\n{}",
        String::from_utf8_lossy(&res_b.stderr)
    );
    let out_a = parse_out(&res_a.stdout);
    let out_b = parse_out(&res_b.stdout);
    for key in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must reproduce byte-for-byte"
        );
    }

    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.verify"]).expect("read ver"))
            .expect("parse ver");
    assert_eq!(ver_json["format"], "gaia.mcu-media-receipt-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_overall"], "nominal");
    assert_eq!(ver_json["worst_stage"], "none");
    assert_eq!(ver_json["floor_media_score_permille"], 1000);
    assert_eq!(ver_json["floor_active_stages"], 4);
    assert_eq!(ver_json["common_active_stage_mask"], 15);
    assert_eq!(ver_json["worst_total_max_us"], 12800);
    gaia_report::reject_media_receipt_forbidden_min_keys(&ver_json, "")
        .expect("verify receipt must have zero min keys");

    // 2. Fail-closed on all 7 policy breaches simultaneously.
    let mut bad_pol = good_media.clone();
    bad_pol["overall"] = serde_json::json!("critical");
    bad_pol["worst_stage"] = serde_json::json!("relay");
    bad_pol["active_stage_mask"] = serde_json::json!(7);
    bad_pol["nominal_count"] = serde_json::json!(1);
    bad_pol["degraded_count"] = serde_json::json!(1);
    bad_pol["critical_count"] = serde_json::json!(1);
    bad_pol["media_score_permille"] = serde_json::json!(450);
    bad_pol["worst_total_max_us"] = serde_json::json!(24500);
    bad_pol["total_crc_errors"] = serde_json::json!(3);
    bad_pol["total_underruns"] = serde_json::json!(2);
    bad_pol["stages"]["camera"]["verdict"] = serde_json::json!("degraded");
    bad_pol["stages"]["relay"]["verdict"] = serde_json::json!("critical");
    bad_pol["stages"]["display"]["present"] = serde_json::json!(false);
    bad_pol["stages"]["display"]["verdict"] = serde_json::json!("nominal");
    bad_pol["stages"]["display"]["detail"] = serde_json::json!(0);
    std::fs::write(
        files_dir.join("media-receipt.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy breach must fail");
    let stderr = String::from_utf8_lossy(&res.stderr);
    for expected in [
        "required_media_score_permille",
        "required_active_stages",
        "max_degraded_count",
        "require_zero_critical_count",
        "max_worst_total_max_us",
        "max_total_crc_errors",
        "max_total_underruns",
    ] {
        assert!(
            stderr.contains(expected),
            "missing `{expected}` in {stderr}"
        );
    }

    // 3. Fail-closed on active_stage_mask > 0x0F.
    let mut bad_mask = good_media.clone();
    bad_mask["active_stage_mask"] = serde_json::json!(0x1F);
    std::fs::write(
        files_dir.join("media-receipt.json"),
        serde_json::to_vec_pretty(&bad_mask).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mask"));
    assert!(!res.status.success(), "mask > 0x0F must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("exceeds 0x0F"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on nominal + degraded + critical != active_stage_mask.count_ones().
    let mut bad_sum = good_media.clone();
    bad_sum["nominal_count"] = serde_json::json!(3);
    std::fs::write(
        files_dir.join("media-receipt.json"),
        serde_json::to_vec_pretty(&bad_sum).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-sum"));
    assert!(!res.status.success(), "count sum mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("active_stage_mask.count_ones()"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_media;
    bad_min["stages"]["vision"]["min_us"] = serde_json::json!(100);
    std::fs::write(
        files_dir.join("media-receipt.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_node_executive_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path();

    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_exec = serde_json::json!({
        "overall": "ready",
        "worst_domain": "none",
        "worst_sub": "none",
        "active_domain_mask": 15,
        "ready_count": 4,
        "degraded_count": 0,
        "blocked_count": 0,
        "executive_score_permille": 1000,
        "worst_latency_us": 9500,
        "total_fault_events": 0,
        "domains": {
            "vision": { "present": true, "verdict": "ready", "score_permille": 1000, "worst_sub": "none" },
            "media": { "present": true, "verdict": "ready", "score_permille": 1000, "worst_sub": "none" },
            "runtime": { "present": true, "verdict": "ready", "score_permille": 1000, "worst_sub": "none" },
            "platform": { "present": true, "verdict": "ready", "score_permille": 1000, "worst_sub": "none" }
        }
    });
    std::fs::write(
        files_dir.join("node-executive.json"),
        serde_json::to_vec_pretty(&good_exec).expect("serialize good_exec"),
    )
    .expect("w good_exec");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/node-executive-proof.toml"),
        r#"version = 1
name = "node-executive-proof"
description = "Standalone MCU 4-domain node executive receipt gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-node-executive-gate"
verify = "gaia.check.mcu-node-executive-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "node-executive.json"
"art.kind" = "report"
"gate.product" = "node-executive-proof"
"gate.required_executive_score_permille" = 850
"gate.required_active_domains" = 4
"gate.max_degraded_domains" = 0
"gate.require_zero_blocked_domains" = true
"gate.max_worst_latency_us" = 20000
"gate.max_total_fault_events" = 0
"gate.fail_on_violation" = true
"verify.required_executive_score_permille" = 850
"verify.required_active_domains" = 4
"verify.max_degraded_domains" = 0
"verify.require_zero_blocked_domains" = true
"verify.max_worst_latency_us" = 20000
"verify.max_total_fault_events" = 0
"policy.product" = "node-executive-proof"
"policy.required_formats" = "gaia.mcu-node-executive-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "node-executive-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "node-executive-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args(["build", "product.toml", "--recipes", "recipes"])
            .output()
            .expect("run gaia build")
    };

    let parse_out = |stdout: &[u8]| -> BTreeMap<String, PathBuf> {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Clean pass + cross-store byte reproducibility under PATH="".
    let res_a = run(&root.join("store-a"));
    assert!(
        res_a.status.success(),
        "clean node-executive gate failed:\n{}",
        String::from_utf8_lossy(&res_a.stderr)
    );
    let res_b = run(&root.join("store-b"));
    assert!(
        res_b.status.success(),
        "second node-executive gate failed:\n{}",
        String::from_utf8_lossy(&res_b.stderr)
    );
    let out_a = parse_out(&res_a.stdout);
    let out_b = parse_out(&res_b.stdout);
    for key in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must reproduce byte-for-byte"
        );
    }

    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.verify"]).expect("read ver"))
            .expect("parse ver");
    assert_eq!(ver_json["format"], "gaia.mcu-node-executive-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_overall"], "ready");
    assert_eq!(ver_json["floor_executive_score_permille"], 1000);
    assert_eq!(ver_json["floor_active_domains"], 4);
    assert_eq!(ver_json["common_active_domain_mask"], 15);
    assert_eq!(ver_json["worst_latency_us"], 9500);
    assert_eq!(ver_json["total_fault_events"], 0);
    gaia_report::reject_node_executive_forbidden_min_keys(&ver_json, "")
        .expect("verify receipt must have zero min keys");

    // 2. Fail-closed on all 6 policy breaches simultaneously.
    let mut bad_pol = good_exec.clone();
    bad_pol["overall"] = serde_json::json!("blocked");
    bad_pol["worst_domain"] = serde_json::json!("runtime");
    bad_pol["worst_sub"] = serde_json::json!("clock");
    bad_pol["active_domain_mask"] = serde_json::json!(7);
    bad_pol["ready_count"] = serde_json::json!(1);
    bad_pol["degraded_count"] = serde_json::json!(1);
    bad_pol["blocked_count"] = serde_json::json!(1);
    bad_pol["executive_score_permille"] = serde_json::json!(450);
    bad_pol["worst_latency_us"] = serde_json::json!(24500);
    bad_pol["total_fault_events"] = serde_json::json!(4);
    bad_pol["domains"]["media"]["verdict"] = serde_json::json!("degraded");
    bad_pol["domains"]["media"]["score_permille"] = serde_json::json!(850);
    bad_pol["domains"]["media"]["worst_sub"] = serde_json::json!("vision");
    bad_pol["domains"]["runtime"]["verdict"] = serde_json::json!("blocked");
    bad_pol["domains"]["runtime"]["score_permille"] = serde_json::json!(600);
    bad_pol["domains"]["runtime"]["worst_sub"] = serde_json::json!("clock");
    bad_pol["domains"]["platform"]["present"] = serde_json::json!(false);
    bad_pol["domains"]["platform"]["verdict"] = serde_json::json!("ready");
    bad_pol["domains"]["platform"]["score_permille"] = serde_json::json!(1000);
    bad_pol["domains"]["platform"]["worst_sub"] = serde_json::json!("none");
    std::fs::write(
        files_dir.join("node-executive.json"),
        serde_json::to_vec_pretty(&bad_pol).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-pol"));
    assert!(!res.status.success(), "policy breach must fail");
    let stderr = String::from_utf8_lossy(&res.stderr);
    for expected in [
        "executive_score_permille 450 below required 850",
        "active_domains 3 (mask 0x07) below required 4",
        "max_degraded_domains",
        "require_zero_blocked_domains",
        "max_worst_latency_us",
        "max_total_fault_events",
    ] {
        assert!(
            stderr.contains(expected),
            "missing `{expected}` in {stderr}"
        );
    }

    // 3. Fail-closed on active_domain_mask > 0x0F.
    let mut bad_mask = good_exec.clone();
    bad_mask["active_domain_mask"] = serde_json::json!(0x1F);
    std::fs::write(
        files_dir.join("node-executive.json"),
        serde_json::to_vec_pretty(&bad_mask).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mask"));
    assert!(!res.status.success(), "mask > 0x0F must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("exceeds 0x0f"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on ready + degraded + blocked != active_domain_mask.count_ones().
    let mut bad_sum = good_exec.clone();
    bad_sum["ready_count"] = serde_json::json!(3);
    std::fs::write(
        files_dir.join("node-executive.json"),
        serde_json::to_vec_pretty(&bad_sum).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-sum"));
    assert!(!res.status.success(), "count sum mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("active_domain_mask popcount"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key.
    let mut bad_min = good_exec;
    bad_min["domains"]["vision"]["min_us"] = serde_json::json!(100);
    std::fs::write(
        files_dir.join("node-executive.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_fleet_executive_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path();

    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_fleet = serde_json::json!({
        "verdict": "ready",
        "worst_node_id": "none",
        "now_ms": 1200,
        "stale_timeout_ms": 5000,
        "active_nodes": 2,
        "ready_nodes": 2,
        "degraded_nodes": 0,
        "blocked_nodes": 0,
        "stale_nodes": 0,
        "fleet_score_permille": 1000,
        "worst_latency_us": 5000,
        "total_fault_events": 0,
        "ingested_beacons": 4,
        "rejected_out_of_order": 0,
        "rejected_bad_beacons": 0,
        "rejected_table_full": 0,
        "latency_us": {
            "samples": 4,
            "avg": 4500,
            "p50": 4500,
            "p90": 5000,
            "p99": 5000,
            "max": 5000,
            "lifetime_max": 5000
        },
        "nodes": [
            {
                "node_id": "node_a",
                "overall": "ready",
                "worst_domain": "none",
                "worst_sub": "none",
                "stale": false,
                "seq": 2,
                "uptime_ms": 10100,
                "score_permille": 1000,
                "active_domain_mask": 15,
                "worst_latency_us": 4000,
                "total_fault_events": 0,
                "rx_count": 2
            },
            {
                "node_id": "node_b",
                "overall": "ready",
                "worst_domain": "none",
                "worst_sub": "none",
                "stale": false,
                "seq": 2,
                "uptime_ms": 10200,
                "score_permille": 1000,
                "active_domain_mask": 15,
                "worst_latency_us": 5000,
                "total_fault_events": 0,
                "rx_count": 2
            }
        ]
    });
    std::fs::write(
        files_dir.join("fleet-executive.json"),
        serde_json::to_vec_pretty(&good_fleet).expect("serialize good_fleet"),
    )
    .expect("w good_fleet");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/fleet-executive-proof.toml"),
        r#"version = 1
name = "fleet-executive-proof"
description = "Standalone MCU multi-node fleet executive rollup gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-fleet-executive-gate"
verify = "gaia.check.mcu-fleet-executive-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "fleet-executive.json"
"art.kind" = "report"
"gate.product" = "fleet-executive-proof"
"gate.required_ready_nodes" = 2
"gate.required_fleet_score_permille" = 850
"gate.max_degraded_nodes" = 0
"gate.require_zero_blocked_nodes" = true
"gate.max_stale_nodes" = 0
"gate.max_worst_latency_us" = 20000
"gate.fail_on_violation" = true
"verify.required_ready_nodes" = 2
"verify.required_fleet_score_permille" = 850
"verify.max_degraded_nodes" = 0
"verify.require_zero_blocked_nodes" = true
"verify.max_stale_nodes" = 0
"verify.max_worst_latency_us" = 20000
"policy.product" = "fleet-executive-proof"
"policy.required_formats" = "gaia.mcu-fleet-executive-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.telemetry"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
report = "gate.report"
summary = "gate.summary"
verify = "verify.report"
policy = "policy.report"
"#,
    )
    .expect("w recipe");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "fleet-executive-proof"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "fleet-executive-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .args(["build", "product.toml"])
            .output()
            .expect("run gaia build")
    };

    let parse_out = |stdout: &[u8]| {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Clean pass + byte-for-byte cross-store reproducibility under PATH=""
    let store_a = root.join("store-a");
    let store_b = root.join("store-b");
    let res_a = run(&store_a);
    assert!(
        res_a.status.success(),
        "clean fleet-executive gate failed:\n{}",
        String::from_utf8_lossy(&res_a.stderr)
    );
    let res_b = run(&store_b);
    assert!(
        res_b.status.success(),
        "second fleet-executive gate failed:\n{}",
        String::from_utf8_lossy(&res_b.stderr)
    );
    let out_a = parse_out(&res_a.stdout);
    let out_b = parse_out(&res_b.stdout);
    for key in ["mcu.report", "mcu.summary", "mcu.verify", "mcu.policy"] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must reproduce byte-for-byte"
        );
    }

    let ver_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.verify"]).expect("read verify"))
            .expect("parse verify");
    assert_eq!(ver_json["format"], "gaia.mcu-fleet-executive-gate-verify");
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["worst_verdict"], "ready");
    assert_eq!(ver_json["floor_ready_nodes"], 2);
    assert_eq!(ver_json["floor_fleet_score_permille"], 1000);
    assert_eq!(ver_json["worst_latency_us"], 5000);
    assert_eq!(ver_json["worst_lifetime_max_us"], 5000);
    gaia_report::reject_fleet_executive_forbidden_min_keys(&ver_json, "")
        .expect("verify receipt must have zero min keys");

    // 2. Fail-closed on policy violations (ready nodes, score, degraded, blocked, stale, latency)
    let cases: [(&str, serde_json::Value, &str); 6] = [
        (
            "few-ready",
            {
                let mut f = good_fleet.clone();
                f["active_nodes"] = serde_json::json!(1);
                f["ready_nodes"] = serde_json::json!(1);
                f["worst_latency_us"] = serde_json::json!(4000);
                f["nodes"] = serde_json::json!([f["nodes"][0].clone()]);
                f
            },
            "ready_nodes 1 below required 2",
        ),
        (
            "low-score",
            {
                let mut f = good_fleet.clone();
                f["verdict"] = serde_json::json!("degraded");
                f["worst_node_id"] = serde_json::json!("node_b");
                f["ready_nodes"] = serde_json::json!(1);
                f["degraded_nodes"] = serde_json::json!(1);
                f["fleet_score_permille"] = serde_json::json!(750);
                f["nodes"][1]["overall"] = serde_json::json!("degraded");
                f["nodes"][1]["worst_domain"] = serde_json::json!("media");
                f["nodes"][1]["worst_sub"] = serde_json::json!("vision");
                f["nodes"][1]["score_permille"] = serde_json::json!(500);
                f
            },
            "fleet_score_permille 750 below required 850",
        ),
        (
            "degraded",
            {
                let mut f = good_fleet.clone();
                f["verdict"] = serde_json::json!("degraded");
                f["worst_node_id"] = serde_json::json!("node_b");
                f["ready_nodes"] = serde_json::json!(1);
                f["degraded_nodes"] = serde_json::json!(1);
                f["fleet_score_permille"] = serde_json::json!(925);
                f["nodes"][1]["overall"] = serde_json::json!("degraded");
                f["nodes"][1]["worst_domain"] = serde_json::json!("media");
                f["nodes"][1]["worst_sub"] = serde_json::json!("vision");
                f["nodes"][1]["score_permille"] = serde_json::json!(850);
                f
            },
            "max_degraded_nodes",
        ),
        (
            "blocked",
            {
                let mut f = good_fleet.clone();
                f["verdict"] = serde_json::json!("blocked");
                f["worst_node_id"] = serde_json::json!("node_a");
                f["ready_nodes"] = serde_json::json!(1);
                f["blocked_nodes"] = serde_json::json!(1);
                f["fleet_score_permille"] = serde_json::json!(700);
                f["nodes"][0]["overall"] = serde_json::json!("blocked");
                f["nodes"][0]["worst_domain"] = serde_json::json!("runtime");
                f["nodes"][0]["worst_sub"] = serde_json::json!("clock");
                f["nodes"][0]["score_permille"] = serde_json::json!(400);
                f
            },
            "require_zero_blocked_nodes",
        ),
        (
            "stale",
            {
                let mut f = good_fleet.clone();
                f["verdict"] = serde_json::json!("degraded");
                f["worst_node_id"] = serde_json::json!("node_b");
                f["ready_nodes"] = serde_json::json!(1);
                f["stale_nodes"] = serde_json::json!(1);
                f["fleet_score_permille"] = serde_json::json!(500);
                f["worst_latency_us"] = serde_json::json!(4000);
                f["nodes"][1]["stale"] = serde_json::json!(true);
                f
            },
            "max_stale_nodes",
        ),
        (
            "slow",
            {
                let mut f = good_fleet.clone();
                f["worst_latency_us"] = serde_json::json!(25_000);
                f["latency_us"]["p99"] = serde_json::json!(25_000);
                f["latency_us"]["max"] = serde_json::json!(25_000);
                f["latency_us"]["lifetime_max"] = serde_json::json!(25_000);
                f["nodes"][1]["worst_latency_us"] = serde_json::json!(25_000);
                f
            },
            "max_worst_latency_us",
        ),
    ];

    for (tag, payload, needle) in cases {
        std::fs::write(
            files_dir.join("fleet-executive.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-{tag}")));
        assert!(!res.status.success(), "{tag} violation must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }

    // 3. Fail-closed on non-monotonic rolling latency_us (p90 > p99)
    let mut bad_mono = good_fleet.clone();
    bad_mono["latency_us"]["p90"] = serde_json::json!(6000);
    bad_mono["latency_us"]["p99"] = serde_json::json!(5000);
    std::fs::write(
        files_dir.join("fleet-executive.json"),
        serde_json::to_vec_pretty(&bad_mono).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mono"));
    assert!(!res.status.success(), "non-monotonic latency_us must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("non-monotonic"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on count/node parity mismatch
    let mut bad_counts = good_fleet.clone();
    bad_counts["ready_nodes"] = serde_json::json!(1);
    std::fs::write(
        files_dir.join("fleet-executive.json"),
        serde_json::to_vec_pretty(&bad_counts).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-counts"));
    assert!(!res.status.success(), "count sum mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("does not equal active_nodes"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on forbidden `min` key inside latency_us
    let mut bad_min = good_fleet;
    bad_min["latency_us"]["min_us"] = serde_json::json!(1000);
    std::fs::write(
        files_dir.join("fleet-executive.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_ops_health_gate_reproduces_and_fails_closed_under_empty_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_ops = serde_json::json!({
        "overall": "ready",
        "worst_monitor": "none",
        "active_monitor_mask": 15,
        "ready_count": 4,
        "degraded_count": 0,
        "critical_count": 0,
        "ops_score_permille": 1000,
        "max_throttle_level": 0,
        "total_brownouts": 0,
        "total_net_conflicts": 0,
        "monitors": [
            { "name": "calib", "present": true, "verdict": "ready", "detail": 4 },
            { "name": "timesync", "present": true, "verdict": "ready", "detail": 18 },
            { "name": "netstack", "present": true, "verdict": "ready", "detail": 42 },
            { "name": "pwrtherm", "present": true, "verdict": "ready", "detail": 2150 }
        ]
    });
    std::fs::write(
        files_dir.join("ops-health.json"),
        serde_json::to_vec_pretty(&good_ops).expect("serialize good ops"),
    )
    .expect("w ops-health.json");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/ops-health-proof.toml"),
        r#"version = 1
name = "ops-health-proof"
description = "Standalone MCU 4-monitor operations health gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-ops-health-gate"
verify = "gaia.check.mcu-ops-health-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "ops-health.json"
"art.kind" = "report"
"gate.product" = "mcu-ops-demo"
"gate.required_ops_score_permille" = 850
"gate.required_active_monitors" = 4
"gate.max_degraded_count" = 0
"gate.require_zero_critical_count" = true
"gate.max_throttle_level" = 0
"gate.max_total_brownouts" = 0
"gate.max_total_net_conflicts" = 0
"gate.fail_on_violation" = true
"verify.required_ops_score_permille" = 850
"verify.required_active_monitors" = 4
"verify.max_degraded_count" = 0
"verify.require_zero_critical_count" = true
"verify.max_throttle_level" = 0
"verify.max_total_brownouts" = 0
"verify.max_total_net_conflicts" = 0
"policy.product" = "mcu-ops-demo"
"policy.required_formats" = "gaia.mcu-ops-health-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.ops_health"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
ops_health_report = "gate.report"
ops_health_summary = "gate.summary"
ops_health_verify = "verify.report"
ops_health_policy = "policy.report"
"#,
    )
    .expect("w recipe");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-ops-demo"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "ops-health-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("PATH", "")
            .env("GAIA_STORE", store)
            .args(["build", "product.toml"])
            .output()
            .expect("run gaia")
    };
    let parse_out = |stdout: &[u8]| {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Cross-store byte-for-byte reproducibility under PATH=""
    let a = run(&root.join("store-a"));
    assert!(
        a.status.success(),
        "run a failed: {}",
        String::from_utf8_lossy(&a.stderr)
    );
    let b = run(&root.join("store-b"));
    assert!(
        b.status.success(),
        "run b failed: {}",
        String::from_utf8_lossy(&b.stderr)
    );
    let out_a = parse_out(&a.stdout);
    let out_b = parse_out(&b.stdout);
    for key in [
        "mcu.ops_health_report",
        "mcu.ops_health_summary",
        "mcu.ops_health_verify",
        "mcu.ops_health_policy",
    ] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must be byte-identical across clean stores under PATH=\"\""
        );
    }
    let report_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.ops_health_report"]).expect("r"))
            .expect("parse report");
    assert_eq!(report_json["format"], "gaia.mcu-ops-health-gate");
    assert_eq!(report_json["passed"], true);
    assert_eq!(report_json["worst_overall"], "ready");
    assert_eq!(report_json["floor_ops_score_permille"], 1000);
    assert_eq!(report_json["floor_active_monitors"], 4);

    let verify_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.ops_health_verify"]).expect("v"))
            .expect("parse verify");
    assert_eq!(verify_json["format"], "gaia.mcu-ops-health-gate-verify");
    assert_eq!(verify_json["verified"], true);
    let policy_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.ops_health_policy"]).expect("p"))
            .expect("parse policy");
    assert_eq!(policy_json["format"], "gaia.fleet-policy");
    assert_eq!(policy_json["passed"], true);
    assert_eq!(policy_json["total_gates"], 1);

    // 2. Fail-closed on all 7 policy thresholds
    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "low-score",
            {
                let mut f = good_ops.clone();
                f["overall"] = serde_json::json!("degraded");
                f["worst_monitor"] = serde_json::json!("calib");
                f["ready_count"] = serde_json::json!(3);
                f["degraded_count"] = serde_json::json!(1);
                f["ops_score_permille"] = serde_json::json!(800);
                f["monitors"][0]["verdict"] = serde_json::json!("degraded");
                f
            },
            "required_ops_score_permille",
        ),
        (
            "degraded",
            {
                let mut f = good_ops.clone();
                f["overall"] = serde_json::json!("degraded");
                f["worst_monitor"] = serde_json::json!("timesync");
                f["ready_count"] = serde_json::json!(3);
                f["degraded_count"] = serde_json::json!(1);
                f["ops_score_permille"] = serde_json::json!(900);
                f["monitors"][1]["verdict"] = serde_json::json!("degraded");
                f
            },
            "max_degraded_count",
        ),
        (
            "active-monitors",
            {
                let mut f = good_ops.clone();
                f["active_monitor_mask"] = serde_json::json!(7);
                f["ready_count"] = serde_json::json!(3);
                f["monitors"][3]["present"] = serde_json::json!(false);
                f["monitors"][3]["detail"] = serde_json::json!(0);
                f
            },
            "required_active_monitors",
        ),
        (
            "critical",
            {
                let mut f = good_ops.clone();
                f["overall"] = serde_json::json!("critical");
                f["worst_monitor"] = serde_json::json!("pwrtherm");
                f["ready_count"] = serde_json::json!(3);
                f["critical_count"] = serde_json::json!(1);
                f["ops_score_permille"] = serde_json::json!(550);
                f["monitors"][3]["verdict"] = serde_json::json!("critical");
                f
            },
            "require_zero_critical_count",
        ),
        (
            "throttle",
            {
                let mut f = good_ops.clone();
                f["max_throttle_level"] = serde_json::json!(2);
                f
            },
            "max_throttle_level",
        ),
        (
            "brownouts",
            {
                let mut f = good_ops.clone();
                f["total_brownouts"] = serde_json::json!(1);
                f
            },
            "max_total_brownouts",
        ),
        (
            "net-conflicts",
            {
                let mut f = good_ops.clone();
                f["total_net_conflicts"] = serde_json::json!(2);
                f
            },
            "max_total_net_conflicts",
        ),
    ];

    for (tag, payload, needle) in cases {
        std::fs::write(
            files_dir.join("ops-health.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-{tag}")));
        assert!(!res.status.success(), "{tag} violation must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }

    // 3. Fail-closed on active_monitor_mask > 0x0F
    let mut bad_mask = good_ops.clone();
    bad_mask["active_monitor_mask"] = serde_json::json!(0x1F);
    std::fs::write(
        files_dir.join("ops-health.json"),
        serde_json::to_vec_pretty(&bad_mask).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mask"));
    assert!(!res.status.success(), "mask > 0x0f must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("exceeds 0x0f"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on count parity mismatch
    let mut bad_counts = good_ops.clone();
    bad_counts["ready_count"] = serde_json::json!(3);
    std::fs::write(
        files_dir.join("ops-health.json"),
        serde_json::to_vec_pretty(&bad_counts).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-counts"));
    assert!(!res.status.success(), "count sum mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("active_monitor_mask.count_ones()"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on 4-monitor parity mismatch
    let mut bad_mons = good_ops.clone();
    bad_mons["monitors"][2]["name"] = serde_json::json!("calib");
    std::fs::write(
        files_dir.join("ops-health.json"),
        serde_json::to_vec_pretty(&bad_mons).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mons"));
    assert!(!res.status.success(), "duplicate monitor must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("duplicate monitor"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 6. Fail-closed on forbidden `min` key inside monitors
    let mut bad_min = good_ops;
    bad_min["monitors"][0]["min_detail"] = serde_json::json!(1);
    std::fs::write(
        files_dir.join("ops-health.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_reliability_gate_reproduces_and_fails_closed_under_empty_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_rel = serde_json::json!({
        "overall": "healthy",
        "worst_monitor": "none",
        "active_monitor_mask": 7,
        "healthy_count": 3,
        "degraded_count": 0,
        "faulted_count": 0,
        "reliability_score_permille": 1000,
        "max_wear_permille": 120,
        "total_rollbacks": 0,
        "total_unexpected_resets": 0,
        "monitors": [
            { "name": "storage", "present": true, "verdict": "healthy", "detail": 120 },
            { "name": "ota", "present": true, "verdict": "healthy", "detail": 0 },
            { "name": "watchdog", "present": true, "verdict": "healthy", "detail": 45 }
        ]
    });
    std::fs::write(
        files_dir.join("reliability-health.json"),
        serde_json::to_vec_pretty(&good_rel).expect("serialize good reliability"),
    )
    .expect("w reliability-health.json");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/reliability-proof.toml"),
        r#"version = 1
name = "reliability-proof"
description = "Standalone MCU 3-monitor persistence & reliability gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-reliability-gate"
verify = "gaia.check.mcu-reliability-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "reliability-health.json"
"art.kind" = "report"
"gate.product" = "mcu-rel-demo"
"gate.required_reliability_score_permille" = 850
"gate.required_active_monitors" = 3
"gate.max_degraded_count" = 0
"gate.require_zero_faulted_count" = true
"gate.max_wear_permille" = 800
"gate.max_total_rollbacks" = 0
"gate.max_total_unexpected_resets" = 0
"gate.fail_on_violation" = true
"verify.required_reliability_score_permille" = 850
"verify.required_active_monitors" = 3
"verify.max_degraded_count" = 0
"verify.require_zero_faulted_count" = true
"verify.max_wear_permille" = 800
"verify.max_total_rollbacks" = 0
"verify.max_total_unexpected_resets" = 0
"policy.product" = "mcu-rel-demo"
"policy.required_formats" = "gaia.mcu-reliability-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.reliability"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
reliability_report = "gate.report"
reliability_summary = "gate.summary"
reliability_verify = "verify.report"
reliability_policy = "policy.report"
"#,
    )
    .expect("w recipe");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-rel-demo"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "reliability-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("PATH", "")
            .env("GAIA_STORE", store)
            .args(["build", "product.toml"])
            .output()
            .expect("run gaia")
    };
    let parse_out = |stdout: &[u8]| {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Cross-store byte-for-byte reproducibility under PATH=""
    let a = run(&root.join("store-a"));
    assert!(
        a.status.success(),
        "run a failed: {}",
        String::from_utf8_lossy(&a.stderr)
    );
    let b = run(&root.join("store-b"));
    assert!(
        b.status.success(),
        "run b failed: {}",
        String::from_utf8_lossy(&b.stderr)
    );
    let out_a = parse_out(&a.stdout);
    let out_b = parse_out(&b.stdout);
    for key in [
        "mcu.reliability_report",
        "mcu.reliability_summary",
        "mcu.reliability_verify",
        "mcu.reliability_policy",
    ] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must be byte-identical across clean stores under PATH=\"\""
        );
    }
    let report_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.reliability_report"]).expect("r"))
            .expect("parse report");
    assert_eq!(report_json["format"], "gaia.mcu-reliability-gate");
    assert_eq!(report_json["passed"], true);
    assert_eq!(report_json["worst_overall"], "healthy");
    assert_eq!(report_json["floor_reliability_score_permille"], 1000);
    assert_eq!(report_json["floor_active_monitors"], 3);
    assert_eq!(report_json["worst_wear_permille"], 120);

    let verify_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.reliability_verify"]).expect("v"))
            .expect("parse verify");
    assert_eq!(verify_json["format"], "gaia.mcu-reliability-gate-verify");
    assert_eq!(verify_json["verified"], true);

    let policy_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.reliability_policy"]).expect("p"))
            .expect("parse policy");
    assert_eq!(policy_json["format"], "gaia.fleet-policy");
    assert_eq!(policy_json["passed"], true);
    assert_eq!(policy_json["total_gates"], 1);

    // 2. Fail-closed on all 7 policy thresholds
    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "low-score",
            {
                let mut f = good_rel.clone();
                f["overall"] = serde_json::json!("degraded");
                f["worst_monitor"] = serde_json::json!("storage");
                f["healthy_count"] = serde_json::json!(2);
                f["degraded_count"] = serde_json::json!(1);
                f["reliability_score_permille"] = serde_json::json!(800);
                f["monitors"][0]["verdict"] = serde_json::json!("degraded");
                f
            },
            "required_reliability_score_permille",
        ),
        (
            "degraded",
            {
                let mut f = good_rel.clone();
                f["overall"] = serde_json::json!("degraded");
                f["worst_monitor"] = serde_json::json!("ota");
                f["healthy_count"] = serde_json::json!(2);
                f["degraded_count"] = serde_json::json!(1);
                f["reliability_score_permille"] = serde_json::json!(900);
                f["monitors"][1]["verdict"] = serde_json::json!("degraded");
                f
            },
            "max_degraded_count",
        ),
        (
            "active-monitors",
            {
                let mut f = good_rel.clone();
                f["active_monitor_mask"] = serde_json::json!(3);
                f["healthy_count"] = serde_json::json!(2);
                f["monitors"][2]["present"] = serde_json::json!(false);
                f["monitors"][2]["detail"] = serde_json::json!(0);
                f
            },
            "required_active_monitors",
        ),
        (
            "faulted",
            {
                let mut f = good_rel.clone();
                f["overall"] = serde_json::json!("faulted");
                f["worst_monitor"] = serde_json::json!("watchdog");
                f["healthy_count"] = serde_json::json!(2);
                f["faulted_count"] = serde_json::json!(1);
                f["reliability_score_permille"] = serde_json::json!(550);
                f["monitors"][2]["verdict"] = serde_json::json!("faulted");
                f
            },
            "require_zero_faulted_count",
        ),
        (
            "wear",
            {
                let mut f = good_rel.clone();
                f["max_wear_permille"] = serde_json::json!(850);
                f["monitors"][0]["detail"] = serde_json::json!(850);
                f
            },
            "max_wear_permille",
        ),
        (
            "rollbacks",
            {
                let mut f = good_rel.clone();
                f["total_rollbacks"] = serde_json::json!(1);
                f
            },
            "max_total_rollbacks",
        ),
        (
            "unexpected-resets",
            {
                let mut f = good_rel.clone();
                f["total_unexpected_resets"] = serde_json::json!(1);
                f
            },
            "max_total_unexpected_resets",
        ),
    ];

    for (tag, payload, needle) in cases {
        std::fs::write(
            files_dir.join("reliability-health.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-{tag}")));
        assert!(!res.status.success(), "{tag} violation must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }

    // 3. Fail-closed on active_monitor_mask > 0x07
    let mut bad_mask = good_rel.clone();
    bad_mask["active_monitor_mask"] = serde_json::json!(8);
    std::fs::write(
        files_dir.join("reliability-health.json"),
        serde_json::to_vec_pretty(&bad_mask).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mask"));
    assert!(!res.status.success(), "mask > 0x07 must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("exceeds 3-monitor range 0x07"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on count/popcount mismatch
    let mut bad_counts = good_rel.clone();
    bad_counts["healthy_count"] = serde_json::json!(2);
    std::fs::write(
        files_dir.join("reliability-health.json"),
        serde_json::to_vec_pretty(&bad_counts).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-counts"));
    assert!(!res.status.success(), "count mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr)
            .contains("does not equal active_monitor_mask popcount"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on storage wear parity mismatch
    let mut bad_wear = good_rel.clone();
    bad_wear["max_wear_permille"] = serde_json::json!(121);
    std::fs::write(
        files_dir.join("reliability-health.json"),
        serde_json::to_vec_pretty(&bad_wear).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-wear-parity"));
    assert!(!res.status.success(), "wear parity mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("does not match present storage monitor"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 6. Fail-closed on forbidden `min` key inside monitors
    let mut bad_min = good_rel;
    bad_min["monitors"][0]["min_wear"] = serde_json::json!(10);
    std::fs::write(
        files_dir.join("reliability-health.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_peripherals_health_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_periph = serde_json::json!({
        "overall": "nominal",
        "worst_monitor": "none",
        "active_monitor_mask": 7,
        "nominal_count": 3,
        "degraded_count": 0,
        "faulted_count": 0,
        "peripherals_score_permille": 1000,
        "motion_blur_risk_permille": 35,
        "total_i2c_errors": 0,
        "worst_touch_p99_us": 4200,
        "monitors": [
            { "name": "imu", "present": true, "verdict": "nominal", "detail": 35 },
            { "name": "touch", "present": true, "verdict": "nominal", "detail": 4200 },
            { "name": "i2c", "present": true, "verdict": "nominal", "detail": 0 }
        ]
    });
    std::fs::write(
        files_dir.join("peripherals-health.json"),
        serde_json::to_vec_pretty(&good_periph).expect("serialize periph"),
    )
    .expect("w peripherals-health.json");

    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/peripherals-health-proof.toml"),
        r#"version = 1
name = "peripherals-health-proof"
description = "Standalone MCU 3-monitor peripherals health gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-peripherals-health-gate"
verify = "gaia.check.mcu-peripherals-health-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "peripherals-health.json"
"art.kind" = "report"
"gate.product" = "mcu-periph-demo"
"gate.required_peripherals_score_permille" = 850
"gate.required_active_monitors" = 3
"gate.max_degraded_count" = 0
"gate.require_zero_faulted_count" = true
"gate.max_motion_blur_risk_permille" = 250
"gate.max_total_i2c_errors" = 0
"gate.max_worst_touch_p99_us" = 15000
"gate.fail_on_violation" = true
"verify.required_peripherals_score_permille" = 850
"verify.required_active_monitors" = 3
"verify.max_degraded_count" = 0
"verify.require_zero_faulted_count" = true
"verify.max_motion_blur_risk_permille" = 250
"verify.max_total_i2c_errors" = 0
"verify.max_worst_touch_p99_us" = 15000
"policy.product" = "mcu-periph-demo"
"policy.required_formats" = "gaia.mcu-peripherals-health-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.peripherals_health"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
peripherals_health_report = "gate.report"
peripherals_health_summary = "gate.summary"
peripherals_health_verify = "verify.report"
peripherals_health_policy = "policy.report"
"#,
    )
    .expect("w recipe");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-periph-demo"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "peripherals-health-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("PATH", "")
            .env("GAIA_STORE", store)
            .args(["build", "product.toml"])
            .output()
            .expect("run gaia")
    };
    let parse_out = |stdout: &[u8]| {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Cross-store byte-for-byte reproducibility under PATH=""
    let a = run(&root.join("store-a"));
    assert!(
        a.status.success(),
        "run a failed: {}",
        String::from_utf8_lossy(&a.stderr)
    );
    let b = run(&root.join("store-b"));
    assert!(
        b.status.success(),
        "run b failed: {}",
        String::from_utf8_lossy(&b.stderr)
    );
    let out_a = parse_out(&a.stdout);
    let out_b = parse_out(&b.stdout);
    for key in [
        "mcu.peripherals_health_report",
        "mcu.peripherals_health_summary",
        "mcu.peripherals_health_verify",
        "mcu.peripherals_health_policy",
    ] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must be byte-identical across clean stores under PATH=\"\""
        );
    }
    let report_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.peripherals_health_report"]).expect("r"))
            .expect("parse report");
    assert_eq!(report_json["format"], "gaia.mcu-peripherals-health-gate");
    assert_eq!(report_json["passed"], true);
    assert_eq!(report_json["worst_overall"], "nominal");
    assert_eq!(report_json["floor_peripherals_score_permille"], 1000);
    assert_eq!(report_json["floor_active_monitors"], 3);
    assert_eq!(report_json["worst_motion_blur_risk_permille"], 35);
    assert_eq!(report_json["total_i2c_errors"], 0);
    assert_eq!(report_json["worst_touch_p99_us"], 4200);

    let verify_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.peripherals_health_verify"]).expect("v"))
            .expect("parse verify");
    assert_eq!(
        verify_json["format"],
        "gaia.mcu-peripherals-health-gate-verify"
    );
    assert_eq!(verify_json["verified"], true);

    let policy_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.peripherals_health_policy"]).expect("p"))
            .expect("parse policy");
    assert_eq!(policy_json["format"], "gaia.fleet-policy");
    assert_eq!(policy_json["passed"], true);
    assert_eq!(policy_json["total_gates"], 1);

    // 2. Fail-closed on all 7 policy thresholds
    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "low-score",
            {
                let mut f = good_periph.clone();
                f["overall"] = serde_json::json!("degraded");
                f["worst_monitor"] = serde_json::json!("imu");
                f["nominal_count"] = serde_json::json!(2);
                f["degraded_count"] = serde_json::json!(1);
                f["peripherals_score_permille"] = serde_json::json!(800);
                f["monitors"][0]["verdict"] = serde_json::json!("degraded");
                f
            },
            "required_peripherals_score_permille",
        ),
        (
            "degraded",
            {
                let mut f = good_periph.clone();
                f["overall"] = serde_json::json!("degraded");
                f["worst_monitor"] = serde_json::json!("touch");
                f["nominal_count"] = serde_json::json!(2);
                f["degraded_count"] = serde_json::json!(1);
                f["peripherals_score_permille"] = serde_json::json!(900);
                f["monitors"][1]["verdict"] = serde_json::json!("degraded");
                f
            },
            "max_degraded_count",
        ),
        (
            "active-monitors",
            {
                let mut f = good_periph.clone();
                f["active_monitor_mask"] = serde_json::json!(3);
                f["nominal_count"] = serde_json::json!(2);
                f["monitors"][2]["present"] = serde_json::json!(false);
                f["monitors"][2]["detail"] = serde_json::json!(0);
                f
            },
            "required_active_monitors",
        ),
        (
            "faulted",
            {
                let mut f = good_periph.clone();
                f["overall"] = serde_json::json!("faulted");
                f["worst_monitor"] = serde_json::json!("i2c");
                f["nominal_count"] = serde_json::json!(2);
                f["faulted_count"] = serde_json::json!(1);
                f["peripherals_score_permille"] = serde_json::json!(550);
                f["monitors"][2]["verdict"] = serde_json::json!("faulted");
                f
            },
            "require_zero_faulted_count",
        ),
        (
            "blur-risk",
            {
                let mut f = good_periph.clone();
                f["motion_blur_risk_permille"] = serde_json::json!(320);
                f["monitors"][0]["detail"] = serde_json::json!(320);
                f
            },
            "max_motion_blur_risk_permille",
        ),
        (
            "i2c-errors",
            {
                let mut f = good_periph.clone();
                f["total_i2c_errors"] = serde_json::json!(2);
                f["monitors"][2]["detail"] = serde_json::json!(2);
                f
            },
            "max_total_i2c_errors",
        ),
        (
            "touch-p99",
            {
                let mut f = good_periph.clone();
                f["worst_touch_p99_us"] = serde_json::json!(16000);
                f["monitors"][1]["detail"] = serde_json::json!(16000);
                f
            },
            "max_worst_touch_p99_us",
        ),
    ];

    for (tag, payload, needle) in cases {
        std::fs::write(
            files_dir.join("peripherals-health.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-{tag}")));
        assert!(!res.status.success(), "{tag} violation must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }

    // 3. Fail-closed on active_monitor_mask > 0x07
    let mut bad_mask = good_periph.clone();
    bad_mask["active_monitor_mask"] = serde_json::json!(8);
    std::fs::write(
        files_dir.join("peripherals-health.json"),
        serde_json::to_vec_pretty(&bad_mask).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mask"));
    assert!(!res.status.success(), "mask > 0x07 must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("exceeds 3-monitor range 0x07"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on count/popcount mismatch
    let mut bad_counts = good_periph.clone();
    bad_counts["nominal_count"] = serde_json::json!(2);
    std::fs::write(
        files_dir.join("peripherals-health.json"),
        serde_json::to_vec_pretty(&bad_counts).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-counts"));
    assert!(!res.status.success(), "count mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr)
            .contains("does not equal active_monitor_mask popcount"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on IMU blur parity mismatch
    let mut bad_blur = good_periph.clone();
    bad_blur["motion_blur_risk_permille"] = serde_json::json!(36);
    std::fs::write(
        files_dir.join("peripherals-health.json"),
        serde_json::to_vec_pretty(&bad_blur).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-blur-parity"));
    assert!(!res.status.success(), "blur parity mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("does not match present imu monitor"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 6. Fail-closed on touch p99 parity mismatch
    let mut bad_touch = good_periph.clone();
    bad_touch["worst_touch_p99_us"] = serde_json::json!(4201);
    std::fs::write(
        files_dir.join("peripherals-health.json"),
        serde_json::to_vec_pretty(&bad_touch).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-touch-parity"));
    assert!(!res.status.success(), "touch parity mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("does not match present touch monitor"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 7. Fail-closed on forbidden `min` key inside monitors
    let mut bad_min = good_periph;
    bad_min["monitors"][0]["min_blur"] = serde_json::json!(5);
    std::fs::write(
        files_dir.join("peripherals-health.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_full_node_health_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_full = serde_json::json!({
        "overall": "nominal",
        "worst_domain": "none",
        "active_domain_mask": 127,
        "nominal_count": 7,
        "degraded_count": 0,
        "faulted_count": 0,
        "full_score_permille": 1000,
        "total_faults": 0,
        "domains": [
            { "name": "vision", "present": true, "verdict": "nominal", "score_permille": 1000 },
            { "name": "media", "present": true, "verdict": "nominal", "score_permille": 1000 },
            { "name": "runtime", "present": true, "verdict": "nominal", "score_permille": 1000 },
            { "name": "platform", "present": true, "verdict": "nominal", "score_permille": 980 },
            { "name": "ops", "present": true, "verdict": "nominal", "score_permille": 1000 },
            { "name": "reliability", "present": true, "verdict": "nominal", "score_permille": 990 },
            { "name": "peripherals", "present": true, "verdict": "nominal", "score_permille": 1000 }
        ]
    });
    std::fs::write(
        files_dir.join("full-node-health.json"),
        serde_json::to_vec_pretty(&good_full).expect("ser"),
    )
    .expect("w full node health");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/full-node-health-proof.toml"),
        r#"version = 1
name = "full-node-health-proof"
description = "Standalone MCU 7-domain full-node health crown gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-full-node-health-gate"
verify = "gaia.check.mcu-full-node-health-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "full-node-health.json"
"art.kind" = "report"
"gate.product" = "mcu-full-node-demo"
"gate.required_full_score_permille" = 850
"gate.required_active_domains" = 7
"gate.required_domain_score_permille" = 800
"gate.max_degraded_count" = 0
"gate.require_zero_faulted_count" = true
"gate.max_total_faults" = 0
"gate.fail_on_violation" = true
"verify.required_full_score_permille" = 850
"verify.required_active_domains" = 7
"verify.required_domain_score_permille" = 800
"verify.max_degraded_count" = 0
"verify.require_zero_faulted_count" = true
"verify.max_total_faults" = 0
"policy.product" = "mcu-full-node-demo"
"policy.required_formats" = "gaia.mcu-full-node-health-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.full_node_health"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
full_node_health_report = "gate.report"
full_node_health_summary = "gate.summary"
full_node_health_verify = "verify.report"
full_node_health_policy = "policy.report"
"#,
    )
    .expect("w recipe");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-full-node-demo"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "full-node-health-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("PATH", "")
            .env("GAIA_STORE", store)
            .args(["build", "product.toml"])
            .output()
            .expect("run gaia")
    };
    let parse_out = |stdout: &[u8]| {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Cross-store byte-for-byte reproducibility under PATH=""
    let a = run(&root.join("store-a"));
    assert!(
        a.status.success(),
        "run a failed: {}",
        String::from_utf8_lossy(&a.stderr)
    );
    let b = run(&root.join("store-b"));
    assert!(
        b.status.success(),
        "run b failed: {}",
        String::from_utf8_lossy(&b.stderr)
    );
    let out_a = parse_out(&a.stdout);
    let out_b = parse_out(&b.stdout);
    for key in [
        "mcu.full_node_health_report",
        "mcu.full_node_health_summary",
        "mcu.full_node_health_verify",
        "mcu.full_node_health_policy",
    ] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must be byte-identical across clean stores under PATH=\"\""
        );
    }
    let report_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.full_node_health_report"]).expect("r"))
            .expect("parse report");
    assert_eq!(report_json["format"], "gaia.mcu-full-node-health-gate");
    assert_eq!(report_json["passed"], true);
    assert_eq!(report_json["worst_overall"], "nominal");
    assert_eq!(report_json["worst_domain"], "none");
    assert_eq!(report_json["floor_full_score_permille"], 1000);
    assert_eq!(report_json["floor_domain_score_permille"], 980);
    assert_eq!(report_json["floor_active_domains"], 7);
    assert_eq!(report_json["total_faults"], 0);

    let verify_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.full_node_health_verify"]).expect("v"))
            .expect("parse verify");
    assert_eq!(
        verify_json["format"],
        "gaia.mcu-full-node-health-gate-verify"
    );
    assert_eq!(verify_json["verified"], true);

    let policy_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.full_node_health_policy"]).expect("p"))
            .expect("parse policy");
    assert_eq!(policy_json["format"], "gaia.fleet-policy");
    assert_eq!(policy_json["passed"], true);
    assert_eq!(policy_json["total_gates"], 1);

    // 2. Fail-closed on all 6 policy thresholds
    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "low-full-score",
            {
                let mut f = good_full.clone();
                f["overall"] = serde_json::json!("degraded");
                f["worst_domain"] = serde_json::json!("ops");
                f["nominal_count"] = serde_json::json!(6);
                f["degraded_count"] = serde_json::json!(1);
                f["full_score_permille"] = serde_json::json!(820);
                f["domains"][4]["verdict"] = serde_json::json!("degraded");
                f["domains"][4]["score_permille"] = serde_json::json!(860);
                f
            },
            "required_full_score_permille",
        ),
        (
            "active-domains",
            {
                let mut f = good_full.clone();
                f["active_domain_mask"] = serde_json::json!(63);
                f["nominal_count"] = serde_json::json!(6);
                f["domains"][6]["present"] = serde_json::json!(false);
                f["domains"][6]["score_permille"] = serde_json::json!(0);
                f
            },
            "required_active_domains",
        ),
        (
            "low-domain-score",
            {
                let mut f = good_full.clone();
                f["domains"][3]["score_permille"] = serde_json::json!(750);
                f
            },
            "required_domain_score_permille",
        ),
        (
            "degraded",
            {
                let mut f = good_full.clone();
                f["overall"] = serde_json::json!("degraded");
                f["worst_domain"] = serde_json::json!("ops");
                f["nominal_count"] = serde_json::json!(6);
                f["degraded_count"] = serde_json::json!(1);
                f["full_score_permille"] = serde_json::json!(900);
                f["domains"][4]["verdict"] = serde_json::json!("degraded");
                f["domains"][4]["score_permille"] = serde_json::json!(860);
                f
            },
            "max_degraded_count",
        ),
        (
            "faulted",
            {
                let mut f = good_full.clone();
                f["overall"] = serde_json::json!("faulted");
                f["worst_domain"] = serde_json::json!("peripherals");
                f["nominal_count"] = serde_json::json!(6);
                f["faulted_count"] = serde_json::json!(1);
                f["full_score_permille"] = serde_json::json!(750);
                f["domains"][6]["verdict"] = serde_json::json!("faulted");
                f["domains"][6]["score_permille"] = serde_json::json!(860);
                f
            },
            "require_zero_faulted_count",
        ),
        (
            "total-faults",
            {
                let mut f = good_full.clone();
                f["total_faults"] = serde_json::json!(1);
                f
            },
            "max_total_faults",
        ),
    ];

    for (tag, payload, needle) in cases {
        std::fs::write(
            files_dir.join("full-node-health.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-{tag}")));
        assert!(!res.status.success(), "{tag} violation must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }

    // 3. Fail-closed on active_domain_mask > 0x7F
    let mut bad_mask = good_full.clone();
    bad_mask["active_domain_mask"] = serde_json::json!(128);
    std::fs::write(
        files_dir.join("full-node-health.json"),
        serde_json::to_vec_pretty(&bad_mask).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mask"));
    assert!(!res.status.success(), "mask > 0x7F must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("exceeds 7-domain range 0x7F"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on count/popcount mismatch
    let mut bad_counts = good_full.clone();
    bad_counts["nominal_count"] = serde_json::json!(6);
    std::fs::write(
        files_dir.join("full-node-health.json"),
        serde_json::to_vec_pretty(&bad_counts).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-counts"));
    assert!(!res.status.success(), "count mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("does not equal active_domain_mask popcount"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on overall/worst_domain parity mismatch
    let mut bad_overall = good_full.clone();
    bad_overall["overall"] = serde_json::json!("degraded");
    std::fs::write(
        files_dir.join("full-node-health.json"),
        serde_json::to_vec_pretty(&bad_overall).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-overall"));
    assert!(!res.status.success(), "overall mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("require `nominal`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    let mut bad_worst = good_full.clone();
    bad_worst["worst_domain"] = serde_json::json!("vision");
    std::fs::write(
        files_dir.join("full-node-health.json"),
        serde_json::to_vec_pretty(&bad_worst).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-worst"));
    assert!(!res.status.success(), "worst_domain mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("canonical evaluation yields `none`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 6. Fail-closed on absent domain with non-zero score_permille
    let mut bad_absent = good_full.clone();
    bad_absent["active_domain_mask"] = serde_json::json!(63);
    bad_absent["nominal_count"] = serde_json::json!(6);
    bad_absent["domains"][6]["present"] = serde_json::json!(false);
    bad_absent["domains"][6]["score_permille"] = serde_json::json!(500);
    std::fs::write(
        files_dir.join("full-node-health.json"),
        serde_json::to_vec_pretty(&bad_absent).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-absent"));
    assert!(
        !res.status.success(),
        "absent domain non-zero score must fail"
    );
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("absent domain `peripherals`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 7. Fail-closed on forbidden `min` key inside domains
    let mut bad_min = good_full;
    bad_min["domains"][0]["min_score"] = serde_json::json!(800);
    std::fs::write(
        files_dir.join("full-node-health.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_full_fleet_health_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_fleet = serde_json::json!({
        "overall": "nominal",
        "worst_node_id": "none",
        "worst_domain": "none",
        "now_ms": 12000,
        "total_nodes": 3,
        "nominal_nodes": 3,
        "degraded_nodes": 0,
        "faulted_nodes": 0,
        "stale_nodes": 0,
        "fleet_full_score_permille": 1000,
        "total_fleet_faults": 0,
        "union_active_domain_mask": 127,
        "domain_capacity": 7
    });
    std::fs::write(
        files_dir.join("full-fleet-health.json"),
        serde_json::to_vec_pretty(&good_fleet).expect("ser"),
    )
    .expect("w full fleet health");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/full-fleet-health-proof.toml"),
        r#"version = 1
name = "full-fleet-health-proof"
description = "Standalone MCU 7-domain full-fleet health rollup gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-full-fleet-health-gate"
verify = "gaia.check.mcu-full-fleet-health-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "full-fleet-health.json"
"art.kind" = "report"
"gate.product" = "mcu-full-fleet-demo"
"gate.required_fleet_full_score_permille" = 850
"gate.required_total_nodes" = 1
"gate.required_union_active_domains" = 7
"gate.max_degraded_nodes" = 0
"gate.require_zero_faulted_nodes" = true
"gate.max_stale_nodes" = 0
"gate.max_total_fleet_faults" = 0
"gate.fail_on_violation" = true
"verify.required_fleet_full_score_permille" = 850
"verify.required_total_nodes" = 1
"verify.required_union_active_domains" = 7
"verify.max_degraded_nodes" = 0
"verify.require_zero_faulted_nodes" = true
"verify.max_stale_nodes" = 0
"verify.max_total_fleet_faults" = 0
"policy.product" = "mcu-full-fleet-demo"
"policy.required_formats" = "gaia.mcu-full-fleet-health-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.full_fleet_health"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
full_fleet_health_report = "gate.report"
full_fleet_health_summary = "gate.summary"
full_fleet_health_verify = "verify.report"
full_fleet_health_policy = "policy.report"
"#,
    )
    .expect("w recipe");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-full-fleet-demo"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "full-fleet-health-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("PATH", "")
            .env("GAIA_STORE", store)
            .args(["build", "product.toml"])
            .output()
            .expect("run gaia")
    };
    let parse_out = |stdout: &[u8]| {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Cross-store byte-for-byte reproducibility under PATH=""
    let a = run(&root.join("store-a"));
    assert!(
        a.status.success(),
        "run a failed: {}",
        String::from_utf8_lossy(&a.stderr)
    );
    let b = run(&root.join("store-b"));
    assert!(
        b.status.success(),
        "run b failed: {}",
        String::from_utf8_lossy(&b.stderr)
    );
    let out_a = parse_out(&a.stdout);
    let out_b = parse_out(&b.stdout);
    for key in [
        "mcu.full_fleet_health_report",
        "mcu.full_fleet_health_summary",
        "mcu.full_fleet_health_verify",
        "mcu.full_fleet_health_policy",
    ] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must be byte-identical across clean stores under PATH=\"\""
        );
    }
    let report_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.full_fleet_health_report"]).expect("r"))
            .expect("parse report");
    assert_eq!(report_json["format"], "gaia.mcu-full-fleet-health-gate");
    assert_eq!(report_json["passed"], true);
    assert_eq!(report_json["worst_overall"], "nominal");
    assert_eq!(report_json["worst_node_id"], "none");
    assert_eq!(report_json["worst_domain"], "none");
    assert_eq!(report_json["floor_fleet_full_score_permille"], 1000);
    assert_eq!(report_json["floor_total_nodes"], 3);
    assert_eq!(report_json["floor_union_active_domains"], 7);
    assert_eq!(report_json["total_fleet_faults"], 0);

    let verify_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.full_fleet_health_verify"]).expect("v"))
            .expect("parse verify");
    assert_eq!(
        verify_json["format"],
        "gaia.mcu-full-fleet-health-gate-verify"
    );
    assert_eq!(verify_json["verified"], true);

    let policy_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.full_fleet_health_policy"]).expect("p"))
            .expect("parse policy");
    assert_eq!(policy_json["format"], "gaia.fleet-policy");
    assert_eq!(policy_json["passed"], true);
    assert_eq!(policy_json["total_gates"], 1);

    // 2. Fail-closed on all 7 policy thresholds
    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "low-score",
            {
                let mut f = good_fleet.clone();
                f["overall"] = serde_json::json!("degraded");
                f["worst_node_id"] = serde_json::json!("node-01");
                f["worst_domain"] = serde_json::json!("ops");
                f["nominal_nodes"] = serde_json::json!(2);
                f["degraded_nodes"] = serde_json::json!(1);
                f["fleet_full_score_permille"] = serde_json::json!(820);
                f
            },
            "required_fleet_full_score_permille",
        ),
        (
            "empty-fleet",
            {
                let mut f = good_fleet.clone();
                f["total_nodes"] = serde_json::json!(0);
                f["nominal_nodes"] = serde_json::json!(0);
                f["union_active_domain_mask"] = serde_json::json!(0);
                f
            },
            "required_total_nodes",
        ),
        (
            "union-domains",
            {
                let mut f = good_fleet.clone();
                f["union_active_domain_mask"] = serde_json::json!(63);
                f
            },
            "required_union_active_domains",
        ),
        (
            "degraded",
            {
                let mut f = good_fleet.clone();
                f["overall"] = serde_json::json!("degraded");
                f["worst_node_id"] = serde_json::json!("node-02");
                f["worst_domain"] = serde_json::json!("peripherals");
                f["nominal_nodes"] = serde_json::json!(2);
                f["degraded_nodes"] = serde_json::json!(1);
                f["fleet_full_score_permille"] = serde_json::json!(930);
                f
            },
            "max_degraded_nodes",
        ),
        (
            "faulted",
            {
                let mut f = good_fleet.clone();
                f["overall"] = serde_json::json!("faulted");
                f["worst_node_id"] = serde_json::json!("node-03");
                f["worst_domain"] = serde_json::json!("reliability");
                f["nominal_nodes"] = serde_json::json!(2);
                f["faulted_nodes"] = serde_json::json!(1);
                f["fleet_full_score_permille"] = serde_json::json!(800);
                f
            },
            "require_zero_faulted_nodes",
        ),
        (
            "stale",
            {
                let mut f = good_fleet.clone();
                f["overall"] = serde_json::json!("degraded");
                f["worst_node_id"] = serde_json::json!("node-03");
                f["worst_domain"] = serde_json::json!("none");
                f["nominal_nodes"] = serde_json::json!(2);
                f["stale_nodes"] = serde_json::json!(1);
                f["fleet_full_score_permille"] = serde_json::json!(666);
                f
            },
            "max_stale_nodes",
        ),
        (
            "total-faults",
            {
                let mut f = good_fleet.clone();
                f["total_fleet_faults"] = serde_json::json!(2);
                f
            },
            "max_total_fleet_faults",
        ),
    ];

    for (tag, payload, needle) in cases {
        std::fs::write(
            files_dir.join("full-fleet-health.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-{tag}")));
        assert!(!res.status.success(), "{tag} violation must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }

    // 3. Fail-closed on union_active_domain_mask > 0x7F
    let mut bad_mask = good_fleet.clone();
    bad_mask["union_active_domain_mask"] = serde_json::json!(128);
    std::fs::write(
        files_dir.join("full-fleet-health.json"),
        serde_json::to_vec_pretty(&bad_mask).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-mask"));
    assert!(!res.status.success(), "mask > 0x7F must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("exceeds 7-domain range 0x7F"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. Fail-closed on node count parity mismatch
    let mut bad_counts = good_fleet.clone();
    bad_counts["nominal_nodes"] = serde_json::json!(2);
    std::fs::write(
        files_dir.join("full-fleet-health.json"),
        serde_json::to_vec_pretty(&bad_counts).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-counts"));
    assert!(!res.status.success(), "count mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("does not equal total_nodes"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 5. Fail-closed on overall / worst_node_id / worst_domain parity mismatch
    let mut bad_overall = good_fleet.clone();
    bad_overall["overall"] = serde_json::json!("degraded");
    std::fs::write(
        files_dir.join("full-fleet-health.json"),
        serde_json::to_vec_pretty(&bad_overall).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-overall"));
    assert!(!res.status.success(), "overall mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("require `nominal`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    let mut bad_worst_node = good_fleet.clone();
    bad_worst_node["worst_node_id"] = serde_json::json!("node-01");
    std::fs::write(
        files_dir.join("full-fleet-health.json"),
        serde_json::to_vec_pretty(&bad_worst_node).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-worst-node"));
    assert!(!res.status.success(), "worst_node_id mismatch must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("expected `none`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 6. Fail-closed on forged score above upper bound for stale fleet
    let mut bad_score = good_fleet.clone();
    bad_score["overall"] = serde_json::json!("degraded");
    bad_score["worst_node_id"] = serde_json::json!("node-03");
    bad_score["nominal_nodes"] = serde_json::json!(2);
    bad_score["stale_nodes"] = serde_json::json!(1);
    bad_score["fleet_full_score_permille"] = serde_json::json!(900);
    std::fs::write(
        files_dir.join("full-fleet-health.json"),
        serde_json::to_vec_pretty(&bad_score).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-score-bound"));
    assert!(
        !res.status.success(),
        "score upper bound mismatch must fail"
    );
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("exceeds upper bound"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 7. Fail-closed on forbidden `min` key
    let mut bad_min = good_fleet;
    bad_min["min_fleet_score"] = serde_json::json!(850);
    std::fs::write(
        files_dir.join("full-fleet-health.json"),
        serde_json::to_vec_pretty(&bad_min).expect("s"),
    )
    .expect("w");
    let res = run(&root.join("store-min"));
    assert!(!res.status.success(), "min key must fail");
    assert!(
        String::from_utf8_lossy(&res.stderr).contains("forbidden `min`"),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
}

#[test]
fn mcu_vision_pacing_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_pacing = serde_json::json!({
        "endpoint": "/v1/vision/pacing-receipt",
        "overall": "locked",
        "active_mask": 3,
        "current_vts": 1120,
        "current_period_us": 33333,
        "recommended_action": "hold",
        "recommended_vts": 1120,
        "dominant_stage_tag": "detect",
        "worst_spike_stage_tag": "",
        "loop_p99_us": 22500,
        "loop_max_us": 24800,
        "det_p99_us": 6200,
        "det_max_us": 6800,
        "headroom_us": 10833,
        "spike_frame_count": 0
    });
    std::fs::write(
        files_dir.join("vision-pacing.json"),
        serde_json::to_vec_pretty(&good_pacing).expect("ser"),
    )
    .expect("w vision pacing");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/vision-pacing-proof.toml"),
        r#"version = 1
name = "vision-pacing-proof"
description = "Standalone MCU /v1/vision/pacing-receipt gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-vision-pacing-gate"
verify = "gaia.check.mcu-vision-pacing-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "vision-pacing.json"
"art.kind" = "report"
"gate.product" = "mcu-vision-pacing-demo"
"gate.require_locked" = true
"gate.required_active_monitors" = 2
"gate.required_headroom_us" = 2000
"gate.max_loop_us" = 33333
"gate.max_det_us" = 12000
"gate.max_spike_frame_count" = 0
"gate.forbid_back_off" = true
"gate.fail_on_violation" = true
"verify.require_locked" = true
"verify.required_active_monitors" = 2
"verify.required_headroom_us" = 2000
"verify.max_loop_us" = 33333
"verify.max_det_us" = 12000
"verify.max_spike_frame_count" = 0
"verify.forbid_back_off" = true
"policy.product" = "mcu-vision-pacing-demo"
"policy.required_formats" = "gaia.mcu-vision-pacing-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.vision_pacing"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
vision_pacing_report = "gate.report"
vision_pacing_summary = "gate.summary"
vision_pacing_verify = "verify.report"
vision_pacing_policy = "policy.report"
"#,
    )
    .expect("w recipe");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-vision-pacing-demo"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "vision-pacing-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("PATH", "")
            .env("GAIA_STORE", store)
            .args(["build", "product.toml"])
            .output()
            .expect("run gaia")
    };
    let parse_out = |stdout: &[u8]| {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Cross-store byte-for-byte reproducibility under PATH=""
    let a = run(&root.join("store-a"));
    assert!(
        a.status.success(),
        "run a failed: {}",
        String::from_utf8_lossy(&a.stderr)
    );
    let b = run(&root.join("store-b"));
    assert!(
        b.status.success(),
        "run b failed: {}",
        String::from_utf8_lossy(&b.stderr)
    );
    let out_a = parse_out(&a.stdout);
    let out_b = parse_out(&b.stdout);
    for key in [
        "mcu.vision_pacing_report",
        "mcu.vision_pacing_summary",
        "mcu.vision_pacing_verify",
        "mcu.vision_pacing_policy",
    ] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must be byte-identical across clean stores under PATH=\"\""
        );
    }
    let report_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.vision_pacing_report"]).expect("r"))
            .expect("parse report");
    assert_eq!(report_json["format"], "gaia.mcu-vision-pacing-gate");
    assert_eq!(report_json["passed"], true);
    assert_eq!(report_json["worst_overall"], "locked");
    assert_eq!(report_json["worst_action"], "hold");
    assert_eq!(report_json["floor_active_monitors"], 2);
    assert_eq!(report_json["floor_headroom_us"], 10833);
    assert_eq!(report_json["worst_loop_max_us"], 24800);
    assert_eq!(report_json["worst_det_max_us"], 6800);
    assert_eq!(report_json["total_spike_frames"], 0);

    let verify_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.vision_pacing_verify"]).expect("v"))
            .expect("parse verify");
    assert_eq!(verify_json["format"], "gaia.mcu-vision-pacing-gate-verify");
    assert_eq!(verify_json["verified"], true);

    let policy_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.vision_pacing_policy"]).expect("p"))
            .expect("parse policy");
    assert_eq!(policy_json["format"], "gaia.fleet-policy");
    assert_eq!(policy_json["passed"], true);
    assert_eq!(policy_json["total_gates"], 1);

    // 2. Fail-closed on all 7 policy thresholds (plus slipping)
    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "tight-verdict",
            {
                let mut p = good_pacing.clone();
                p["overall"] = serde_json::json!("headroom_tight");
                p
            },
            "require_locked",
        ),
        (
            "slipping-verdict",
            {
                let mut p = good_pacing.clone();
                p["overall"] = serde_json::json!("slipping");
                p
            },
            "overall verdict is `slipping`",
        ),
        (
            "active-monitors",
            {
                let mut p = good_pacing.clone();
                p["active_mask"] = serde_json::json!(1);
                p
            },
            "required_active_monitors",
        ),
        (
            "low-headroom",
            {
                let mut p = good_pacing.clone();
                p["loop_p99_us"] = serde_json::json!(32000);
                p["loop_max_us"] = serde_json::json!(32500);
                p["headroom_us"] = serde_json::json!(1333);
                p
            },
            "required_headroom_us",
        ),
        (
            "loop-max",
            {
                let mut p = good_pacing.clone();
                p["loop_max_us"] = serde_json::json!(35000);
                p
            },
            "max_loop_us",
        ),
        (
            "det-max",
            {
                let mut p = good_pacing.clone();
                p["det_max_us"] = serde_json::json!(14000);
                p
            },
            "max_det_us",
        ),
        (
            "spikes",
            {
                let mut p = good_pacing.clone();
                p["spike_frame_count"] = serde_json::json!(2);
                p["worst_spike_stage_tag"] = serde_json::json!("detect");
                p
            },
            "max_spike_frame_count",
        ),
        (
            "back-off",
            {
                let mut p = good_pacing.clone();
                p["recommended_action"] = serde_json::json!("back_off");
                p["recommended_vts"] = serde_json::json!(1240);
                p
            },
            "forbid_back_off",
        ),
    ];

    for (tag, payload, needle) in cases {
        std::fs::write(
            files_dir.join("vision-pacing.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-{tag}")));
        assert!(!res.status.success(), "{tag} violation must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }

    // 3. Fail-closed on structural / DVP1 invariants
    let invariant_cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "zero-period",
            {
                let mut p = good_pacing.clone();
                p["current_period_us"] = serde_json::json!(0);
                p["headroom_us"] = serde_json::json!(-22500);
                p
            },
            "current_period_us",
        ),
        (
            "loop-non-monotonic",
            {
                let mut p = good_pacing.clone();
                p["loop_p99_us"] = serde_json::json!(25000);
                p["loop_max_us"] = serde_json::json!(24800);
                p["headroom_us"] = serde_json::json!(8333);
                p
            },
            "non-monotonic loop timings",
        ),
        (
            "det-non-monotonic",
            {
                let mut p = good_pacing.clone();
                p["det_p99_us"] = serde_json::json!(7200);
                p["det_max_us"] = serde_json::json!(6800);
                p
            },
            "non-monotonic det timings",
        ),
        (
            "headroom-parity",
            {
                let mut p = good_pacing.clone();
                p["headroom_us"] = serde_json::json!(9999);
                p
            },
            "current_period_us(33333) - loop_p99_us(22500) = 10833",
        ),
        (
            "hold-vts-parity",
            {
                let mut p = good_pacing.clone();
                p["recommended_vts"] = serde_json::json!(1125);
                p
            },
            "recommended_vts(1125) != current_vts(1120)",
        ),
        (
            "bad-stage-tag",
            {
                let mut p = good_pacing.clone();
                p["dominant_stage_tag"] = serde_json::json!("stage_too_long");
                p
            },
            "invalid `dominant_stage_tag`",
        ),
        (
            "forbidden-min",
            {
                let mut p = good_pacing;
                p["min_headroom_us"] = serde_json::json!(2000);
                p
            },
            "forbidden `min`",
        ),
    ];

    for (tag, payload, needle) in invariant_cases {
        std::fs::write(
            files_dir.join("vision-pacing.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-inv-{tag}")));
        assert!(!res.status.success(), "{tag} invariant must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }
}

#[test]
fn mcu_compute_efficiency_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_ce = serde_json::json!({
        "endpoint": "/v1/runtime/compute-efficiency",
        "overall": "optimal",
        "active_mask": 3,
        "compute_efficiency_score_permille": 1000,
        "actual_bus_mode": "quad",
        "actual_flash_mhz": 80,
        "xip_stall_p99_us": 180,
        "xip_stall_max_us": 240,
        "core0_util_p99_permille": 540,
        "core1_util_p99_permille": 500,
        "imbalance_max_permille": 85,
        "barrier_wait_p99_us": 220,
        "primary_bottleneck_tag": "none"
    });
    std::fs::write(
        files_dir.join("compute-efficiency.json"),
        serde_json::to_vec_pretty(&good_ce).expect("ser"),
    )
    .expect("w compute efficiency");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/compute-efficiency-proof.toml"),
        r#"version = 1
name = "compute-efficiency-proof"
description = "Standalone MCU /v1/runtime/compute-efficiency gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-compute-efficiency-gate"
verify = "gaia.check.mcu-compute-efficiency-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "compute-efficiency.json"
"art.kind" = "report"
"gate.product" = "mcu-compute-eff-demo"
"gate.require_optimal" = true
"gate.required_active_monitors" = 2
"gate.required_score_permille" = 850
"gate.required_bus_mode" = "quad"
"gate.required_flash_mhz" = 80
"gate.max_xip_stall_us" = 500
"gate.max_core_util_p99_permille" = 850
"gate.max_imbalance_permille" = 250
"gate.max_barrier_wait_p99_us" = 1000
"gate.fail_on_violation" = true
"verify.require_optimal" = true
"verify.required_active_monitors" = 2
"verify.required_score_permille" = 850
"verify.required_bus_mode" = "quad"
"verify.required_flash_mhz" = 80
"verify.max_xip_stall_us" = 500
"verify.max_core_util_p99_permille" = 850
"verify.max_imbalance_permille" = 250
"verify.max_barrier_wait_p99_us" = 1000
"policy.product" = "mcu-compute-eff-demo"
"policy.required_formats" = "gaia.mcu-compute-efficiency-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.compute_efficiency"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
compute_efficiency_report = "gate.report"
compute_efficiency_summary = "gate.summary"
compute_efficiency_verify = "verify.report"
compute_efficiency_policy = "policy.report"
"#,
    )
    .expect("w recipe");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-compute-eff-demo"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "compute-efficiency-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("PATH", "")
            .env("GAIA_STORE", store)
            .args(["build", "product.toml"])
            .output()
            .expect("run gaia")
    };
    let parse_out = |stdout: &[u8]| {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Cross-store byte-for-byte reproducibility under PATH=""
    let a = run(&root.join("store-a"));
    assert!(
        a.status.success(),
        "run a failed: {}",
        String::from_utf8_lossy(&a.stderr)
    );
    let b = run(&root.join("store-b"));
    assert!(
        b.status.success(),
        "run b failed: {}",
        String::from_utf8_lossy(&b.stderr)
    );
    let out_a = parse_out(&a.stdout);
    let out_b = parse_out(&b.stdout);
    for key in [
        "mcu.compute_efficiency_report",
        "mcu.compute_efficiency_summary",
        "mcu.compute_efficiency_verify",
        "mcu.compute_efficiency_policy",
    ] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must be byte-identical across clean stores under PATH=\"\""
        );
    }
    let report_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.compute_efficiency_report"]).expect("r"))
            .expect("parse report");
    assert_eq!(report_json["format"], "gaia.mcu-compute-efficiency-gate");
    assert_eq!(report_json["passed"], true);
    assert_eq!(report_json["worst_overall"], "optimal");
    assert_eq!(report_json["floor_active_monitors"], 2);
    assert_eq!(report_json["floor_score_permille"], 1000);
    assert_eq!(report_json["floor_bus_mode"], "quad");
    assert_eq!(report_json["floor_flash_mhz"], 80);
    assert_eq!(report_json["worst_xip_stall_max_us"], 240);
    assert_eq!(report_json["worst_core_util_p99_permille"], 540);
    assert_eq!(report_json["worst_imbalance_max_permille"], 85);
    assert_eq!(report_json["worst_barrier_wait_p99_us"], 220);
    assert_eq!(report_json["primary_bottleneck_tag"], "none");

    let verify_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.compute_efficiency_verify"]).expect("v"))
            .expect("parse verify");
    assert_eq!(
        verify_json["format"],
        "gaia.mcu-compute-efficiency-gate-verify"
    );
    assert_eq!(verify_json["verified"], true);

    let policy_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.compute_efficiency_policy"]).expect("p"))
            .expect("parse policy");
    assert_eq!(policy_json["format"], "gaia.fleet-policy");
    assert_eq!(policy_json["passed"], true);
    assert_eq!(policy_json["total_gates"], 1);

    // 2. Fail-closed on all policy thresholds (including dual @ 40 MHz regression)
    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "bottlenecked",
            {
                let mut p = good_ce.clone();
                p["overall"] = serde_json::json!("bottlenecked");
                p["primary_bottleneck_tag"] = serde_json::json!("xip_bw");
                p
            },
            "require_optimal",
        ),
        (
            "saturated",
            {
                let mut p = good_ce.clone();
                p["overall"] = serde_json::json!("saturated");
                p["primary_bottleneck_tag"] = serde_json::json!("core_sat");
                p
            },
            "overall verdict is `saturated`",
        ),
        (
            "active-monitors",
            {
                let mut p = good_ce.clone();
                p["active_mask"] = serde_json::json!(1);
                p
            },
            "required_active_monitors",
        ),
        (
            "low-score",
            {
                let mut p = good_ce.clone();
                p["compute_efficiency_score_permille"] = serde_json::json!(750);
                p
            },
            "required_score_permille",
        ),
        (
            "dual-bus-regression",
            {
                let mut p = good_ce.clone();
                p["actual_bus_mode"] = serde_json::json!("dual");
                p
            },
            "required_bus_mode",
        ),
        (
            "flash-40mhz-regression",
            {
                let mut p = good_ce.clone();
                p["actual_flash_mhz"] = serde_json::json!(40);
                p
            },
            "required_flash_mhz",
        ),
        (
            "xip-stall",
            {
                let mut p = good_ce.clone();
                p["xip_stall_max_us"] = serde_json::json!(650);
                p
            },
            "max_xip_stall_us",
        ),
        (
            "core-util",
            {
                let mut p = good_ce.clone();
                p["core1_util_p99_permille"] = serde_json::json!(920);
                p
            },
            "max_core_util_p99_permille",
        ),
        (
            "imbalance",
            {
                let mut p = good_ce.clone();
                p["imbalance_max_permille"] = serde_json::json!(310);
                p
            },
            "max_imbalance_permille",
        ),
        (
            "barrier-wait",
            {
                let mut p = good_ce.clone();
                p["barrier_wait_p99_us"] = serde_json::json!(1400);
                p
            },
            "max_barrier_wait_p99_us",
        ),
    ];

    for (tag, payload, needle) in cases {
        std::fs::write(
            files_dir.join("compute-efficiency.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-{tag}")));
        assert!(!res.status.success(), "{tag} violation must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }

    // 3. Fail-closed on structural invariants and forbidden `min` keys
    let invariant_cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "stall-non-monotonic",
            {
                let mut p = good_ce.clone();
                p["xip_stall_p99_us"] = serde_json::json!(300);
                p["xip_stall_max_us"] = serde_json::json!(240);
                p
            },
            "non-monotonic XIP stall timings",
        ),
        (
            "bad-bus-mode",
            {
                let mut p = good_ce.clone();
                p["actual_bus_mode"] = serde_json::json!("triple");
                p
            },
            "invalid `actual_bus_mode`",
        ),
        (
            "bad-bottleneck-tag",
            {
                let mut p = good_ce.clone();
                p["primary_bottleneck_tag"] = serde_json::json!("unknown");
                p
            },
            "invalid `primary_bottleneck_tag`",
        ),
        (
            "bad-mask",
            {
                let mut p = good_ce.clone();
                p["active_mask"] = serde_json::json!(4);
                p
            },
            "exceeds 2-monitor range 0x03",
        ),
        (
            "score-over-1000",
            {
                let mut p = good_ce.clone();
                p["compute_efficiency_score_permille"] = serde_json::json!(1001);
                p
            },
            "exceeds 1000 permille",
        ),
        (
            "forbidden-min",
            {
                let mut p = good_ce;
                p["min_flash_mhz"] = serde_json::json!(80);
                p
            },
            "forbidden `min`",
        ),
    ];

    for (tag, payload, needle) in invariant_cases {
        std::fs::write(
            files_dir.join("compute-efficiency.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-inv-{tag}")));
        assert!(!res.status.success(), "{tag} invariant must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }
}

#[test]
fn mcu_display_subsystem_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_ds = serde_json::json!({
        "endpoint": "/v1/display/health-receipt",
        "overall": "clean",
        "active_monitor_mask": 7,
        "clean_count": 3,
        "degraded_count": 0,
        "faulted_count": 0,
        "display_score_permille": 1000,
        "worst_monitor_tag": "none",
        "total_underruns": 0,
        "total_tear_events": 0,
        "worst_commit_or_wait_p99_us": 2400,
        "spi_overlap_permille": 920
    });
    std::fs::write(
        files_dir.join("display-subsystem.json"),
        serde_json::to_vec_pretty(&good_ds).expect("ser"),
    )
    .expect("w display subsystem");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/display-subsystem-proof.toml"),
        r#"version = 1
name = "display-subsystem-proof"
description = "Standalone MCU /v1/display/health-receipt gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-display-subsystem-gate"
verify = "gaia.check.mcu-display-subsystem-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "display-subsystem.json"
"art.kind" = "report"
"gate.product" = "mcu-display-sub-demo"
"gate.require_clean" = true
"gate.required_active_monitors" = 3
"gate.required_score_permille" = 850
"gate.max_total_underruns" = 0
"gate.max_total_tear_events" = 0
"gate.max_commit_or_wait_p99_us" = 8000
"gate.required_spi_overlap_permille" = 800
"gate.fail_on_violation" = true
"verify.require_clean" = true
"verify.required_active_monitors" = 3
"verify.required_score_permille" = 850
"verify.max_total_underruns" = 0
"verify.max_total_tear_events" = 0
"verify.max_commit_or_wait_p99_us" = 8000
"verify.required_spi_overlap_permille" = 800
"policy.product" = "mcu-display-sub-demo"
"policy.required_formats" = "gaia.mcu-display-subsystem-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.display_subsystem"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
display_subsystem_report = "gate.report"
display_subsystem_summary = "gate.summary"
display_subsystem_verify = "verify.report"
display_subsystem_policy = "policy.report"
"#,
    )
    .expect("w recipe");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-display-sub-demo"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "display-subsystem-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("PATH", "")
            .env("GAIA_STORE", store)
            .args(["build", "product.toml"])
            .output()
            .expect("run gaia")
    };
    let parse_out = |stdout: &[u8]| {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Cross-store byte-for-byte reproducibility under PATH=""
    let a = run(&root.join("store-a"));
    assert!(
        a.status.success(),
        "run a failed: {}",
        String::from_utf8_lossy(&a.stderr)
    );
    let b = run(&root.join("store-b"));
    assert!(
        b.status.success(),
        "run b failed: {}",
        String::from_utf8_lossy(&b.stderr)
    );
    let out_a = parse_out(&a.stdout);
    let out_b = parse_out(&b.stdout);
    for key in [
        "mcu.display_subsystem_report",
        "mcu.display_subsystem_summary",
        "mcu.display_subsystem_verify",
        "mcu.display_subsystem_policy",
    ] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must be byte-identical across clean stores under PATH=\"\""
        );
    }
    let report_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.display_subsystem_report"]).expect("r"))
            .expect("parse report");
    assert_eq!(report_json["format"], "gaia.mcu-display-subsystem-gate");
    assert_eq!(report_json["passed"], true);
    assert_eq!(report_json["worst_overall"], "clean");
    assert_eq!(report_json["floor_active_monitors"], 3);
    assert_eq!(report_json["floor_score_permille"], 1000);
    assert_eq!(report_json["total_underruns"], 0);
    assert_eq!(report_json["total_tear_events"], 0);
    assert_eq!(report_json["worst_commit_or_wait_p99_us"], 2400);
    assert_eq!(report_json["floor_spi_overlap_permille"], 920);
    assert_eq!(report_json["worst_monitor_tag"], "none");

    let verify_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.display_subsystem_verify"]).expect("v"))
            .expect("parse verify");
    assert_eq!(
        verify_json["format"],
        "gaia.mcu-display-subsystem-gate-verify"
    );
    assert_eq!(verify_json["verified"], true);

    let policy_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.display_subsystem_policy"]).expect("p"))
            .expect("parse policy");
    assert_eq!(policy_json["format"], "gaia.fleet-policy");
    assert_eq!(policy_json["passed"], true);
    assert_eq!(policy_json["total_gates"], 1);

    // 2. Fail-closed on all policy thresholds
    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "degraded",
            {
                let mut p = good_ds.clone();
                p["overall"] = serde_json::json!("degraded");
                p["clean_count"] = serde_json::json!(2);
                p["degraded_count"] = serde_json::json!(1);
                p["worst_monitor_tag"] = serde_json::json!("dsi_phy");
                p
            },
            "require_clean",
        ),
        (
            "faulted",
            {
                let mut p = good_ds.clone();
                p["overall"] = serde_json::json!("faulted");
                p["clean_count"] = serde_json::json!(2);
                p["faulted_count"] = serde_json::json!(1);
                p["worst_monitor_tag"] = serde_json::json!("pipeline");
                p
            },
            "overall verdict is `faulted`",
        ),
        (
            "active-monitors",
            {
                let mut p = good_ds.clone();
                p["active_monitor_mask"] = serde_json::json!(5);
                p["clean_count"] = serde_json::json!(2);
                p
            },
            "required_active_monitors",
        ),
        (
            "low-score",
            {
                let mut p = good_ds.clone();
                p["display_score_permille"] = serde_json::json!(750);
                p
            },
            "required_score_permille",
        ),
        (
            "underruns",
            {
                let mut p = good_ds.clone();
                p["total_underruns"] = serde_json::json!(2);
                p
            },
            "max_total_underruns",
        ),
        (
            "tear-events",
            {
                let mut p = good_ds.clone();
                p["total_tear_events"] = serde_json::json!(1);
                p
            },
            "max_total_tear_events",
        ),
        (
            "commit-wait-p99",
            {
                let mut p = good_ds.clone();
                p["worst_commit_or_wait_p99_us"] = serde_json::json!(12000);
                p
            },
            "max_commit_or_wait_p99_us",
        ),
        (
            "spi-overlap",
            {
                let mut p = good_ds.clone();
                p["spi_overlap_permille"] = serde_json::json!(600);
                p
            },
            "required_spi_overlap_permille",
        ),
    ];

    for (tag, payload, needle) in cases {
        std::fs::write(
            files_dir.join("display-subsystem.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-{tag}")));
        assert!(!res.status.success(), "{tag} violation must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }

    // 3. Fail-closed on structural invariants and forbidden `min` keys
    let invariant_cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "bad-mask",
            {
                let mut p = good_ds.clone();
                p["active_monitor_mask"] = serde_json::json!(8);
                p
            },
            "exceeds 3-monitor range 0x07",
        ),
        (
            "count-sum-mismatch",
            {
                let mut p = good_ds.clone();
                p["clean_count"] = serde_json::json!(2);
                p
            },
            "does not equal popcount",
        ),
        (
            "verdict-count-mismatch",
            {
                let mut p = good_ds.clone();
                p["overall"] = serde_json::json!("clean");
                p["clean_count"] = serde_json::json!(2);
                p["degraded_count"] = serde_json::json!(1);
                p
            },
            "disagrees with monitor counts",
        ),
        (
            "clean-with-tag",
            {
                let mut p = good_ds.clone();
                p["worst_monitor_tag"] = serde_json::json!("spi_dma");
                p
            },
            "must be `none`",
        ),
        (
            "nonclean-with-none",
            {
                let mut p = good_ds.clone();
                p["overall"] = serde_json::json!("degraded");
                p["clean_count"] = serde_json::json!(2);
                p["degraded_count"] = serde_json::json!(1);
                p["worst_monitor_tag"] = serde_json::json!("none");
                p
            },
            "must name an active offending monitor",
        ),
        (
            "tag-bit-unset",
            {
                let mut p = good_ds.clone();
                p["overall"] = serde_json::json!("degraded");
                p["active_monitor_mask"] = serde_json::json!(3);
                p["clean_count"] = serde_json::json!(1);
                p["degraded_count"] = serde_json::json!(1);
                p["worst_monitor_tag"] = serde_json::json!("spi_dma");
                p
            },
            "is not enabled in active_monitor_mask",
        ),
        (
            "invalid-tag",
            {
                let mut p = good_ds.clone();
                p["worst_monitor_tag"] = serde_json::json!("hdmi");
                p
            },
            "invalid `worst_monitor_tag`",
        ),
        (
            "score-over-1000",
            {
                let mut p = good_ds.clone();
                p["display_score_permille"] = serde_json::json!(1001);
                p
            },
            "exceeds 1000 permille",
        ),
        (
            "forbidden-min",
            {
                let mut p = good_ds;
                p["min_spi_overlap_permille"] = serde_json::json!(800);
                p
            },
            "forbidden `min`",
        ),
    ];

    for (tag, payload, needle) in invariant_cases {
        std::fs::write(
            files_dir.join("display-subsystem.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-inv-{tag}")));
        assert!(!res.status.success(), "{tag} invariant must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }
}

#[test]
fn mcu_arch_audit_gate_reproduces_and_fails_closed_under_empty_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files_dir = root.join("components/device/files");
    std::fs::create_dir_all(&files_dir).expect("mkdir files");
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir board");
    std::fs::create_dir_all(root.join("recipes")).expect("mkdir recipes");

    let good_aa = serde_json::json!({
        "endpoint": "/v1/platform/arch-audit",
        "overall": "optimal",
        "active_monitor_mask": 7,
        "optimal_count": 3,
        "bottlenecked_count": 0,
        "faulted_count": 0,
        "arch_score_permille": 1000,
        "worst_monitor_tag": "none",
        "actual_bus_mode": "quad",
        "actual_flash_mhz": 80,
        "hot_iram_text_bytes": 16384,
        "total_ext_spills": 0,
        "max_abs_heap_delta_bytes": 0,
        "imbalance_max_permille": 85,
        "xip_stall_p99_us": 180
    });
    std::fs::write(
        files_dir.join("arch-audit.json"),
        serde_json::to_vec_pretty(&good_aa).expect("ser"),
    )
    .expect("w arch audit");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n",
    )
    .expect("w board");
    std::fs::write(
        root.join("components/device/component.toml"),
        "version = 1\nname = \"device\"\n[sources.files]\npath = \"files\"\n",
    )
    .expect("w comp");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("w lock");
    std::fs::write(
        root.join("recipes/arch-audit-proof.toml"),
        r#"version = 1
name = "arch-audit-proof"
description = "Standalone MCU /v1/platform/arch-audit gate proof."

[stages]
pick = "gaia.tree.pick"
art = "gaia.tree.artifact"
gate = "gaia.report.mcu-arch-audit-gate"
verify = "gaia.check.mcu-arch-audit-gate"
policy = "gaia.check.fleet-policy"

[consts]
"pick.path" = "arch-audit.json"
"art.kind" = "report"
"gate.product" = "mcu-arch-audit-demo"
"gate.require_optimal" = true
"gate.required_active_monitors" = 3
"gate.required_score_permille" = 850
"gate.required_bus_mode" = "quad"
"gate.required_flash_mhz" = 80
"gate.required_hot_iram_text_bytes" = 8192
"gate.max_total_ext_spills" = 0
"gate.max_abs_heap_delta_bytes" = 0
"gate.max_imbalance_permille" = 250
"gate.max_xip_stall_p99_us" = 500
"gate.fail_on_violation" = true
"verify.require_optimal" = true
"verify.required_active_monitors" = 3
"verify.required_score_permille" = 850
"verify.required_bus_mode" = "quad"
"verify.required_flash_mhz" = 80
"verify.required_hot_iram_text_bytes" = 8192
"verify.max_total_ext_spills" = 0
"verify.max_abs_heap_delta_bytes" = 0
"verify.max_imbalance_permille" = 250
"verify.max_xip_stall_p99_us" = 500
"policy.product" = "mcu-arch-audit-demo"
"policy.required_formats" = "gaia.mcu-arch-audit-gate-verify"
"policy.fail_on_policy_violation" = true

[[connects]]
from = "pick.tree"
to = "art.tree"

[[connects]]
from = "art.artifact"
to = "gate.arch_audit"

[[connects]]
from = "gate.report"
to = "verify.report"

[[connects]]
from = "verify.report"
to = "policy.gates0"

[inputs]
source = ["pick.tree"]

[outputs]
arch_audit_report = "gate.report"
arch_audit_summary = "gate.summary"
arch_audit_verify = "verify.report"
arch_audit_policy = "policy.report"
"#,
    )
    .expect("w recipe");
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "mcu-arch-audit-demo"

[components]
device = "components/device/component.toml"

[[images]]
name = "mcu"
board = "boards/mcu/board.toml"
components = ["device"]
recipe = "arch-audit-proof"
"#,
    )
    .expect("w product");

    let run = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .current_dir(root)
            .env("PATH", "")
            .env("GAIA_STORE", store)
            .args(["build", "product.toml"])
            .output()
            .expect("run gaia")
    };
    let parse_out = |stdout: &[u8]| {
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(port), Some(path)) = (parts.next(), parts.next())
                && port.contains('.')
            {
                map.insert(port.to_string(), PathBuf::from(path));
            }
        }
        map
    };

    // 1. Cross-store byte-for-byte reproducibility under PATH=""
    let a = run(&root.join("store-a"));
    assert!(
        a.status.success(),
        "run a failed: {}",
        String::from_utf8_lossy(&a.stderr)
    );
    let b = run(&root.join("store-b"));
    assert!(
        b.status.success(),
        "run b failed: {}",
        String::from_utf8_lossy(&b.stderr)
    );
    let out_a = parse_out(&a.stdout);
    let out_b = parse_out(&b.stdout);
    for key in [
        "mcu.arch_audit_report",
        "mcu.arch_audit_summary",
        "mcu.arch_audit_verify",
        "mcu.arch_audit_policy",
    ] {
        assert_eq!(
            std::fs::read(&out_a[key]).expect("read a"),
            std::fs::read(&out_b[key]).expect("read b"),
            "{key} must be byte-identical across clean stores under PATH=\"\""
        );
    }
    let report_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.arch_audit_report"]).expect("r"))
            .expect("parse report");
    assert_eq!(report_json["format"], "gaia.mcu-arch-audit-gate");
    assert_eq!(report_json["passed"], true);
    assert_eq!(report_json["worst_overall"], "optimal");
    assert_eq!(report_json["floor_active_monitors"], 3);
    assert_eq!(report_json["floor_score_permille"], 1000);
    assert_eq!(report_json["floor_bus_mode"], "quad");
    assert_eq!(report_json["floor_flash_mhz"], 80);
    assert_eq!(report_json["floor_hot_iram_text_bytes"], 16384);
    assert_eq!(report_json["total_ext_spills"], 0);
    assert_eq!(report_json["worst_abs_heap_delta_bytes"], 0);
    assert_eq!(report_json["worst_imbalance_max_permille"], 85);
    assert_eq!(report_json["worst_xip_stall_p99_us"], 180);
    assert_eq!(report_json["worst_monitor_tag"], "none");

    let verify_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.arch_audit_verify"]).expect("v"))
            .expect("parse verify");
    assert_eq!(verify_json["format"], "gaia.mcu-arch-audit-gate-verify");
    assert_eq!(verify_json["verified"], true);

    let policy_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_a["mcu.arch_audit_policy"]).expect("p"))
            .expect("parse policy");
    assert_eq!(policy_json["format"], "gaia.fleet-policy");
    assert_eq!(policy_json["passed"], true);
    assert_eq!(policy_json["total_gates"], 1);

    // 2. Fail-closed on all policy thresholds
    let cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "bottlenecked",
            {
                let mut p = good_aa.clone();
                p["overall"] = serde_json::json!("bottlenecked");
                p["optimal_count"] = serde_json::json!(2);
                p["bottlenecked_count"] = serde_json::json!(1);
                p["worst_monitor_tag"] = serde_json::json!("mem_tier");
                p
            },
            "require_optimal",
        ),
        (
            "faulted",
            {
                let mut p = good_aa.clone();
                p["overall"] = serde_json::json!("faulted");
                p["optimal_count"] = serde_json::json!(2);
                p["faulted_count"] = serde_json::json!(1);
                p["worst_monitor_tag"] = serde_json::json!("xip");
                p
            },
            "overall verdict is `faulted`",
        ),
        (
            "active-monitors",
            {
                let mut p = good_aa.clone();
                p["active_monitor_mask"] = serde_json::json!(5);
                p["optimal_count"] = serde_json::json!(2);
                p
            },
            "required_active_monitors",
        ),
        (
            "low-score",
            {
                let mut p = good_aa.clone();
                p["arch_score_permille"] = serde_json::json!(750);
                p
            },
            "required_score_permille",
        ),
        (
            "dual-bus-regression",
            {
                let mut p = good_aa.clone();
                p["actual_bus_mode"] = serde_json::json!("dual");
                p
            },
            "required_bus_mode",
        ),
        (
            "flash-40mhz-regression",
            {
                let mut p = good_aa.clone();
                p["actual_flash_mhz"] = serde_json::json!(40);
                p
            },
            "required_flash_mhz",
        ),
        (
            "hot-iram-shortfall",
            {
                let mut p = good_aa.clone();
                p["hot_iram_text_bytes"] = serde_json::json!(4096);
                p
            },
            "required_hot_iram_text_bytes",
        ),
        (
            "ext-spills",
            {
                let mut p = good_aa.clone();
                p["total_ext_spills"] = serde_json::json!(1);
                p
            },
            "max_total_ext_spills",
        ),
        (
            "heap-drift",
            {
                let mut p = good_aa.clone();
                p["max_abs_heap_delta_bytes"] = serde_json::json!(32);
                p
            },
            "max_abs_heap_delta_bytes",
        ),
        (
            "imbalance",
            {
                let mut p = good_aa.clone();
                p["imbalance_max_permille"] = serde_json::json!(320);
                p
            },
            "max_imbalance_permille",
        ),
        (
            "xip-stall",
            {
                let mut p = good_aa.clone();
                p["xip_stall_p99_us"] = serde_json::json!(750);
                p
            },
            "max_xip_stall_p99_us",
        ),
    ];

    for (tag, payload, needle) in cases {
        std::fs::write(
            files_dir.join("arch-audit.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-{tag}")));
        assert!(!res.status.success(), "{tag} violation must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }

    // 3. Fail-closed on structural invariants and forbidden `min` keys
    let invariant_cases: Vec<(&str, serde_json::Value, &str)> = vec![
        (
            "bad-mask",
            {
                let mut p = good_aa.clone();
                p["active_monitor_mask"] = serde_json::json!(8);
                p
            },
            "exceeds 3-monitor range 0x07",
        ),
        (
            "count-sum-mismatch",
            {
                let mut p = good_aa.clone();
                p["optimal_count"] = serde_json::json!(2);
                p
            },
            "does not equal popcount",
        ),
        (
            "verdict-count-mismatch",
            {
                let mut p = good_aa.clone();
                p["overall"] = serde_json::json!("optimal");
                p["optimal_count"] = serde_json::json!(2);
                p["bottlenecked_count"] = serde_json::json!(1);
                p
            },
            "disagrees with monitor counts",
        ),
        (
            "optimal-with-tag",
            {
                let mut p = good_aa.clone();
                p["worst_monitor_tag"] = serde_json::json!("xip");
                p
            },
            "must be `none`",
        ),
        (
            "nonoptimal-with-none",
            {
                let mut p = good_aa.clone();
                p["overall"] = serde_json::json!("bottlenecked");
                p["optimal_count"] = serde_json::json!(2);
                p["bottlenecked_count"] = serde_json::json!(1);
                p["worst_monitor_tag"] = serde_json::json!("none");
                p
            },
            "must name an active offending monitor",
        ),
        (
            "tag-bit-unset",
            {
                let mut p = good_aa.clone();
                p["overall"] = serde_json::json!("bottlenecked");
                p["active_monitor_mask"] = serde_json::json!(3);
                p["optimal_count"] = serde_json::json!(1);
                p["bottlenecked_count"] = serde_json::json!(1);
                p["worst_monitor_tag"] = serde_json::json!("dualcore");
                p
            },
            "is not enabled in active_monitor_mask",
        ),
        (
            "invalid-tag",
            {
                let mut p = good_aa.clone();
                p["worst_monitor_tag"] = serde_json::json!("cache");
                p
            },
            "invalid `worst_monitor_tag`",
        ),
        (
            "bad-bus-mode",
            {
                let mut p = good_aa.clone();
                p["actual_bus_mode"] = serde_json::json!("triple");
                p
            },
            "invalid `actual_bus_mode`",
        ),
        (
            "score-over-1000",
            {
                let mut p = good_aa.clone();
                p["arch_score_permille"] = serde_json::json!(1001);
                p
            },
            "exceeds 1000 permille",
        ),
        (
            "forbidden-min",
            {
                let mut p = good_aa;
                p["min_flash_mhz"] = serde_json::json!(80);
                p
            },
            "forbidden `min`",
        ),
    ];

    for (tag, payload, needle) in invariant_cases {
        std::fs::write(
            files_dir.join("arch-audit.json"),
            serde_json::to_vec_pretty(&payload).expect("s"),
        )
        .expect("w");
        let res = run(&root.join(format!("store-inv-{tag}")));
        assert!(!res.status.success(), "{tag} invariant must fail");
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            stderr.contains(needle),
            "{tag}: expected `{needle}`, got:\n{stderr}"
        );
    }
}
