//! A product that extends another plans as the product merged by hand: an
//! app product on a board product, each path relative to its own file, the
//! board product's tree beside the app's as a submodule checkout would be.

use crate::recipes::{COMMIT, IMAGE, IMAGE_DIGEST, TOOLS, URL, repo};
use std::path::Path;
use std::process::{Command, Output};

pub(crate) fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// The lock entries of a copy of the test component named `name`.
pub(crate) fn component_lock(name: &str) -> String {
    let mut lock = format!(
        "[source.\"{name}.src\"]\nkind = \"git\"\nurl = \"{URL}\"\nref = \"master\"\ncommit = \"{COMMIT}\"\n[source.\"{name}.root\"]\nkind = \"image\"\nreference = \"{IMAGE}\"\ndigest = \"{IMAGE_DIGEST}\"\n"
    );
    let pieces = gaia_describe::rust_pieces("1.99.0", &["x86_64-unknown-linux-musl".to_string()]);
    for (n, piece) in pieces.into_iter().enumerate() {
        lock.push_str(&format!(
            "[source.\"{name}.toolchain.{}\"]\nkind = \"download\"\nurl = \"{}\"\ndigest = \"sha256:{:064x}\"\n",
            piece.suffix,
            piece.url,
            n + 1
        ));
    }
    lock
}

const BASE: &str = r#"version = 1
name = "board-base"
description = "The board's own image"

[components]
test-tree = "../../components/test-tree/component.toml"

[[images]]
name = "data"
board = "../../boards/generic-test/board.toml"
data = ["test-tree"]
recipe = "data-ext4"

[images.settings]
label = "base"
journal = false
"#;

const APP: &str = r#"version = 1
extends = "../atlas/products/board-base/product.toml"
name = "app"

[components]
app-tree = "components/app-tree/component.toml"

[[images]]
name = "data"
budget = "64M"

[images.settings]
label = "app"

[[images]]
name = "app-data"
board = "../atlas/boards/generic-test/board.toml"
data = ["app-tree"]
recipe = "data-ext4"
"#;

/// APP merged with BASE by hand, beside APP.
const MERGED: &str = r#"version = 1
name = "app"
description = "The board's own image"

[components]
test-tree = "../atlas/components/test-tree/component.toml"
app-tree = "components/app-tree/component.toml"

[[images]]
name = "data"
board = "../atlas/boards/generic-test/board.toml"
data = ["test-tree"]
recipe = "data-ext4"
budget = "64M"

[images.settings]
label = "app"
journal = false

[[images]]
name = "app-data"
board = "../atlas/boards/generic-test/board.toml"
data = ["app-tree"]
recipe = "data-ext4"
"#;

/// The board product under `atlas/`, the app and the merged product under
/// `app/`, with the app's lock.
fn fixture(root: &Path) {
    let examples = repo().join("examples");
    let board =
        std::fs::read_to_string(examples.join("boards/generic-test/board.toml")).expect("board");
    let component = std::fs::read_to_string(examples.join("components/test-tree/component.toml"))
        .expect("component");
    write(&root.join("atlas/boards/generic-test/board.toml"), &board);
    write(
        &root.join("atlas/components/test-tree/component.toml"),
        &component,
    );
    write(&root.join("atlas/products/board-base/product.toml"), BASE);
    write(
        &root.join("app/components/app-tree/component.toml"),
        &component.replace("name = \"test-tree\"", "name = \"app-tree\""),
    );
    write(&root.join("app/product.toml"), APP);
    write(&root.join("app/merged.toml"), MERGED);
    write(
        &root.join("app/gaia.lock"),
        &format!(
            "version = 1\n\n{}{}",
            component_lock("test-tree"),
            component_lock("app-tree")
        ),
    );
}

pub(crate) fn gaia(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gaia"));
    command
        .args(args)
        .current_dir(dir)
        .env("GAIA_STORE", dir.join("store"));
    if args[0] == "plan" {
        command.arg("--recipes").arg(repo().join("recipes"));
        for (tool, path) in TOOLS {
            command.arg("--tool").arg(format!("{tool}={path}"));
        }
    }
    command.output().expect("gaia runs")
}

fn stdout(out: &Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn an_extending_product_plans_as_the_product_merged_by_hand() {
    let root = tempfile::tempdir().expect("tempdir");
    fixture(root.path());
    let app = root.path().join("app");
    let extended = stdout(&gaia(&app, &["plan", "product.toml", "--json"]));
    let merged = stdout(&gaia(&app, &["plan", "merged.toml", "--json"]));
    println!("{extended}");
    assert_eq!(extended, merged);
    // The app's setting replaced the base's, which the plan carries.
    assert!(extended.contains("\"value\": \"app\""), "the app's label");
    assert!(
        !extended.contains("\"value\": \"base\""),
        "the base's label"
    );
    for stage in ["data::", "app-data::"] {
        assert!(extended.contains(stage), "no {stage} in the plan");
    }
    assert!(!app.join("store").exists(), "plan touched the store");
}

#[test]
fn validate_follows_the_chain() {
    let root = tempfile::tempdir().expect("tempdir");
    fixture(root.path());
    let app = root.path().join("app");
    let out = stdout(&gaia(&app, &["validate", "product.toml"]));
    assert!(out.contains("product"), "{out}");

    // A component the base lacks is an error in the app's file.
    write(
        &app.join("product.toml"),
        &APP.replace("data = [\"app-tree\"]", "data = [\"no-such\"]"),
    );
    let out = gaia(&app, &["validate", "product.toml"]);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(error.contains("no-such"), "{error}");

    // So is a base the checkout lacks.
    std::fs::remove_dir_all(root.path().join("atlas/products")).expect("remove");
    write(&app.join("product.toml"), APP);
    let out = gaia(&app, &["validate", "product.toml"]);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        error.contains("extends") && error.contains("missing"),
        "{error}"
    );
}
