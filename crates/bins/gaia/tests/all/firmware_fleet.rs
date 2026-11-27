//! End-to-end multi-board firmware fleet tests:
//! - builds multiple `esp-flash-prebuilt` images through `gaia build` with
//!   build-time ELF target-architecture validation (pass + mismatch refusal),
//! - wires their emitted `gaia.report.firmware` manifests into
//!   `gaia.report.firmware-bundle` (fleet JSON + Markdown, order-independent,
//!   reproducible across fresh stores), and
//! - diffs baseline vs current `gaia.size.elf` reports through `gaia.size.diff`
//!   (both pass and over-budget CI regression failure paths).

use gaia_report::{BUNDLE_FORMAT, BUNDLE_VERSION, FirmwareBundle, bundle_manifests};
use gaia_size::{DIFF_FORMAT, DIFF_VERSION, EM_RISCV, EM_XTENSA, ElfDiffReport, size_diff};
use gaia_step::Ctx;
use gaia_store::Store;
use gaia_types::{Artifact, ArtifactKind};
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
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
    echo "espflash 4.7.0-stub"
    exit 0
fi
shift
chip=""
size=""
while [ $# -gt 0 ]; do
    case "$1" in
        --chip) chip="$2"; shift 2 ;;
        --flash-size) size="$2"; shift 2 ;;
        --flash-mode|--flash-freq|--xtal-freq|--min-chip-rev|--bootloader|--partition-table|--partition-table-offset) shift 2 ;;
        --merge|--skip-padding|--ignore-app-descriptor|--skip-update-check) shift ;;
        *) break ;;
    esac
done
elf="$1"
out="$2"
printf 'CHIP=%s SIZE=%s LEN=' "$chip" "$size" > "$out"
wc -c < "$elf" | tr -d ' \n' >> "$out"
printf '\n' >> "$out"
cat "$elf" >> "$out"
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
