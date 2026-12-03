//! Declarative extra boot files on boards (`[boot].extra_files`), products
//! (`[[images.extra_boot_files]]`), and `[generate.image].extra_file_args`.

use gaia_describe::{Board, Component, FileRef, Product};

fn files(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (path, text) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }
    dir
}

#[test]
fn board_extra_files_merge_over_family_and_sort_by_to() {
    let dir = files(&[
        ("assets/base.bin", "base-bin"),
        ("assets/shared.sig", "family-sig"),
        ("b/assets/shared.sig", "board-sig"),
        ("b/assets/added.txt", "board-added"),
        (
            "family.toml",
            r#"version = 1
[target]
arch = "aarch64"

[boot]
extra_files = [
  { from = { file = "assets/shared.sig" }, to = "shared.sig" },
  { from = { file = "assets/base.bin" }, to = "z/base.bin" },
]
"#,
        ),
        (
            "b/board.toml",
            r#"version = 1
name = "b"
extends = "../family.toml"

[boot]
extra_files = [
  { from = { file = "assets/shared.sig" }, to = "shared.sig" },
  { from = { file = "assets/added.txt" }, to = "a.txt" },
]
"#,
        ),
    ]);
    let board = Board::read(dir.path().join("b/board.toml")).expect("board");
    let boot = board.boot.expect("boot");
    let tos: Vec<&str> = boot.extra_files.iter().map(|e| e.to.as_str()).collect();
    assert_eq!(tos, vec!["a.txt", "shared.sig", "z/base.bin"]);
    // Board's `shared.sig` replaced the family's.
    match &boot.extra_files[1].from {
        FileRef::Local { file } => {
            assert_eq!(
                std::fs::read_to_string(file.path()).expect("read"),
                "board-sig"
            );
        }
        other => panic!("expected FileRef::Local, got {other:?}"),
    }
}

#[test]
fn product_extra_boot_files_merge_across_extends_and_affect_content_digest() {
    let dir = files(&[
        ("boards/b/assets/board.bin", "b-v1"),
        (
            "boards/b/board.toml",
            r#"version = 1
name = "b"
[target]
arch = "aarch64"

[[boot.extra_files]]
from = { file = "assets/board.bin" }
to = "board.bin"
"#,
        ),
        (
            "components/c/component.toml",
            r#"version = 1
name = "c"
"#,
        ),
        ("base/assets/base.upd", "base-v1"),
        ("base/assets/override.sig", "from-base"),
        (
            "base/product.toml",
            r#"version = 1
name = "base"

[components]
c = "../components/c/component.toml"

[[images]]
name = "img"
board = "../boards/b/board.toml"
components = ["c"]
recipe = "slot-boot"

[[images.extra_boot_files]]
from = { file = "assets/base.upd" }
to = "update.bin"

[[images.extra_boot_files]]
from = { file = "assets/override.sig" }
to = "update.sig"
"#,
        ),
        ("app/assets/override.sig", "from-app"),
        ("app/assets/extra.txt", "app-extra"),
        (
            "app/product.toml",
            r#"version = 1
name = "app"
extends = "../base/product.toml"

[[images]]
name = "img"

[[images.extra_boot_files]]
from = { file = "assets/override.sig" }
to = "update.sig"

[[images.extra_boot_files]]
from = { file = "assets/extra.txt" }
to = "app/extra.txt"
"#,
        ),
    ]);

    let app_path = dir.path().join("app/product.toml");
    let app = Product::read(&app_path).expect("app");
    let extra = &app.images[0].extra_boot_files;
    let tos: Vec<&str> = extra.iter().map(|e| e.to.as_str()).collect();
    assert_eq!(tos, vec!["app/extra.txt", "update.bin", "update.sig"]);
    match &extra[2].from {
        FileRef::Local { file } => {
            assert_eq!(
                std::fs::read_to_string(file.path()).expect("read"),
                "from-app"
            );
        }
        other => panic!("expected FileRef::Local, got {other:?}"),
    }

    // The extended base product's digest changes when either a board-level or
    // image-level extra boot file changes on disk.
    let d1 = app.bases[0].digest.clone();
    std::fs::write(dir.path().join("base/assets/base.upd"), "base-v2").expect("edit");
    let d2 = Product::read(&app_path).expect("app 2").bases[0]
        .digest
        .clone();
    assert_ne!(
        d1, d2,
        "image extra_boot_files must contribute to extended base digest"
    );

    std::fs::write(dir.path().join("boards/b/assets/board.bin"), "b-v2").expect("edit");
    let d3 = Product::read(&app_path).expect("app 3").bases[0]
        .digest
        .clone();
    assert_ne!(
        d2, d3,
        "board boot.extra_files must contribute to extended base digest"
    );
}

#[test]
fn bad_extra_boot_files_are_refused_at_their_keys() {
    let bad_tos = [
        ("", "empty"),
        ("/leading.bin", "relative"),
        ("trailing/", "relative"),
        ("a/../b", "`.` or `..`"),
        ("./a", "`.` or `..`"),
        ("a\\b", "`\\`"),
        ("a:b", "`:`"),
        ("a b", "whitespace"),
    ];
    for (to, expected) in bad_tos {
        let dir = files(&[
            ("b/f.bin", "ok"),
            (
                "b/board.toml",
                &format!(
                    r#"version = 1
name = "b"
[target]
arch = "aarch64"
[[boot.extra_files]]
from = {{ file = "f.bin" }}
to = {to:?}
"#
                ),
            ),
        ]);
        let err = Board::read(dir.path().join("b/board.toml")).expect_err(to);
        assert_eq!(err.key, "boot.extra_files[0].to", "{err}");
        assert!(err.message.contains(expected), "{to}: {err}");
    }

    // Duplicate destination path is refused.
    let dir = files(&[
        ("b/a.bin", "a"),
        ("b/b.bin", "b"),
        (
            "b/board.toml",
            r#"version = 1
name = "b"
[target]
arch = "aarch64"
[[boot.extra_files]]
from = { file = "a.bin" }
to = "dup.bin"
[[boot.extra_files]]
from = { file = "b.bin" }
to = "dup.bin"
"#,
        ),
    ]);
    let err = Board::read(dir.path().join("b/board.toml")).expect_err("dup");
    assert_eq!(err.key, "boot.extra_files[1].to", "{err}");
    assert!(
        err.message
            .contains("names the same boot partition path twice"),
        "{err}"
    );

    // Disallowed FileRef kind (`input`) is refused.
    let dir = files(&[(
        "b/board.toml",
        r#"version = 1
name = "b"
[target]
arch = "aarch64"
[[boot.extra_files]]
from = { input = "foo" }
to = "foo.bin"
"#,
    )]);
    let err = Board::read(dir.path().join("b/board.toml")).expect_err("input");
    assert_eq!(err.key, "boot.extra_files[0].from", "{err}");
    assert!(
        err.message
            .contains("a named input is only for a component's install entry"),
        "{err}"
    );

    // Missing local file is refused.
    let dir = files(&[(
        "b/board.toml",
        r#"version = 1
name = "b"
[target]
arch = "aarch64"
[[boot.extra_files]]
from = { file = "missing.bin" }
to = "missing.bin"
"#,
    )]);
    let err = Board::read(dir.path().join("b/board.toml")).expect_err("missing");
    assert_eq!(err.key, "boot.extra_files[0].from.file", "{err}");
}

#[test]
fn generate_image_extra_file_args_are_validated() {
    let make = |image_block: &str| {
        let dir = files(&[(
            "c/component.toml",
            &format!(
                r#"version = 1
name = "c"
[sources.src]
git = "https://example.invalid/repo"
ref = "main"

[generate]
tool = {{ source = "src", package = "c" }}
description = "d"
args = ["gen", "@description@", "@out@"]
outputs = ["out.txt"]

[generate.image]
{image_block}
"#
            ),
        )]);
        Component::read(dir.path().join("c/component.toml"))
    };

    // Valid configuration.
    make(
        r#"fit = ["part", "--min-size", "@extra-file-args@"]
args = ["part", "--out", "@out@", "@extra-file-args@"]
verify = ["part", "--verify", "@out@", "@extra-file-args@"]
extra_file_args = ["--extra-file", "@extra-src@:@extra-dest@"]"#,
    )
    .expect("valid");

    // Embedded `@extra-file-args@` inside a larger argument is refused.
    let err = make(
        r#"args = ["part", "--out", "@out@", "--flag=@extra-file-args@"]
extra_file_args = ["--extra-file", "@extra-src@:@extra-dest@"]"#,
    )
    .expect_err("embedded");
    assert_eq!(err.key, "generate.image.args[3]", "{err}");
    assert!(err.message.contains("its own argument"), "{err}");

    // `@extra-file-args@` without `extra_file_args` is refused.
    let err = make(r#"args = ["part", "--out", "@out@", "@extra-file-args@"]"#)
        .expect_err("missing template");
    assert_eq!(err.key, "generate.image.extra_file_args", "{err}");
    assert!(err.message.contains("`extra_file_args` is empty"), "{err}");

    // `extra_file_args` missing `@extra-dest@` is refused.
    let err = make(
        r#"args = ["part", "--out", "@out@", "@extra-file-args@"]
extra_file_args = ["--extra-file", "@extra-src@"]"#,
    )
    .expect_err("missing dest");
    assert_eq!(err.key, "generate.image.extra_file_args", "{err}");
    assert!(err.message.contains("@extra-dest@"), "{err}");

    // Unknown token inside `extra_file_args` is refused.
    let err = make(
        r#"args = ["part", "--out", "@out@", "@extra-file-args@"]
extra_file_args = ["--extra-file", "@extra-src@:@extra-dest@", "@bogus@"]"#,
    )
    .expect_err("bogus");
    assert_eq!(err.key, "generate.image.extra_file_args[2]", "{err}");
    assert!(err.message.contains("@bogus@"), "{err}");
}
