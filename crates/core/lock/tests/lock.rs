use gaia_lock::{DownloadFile, Entry, Hashed, Lock, LockError, Want};

const COMMIT: &str = "3b9ee52ca0dbddcb64eb835e847f2059a8008ac5";

fn digest(byte: &str) -> String {
    format!("sha256:{}", byte.repeat(32))
}

fn sample() -> Lock {
    let mut lock = Lock::default();
    // Inserted out of order, with names that need quoting.
    lock.insert(
        "toolchain image",
        Entry::Image {
            reference: "docker.io/library/rust:1.99".into(),
            digest: digest("ab"),
        },
    );
    lock.insert(
        "kernel",
        Entry::Git {
            url: "https://user:secret@example.org/linux.git".into(),
            reference: "v7.3.3".into(),
            commit: COMMIT.into(),
        },
    );
    lock.insert(
        "blob \"ddr\"",
        Entry::Download {
            url: "https://example.org/firmware/ddr.bin".into(),
            digest: digest("01"),
        },
    );
    lock.insert(
        "overlay",
        Entry::Tree {
            path: "boards/x/overlay".into(),
            digest: digest("cd"),
        },
    );
    lock
}

fn wants() -> Vec<(&'static str, Want)> {
    vec![
        (
            "kernel",
            Want::Git {
                url: "https://user:secret@example.org/linux.git".into(),
                reference: "v7.3.3".into(),
            },
        ),
        (
            "blob \"ddr\"",
            Want::Download {
                url: "https://example.org/firmware/ddr.bin".into(),
            },
        ),
        (
            "toolchain image",
            Want::Image {
                reference: "docker.io/library/rust:1.99".into(),
            },
        ),
        (
            "overlay",
            Want::Tree {
                path: "boards/x/overlay".into(),
            },
        ),
    ]
}

fn check(lock: &Lock, wants: &[(&'static str, Want)]) -> Result<(), LockError> {
    lock.check(wants.iter().map(|(name, want)| (*name, want)))
}

const RECORDED: &str = r#"# Written by `gaia lock`. Do not edit.
version = 1

[source."blob \"ddr\""]
kind = "download"
url = "https://example.org/firmware/ddr.bin"
digest = "sha256:0101010101010101010101010101010101010101010101010101010101010101"

[source."kernel"]
kind = "git"
url = "https://example.org/linux.git"
ref = "v7.3.3"
commit = "3b9ee52ca0dbddcb64eb835e847f2059a8008ac5"

[source."overlay"]
kind = "tree"
path = "boards/x/overlay"
digest = "sha256:cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd"

[source."toolchain image"]
kind = "image"
reference = "docker.io/library/rust:1.99"
digest = "sha256:abababababababababababababababababababababababababababababababab"
"#;

#[test]
fn write_and_read_round_trip_byte_for_byte() {
    let lock = sample();
    assert_eq!(lock.render(), RECORDED);
    let dir = tempfile::tempdir().expect("tempdir");
    let first = dir.path().join("product.lock");
    let second = dir.path().join("again.lock");
    lock.write(&first).expect("write");
    let read = Lock::read(&first).expect("read");
    assert_eq!(read, lock);
    read.write(&second).expect("write again");
    assert_eq!(
        std::fs::read(&first).expect("first"),
        std::fs::read(&second).expect("second")
    );
    assert_eq!(Lock::parse(RECORDED).expect("parse").render(), RECORDED);
    // No temporary file is left next to it.
    assert_eq!(std::fs::read_dir(dir.path()).expect("ls").count(), 2);
}

#[test]
fn a_lock_matching_the_descriptions_passes() {
    check(&sample(), &wants()).expect("matches");
    assert_eq!(sample().get("kernel").map(Entry::resolved), Some(COMMIT));
}

#[test]
fn a_missing_entry_fails_with_its_name() {
    let mut wants = wants();
    wants.push((
        "bootloader",
        Want::Git {
            url: "https://example.org/u-boot.git".into(),
            reference: "v2026.01".into(),
        },
    ));
    let error = check(&sample(), &wants).expect_err("missing");
    assert_eq!(
        error,
        LockError::Mismatch {
            missing: vec!["bootloader".into()],
            unused: vec![],
            changed: vec![]
        }
    );
    assert_eq!(
        error.to_string(),
        "the lock does not match the descriptions; run `gaia lock`\n  not in the lock: bootloader"
    );
}

#[test]
fn a_stale_entry_fails_with_its_name() {
    let wants: Vec<_> = wants()
        .into_iter()
        .filter(|(name, _)| *name != "overlay")
        .collect();
    let error = check(&sample(), &wants).expect_err("stale");
    assert_eq!(
        error,
        LockError::Mismatch {
            missing: vec![],
            unused: vec!["overlay".into()],
            changed: vec![]
        }
    );
    assert!(
        error
            .to_string()
            .ends_with("in the lock but used by nothing: overlay"),
        "{error}"
    );
}

#[test]
fn an_entry_locked_for_another_ref_fails_with_its_name() {
    let mut wants = wants();
    wants[0].1 = Want::Git {
        url: "https://example.org/linux.git".into(),
        reference: "v7.4".into(),
    };
    wants[2].1 = Want::Image {
        reference: "docker.io/library/rust:1.100".into(),
    };
    let error = check(&sample(), &wants).expect_err("changed");
    assert_eq!(
        error,
        LockError::Mismatch {
            missing: vec![],
            unused: vec![],
            changed: vec!["kernel".into(), "toolchain image".into()],
        }
    );
}

/// A ref that is a commit, and an image named by its digest, lock to what
/// they name and nothing else, though the entry's ref is the description's.
#[test]
fn an_entry_whose_ref_names_another_commit_fails_with_its_name() {
    let named = |commit: &str, image: &str| {
        let mut lock = Lock::default();
        lock.insert(
            "kernel",
            Entry::Git {
                url: "https://example.org/linux.git".into(),
                reference: COMMIT.into(),
                commit: commit.into(),
            },
        );
        lock.insert(
            "image",
            Entry::Image {
                reference: format!("example.org/rust@{}", digest("ab")),
                digest: digest(image),
            },
        );
        lock
    };
    let wants = |reference: &str| {
        vec![
            (
                "kernel",
                Want::Git {
                    url: "https://example.org/linux.git".into(),
                    reference: reference.into(),
                },
            ),
            (
                "image",
                Want::Image {
                    reference: format!("example.org/rust@{}", digest("ab")),
                },
            ),
        ]
    };
    check(&named(COMMIT, "ab"), &wants(COMMIT)).expect("what they name");
    let error = check(&named(&"0".repeat(40), "cd"), &wants(COMMIT)).expect_err("another");
    assert_eq!(
        error,
        LockError::Mismatch {
            missing: vec![],
            unused: vec![],
            changed: vec!["image".into(), "kernel".into()],
        }
    );
}

#[test]
fn every_problem_is_reported_at_once() {
    let wants = vec![
        (
            "kernel",
            Want::Tree {
                path: "kernel".into(),
            },
        ),
        (
            "new",
            Want::Download {
                url: "https://example.org/x".into(),
            },
        ),
    ];
    let error = check(&sample(), &wants).expect_err("several");
    assert_eq!(
        error,
        LockError::Mismatch {
            missing: vec!["new".into()],
            unused: vec![
                "blob \"ddr\"".into(),
                "overlay".into(),
                "toolchain image".into()
            ],
            changed: vec!["kernel".into()],
        }
    );
    println!("{error}");
}

#[test]
fn credentials_never_reach_the_lock() {
    assert!(!sample().render().contains("secret"));
    assert_eq!(
        gaia_lock::redact("https://a:b@host/x@y"),
        "https://host/x@y"
    );
    assert_eq!(gaia_lock::redact("git@host:repo.git"), "git@host:repo.git");
}

#[test]
fn a_lock_not_in_form_is_refused() {
    let bad = [
        RECORDED.replace("version = 1", "version = 2"),
        RECORDED.replace(COMMIT, "main"),
        RECORDED.replace(&digest("01"), "md5:1234"),
        RECORDED.replace("kind = \"tree\"", "kind = \"svn\""),
        RECORDED.replace(
            "path = \"boards/x/overlay\"",
            "path = \"boards/x/overlay\"\nextra = 1",
        ),
    ];
    for text in bad {
        let error = Lock::parse(&text).expect_err("refused");
        std::assert_matches!(error, LockError::Parse(_), "{error}");
    }
}

/// A product another extends: its path and content digest, written and read
/// back the same; a want of another digest is stale, by name.
#[test]
fn a_base_product_round_trips_and_its_digest_is_checked() {
    let mut lock = Lock::default();
    lock.insert(
        "extends.board-base",
        Entry::Product {
            path: "../atlas/products/board-base/product.toml".into(),
            digest: digest("ef"),
        },
    );
    let text = lock.render();
    assert!(text.contains("kind = \"product\""), "{text}");
    let read = Lock::parse(&text).expect("parse");
    assert_eq!(read, lock);
    assert_eq!(read.render(), text);

    let want = |byte: &str| {
        vec![(
            "extends.board-base",
            Want::Product {
                path: "../atlas/products/board-base/product.toml".into(),
                digest: digest(byte),
            },
        )]
    };
    check(&read, &want("ef")).expect("the same content");
    let error = check(&read, &want("00")).expect_err("another content");
    assert!(error.to_string().contains("extends.board-base"), "{error}");
}

/// An image built from a Dockerfile: its Dockerfile's path and the digest
/// of its build inputs, written and read back the same, and checked.
#[test]
fn a_dockerfile_image_round_trips_and_its_digest_is_checked() {
    let mut lock = Lock::default();
    let path = "components/app/docker/build/Dockerfile";
    lock.insert(
        "app.root",
        Entry::Dockerfile {
            path: path.into(),
            digest: digest("12"),
        },
    );
    let text = lock.render();
    assert!(text.contains("kind = \"dockerfile\""), "{text}");
    let read = Lock::parse(&text).expect("parse");
    assert_eq!(read, lock);
    assert_eq!(read.render(), text);
    let want = |byte: &str| {
        vec![(
            "app.root",
            Want::Dockerfile {
                path: path.into(),
                digest: digest(byte),
            },
        )]
    };
    check(&read, &want("12")).expect("the same inputs");
    let error = check(&read, &want("34")).expect_err("other inputs");
    assert!(error.to_string().contains("app.root"), "{error}");
    assert!(
        Lock::parse(&text.replace(&digest("12"), "sha256:12")).is_err(),
        "a digest out of form"
    );
}

/// A prefetch's fixed output: the digest of its description and the digest
/// of the tree it made, written and read back the same; checked by the
/// description alone.
#[test]
fn a_fixed_output_round_trips_and_is_checked_by_its_inputs() {
    let mut lock = Lock::default();
    lock.insert(
        "app.prefetch",
        Entry::Fixed {
            inputs: digest("12"),
            digest: digest("34"),
        },
    );
    let text = lock.render();
    assert!(text.contains("kind = \"fixed\""), "{text}");
    let read = Lock::parse(&text).expect("parse");
    assert_eq!(read, lock);
    assert_eq!(read.render(), text);
    let want = |byte: &str| {
        vec![(
            "app.prefetch",
            Want::Fixed {
                inputs: digest(byte),
            },
        )]
    };
    check(&read, &want("12")).expect("the same description");
    let error = check(&read, &want("56")).expect_err("another description");
    assert!(error.to_string().contains("app.prefetch"), "{error}");
    assert!(
        Lock::parse(&text.replace(&digest("34"), "sha256:34")).is_err(),
        "a digest out of form"
    );
}

#[test]
fn buildroot_downloads_round_trip_with_their_places_and_how_they_were_hashed() {
    let mut lock = Lock::default();
    let file = |path: &str, byte: &str, hashed| DownloadFile {
        path: path.into(),
        urls: vec![
            format!("https://upstream.example/{path}"),
            format!("https://sources.buildroot.net/{path}"),
        ],
        digest: digest(byte),
        hashed,
    };
    lock.insert(
        "img.os.downloads",
        Entry::Downloads {
            inputs: digest("12"),
            files: vec![
                file("busybox/busybox-1.37.0.tar.bz2", "34", Hashed::HashFile),
                file("gcc/gcc-15.3.0.tar.xz", "56", Hashed::FirstFetch),
            ],
        },
    );
    let text = lock.render();
    assert!(text.contains("kind = \"downloads\""), "{text}");
    assert!(text.contains("hashed = \"first-fetch\""), "{text}");
    let read = Lock::parse(&text).expect("parse");
    assert_eq!(read, lock);
    assert_eq!(read.render(), text);
    let want = |byte: &str| {
        vec![(
            "img.os.downloads",
            Want::Downloads {
                inputs: digest(byte),
            },
        )]
    };
    check(&read, &want("12")).expect("the same OS description");
    let error = check(&read, &want("78")).expect_err("another OS description");
    assert!(error.to_string().contains("img.os.downloads"), "{error}");
    for (bad, what) in [
        (
            text.replace(&digest("56"), "sha256:56"),
            "a digest out of form",
        ),
        (
            text.replace("https://upstream.example/", "ftp://upstream.example/"),
            "a place not http(s)",
        ),
        (text.replace("first-fetch", "guessed"), "an unknown hashed"),
    ] {
        assert!(Lock::parse(&bad).is_err(), "{what}");
    }
}

/// An image's promise: written and read back, matched by level, libraries
/// and the level last released. Before a release the list changes freely;
/// once its level is released, a library leaving at that level is refused
/// by name, and the release is not taken back.
#[test]
fn a_promise_grows_within_its_level_and_shrinks_only_with_a_new_one() {
    use gaia_lock::{Entry, Lock, LockError, Want, promise_libs};
    let libs = |l: &[&str]| promise_libs(l);
    let entry = |released: Option<&str>| Entry::Promise {
        level: "1".into(),
        libs: libs(&["libstdc++", "libc", "libz", "libm"]),
        released: released.map(Into::into),
    };
    let mut lock = Lock::default();
    lock.insert("base-libs.root", entry(None));
    let text = lock.render();
    assert!(
        text.contains("kind = \"promise\"\nlevel = \"1\"\nlibs = \"libc,libm,libstdc++,libz\"\n\n")
            || text.ends_with("libs = \"libc,libm,libstdc++,libz\"\n"),
        "no released line before a release:\n{text}"
    );
    assert_eq!(Lock::parse(&text).expect("reads"), lock);
    assert!(
        Lock::parse(&text.replace("libc,libm", "libm,libc")).is_err(),
        "unsorted"
    );
    assert!(
        Lock::parse(&text.replace("level = \"1\"", "level = \"0\"")).is_err(),
        "level 0"
    );
    // The dynamic loader is promised by its name, as a library is.
    assert!(
        Lock::parse(&text.replace("libc,libm", "ld-linux-aarch64,libc,libm")).is_ok(),
        "the loader"
    );
    assert!(gaia_lock::is_promise_name("ld-linux-aarch64"));
    for bad in ["ld-linux-aarch64.so.1", "ld-", "gcc_s", "lib"] {
        assert!(!gaia_lock::is_promise_name(bad), "{bad}");
    }

    let want = |level: &str, l: &[&str], released: Option<&str>| Want::Promise {
        level: level.into(),
        libs: libs(l),
        released: released.map(Into::into),
    };
    let check = |lock: &Lock, w: &Want| lock.check([("base-libs.root", w)]);
    let behind = |result: Result<(), LockError>| matches!(result, Err(LockError::Mismatch { changed, .. }) if changed == ["base-libs.root"]);
    let all = ["libc", "libm", "libstdc++", "libz"];
    let fewer = ["libc", "libm", "libstdc++"];

    // Before a release: one fewer at the same level is a change like any.
    check(&lock, &want("1", &all, None)).expect("the same");
    assert!(behind(check(&lock, &want("1", &fewer, None))));
    // Released in the description, not yet in the lock: still free.
    assert!(behind(check(&lock, &want("1", &fewer, Some("1")))));

    // The lock records level 1 as released: it reads back, and is armed.
    let mut released = Lock::default();
    released.insert("base-libs.root", entry(Some("1")));
    let text = released.render();
    assert!(
        text.contains("libs = \"libc,libm,libstdc++,libz\"\nreleased = \"1\"\n"),
        "{text}"
    );
    assert_eq!(Lock::parse(&text).expect("reads"), released);
    assert!(
        Lock::parse(&text.replace("released = \"1\"", "released = \"2\"")).is_err(),
        "released above the level"
    );
    check(&released, &want("1", &all, Some("1"))).expect("the same");
    // One more at the same level: the lock is behind, and `gaia lock` takes it.
    assert!(behind(check(
        &released,
        &want(
            "1",
            &["libatomic", "libc", "libm", "libstdc++", "libz"],
            Some("1")
        )
    )));
    // One fewer at the released level: refused, naming it.
    let err = check(&released, &want("1", &fewer, Some("1"))).expect_err("libz left");
    assert!(matches!(err, LockError::Promise(_)), "{err:?}");
    let text = err.to_string();
    assert!(
        text.contains("base-libs.root") && text.contains("libz would leave it"),
        "{text}"
    );
    // The release is not taken back to get round it.
    let err = check(&released, &want("1", &fewer, None)).expect_err("unreleased");
    assert!(
        err.to_string().contains("a release is not taken back"),
        "{err}"
    );
    // One fewer with a new level: the lock is behind, not broken, and the
    // new level is free until it is released.
    assert!(behind(check(&released, &want("2", &fewer, Some("1")))));
}
