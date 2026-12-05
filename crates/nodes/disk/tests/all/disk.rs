//! Disk images: the partition table is what `sfdisk --dump` reads back, each
//! partition and blob sits at its offset byte for byte, the layout refusals
//! name their rule, the same inputs give the same bytes from any store, and a
//! U-Boot environment is a partition's content.
//!
//! The `sfdisk` tests say SKIPPED without util-linux's `sfdisk`, unless
//! `GAIA_REQUIRE_TOOLS=1`, when they fail. The rest run everywhere.

use gaia_disk::{
    DiskPartition, DiskTable, PartitionInput, RawBlob, TableScheme, UbootVar, disk_image, layout,
    uboot_env_artifact, uboot_env_image,
};
use gaia_step::Ctx;
use gaia_store::Store;
use gaia_types::{PartitionRole, Size, StoreRef};
use std::path::{Path, PathBuf};
use std::process::Command;

const MIB: u64 = 1024 * 1024;
const GPT_EFI: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";
const GPT_LINUX: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";

fn sfdisk() -> Option<PathBuf> {
    ["/usr/sbin/sfdisk", "/sbin/sfdisk", "/usr/bin/sfdisk"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.exists())
}

/// The `sfdisk` binary, or `None` with a SKIPPED note.
fn require_sfdisk() -> Option<PathBuf> {
    let found = sfdisk();
    if found.is_none() {
        assert!(
            std::env::var_os("GAIA_REQUIRE_TOOLS").is_none(),
            "GAIA_REQUIRE_TOOLS is set, and sfdisk is missing"
        );
        println!("SKIPPED: sfdisk (util-linux) is not installed");
    }
    found
}

/// A pattern of `len` bytes that differs from its neighbours, so an offset
/// error shows as a byte mismatch.
fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) | 1)
        .collect()
}

/// A file's bytes in `store`, as a reference a partition or blob names.
fn put(store: &Store, dir: &Path, name: &str, bytes: &[u8]) -> StoreRef {
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("write");
    store.put_file(&path).expect("put").into()
}

fn partition(
    name: &str,
    role: &str,
    table_type: &str,
    size: Option<u64>,
    content: Option<StoreRef>,
) -> DiskPartition {
    DiskPartition {
        name: name.into(),
        role: PartitionRole::parse(role),
        table_type: table_type.into(),
        bootable: false,
        offset: None,
        size: size.map(Size),
        content,
    }
}

fn blob(name: &str, offset: u64, content: StoreRef) -> RawBlob {
    RawBlob {
        name: name.into(),
        offset: Size(offset),
        content,
    }
}

fn table(scheme: TableScheme, size: Option<u64>) -> DiskTable {
    DiskTable {
        scheme,
        first: None,
        alignment: None,
        size: size.map(Size),
    }
}

/// The image's bytes, read from the store path the result names.
fn bytes_of(store: &Store, image: &gaia_types::Image) -> Vec<u8> {
    let object = image.object.object_ref().expect("object");
    std::fs::read(store.path(&object)).expect("read image")
}

/// `sfdisk --dump` of `path`: its stdout and stderr.
fn dump(sfdisk: &Path, path: &Path) -> (String, String) {
    let out = Command::new(sfdisk)
        .arg("--dump")
        .arg(path)
        .output()
        .expect("sfdisk runs");
    assert!(
        out.status.success(),
        "sfdisk --dump failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A dump line's fields: start and size in sectors, and the text after
/// `type=` up to the next comma (the type GUID or byte).
fn fields(line: &str) -> (u64, u64, String) {
    let value = |key: &str| {
        let at = line
            .find(key)
            .unwrap_or_else(|| panic!("no {key} in {line}"));
        line[at + key.len()..]
            .trim_start()
            .split([',', ' '])
            .next()
            .unwrap_or("")
            .to_string()
    };
    (
        value("start=").parse().expect("start"),
        value("size=").parse().expect("size"),
        value("type="),
    )
}

#[test]
fn a_gpt_disk_matches_its_declared_layout_in_sfdisk() {
    let Some(sfdisk) = require_sfdisk() else {
        return;
    };
    let root = tempfile::tempdir().expect("tempdir");
    let store = Store::open(root.path().join("store")).expect("store");
    let src = root.path().join("src");
    std::fs::create_dir_all(&src).expect("src");

    let boot = pattern(3 * MIB as usize, 1);
    let rootfs = pattern(5000, 2);
    let idbloader = pattern(1000, 3);
    let uboot = pattern(300 * 1024, 4);
    let parts = vec![
        partition(
            "boot",
            "esp",
            GPT_EFI,
            None,
            Some(put(&store, &src, "boot", &boot)),
        ),
        partition(
            "rootfs",
            "rootfs",
            GPT_LINUX,
            None,
            Some(put(&store, &src, "rootfs", &rootfs)),
        ),
        partition("data", "data", GPT_LINUX, Some(2 * MIB), None),
    ];
    let blobs = vec![
        blob(
            "idbloader",
            32 * 1024,
            put(&store, &src, "idbloader", &idbloader),
        ),
        blob("u-boot", 8 * MIB, put(&store, &src, "u-boot", &uboot)),
    ];
    let image = disk_image(
        &store.root().display().to_string(),
        "test-gpt",
        &table(TableScheme::Gpt, Some(10 * MIB)),
        &parts,
        &blobs,
        &Ctx::new(),
    )
    .expect("the disk is made");

    // Partition by partition, from the description: boot at 1 MiB sized by
    // its content; rootfs at the next MiB boundary, its 5000 bytes rounded to
    // 5120; data at the next boundary, 2 MiB.
    let expected = [
        (2048u64, 6144u64, GPT_EFI, "boot"),
        (8192, 10, GPT_LINUX, "rootfs"),
        (10240, 4096, GPT_LINUX, "data"),
    ];
    let (out, err) = dump(&sfdisk, &store_path(&store, &image));
    assert!(!err.to_lowercase().contains("crc"), "sfdisk: {err}");
    assert!(out.contains("label: gpt"), "{out}");
    let rows: Vec<&str> = out.lines().filter(|l| l.contains("start=")).collect();
    assert_eq!(rows.len(), expected.len(), "{out}");
    for (row, (start, size, type_guid, name)) in rows.iter().zip(expected) {
        let (got_start, got_size, got_type) = fields(row);
        assert_eq!((got_start, got_size), (start, size), "{row}");
        assert_eq!(got_type, type_guid, "{row}");
        assert!(row.contains(&format!("name=\"{name}\"")), "{row}");
    }

    let made = bytes_of(&store, &image);
    assert_eq!(made.len() as u64, 10 * MIB);
    assert_eq!(
        &made[32 * 1024..32 * 1024 + idbloader.len()],
        &idbloader[..]
    );
    assert_eq!(
        &made[8 * MIB as usize..8 * MIB as usize + uboot.len()],
        &uboot[..]
    );
    assert_eq!(&made[MIB as usize..MIB as usize + boot.len()], &boot[..]);
    let rootfs_at = 4 * MIB as usize;
    assert_eq!(&made[rootfs_at..rootfs_at + rootfs.len()], &rootfs[..]);
    assert!(
        made[rootfs_at + rootfs.len()..rootfs_at + 5120]
            .iter()
            .all(|b| *b == 0)
    );
}

#[test]
fn an_mbr_disk_matches_its_declared_layout_in_sfdisk() {
    let Some(sfdisk) = require_sfdisk() else {
        return;
    };
    let root = tempfile::tempdir().expect("tempdir");
    let store = Store::open(root.path().join("store")).expect("store");
    let src = root.path().join("src");
    std::fs::create_dir_all(&src).expect("src");

    let kernel = pattern(40_000, 5);
    let mut boot = partition(
        "boot",
        "boot",
        "0x0c",
        None,
        Some(put(&store, &src, "boot", &kernel)),
    );
    boot.bootable = true;
    let parts = vec![
        boot,
        partition("rootfs", "rootfs", "0x83", Some(MIB), None),
        partition("data", "data", "0x83", Some(2 * MIB), None),
    ];
    let blobs = vec![blob(
        "loader",
        64 * 1024,
        put(&store, &src, "loader", &kernel[..4096]),
    )];
    let image = disk_image(
        &store.root().display().to_string(),
        "test-mbr",
        &table(TableScheme::Mbr, None),
        &parts,
        &blobs,
        &Ctx::new(),
    )
    .expect("the disk is made");

    let (out, _err) = dump(&sfdisk, &store_path(&store, &image));
    assert!(out.contains("label: dos"), "{out}");
    let rows: Vec<&str> = out.lines().filter(|l| l.contains("start=")).collect();
    assert_eq!(rows.len(), 3, "{out}");
    // boot at 1 MiB, its 40000 bytes rounded to 40448; rootfs at the next
    // MiB boundary; data after it at the boundary past rootfs's 1 MiB.
    let expected = [
        (2048u64, 79u64, "c"),
        (4096, 2048, "83"),
        (6144, 4096, "83"),
    ];
    for (row, (start, size, type_byte)) in rows.iter().zip(expected) {
        let (got_start, got_size, got_type) = fields(row);
        assert_eq!(
            (got_start, got_size, got_type.as_str()),
            (start, size, type_byte),
            "{row}"
        );
    }
    assert!(
        rows[0].contains("bootable") || rows[0].contains('*'),
        "{}",
        rows[0]
    );
    assert!(!rows[1].contains("bootable"), "{}", rows[1]);

    let made = bytes_of(&store, &image);
    assert_eq!(&made[64 * 1024..64 * 1024 + 4096], &kernel[..4096]);
    assert_eq!(
        &made[MIB as usize..MIB as usize + kernel.len()],
        &kernel[..]
    );
}

#[test]
fn an_mbr_disk_with_a_larger_medium_size_omits_trailing_zero_padding() {
    let root = tempfile::tempdir().expect("tempdir");
    let store = Store::open(root.path().join("store")).expect("store");
    let src = root.path().join("src");
    std::fs::create_dir_all(&src).expect("src");

    let boot_bytes = pattern(64 * 1024, 11);
    let slot_bytes = pattern(2 * MIB as usize, 17);
    let mut boot = partition(
        "boot",
        "boot",
        "0x0c",
        Some(MIB),
        Some(put(&store, &src, "boot", &boot_bytes)),
    );
    boot.bootable = true;
    let slot = partition(
        "slot-a",
        "rootfs",
        "0x83",
        Some(2 * MIB),
        Some(put(&store, &src, "slot", &slot_bytes)),
    );
    let parts = vec![boot, slot];

    // Medium capacity is 64 MiB, but placed partitions end at 1 + 1 + 2 = 4 MiB.
    let image = disk_image(
        &store.root().display().to_string(),
        "compact-mbr",
        &table(TableScheme::Mbr, Some(64 * MIB)),
        &parts,
        &[],
        &Ctx::new(),
    )
    .expect("compact MBR disk");

    assert_eq!(image.size, Size(4 * MIB));
    let disk_path = store_path(&store, &image);
    let file_len = std::fs::metadata(&disk_path).expect("metadata").len();
    assert_eq!(file_len, 4 * MIB);

    let made = bytes_of(&store, &image);
    assert_eq!(
        &made[MIB as usize..MIB as usize + boot_bytes.len()],
        &boot_bytes[..]
    );
    assert_eq!(
        &made[2 * MIB as usize..2 * MIB as usize + slot_bytes.len()],
        &slot_bytes[..]
    );

    // Medium capacity is still enforced: a smaller capacity that cannot fit the
    // partitions is refused.
    let err = disk_image(
        &store.root().display().to_string(),
        "compact-mbr",
        &table(TableScheme::Mbr, Some(3 * MIB)),
        &parts,
        &[],
        &Ctx::new(),
    )
    .expect_err("over medium capacity")
    .to_string();
    assert!(err.contains("need"), "{err}");

    if let Some(sfdisk) = sfdisk() {
        let (out, err) = dump(&sfdisk, &disk_path);
        assert!(err.trim().is_empty(), "sfdisk stderr: {err}");
        assert!(out.contains("label: dos"), "{out}");
        let rows: Vec<&str> = out.lines().filter(|l| l.contains("start=")).collect();
        assert_eq!(rows.len(), 2, "{out}");
        assert_eq!(fields(rows[0]), (2048, 2048, "c".to_string()));
        assert_eq!(fields(rows[1]), (4096, 4096, "83".to_string()));
    }
}

/// The store path of an image, for tools that read a file.
fn store_path(store: &Store, image: &gaia_types::Image) -> PathBuf {
    store.path(&image.object.object_ref().expect("object"))
}

#[test]
fn a_description_that_cannot_be_placed_is_refused_with_its_rule() {
    let root = tempfile::tempdir().expect("tempdir");
    let store = Store::open(root.path().join("store")).expect("store");
    let src = root.path().join("src");
    std::fs::create_dir_all(&src).expect("src");
    let content = put(&store, &src, "content", &pattern(4096, 6));
    let store_dir = store.root().display().to_string();
    let run = |scheme: TableScheme, parts: &[DiskPartition], blobs: &[RawBlob]| {
        disk_image(
            &store_dir,
            "refused",
            &table(scheme, None),
            parts,
            blobs,
            &Ctx::new(),
        )
        .expect_err("refused")
        .to_string()
    };

    let mut overlap = partition("a", "data", GPT_LINUX, None, Some(content.clone()));
    overlap.offset = Some(Size(MIB / 2));
    assert!(run(TableScheme::Gpt, &[overlap], &[]).contains("inside the space before it"));

    let bad = partition("a", "data", "0x83", None, Some(content.clone()));
    assert!(run(TableScheme::Gpt, std::slice::from_ref(&bad), &[]).contains("table_type"));

    let five: Vec<DiskPartition> = (0..5)
        .map(|i| {
            partition(
                &format!("p{i}"),
                "data",
                "0x83",
                None,
                Some(content.clone()),
            )
        })
        .collect();
    assert!(run(TableScheme::Mbr, &five, &[]).contains("do not fit"));

    let blob_over = blob("loader", MIB, content.clone());
    let part = partition("a", "data", GPT_LINUX, Some(2 * MIB), None);
    assert!(run(TableScheme::Gpt, &[part], &[blob_over]).contains("overlaps partition 'a'"));

    let tree = StoreRef {
        kind: gaia_types::ObjectKind::Tree,
        digest: content.digest.clone(),
    };
    let as_tree = partition("a", "data", GPT_LINUX, Some(MIB), Some(tree));
    assert!(run(TableScheme::Gpt, &[as_tree], &[]).contains("is a tree"));
}

#[test]
fn the_same_inputs_give_the_same_bytes_from_any_store() {
    let make = |mtime: u64| {
        let root = tempfile::tempdir().expect("tempdir");
        let store = Store::open(root.path().join("store")).expect("store");
        let src = root.path().join("src");
        std::fs::create_dir_all(&src).expect("src");
        let file = src.join("boot");
        std::fs::write(&file, pattern(70_000, 7)).expect("write");
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime);
        std::fs::File::open(&file)
            .expect("open")
            .set_times(std::fs::FileTimes::new().set_modified(time))
            .expect("time");
        let content: StoreRef = store.put_file(&file).expect("put").into();
        let parts = vec![partition("boot", "boot", GPT_EFI, None, Some(content))];
        let image = disk_image(
            &store.root().display().to_string(),
            "repro",
            &table(TableScheme::Gpt, None),
            &parts,
            &[],
            &Ctx::new(),
        )
        .expect("made");
        (image.object.digest.clone(), image.size)
    };
    assert_eq!(make(1_000_000), make(2_000_000_000));
}

#[test]
fn a_uboot_environment_is_a_partitions_content() {
    let root = tempfile::tempdir().expect("tempdir");
    let store = Store::open(root.path().join("store")).expect("store");
    let store_dir = store.root().display().to_string();
    let vars = [
        UbootVar {
            name: "boot_slot".into(),
            value: "a".into(),
        },
        UbootVar {
            name: "bootcount".into(),
            value: "0".into(),
        },
    ];
    let artifact =
        uboot_env_artifact(&store_dir, "env", &vars, 0x2000, true, 2, &Ctx::new()).expect("env");
    assert_eq!(artifact.kind.as_str(), "uboot-env");
    let env_path = store.path(&artifact.object.object_ref().expect("object"));
    let once = uboot_env_image(&vars, 0x2000, true).expect("image");
    let bytes = std::fs::read(&env_path).expect("read");
    assert_eq!(bytes.len(), 0x4000);
    assert_eq!(&bytes[..0x2000], &once[..]);
    assert_eq!(&bytes[0x2000..], &once[..]);

    let parts = vec![DiskPartition {
        offset: Some(Size(MIB)),
        ..partition("env", "raw", "0x0c", None, Some(artifact.object.clone()))
    }];
    let image = disk_image(
        &store_dir,
        "env-disk",
        &table(TableScheme::Mbr, None),
        &parts,
        &[],
        &Ctx::new(),
    )
    .expect("disk");
    let made = bytes_of(&store, &image);
    assert_eq!(&made[MIB as usize..MIB as usize + 0x4000], &bytes[..]);

    // The layout alone, for the refusal that a size of zero is.
    let input = PartitionInput {
        name: "x".into(),
        role: PartitionRole::parse("raw"),
        table_type: "0x0c".into(),
        bootable: false,
        offset: None,
        size: None,
        content_len: None,
    };
    assert!(layout(TableScheme::Mbr, None, None, None, &[input], &[]).is_err());
}

/// A tree in `store` holding `files`, as a bootloader artifact.
fn bootloader(store: &Store, dir: &Path, files: &[(&str, &[u8])]) -> gaia_types::Artifact {
    let tree = dir.join("bootloader");
    std::fs::create_dir_all(&tree).expect("mkdir");
    for (name, bytes) in files {
        std::fs::write(tree.join(name), bytes).expect("write");
    }
    gaia_types::Artifact {
        kind: gaia_types::ArtifactKind::parse("bootloader"),
        object: store.put_tree(&tree).expect("put").into(),
    }
}

#[test]
fn a_blob_is_one_file_of_a_tree_at_its_offset() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store_dir = dir.path().join("store");
    let store = Store::open(&store_dir).expect("store");
    let loader = pattern(3000, 5);
    let from = bootloader(
        &store,
        dir.path(),
        &[("u-boot.bin", &loader), ("bl31.elf", &pattern(100, 9))],
    );
    let root = store_dir.display().to_string();
    let blob = gaia_disk::disk_blob(&root, &from, "u-boot.bin", "u-boot", 32 * 1024, &Ctx::new())
        .expect("a blob");
    assert_eq!(
        (blob.name.as_str(), blob.offset),
        ("u-boot", Size(32 * 1024))
    );
    let stored = store.path(&blob.content.object_ref().expect("stored"));
    assert_eq!(std::fs::read(stored).expect("read"), loader);

    // In a disk, its bytes are at the offset.
    let root_fs = put(&store, dir.path(), "root.img", &pattern(8192, 3));
    let image = disk_image(
        &root,
        "blob-disk",
        &table(TableScheme::Gpt, None),
        &[partition(
            "rootfs",
            "rootfs",
            GPT_LINUX,
            None,
            Some(root_fs),
        )],
        &[blob],
        &Ctx::new(),
    )
    .expect("a disk");
    let bytes = bytes_of(&store, &image);
    let at = 32 * 1024;
    println!(
        "blob bytes at {at}: {:02x?} ... (len {})",
        &bytes[at..at + 8],
        loader.len()
    );
    assert_eq!(&bytes[at..at + loader.len()], &loader[..]);

    // The key is the file's bytes: another file in the tree changes nothing.
    let more = bootloader(
        &store,
        &dir.path().join("second"),
        &[("u-boot.bin", &loader), ("bl31.elf", &pattern(100, 77))],
    );
    let same = gaia_disk::disk_blob(&root, &more, "u-boot.bin", "u-boot", 32 * 1024, &Ctx::new())
        .expect("the same blob");
    assert_eq!(same.content, blob_content(&root, &from));
}

/// The blob's content for `u-boot.bin` of `from`.
fn blob_content(root: &str, from: &gaia_types::Artifact) -> StoreRef {
    gaia_disk::disk_blob(root, from, "u-boot.bin", "u-boot", 0, &Ctx::new())
        .expect("a blob")
        .content
}

#[test]
fn a_blob_whose_file_is_missing_names_what_the_tree_has() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store_dir = dir.path().join("store");
    let store = Store::open(&store_dir).expect("store");
    let from = bootloader(
        &store,
        dir.path(),
        &[("u-boot.bin", b"x"), ("bl31.elf", b"y")],
    );
    let root = store_dir.display().to_string();
    let error = gaia_disk::disk_blob(
        &root,
        &from,
        "u-boot-rockchip.bin",
        "u-boot",
        0,
        &Ctx::new(),
    )
    .expect_err("missing");
    let text = error.to_string();
    println!("{text}");
    assert!(
        text.contains("no file 'u-boot-rockchip.bin'; it has bl31.elf, u-boot.bin"),
        "{text}"
    );
    let error =
        gaia_disk::disk_blob(&root, &from, "../x", "u-boot", 0, &Ctx::new()).expect_err("outside");
    assert!(error.to_string().contains("not a path inside the tree"));
}

#[test]
fn a_disk_where_u_boot_would_save_its_environment_over_the_table_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store_dir = dir.path().join("store");
    let store = Store::open(&store_dir).expect("store");
    let root = store_dir.display().to_string();
    let mmc = "CONFIG_ENV_IS_IN_MMC=y\nCONFIG_ENV_SIZE=0x10000\nCONFIG_ENV_REDUNDANT=y\nCONFIG_PARTITION_TYPE_GUID=y\nCONFIG_ENV_OFFSET=0x3f8000\nCONFIG_ENV_OFFSET_REDUND=0x0\n";
    let old = bootloader(
        &store,
        &dir.path().join("old"),
        &[("u-boot.bin", b"x"), ("u-boot.config", mmc.as_bytes())],
    );
    let fixed_text = format!("{mmc}CONFIG_ENV_MMC_USE_DT=y\n");
    let fixed = bootloader(
        &store,
        &dir.path().join("fixed"),
        &[
            ("u-boot.bin", b"x"),
            ("u-boot.config", fixed_text.as_bytes()),
        ],
    );
    let none = bootloader(&store, &dir.path().join("none"), &[("u-boot.bin", b"x")]);
    assert_eq!(
        gaia_disk::bootloader_config(&root, &none).expect("read"),
        None
    );

    let mut env = partition(
        "uboot-env",
        "raw",
        "3DE21764-95BD-54BD-A5C3-4ABE786F38A8",
        Some(128 * 1024),
        None,
    );
    env.offset = Some(Size(MIB));
    let parts = [env];
    let run = |from: &gaia_types::Artifact| {
        let config = gaia_disk::bootloader_config(&root, from).expect("read");
        gaia_disk::disk_image_checked(
            &root,
            "env",
            &table(TableScheme::Gpt, None),
            &parts,
            &[],
            config.as_deref(),
            &Ctx::new(),
        )
    };
    let refused = run(&old).expect_err("refused").to_string();
    assert!(
        refused.contains("CONFIG_ENV_OFFSET_REDUND 0x0") && refused.contains("partition table"),
        "{refused}"
    );
    run(&fixed).expect("the fallback is off, and both copies fit the partition");
}

/// A real U-Boot build's environment through the disk step: with
/// `GAIA_UBOOT_BUILD` naming a built bootloader output (its `u-boot.config`
/// and `u-boot-rockchip.bin`, as `gaia.os.buildroot` gives them for an
/// RK35xx board), the ZERO 3E example board's layout (the loader at 32K
/// outside the table, the 128K `uboot-env` partition at 16M, then the
/// partitions) is accepted, and the same config with the raw-offset fallback
/// turned back on (`CONFIG_ENV_MMC_USE_DT` taken out) is refused. Without the
/// variable this test does nothing.
#[test]
fn a_real_rk35xx_u_boot_keeps_its_environment_in_its_partition() {
    let Some(built) = std::env::var_os("GAIA_UBOOT_BUILD").map(PathBuf::from) else {
        return;
    };
    let config = std::fs::read_to_string(built.join("u-boot.config")).expect("u-boot.config");
    let loader = std::fs::read(built.join("u-boot-rockchip.bin")).expect("u-boot-rockchip.bin");
    assert!(
        config.contains("\nCONFIG_ENV_IS_IN_MMC=y\n"),
        "the env is on MMC, so it is checked"
    );
    assert!(
        config.contains("\nCONFIG_ENV_MMC_USE_DT=y\n"),
        "the board's fragment is in"
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let store_dir = dir.path().join("store");
    let store = Store::open(&store_dir).expect("store");
    let root = store_dir.display().to_string();
    let mut env = partition(
        "uboot-env",
        "raw",
        "3DE21764-95BD-54BD-A5C3-4ABE786F38A8",
        Some(128 * 1024),
        None,
    );
    env.offset = Some(Size(16 * MIB));
    let parts = [
        env,
        partition("boot", "boot", GPT_EFI, Some(4 * MIB), None),
        partition("data", "data", GPT_LINUX, Some(4 * MIB), None),
    ];
    let blobs = [blob(
        "u-boot",
        32 * 1024,
        put(&store, dir.path(), "u-boot-rockchip.bin", &loader),
    )];
    let run = |config: &str| {
        gaia_disk::disk_image_checked(
            &root,
            "zero-3e",
            &table(TableScheme::Gpt, None),
            &parts,
            &blobs,
            Some(config),
            &Ctx::new(),
        )
    };
    let image = run(&config).expect("the built U-Boot saves only inside uboot-env");
    let bytes = bytes_of(&store, &image);
    assert_eq!(&bytes[32 * 1024..32 * 1024 + loader.len()], &loader[..]);
    let fallback = config.replace("\nCONFIG_ENV_MMC_USE_DT=y\n", "\n");
    let refused = run(&fallback)
        .expect_err("the raw fallback lands on the disk")
        .to_string();
    assert!(refused.contains("CONFIG_ENV_OFFSET"), "{refused}");
    println!("refused with the fallback on: {refused}");
}
