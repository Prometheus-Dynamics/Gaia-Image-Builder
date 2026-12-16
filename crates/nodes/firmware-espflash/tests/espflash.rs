//! Integration tests for `gaia.firmware.espflash`:
//! - fake `espflash` stub: step keying (tool version, inputs, options),
//!   cache hits, optional bootloader/partition-table files, size budget
//!   enforcement, and byte-reproducibility across two fresh stores;
//! - real `espflash` (when installed on PATH): synthetic minimal RISC-V ELF32
//!   packed into a merged flashable `.bin` across two fresh stores with
//!   identical digests.

use gaia_firmware_espflash::firmware_espflash;
use gaia_step::{Ctx, logs_dir, step_records};
use gaia_store::Store;
use gaia_types::{ArtifactKind, Tree};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Writes a deterministic executable fake `espflash` script that prints
/// `version` for `--version` and writes the arguments + ELF bytes (plus any
/// bootloader/partition-table bytes) to the output path for `save-image`.
fn write_stub(dir: &Path, name: &str, version: &str, extra_bytes: usize) -> PathBuf {
    let script = dir.join(name);
    let body = format!(
        r#"#!/bin/sh
set -eu
if [ "${{1:-}}" = "--version" ]; then
    printf '%s\n' "{version}"
    exit 0
fi
if [ "${{1:-}}" != "save-image" ]; then
    echo "unexpected subcommand: ${{1:-}}" >&2
    exit 2
fi
shift
out=""
elf=""
boot=""
part=""
meta=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --skip-update-check|--merge|--skip-padding|--ignore-app-descriptor)
            meta="$meta $1"
            shift
            ;;
        --chip|--flash-size|--flash-mode|--flash-freq|--xtal-freq|--min-chip-rev|--partition-table-offset)
            meta="$meta $1=$2"
            shift 2
            ;;
        --bootloader)
            boot="$2"
            shift 2
            ;;
        --partition-table)
            part="$2"
            shift 2
            ;;
        *)
            if [ -z "$elf" ]; then
                elf="$1"
            else
                out="$1"
            fi
            shift
            ;;
    esac
done
{{
    printf 'STUB:%s\n' "$meta"
    cat "$elf"
    if [ -n "$boot" ]; then
        printf '\nBOOT:'
        cat "$boot"
    fi
    if [ -n "$part" ]; then
        printf '\nPART:'
        cat "$part"
    fi
    if [ "{extra_bytes}" -gt 0 ]; then
        dd if=/dev/zero bs=1 count={extra_bytes} 2>/dev/null
    fi
}} > "$out"
"#
    );
    std::fs::write(&script, body).expect("write stub");
    let mut perms = std::fs::metadata(&script).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod");
    script
}

fn put_tree(store: &Store, files: &[(&str, &[u8])]) -> Tree {
    let dir = tempfile::tempdir().expect("tree dir");
    for (rel, bytes) in files {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, bytes).expect("write");
    }
    let obj = store.put_tree(dir.path()).expect("put_tree");
    Tree {
        object: obj.into(),
        entries: Vec::new(),
    }
}

#[test]
fn stub_caches_keys_on_tool_version_and_is_reproducible_across_stores() {
    let work = tempfile::tempdir().expect("tempdir");
    let stub_v1 = write_stub(work.path(), "espflash-v1", "espflash 4.7.0", 0);
    let stub_v2 = write_stub(work.path(), "espflash-v2", "espflash 4.8.0", 0);

    let store_a_path = work.path().join("a/store");
    let store_b_path = work.path().join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");

    let files: &[(&str, &[u8])] = &[
        ("bin/app", b"ELF-PAYLOAD"),
        ("boot.bin", b"BOOT-BLOB"),
        ("partitions.csv", b"nvs,data,nvs,0x9000,0x6000\n"),
    ];
    let tree_a = put_tree(&store_a, files);
    let tree_b = put_tree(&store_b, files);

    let run = |store_dir: &Path, stub: &Path, tree: Tree| {
        firmware_espflash(
            &store_dir.display().to_string(),
            &stub.display().to_string(),
            tree,
            "",
            "esp32c5",
            "4mb",
            "dio",
            "40mhz",
            "48mhz",
            "0.0",
            true,
            false,
            "boot.bin",
            None,
            "partitions.csv",
            None,
            "0x8000",
            4 * 1024 * 1024,
            &Ctx::new(),
        )
        .expect("espflash succeeds")
    };

    let art_a1 = run(&store_a_path, &stub_v1, tree_a.clone());
    assert_eq!(art_a1.kind, ArtifactKind::Other("bin".into()));

    // Second run with same inputs hits the store cache.
    let art_a2 = run(&store_a_path, &stub_v1, tree_a.clone());
    assert_eq!(art_a1.object, art_a2.object);

    // Independent fresh store produces byte-identical output digest.
    let art_b = run(&store_b_path, &stub_v1, tree_b);
    assert_eq!(art_a1.object, art_b.object);

    let out_bytes =
        std::fs::read(art_a1.object.path_in(&store_a).expect("in store")).expect("read");
    let text = String::from_utf8_lossy(&out_bytes);
    assert!(text.contains("--skip-update-check"), "{text}");
    assert!(text.contains("--chip=esp32c5"), "{text}");
    assert!(text.contains("--merge"), "{text}");
    assert!(text.contains("--skip-padding"), "{text}");
    assert!(text.contains("ELF-PAYLOAD"), "{text}");
    assert!(text.contains("BOOT:BOOT-BLOB"), "{text}");
    assert!(text.contains("PART:nvs,data,nvs,0x9000,0x6000"), "{text}");

    // New espflash version produces a new step key and remakes.
    let _art_v2 = run(&store_a_path, &stub_v2, tree_a);
    let records = step_records(&logs_dir(&store_a));
    let made: Vec<bool> = records.iter().map(|r| r.made).collect();
    assert_eq!(made, [true, false, true]);
    assert_ne!(records[0].key, records[2].key);
}

#[test]
fn stub_refuses_image_over_max_bytes() {
    let work = tempfile::tempdir().expect("tempdir");
    let stub = write_stub(work.path(), "espflash-big", "espflash 4.7.0", 2048);
    let store_path = work.path().join("store");
    let store = Store::open(&store_path).expect("store");
    let tree = put_tree(&store, &[("bin/app", b"ELF")]);

    let err = firmware_espflash(
        &store_path.display().to_string(),
        &stub.display().to_string(),
        tree,
        "bin/app",
        "esp32c5",
        "4mb",
        "",
        "",
        "",
        "",
        true,
        false,
        "",
        None,
        "",
        None,
        "",
        1024,
        &Ctx::new(),
    )
    .expect_err("over max_bytes");
    assert!(
        err.to_string().contains("over max_bytes"),
        "unexpected error: {err}"
    );
}

/// Minimal 32-bit little-endian RISC-V ELF (`EM_RISCV = 243`) with one
/// `PT_LOAD` segment holding 4 NOPs at a valid RAM address (`0x40800000`).
fn minimal_riscv32_elf() -> Vec<u8> {
    let ehdr_size: u16 = 52;
    let phdr_size: u16 = 32;
    let code_off: u32 = u32::from(ehdr_size) + u32::from(phdr_size);
    let vaddr: u32 = 0x4080_0000;
    let code: [u8; 16] = [
        0x13, 0x00, 0x00, 0x00, 0x13, 0x00, 0x00, 0x00, 0x13, 0x00, 0x00, 0x00, 0x13, 0x00, 0x00,
        0x00,
    ];
    let mut elf = Vec::with_capacity(code_off as usize + code.len());
    // e_ident: ELF32 little-endian, version 1
    elf.extend_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    elf.extend_from_slice(&2u16.to_le_bytes()); // e_type = ET_EXEC
    elf.extend_from_slice(&243u16.to_le_bytes()); // e_machine = EM_RISCV
    elf.extend_from_slice(&1u32.to_le_bytes()); // e_version
    elf.extend_from_slice(&vaddr.to_le_bytes()); // e_entry
    elf.extend_from_slice(&u32::from(ehdr_size).to_le_bytes()); // e_phoff
    elf.extend_from_slice(&0u32.to_le_bytes()); // e_shoff
    elf.extend_from_slice(&0u32.to_le_bytes()); // e_flags
    elf.extend_from_slice(&ehdr_size.to_le_bytes()); // e_ehsize
    elf.extend_from_slice(&phdr_size.to_le_bytes()); // e_phentsize
    elf.extend_from_slice(&1u16.to_le_bytes()); // e_phnum
    elf.extend_from_slice(&0u16.to_le_bytes()); // e_shentsize
    elf.extend_from_slice(&0u16.to_le_bytes()); // e_shnum
    elf.extend_from_slice(&0u16.to_le_bytes()); // e_shstrndx
    // Program header: PT_LOAD (1), RX (5)
    elf.extend_from_slice(&1u32.to_le_bytes()); // p_type
    elf.extend_from_slice(&code_off.to_le_bytes()); // p_offset
    elf.extend_from_slice(&vaddr.to_le_bytes()); // p_vaddr
    elf.extend_from_slice(&vaddr.to_le_bytes()); // p_paddr
    elf.extend_from_slice(&(code.len() as u32).to_le_bytes()); // p_filesz
    elf.extend_from_slice(&(code.len() as u32).to_le_bytes()); // p_memsz
    elf.extend_from_slice(&5u32.to_le_bytes()); // p_flags = PF_R | PF_X
    elf.extend_from_slice(&4u32.to_le_bytes()); // p_align
    elf.extend_from_slice(&code);
    elf
}

#[test]
fn real_espflash_is_byte_reproducible_across_fresh_stores() {
    let found = Command::new("sh")
        .args(["-c", "command -v espflash"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|p| !p.is_empty());
    let Some(espflash_bin) = found else {
        eprintln!("SKIPPED: espflash not installed on PATH");
        return;
    };
    let elf = minimal_riscv32_elf();
    let work = tempfile::tempdir().expect("tempdir");
    let store_a_path = work.path().join("a/store");
    let store_b_path = work.path().join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let tree_a = put_tree(&store_a, &[("bin/demo", &elf)]);
    let tree_b = put_tree(&store_b, &[("bin/demo", &elf)]);

    let pack = |store_dir: &Path, tree: Tree| {
        firmware_espflash(
            &store_dir.display().to_string(),
            &espflash_bin,
            tree,
            "",
            "esp32c5",
            "4mb",
            "dio",
            "40mhz",
            "48mhz",
            "",
            true,
            true,
            "",
            None,
            "",
            None,
            "",
            4 * 1024 * 1024,
            &Ctx::new(),
        )
        .expect("real espflash packs merged image")
    };

    let art_a = pack(&store_a_path, tree_a.clone());
    let art_a_cached = pack(&store_a_path, tree_a);
    let art_b = pack(&store_b_path, tree_b);

    assert_eq!(art_a.kind, ArtifactKind::Other("bin".into()));
    assert_eq!(art_a.object, art_a_cached.object);
    assert_eq!(
        art_a.object, art_b.object,
        "two fresh stores must produce identical merged .bin digests"
    );
    let bytes = std::fs::read(art_a.object.path_in(&store_a).expect("in store")).expect("read");
    assert!(bytes.len() > 1024, "expected merged bootloader+table+app");
}

/// A bootloader given as an artifact (a file of a source) reaches espflash
/// as `--bootloader`, and its content is in the key: another bootloader is
/// another image. Given with `bootloader` (a path in the tree) as well, it
/// is refused.
#[test]
fn a_bootloader_artifact_reaches_espflash_and_keys_on_its_content() {
    use gaia_types::Artifact;
    let work = tempfile::tempdir().expect("tempdir");
    let stub = write_stub(work.path(), "espflash", "espflash 4.7.0", 0);
    let store_path = work.path().join("store");
    let store = Store::open(&store_path).expect("store");
    let tree = put_tree(&store, &[("bin/app", b"ELF"), ("boot.bin", b"TREE-BOOT")]);
    let bootloader = |bytes: &[u8]| {
        let file = work.path().join("bootloader.bin");
        std::fs::write(&file, bytes).expect("write");
        Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&file).expect("put").into(),
        }
    };
    let pack = |tree_boot: &str, bin: Option<&Artifact>| {
        firmware_espflash(
            &store_path.display().to_string(),
            &stub.display().to_string(),
            tree.clone(),
            "bin/app",
            "esp32c5",
            "4mb",
            "",
            "",
            "",
            "",
            true,
            false,
            tree_boot,
            bin,
            "",
            None,
            "",
            0,
            &Ctx::new(),
        )
    };
    let read = |art: &gaia_types::Artifact| {
        std::fs::read(art.object.path_in(&store).expect("in store")).expect("read")
    };
    let one = bootloader(b"SOURCE-BOOT-1");
    let first = pack("", Some(&one)).expect("packs");
    let text = String::from_utf8_lossy(&read(&first)).into_owned();
    assert!(text.contains("BOOT:SOURCE-BOOT-1"), "{text}");
    let two = bootloader(b"SOURCE-BOOT-2");
    let second = pack("", Some(&two)).expect("packs");
    assert_ne!(
        first.object, second.object,
        "another bootloader, another image"
    );
    assert!(String::from_utf8_lossy(&read(&second)).contains("BOOT:SOURCE-BOOT-2"));

    let err = pack("boot.bin", Some(&one)).expect_err("both refused");
    assert!(
        err.to_string()
            .contains("both `bootloader` (a path in the tree) and `bootloader_bin` (an artifact)"),
        "{err}"
    );
}
