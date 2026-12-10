//! The signed archive: what the packer writes is what the check takes, an
//! independent reading of the format agrees, and every one-byte edit of the
//! file, a wrong key, a wrong name or version, and a domain of the slot
//! formats are refused.

use gaia_package::Control;
use gaia_package::signed::{FILE_SUMS, PAYLOAD, SUMS, check_archive, signed_archive};
use gaia_sign::record::{PublicKey, SeedKey};
use gaia_step::Ctx;
use gaia_store::Store;
use gaia_types::{FileEntry, Icon, Member, Tree};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const DOMAIN: &str = "test-addon";
const SIG: &str = "addon.sig";

/// The variable the packer reads the key's path from in these tests.
const VAR: &str = "GAIA_TEST_ADDON_KEY";

/// A key file of a fixed seed in `dir`, mode 0600.
fn key_file(dir: &Path, byte: u8) -> PathBuf {
    let path = dir.join(format!("{byte}.seed"));
    let hex: String = std::iter::repeat_n(format!("{byte:02x}"), 32).collect();
    std::fs::write(&path, format!("{hex}\n")).expect("seed");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    path
}

/// The key a test signs with, read from the file [`VAR`] names. The packer
/// reads its key from the environment, which a test may not set in its own
/// process: the test runs again as a child with the variable set, and the
/// parent (which gets `None`) checks the child passed.
fn keyed(test: &str, byte: u8) -> Option<SeedKey> {
    if std::env::var("GAIA_ADDON_CHILD").as_deref() == Ok(test) {
        return Some(SeedKey::from_env(VAR).expect("key"));
    }
    let dir = tempfile::tempdir().expect("tmp");
    let status = std::process::Command::new(std::env::current_exe().expect("exe"))
        .args([&format!("signed::{test}"), "--exact", "--nocapture"])
        .env("GAIA_ADDON_CHILD", test)
        .env(VAR, key_file(dir.path(), byte))
        .status()
        .expect("child");
    assert!(status.success(), "the child run of {test} failed");
    None
}

fn control() -> Control {
    Control {
        package: "hello-addon".into(),
        version: "1.0.0".into(),
        architecture: "aarch64".into(),
        maintainer: "Gaia Test <gaia-test@example.invalid>".into(),
        description: "An add-on".into(),
        depends: vec!["board-api (>= 1.2)".into()],
        members: vec![
            Member {
                name: "addon.toml".into(),
                bytes: b"name = \"hello-addon\"\nversion = \"1.0.0\"\n".to_vec(),
                icon: None,
            },
            Member {
                name: "page.toml".into(),
                bytes: b"title = \"Hello\"\n".to_vec(),
                icon: None,
            },
            Member {
                name: "icon.svg".into(),
                bytes: SVG.as_bytes().to_vec(),
                icon: Some(Icon::default()),
            },
            Member {
                name: "icon-dark.png".into(),
                bytes: png(64, 64),
                icon: Some(Icon::default()),
            },
        ],
    }
}

const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><defs><linearGradient id="g"/></defs><circle cx="8" cy="8" r="6" fill="url(#g)"/></svg>"##;

/// A PNG's signature and IHDR chunk: what the icon rule reads.
fn png(w: u32, h: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&[8, 6, 0, 0, 0]);
    // The IHDR's CRC (not checked), then IEND: the end of the file.
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(b"\0\0\0\0IEND\xaeB`\x82");
    b
}

/// A small payload: an executable, a config file in a directory.
fn tree(base: &Path) -> (Store, Tree, String) {
    let src = base.join("src");
    std::fs::create_dir_all(src.join("config")).expect("mkdir");
    std::fs::write(src.join("run"), "#!/bin/sh\necho hello\n").expect("run");
    std::fs::write(src.join("config/hello.conf"), "an add-on\n").expect("conf");
    let store_path = base.join("store");
    let store = Store::open(&store_path).expect("store");
    let tree = Tree {
        object: store.put_tree(&src).expect("put").into(),
        entries: vec![FileEntry {
            path: "run".into(),
            mode: 0o755,
            uid: 0,
            gid: 0,
            xattrs: Default::default(),
        }],
    };
    (store, tree, store_path.display().to_string())
}

/// Packs the sample with the key in `var`; the file.
fn pack(base: &Path, key: &SeedKey, control: &Control) -> PathBuf {
    let (store, tree, root) = tree(base);
    let made = signed_archive(
        &root,
        tree,
        control.clone(),
        DOMAIN,
        SIG,
        "addon",
        VAR,
        &key.id(),
        &Ctx::new(),
    )
    .expect("packs");
    made.object.path_in(&store).expect("in store")
}

fn check(path: &Path, key: &PublicKey) -> Result<(), String> {
    check_archive(path, DOMAIN, SIG, key, "hello-addon", "1.0.0")
}

#[test]
fn a_packed_archive_checks_and_holds_the_members_in_order() {
    let Some(key) = keyed("a_packed_archive_checks_and_holds_the_members_in_order", 7) else {
        return;
    };
    let dir = tempfile::tempdir().expect("tmp");
    let path = pack(dir.path(), &key, &control());
    check(&path, &key.public()).expect("checks");

    let mut archive = tar::Archive::new(std::fs::File::open(&path).expect("open"));
    let mut names = Vec::new();
    for entry in archive.entries().expect("entries") {
        let entry = entry.expect("entry");
        let h = entry.header();
        assert_eq!(h.mode().expect("mode"), 0o644);
        assert_eq!((h.uid().expect("uid"), h.mtime().expect("mtime")), (0, 0));
        assert!(h.as_ustar().is_some(), "a ustar header");
        names.push(entry.path().expect("path").display().to_string());
    }
    assert_eq!(
        names,
        [
            "addon.toml",
            "page.toml",
            "icon.svg",
            "icon-dark.png",
            PAYLOAD,
            SUMS,
            SIG
        ]
    );

    // The payload's first entry is the file hashes, and it lists each file.
    let mut archive = tar::Archive::new(std::fs::File::open(&path).expect("open"));
    let payload = archive
        .entries()
        .expect("entries")
        .map(|e| e.expect("entry"))
        .find(|e| e.path().expect("path").as_os_str() == PAYLOAD)
        .expect("payload");
    let mut inner = tar::Archive::new(zstd::Decoder::new(payload).expect("zstd"));
    let mut entries = inner.entries().expect("inner");
    let mut first = entries.next().expect("first").expect("entry");
    assert_eq!(first.path().expect("path").as_os_str(), FILE_SUMS);
    let mut sums = String::new();
    first.read_to_string(&mut sums).expect("read");
    let listed: Vec<&str> = sums
        .lines()
        .map(|l| l.split_once("  ").expect("line").1)
        .collect();
    assert_eq!(listed, ["config/hello.conf", "run"]);
}

/// An icon that breaks its rule stops the pack, in the rule's words, and
/// before anything is signed.
#[test]
fn an_icon_that_breaks_its_rule_is_refused_at_pack_time() {
    let Some(key) = keyed("an_icon_that_breaks_its_rule_is_refused_at_pack_time", 8) else {
        return;
    };
    let dir = tempfile::tempdir().expect("tmp");
    let (_store, tree, root) = tree(dir.path());
    for (name, bytes, want) in [
        (
            "icon.svg",
            SVG.replace("</svg>", "<script>x()</script></svg>")
                .into_bytes(),
            "the icon icon.svg is refused: it holds a script",
        ),
        (
            "icon-dark.png",
            png(257, 16),
            "the icon icon-dark.png is refused: 257 by 16 pixels; a PNG icon is at most 256 by 256",
        ),
    ] {
        let mut control = control();
        let at = control
            .members
            .iter()
            .position(|m| m.name == name)
            .expect("member");
        control.members[at].bytes = bytes;
        let err = signed_archive(
            &root,
            tree.clone(),
            control,
            DOMAIN,
            SIG,
            "addon",
            VAR,
            &key.id(),
            &Ctx::new(),
        )
        .expect_err("refused");
        assert!(format!("{err:?}").contains(want), "{name}: {err:?}");
    }
}

#[test]
fn the_same_inputs_make_the_same_bytes() {
    let Some(key) = keyed("the_same_inputs_make_the_same_bytes", 9) else {
        return;
    };
    let one = tempfile::tempdir().expect("tmp");
    let two = tempfile::tempdir().expect("tmp");
    let a = pack(one.path(), &key, &control());
    let b = pack(two.path(), &key, &control());
    assert_eq!(std::fs::read(a).expect("a"), std::fs::read(b).expect("b"));
}

/// Every byte is edited in turn: a byte of a header, of a member, of the
/// padding between members or of the end blocks. 11 bytes apart, a step
/// that meets every offset within a 512-byte block, so the run stays short.
#[test]
fn every_one_byte_edit_is_refused() {
    let Some(key) = keyed("every_one_byte_edit_is_refused", 11) else {
        return;
    };
    let dir = tempfile::tempdir().expect("tmp");
    let path = pack(dir.path(), &key, &control());
    let bytes = std::fs::read(&path).expect("read");
    let edited = dir.path().join("edited.addon");
    let mut passed = Vec::new();
    let mut tried = 0;
    for at in (0..bytes.len()).step_by(11) {
        tried += 1;
        let mut copy = bytes.clone();
        copy[at] ^= 0x01;
        std::fs::write(&edited, &copy).expect("write");
        if check(&edited, &key.public()).is_ok() {
            passed.push(at);
        }
    }
    assert!(
        passed.is_empty(),
        "{} of {tried} one-byte edits passed the check, first at {:?}",
        passed.len(),
        passed.first()
    );
}

#[test]
fn another_key_name_version_or_domain_is_refused() {
    let Some(key) = keyed("another_key_name_version_or_domain_is_refused", 13) else {
        return;
    };
    let dir = tempfile::tempdir().expect("tmp");
    let other = SeedKey::read(&key_file(dir.path(), 14), "other").expect("other");
    let path = pack(dir.path(), &key, &control());
    let err = check(&path, &other.public()).expect_err("another key");
    assert!(err.contains("not the trusted key"), "{err}");
    let err = check_archive(&path, DOMAIN, SIG, &key.public(), "hello-addon", "1.0.1")
        .expect_err("another version");
    assert!(err.contains("does not verify"), "{err}");
    let err = check_archive(
        &path,
        "other-addon",
        SIG,
        &key.public(),
        "hello-addon",
        "1.0.0",
    )
    .expect_err("another domain");
    assert!(err.contains("does not verify"), "{err}");
}

#[test]
fn a_slot_domain_or_a_key_of_another_id_is_refused_before_signing() {
    let Some(key) = keyed(
        "a_slot_domain_or_a_key_of_another_id_is_refused_before_signing",
        15,
    ) else {
        return;
    };
    let dir = tempfile::tempdir().expect("tmp");
    let (_store, tree, root) = tree(dir.path());
    let err = signed_archive(
        &root,
        tree.clone(),
        control(),
        "lemnos-slot-bundle",
        SIG,
        "addon",
        VAR,
        &key.id(),
        &Ctx::new(),
    )
    .expect_err("a slot domain");
    assert!(err.to_string().contains("lemnos-"), "{err}");
    let err = signed_archive(
        &root,
        tree,
        control(),
        DOMAIN,
        SIG,
        "addon",
        VAR,
        &"ab".repeat(32),
        &Ctx::new(),
    )
    .expect_err("another key id");
    assert!(err.to_string().contains("not the key"), "{err}");
}
