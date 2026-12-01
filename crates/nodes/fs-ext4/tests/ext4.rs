//! A tree as an ext4 image: the same bytes from two stores, clean under
//! `e2fsck -fn`, owners and modes as the entries say.

use gaia_fs_ext4::fs_ext4;
use gaia_step::Ctx;
use gaia_store::{Store, file_digest};
use gaia_types::{FileEntry, Image, Tree};
use std::path::Path;
use std::process::Command;

/// A program's path: Debian keeps e2fsprogs in /usr/sbin, Fedora in /usr/bin.
fn tool(name: &str) -> String {
    ["/usr/sbin", "/sbin", "/usr/bin"]
        .iter()
        .map(|dir| format!("{dir}/{name}"))
        .find(|p| Path::new(p).exists())
        .unwrap_or_default()
}

fn available() -> bool {
    let ok = ["mke2fs", "debugfs", "e2fsck"]
        .iter()
        .all(|p| !tool(p).is_empty());
    if !ok {
        assert!(
            std::env::var_os("GAIA_REQUIRE_SANDBOX").is_none()
                && std::env::var_os("GAIA_REQUIRE_TOOLS").is_none(),
            "GAIA_REQUIRE_SANDBOX or GAIA_REQUIRE_TOOLS is set, and e2fsprogs is missing"
        );
        println!("SKIPPED: e2fsprogs (mke2fs, debugfs, e2fsck) is not installed");
    }
    ok
}

fn sample(dir: &Path) {
    let write = |p: &str, t: &str| {
        let p = dir.join(p);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(p, t).expect("write");
    };
    write("etc/hostname", "box\n");
    write("usr/bin/tool", "#!/bin/sh\necho tool\n");
    write("var/lib/camera/state", "0\n");
    write("usr/share/big", &"x".repeat(200_000));
    std::os::unix::fs::symlink("usr/bin", dir.join("bin")).expect("symlink");
}

fn entries(uid: u32) -> Vec<FileEntry> {
    let e = |path: &str, mode, uid, gid| FileEntry {
        path: path.into(),
        mode,
        uid,
        gid,
        xattrs: Default::default(),
    };
    vec![
        e("usr/bin/tool", 0o4755, 0, 0),
        e("var/lib/camera", 0o750, uid, uid),
        e("var/lib/camera/state", 0o600, uid, uid),
    ]
}

fn image(root: &Path, uid: u32, size: u64) -> (Image, std::path::PathBuf) {
    let src = root.join("src");
    if !src.exists() {
        sample(&src);
    }
    let store_path = root.join("store");
    let store = Store::open(&store_path).expect("store");
    let tree = Tree {
        object: store.put_tree(&src).expect("put").into(),
        entries: entries(uid),
    };
    let image = fs_ext4(
        &store_path.display().to_string(),
        &tool("mke2fs"),
        &tool("debugfs"),
        tree,
        size,
        1024 * 1024,
        "rootfs",
        true,
        0,
        "",
        0,
        None,
        None,
        None,
        &Ctx::new(),
    )
    .expect("builds");
    let path = image.object.path_in(&store).expect("in store");
    (image, path)
}

fn stat(image: &Path, path: &str) -> String {
    let full = stat_full(image, path);
    assert!(
        full.contains("mtime: 0x00000000:00000000"),
        "{path}: {full}"
    );
    assert!(
        full.contains("ctime: 0x00000000:00000000"),
        "{path}: {full}"
    );
    full.lines().take(4).collect::<Vec<_>>().join(" | ")
}

fn stat_full(image: &Path, path: &str) -> String {
    let out = Command::new(tool("debugfs"))
        .args(["-R", &format!("stat {path}")])
        .arg(image)
        .output()
        .expect("debugfs");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn the_same_tree_gives_the_same_image_and_it_is_clean() {
    if !available() {
        return;
    }
    let (a, b) = (
        tempfile::tempdir().expect("tempdir"),
        tempfile::tempdir().expect("tempdir"),
    );
    let (first, path) = image(a.path(), 1000, 0);
    let (second, other) = image(b.path(), 1000, 0);
    let digest = file_digest(&path).expect("digest");
    println!("store a: {} {} bytes", digest, first.size.0);
    println!(
        "store b: {} {} bytes",
        file_digest(&other).expect("digest"),
        second.size.0
    );
    assert_eq!(digest, file_digest(&other).expect("digest"));

    let fsck = Command::new(tool("e2fsck"))
        .arg("-fn")
        .arg(&path)
        .output()
        .expect("e2fsck");
    let report = String::from_utf8_lossy(&fsck.stdout);
    println!(
        "e2fsck -fn: exit {} | {}",
        fsck.status.code().unwrap_or(-1),
        report.trim().lines().last().unwrap_or("")
    );
    assert!(
        fsck.status.success(),
        "{report}{}",
        String::from_utf8_lossy(&fsck.stderr)
    );

    for (inside, want) in [
        (
            "/usr/bin/tool",
            ["Mode:  04755", "User:     0", "Group:     0"],
        ),
        (
            "/var/lib/camera",
            ["Mode:  0750", "User:  1000", "Group:  1000"],
        ),
        (
            "/var/lib/camera/state",
            ["Mode:  0600", "User:  1000", "Group:  1000"],
        ),
        (
            "/etc/hostname",
            ["Mode:  0644", "User:     0", "Group:     0"],
        ),
    ] {
        let shown = stat(&path, inside);
        println!("{inside}: {shown}");
        for w in want {
            assert!(shown.contains(w), "{inside}: want {w:?} in {shown}");
        }
        assert!(
            shown.contains("ctime: 0x00000000") || !shown.contains("ctime"),
            "{shown}"
        );
    }

    // An owner changed: another key, another image.
    let c = tempfile::tempdir().expect("tempdir");
    let (_, changed) = image(c.path(), 1001, 0);
    let changed = file_digest(&changed).expect("digest");
    println!("uid 1001: {changed}");
    assert_ne!(changed, digest);
}

#[test]
fn a_fixed_size_is_kept_and_too_small_fails() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (image_, _) = image(dir.path(), 1000, 64 * 1024 * 1024);
    assert_eq!(image_.size.0, 64 * 1024 * 1024);
    let small = tempfile::tempdir().expect("tempdir");
    let src = small.path().join("src");
    sample(&src);
    let store_path = small.path().join("store");
    let store = Store::open(&store_path).expect("store");
    let tree = Tree {
        object: store.put_tree(&src).expect("put").into(),
        entries: entries(0),
    };
    let error = fs_ext4(
        &store_path.display().to_string(),
        &tool("mke2fs"),
        &tool("debugfs"),
        tree,
        64 * 1024,
        0,
        "",
        false,
        0,
        "",
        0,
        None,
        None,
        None,
        &Ctx::new(),
    )
    .expect_err("too small");
    println!("64 KiB: {error}");
}

/// A filesystem made to grow on the device (a data partition): one inode per
/// `inode_ratio` bytes, the features asked for (`meta_bg`, no
/// `resize_inode`), and a journal of the size asked for. dumpe2fs reads all
/// three back, and e2fsck finds it clean.
#[test]
fn a_data_filesystem_takes_its_inode_ratio_features_and_journal_size() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    sample(&src);
    let store_path = dir.path().join("store");
    let store = Store::open(&store_path).expect("store");
    let tree = Tree {
        object: store.put_tree(&src).expect("put").into(),
        entries: entries(0),
    };
    // 64 MiB: its default journal (1/64, at least 4 MiB) is not the 8 MiB
    // asked for.
    let size = 64 * 1024 * 1024;
    let made = fs_ext4(
        &store_path.display().to_string(),
        &tool("mke2fs"),
        &tool("debugfs"),
        tree,
        size,
        0,
        "data",
        true,
        16384,
        "meta_bg,^resize_inode",
        8,
        None,
        None,
        None,
        &Ctx::new(),
    )
    .expect("builds");
    let path = made.object.path_in(&store).expect("in store");
    let out = Command::new(tool("dumpe2fs"))
        .arg("-h")
        .arg(&path)
        .env_clear()
        .output()
        .expect("dumpe2fs");
    let text = String::from_utf8_lossy(&out.stdout);
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name))
            .map(|v| v.trim().to_string())
            .unwrap_or_else(|| panic!("no {name} in\n{text}"))
    };
    assert_eq!(field("Inode count:"), (size / 16384).to_string());
    let features = field("Filesystem features:");
    assert!(
        features.split_whitespace().any(|f| f == "meta_bg"),
        "{features}"
    );
    assert!(
        !features.split_whitespace().any(|f| f == "resize_inode"),
        "{features}"
    );
    assert!(
        features.split_whitespace().any(|f| f == "has_journal"),
        "{features}"
    );
    assert_eq!(
        field("Total journal blocks:"),
        (8 * 1024 * 1024 / 4096).to_string()
    );
    let fsck = Command::new(tool("e2fsck"))
        .args(["-fn"])
        .arg(&path)
        .env_clear()
        .output()
        .expect("e2fsck");
    assert!(
        fsck.status.success(),
        "{}",
        String::from_utf8_lossy(&fsck.stdout)
    );
}

/// Settings mke2fs would take wrongly or not at all are refused before it
/// runs, each by name.
#[test]
fn a_data_filesystem_setting_out_of_bounds_is_refused() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    sample(&src);
    let store_path = dir.path().join("store");
    let store = Store::open(&store_path).expect("store");
    let tree = Tree {
        object: store.put_tree(&src).expect("put").into(),
        entries: entries(0),
    };
    let run = |journal: bool, ratio: u64, features: &str, journal_size: u64| {
        fs_ext4(
            &store_path.display().to_string(),
            &tool("mke2fs"),
            &tool("debugfs"),
            tree.clone(),
            64 * 1024 * 1024,
            0,
            "",
            journal,
            ratio,
            features,
            journal_size,
            None,
            None,
            None,
            &Ctx::new(),
        )
        .expect_err("refused")
        .to_string()
    };
    let why = run(true, 512, "", 0);
    assert!(why.contains("inode_ratio 512 is outside"), "{why}");
    let why = run(true, 0, "meta_bg,-resize_inode", 0);
    assert!(
        why.contains("feature \"-resize_inode\" is not an ext4 feature name"),
        "{why}"
    );
    let why = run(true, 0, "^has_journal", 0);
    assert!(
        why.contains("the journal is the `journal` setting"),
        "{why}"
    );
    let why = run(false, 0, "", 4);
    assert!(
        why.contains("journal_size 4 MiB for a filesystem with no journal"),
        "{why}"
    );
    // A ratio that leaves fewer inodes than the tree has entries.
    let small = 4 * 1024 * 1024;
    let why = fs_ext4(
        &store_path.display().to_string(),
        &tool("mke2fs"),
        &tool("debugfs"),
        tree.clone(),
        small,
        0,
        "",
        false,
        64 * 1024 * 1024,
        "",
        0,
        None,
        None,
        None,
        &Ctx::new(),
    )
    .expect_err("too few inodes")
    .to_string();
    assert!(why.contains("inodes; the tree needs"), "{why}");
}

/// An extended attribute the tree's entries give reaches the image's inode,
/// with the value's bytes, read back with `debugfs`.
#[test]
fn an_extended_attribute_reaches_the_image() {
    if !available() {
        return;
    }
    const CAPABILITY: &[u8] = &[1, 0, 0, 2, 0, 0, 0, 0x20, 0, 0, 0, 0, 0, 0, 0, 0];
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    sample(&src);
    let store_path = dir.path().join("store");
    let store = Store::open(&store_path).expect("store");
    let mut listed = entries(1000);
    listed[0]
        .xattrs
        .insert("security.capability".into(), CAPABILITY.to_vec());
    let tree = Tree {
        object: store.put_tree(&src).expect("put").into(),
        entries: listed,
    };
    let image = fs_ext4(
        &store_path.display().to_string(),
        &tool("mke2fs"),
        &tool("debugfs"),
        tree,
        0,
        1024 * 1024,
        "rootfs",
        false,
        0,
        "",
        0,
        None,
        None,
        None,
        &Ctx::new(),
    )
    .expect("builds");
    let path = image.object.path_in(&store).expect("in store");
    let out = dir.path().join("capability.bin");
    let read = Command::new(tool("debugfs"))
        .arg("-R")
        .arg(format!(
            "ea_get -f {} /usr/bin/tool security.capability",
            out.display()
        ))
        .arg(&path)
        .output()
        .expect("debugfs");
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    assert_eq!(std::fs::read(&out).expect("value"), CAPABILITY);
}

const MIB: u64 = 1024 * 1024;

/// A data partition's tree: `files` files of `each` bytes in two directories,
/// as a slot is (one big image, its records).
fn data_tree(dir: &Path, files: usize, each: usize) -> (std::path::PathBuf, Tree) {
    let src = dir.join("src");
    for n in 0..files {
        let file = src.join(format!("slots/{}/part-{n}", n % 2));
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        // Not all zeros, so nothing is sparse.
        std::fs::write(&file, vec![(n % 251) as u8 + 1; each]).expect("write");
    }
    std::fs::create_dir_all(src.join("board/slots")).expect("mkdir");
    std::fs::write(src.join("board/slots/state.env"), "SLOT=a\n").expect("write");
    let store_path = dir.join("store");
    let store = Store::open(&store_path).expect("store");
    let tree = Tree {
        object: store.put_tree(&src).expect("put").into(),
        entries: Vec::new(),
    };
    (store_path, tree)
}

/// The data filesystem's settings: a journal, the tree's inode count.
fn data_fs(
    store: &Path,
    tree: &Tree,
    size: u64,
    margin: u64,
    fit: Option<bool>,
    max: Option<u64>,
    ratio: u64,
) -> Result<(Image, std::path::PathBuf), String> {
    data_fs_for(store, tree, size, margin, fit, max, ratio, None)
}

/// [`data_fs`] with `inode_ratio_for`.
#[allow(clippy::too_many_arguments)]
fn data_fs_for(
    store: &Path,
    tree: &Tree,
    size: u64,
    margin: u64,
    fit: Option<bool>,
    max: Option<u64>,
    ratio: u64,
    ratio_for: Option<&str>,
) -> Result<(Image, std::path::PathBuf), String> {
    let ratio_for = ratio_for.map(str::to_string);
    fs_ext4(
        &store.display().to_string(),
        &tool("mke2fs"),
        &tool("debugfs"),
        tree.clone(),
        size,
        margin,
        "data",
        true,
        ratio,
        "",
        0,
        fit.as_ref(),
        max.as_ref(),
        ratio_for.as_ref(),
        &Ctx::new(),
    )
    .map(|image| {
        let path = image
            .object
            .path_in(&Store::open(store).expect("store"))
            .expect("in store");
        (image, path)
    })
    .map_err(|e| e.to_string())
}

fn journaled(image: &Path) -> bool {
    let out = Command::new(tool("dumpe2fs"))
        .arg("-h")
        .arg(image)
        .output()
        .expect("dumpe2fs");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.starts_with("Filesystem features:") && l.contains("has_journal"))
}

fn clean(image: &Path) {
    let fsck = Command::new(tool("e2fsck"))
        .args(["-fn"])
        .arg(image)
        .output()
        .expect("e2fsck");
    assert!(
        fsck.status.success(),
        "{}",
        String::from_utf8_lossy(&fsck.stdout)
    );
}

/// `fit`: the smallest size in whole MiB that mke2fs takes the tree at, the
/// very image a fixed size of those bytes makes; 1 MiB less does not hold
/// it. A margin is added and rounded up to 1 MiB, the same image again as
/// that fixed size. A small tree and one of tens of MiB, with the tree's
/// inode count and with an inode ratio.
#[test]
fn a_fitted_filesystem_is_the_smallest_that_holds_the_tree() {
    if !available() {
        return;
    }
    for (files, each, ratio) in [
        (3, 5_000, 0),
        (6, 3 * MIB as usize, 0),
        (6, 3 * MIB as usize, 16384),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let (store, tree) = data_tree(dir.path(), files, each);
        let (fitted, path) = data_fs(&store, &tree, 0, 0, Some(true), None, ratio).expect("fits");
        let bytes = fitted.size.0;
        println!("{files} x {each}, ratio {ratio}: fitted {bytes}");
        assert_eq!(bytes % MIB, 0, "whole MiB");
        clean(&path);
        // A fixed size is another step key: the same store makes it anew.
        let (fixed_store, fixed_tree) = (&store, &tree);
        let (_, fixed) =
            data_fs(fixed_store, fixed_tree, bytes, 0, None, None, ratio).expect("the same size");
        assert_eq!(
            file_digest(&path).expect("digest"),
            file_digest(&fixed).expect("digest"),
            "the fitted image is the fixed-size one"
        );
        assert!(journaled(&path), "the journal asked for");
        // 1 MiB less: mke2fs refuses, or leaves the journal out.
        let less = data_fs(fixed_store, fixed_tree, bytes - MIB, 0, None, None, ratio);
        if let Ok((_, less)) = less {
            assert!(!journaled(&less), "1 MiB less holds the tree: {bytes}");
        }

        // A margin: added, then rounded up to 1 MiB.
        let (with, path) =
            data_fs(&store, &tree, 0, 3 * MIB / 2, Some(true), None, ratio).expect("fits");
        assert_eq!(with.size.0, bytes + 2 * MIB);
        clean(&path);
        let (_, fixed) = data_fs(
            fixed_store,
            fixed_tree,
            bytes + 2 * MIB,
            0,
            None,
            None,
            ratio,
        )
        .expect("fits");
        assert_eq!(
            file_digest(&path).expect("digest"),
            file_digest(&fixed).expect("digest")
        );
    }
}

/// `max`: a tree that needs more fails, with both numbers; at `max` exactly it
/// is made. A size or a max that is not for a fitted filesystem is refused.
#[test]
fn a_fitted_filesystem_over_its_max_fails_saying_both() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, tree) = data_tree(dir.path(), 4, 3 * MIB as usize);
    let (fitted, _) = data_fs(&store, &tree, 0, 0, Some(true), None, 0).expect("fits");
    let need = fitted.size.0;
    let (at, _) = data_fs(&store, &tree, 0, MIB, Some(true), Some(need + MIB), 0).expect("at max");
    assert_eq!(at.size.0, need + MIB);
    let why = data_fs(&store, &tree, 0, MIB, Some(true), Some(need), 0).expect_err("over");
    assert!(
        why.contains(&format!("{need} bytes")) && why.contains(&format!("max of {need} bytes")),
        "{why}"
    );
    let why = data_fs(&store, &tree, 0, 0, Some(true), Some(need - MIB), 0).expect_err("over");
    assert!(why.contains("does not fit an ext4 of"), "{why}");
    let why = data_fs(&store, &tree, 64 * MIB, 0, Some(true), None, 0).expect_err("size");
    assert!(
        why.contains("a fitted filesystem is sized from its tree"),
        "{why}"
    );
    let why = data_fs(&store, &tree, 64 * MIB, 0, None, Some(64 * MIB), 0).expect_err("max");
    assert!(why.contains("this one is not fitted"), "{why}");
}

/// The inode count and inodes per group of an ext4 image.
fn inodes(image: &Path) -> (u64, u64) {
    let out = Command::new(tool("dumpe2fs"))
        .arg("-h")
        .arg(image)
        .output()
        .expect("dumpe2fs");
    let text = String::from_utf8_lossy(&out.stdout);
    let field = |name: &str| -> u64 {
        text.lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or_else(|| panic!("no {name} in dumpe2fs -h"))
    };
    (field("Inode count:"), field("Inodes per group:"))
}

/// `inode_ratio_for = "full-group"`: a fitted image, smaller than one group,
/// has a full group's inodes at the ratio (8192 at 16 KiB), so grown on the
/// device it keeps one inode per 16 KiB. Over the image, mke2fs's own `-i`,
/// the partial group's few inodes are what every added group copies. The
/// fitted size counts the bigger inode table, and it is still the smallest.
#[test]
fn a_full_group_ratio_keeps_its_inodes_when_the_filesystem_grows() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, tree) = data_tree(dir.path(), 6, 3 * MIB as usize);
    let grown = 1024 * MIB;
    let mut fitted = Vec::new();
    for ratio_for in [None, Some("full-group")] {
        let (image, path) =
            data_fs_for(&store, &tree, 0, 0, Some(true), None, 16384, ratio_for).expect("fits");
        clean(&path);
        let bytes = image.size.0;
        let less = data_fs_for(&store, &tree, bytes - MIB, 0, None, None, 16384, ratio_for);
        if let Ok((_, less)) = less {
            assert!(!journaled(&less), "1 MiB less holds the tree: {bytes}");
        }
        let copy = dir.path().join("grown.ext4");
        gaia_store::copy_file(&path, &copy).expect("copy");
        let resize = Command::new(tool("resize2fs"))
            .arg(&copy)
            .arg(format!("{}M", grown / MIB))
            .output()
            .expect("resize2fs");
        assert!(
            resize.status.success(),
            "{}",
            String::from_utf8_lossy(&resize.stderr)
        );
        clean(&copy);
        let (made, per_group) = inodes(&path);
        let (count, _) = inodes(&copy);
        println!(
            "{ratio_for:?}: fitted {bytes} bytes, {made} inodes ({per_group} a group); grown to {grown}: {count}"
        );
        fitted.push((bytes, per_group, count));
    }
    let want = grown / 16384;
    let (image_bytes, image_per_group, image_count) = fitted[0];
    let (group_bytes, group_per_group, group_count) = fitted[1];
    assert!(
        image_count < want / 2,
        "over the image, the grown filesystem has few: {image_count}"
    );
    assert_eq!(group_per_group, GROUP_INODES);
    assert_eq!(
        group_count, want,
        "one inode per 16 KiB of the grown filesystem"
    );
    assert!(image_per_group < GROUP_INODES);
    assert!(
        group_bytes > image_bytes,
        "the full group's inode table is counted"
    );
}

/// A full group's inodes at 16 KiB per inode: 32768 blocks of 4 KiB.
const GROUP_INODES: u64 = 32768 * 4096 / 16384;

#[test]
fn a_full_group_ratio_needs_a_ratio_and_a_known_word() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, tree) = data_tree(dir.path(), 1, 100);
    let why = data_fs_for(&store, &tree, 0, 0, Some(true), None, 0, Some("full-group"))
        .expect_err("no ratio");
    assert!(why.contains("with no inode_ratio"), "{why}");
    let why = data_fs_for(&store, &tree, 0, 0, Some(true), None, 16384, Some("group"))
        .expect_err("unknown");
    assert!(why.contains("inode_ratio_for \"group\" is not"), "{why}");
}
