//! A product that extends another: read on top of its base, each path
//! relative to its own file, the same as the product merged by hand; and
//! the errors of a chain that cannot be read.

use gaia_describe::{Error, Kind, Product, kind_of};
use gaia_lock::Want;
use std::path::Path;

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

const BASE: &str = r#"version = 1
name = "base"
description = "The board product"
[sources.buildroot]
git = "https://example.org/br.git"
ref = "1"
[components]
c = "c/component.toml"
[[images]]
name = "sys"
board = "board.toml"
components = ["c"]
os = { provider = "buildroot", source = "buildroot", fragments = ["os.frag"] }
recipe = "r"
[images.settings]
id = "base"
sign_key_env = "BASE_KEY"
[[images]]
name = "plain"
board = "board.toml"
recipe = "r"
"#;

const APP: &str = r#"version = 1
extends = "../base/product.toml"
name = "app"
[components]
d = "d/component.toml"
[[images]]
name = "sys"
components = ["d"]
os = { fragments = ["app.frag"] }
budget = "1G"
[images.settings]
id = "app"
[[images]]
name = "extra"
board = "../base/board.toml"
recipe = "r"
"#;

/// APP merged with BASE by hand, beside APP.
const MERGED: &str = r#"version = 1
name = "app"
description = "The board product"
[sources.buildroot]
git = "https://example.org/br.git"
ref = "1"
[components]
c = "../base/c/component.toml"
d = "d/component.toml"
[[images]]
name = "sys"
board = "../base/board.toml"
components = ["c", "d"]
os = { provider = "buildroot", source = "buildroot", fragments = ["../base/os.frag", "app.frag"] }
recipe = "r"
budget = "1G"
[images.settings]
id = "app"
sign_key_env = "BASE_KEY"
[[images]]
name = "plain"
board = "../base/board.toml"
recipe = "r"
[[images]]
name = "extra"
board = "../base/board.toml"
recipe = "r"
"#;

/// `base/` and `app/` under a new directory, APP as `app/product.toml`.
fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "base/board.toml",
        "version = 1\nname = \"b\"\n[target]\narch = \"x86_64\"\nos = \"linux\"\n",
    );
    write(root, "base/c/component.toml", "version = 1\nname = \"c\"\n");
    write(root, "base/os.frag", "BR2_A=y\n");
    write(root, "base/product.toml", BASE);
    write(root, "app/d/component.toml", "version = 1\nname = \"d\"\n");
    write(root, "app/app.frag", "BR2_B=y\n");
    write(root, "app/product.toml", APP);
    write(root, "app/merged.toml", MERGED);
    dir
}

fn read_error(path: &Path) -> Error {
    let error = Product::read(path).expect_err("an error");
    println!("{error}");
    error
}

#[test]
fn an_extending_product_reads_as_the_product_merged_by_hand() {
    let dir = fixture();
    let app = Product::read(dir.path().join("app/product.toml")).expect("app");
    let merged = Product::read(dir.path().join("app/merged.toml")).expect("merged");
    assert_eq!(app.name, merged.name);
    assert_eq!(app.description, merged.description);
    assert_eq!(app.sources, merged.sources);
    assert_eq!(app.components, merged.components);
    assert_eq!(app.images, merged.images);
    assert_eq!(app.extends, Some(dir.path().join("base/product.toml")));
    assert_eq!(app.bases.len(), 1);
    assert_eq!(app.bases[0].name, "base");
    assert!(
        app.bases[0].digest.starts_with("sha256:"),
        "{:?}",
        app.bases
    );
    assert!(merged.bases.is_empty() && merged.extends.is_none());
    // And its whole description loads, every board and component with it.
    Product::load(dir.path().join("app/product.toml")).expect("loads");
}

#[test]
fn a_chain_lists_its_bases_nearest_first_and_locks_each() {
    let dir = fixture();
    write(
        dir.path(),
        "top/product.toml",
        "version = 1\nextends = \"../app/product.toml\"\nname = \"top\"\n[[images]]\nname = \"plain\"\n[images.settings]\nextra = true\n",
    );
    let loaded = Product::load(dir.path().join("top/product.toml")).expect("loads");
    let names: Vec<&str> = loaded
        .product
        .bases
        .iter()
        .map(|b| b.name.as_str())
        .collect();
    assert_eq!(names, ["app", "base"]);
    assert_eq!(loaded.product.images.len(), 3);
    let wants = loaded.wants();
    for (name, file) in [("extends.app", "app"), ("extends.base", "base")] {
        let want = wants.iter().find(|(n, _)| n == name).map(|(_, w)| w);
        let Some(Want::Product { path, digest }) = want else {
            panic!("no product want {name}: {wants:?}");
        };
        assert!(path.ends_with(&format!("{file}/product.toml")), "{path}");
        assert!(digest.starts_with("sha256:"), "{digest}");
    }
    // A product that extends one is a product, though it names no image.
    assert_eq!(
        kind_of(&dir.path().join("top/product.toml")).expect("kind"),
        Kind::Product
    );
}

#[test]
fn the_digest_follows_the_bases_files_and_only_them() {
    let dir = fixture();
    let digest = || {
        Product::read(dir.path().join("app/product.toml"))
            .expect("app")
            .bases[0]
            .digest
            .clone()
    };
    let first = digest();
    // The app's own files are its own: they are not the base's content.
    write(dir.path(), "app/app.frag", "BR2_C=y\n");
    write(
        dir.path(),
        "app/d/component.toml",
        "version = 1\nname = \"d\"\n# x\n",
    );
    assert_eq!(digest(), first);
    // Each of the base's: its component, board and OS fragment.
    let mut seen = vec![first];
    for (file, text) in [
        (
            "base/c/component.toml",
            "version = 1\nname = \"c\"\n# changed\n",
        ),
        (
            "base/board.toml",
            "version = 1\nname = \"b\"\n[target]\narch = \"x86_64\"\nos = \"linux\"\n# changed\n",
        ),
        ("base/os.frag", "BR2_A=n\n"),
        (
            "base/product.toml",
            &BASE.replace("id = \"base\"", "id = \"other\""),
        ),
    ] {
        write(dir.path(), file, text);
        let now = digest();
        assert!(!seen.contains(&now), "{file} did not change the digest");
        seen.push(now);
    }
    // A base moved with all its files, the paths between them the same, is
    // the same content.
    let moved = tempfile::tempdir().expect("tempdir");
    std::fs::rename(dir.path().join("base"), moved.path().join("base")).expect("move");
    std::fs::rename(dir.path().join("app"), moved.path().join("app")).expect("move");
    let again = Product::read(moved.path().join("app/product.toml"))
        .expect("app")
        .bases[0]
        .digest
        .clone();
    assert_eq!(&again, seen.last().expect("one"));
}

#[test]
fn a_missing_base_names_the_extends_key() {
    let dir = fixture();
    std::fs::remove_file(dir.path().join("base/product.toml")).expect("remove");
    let error = read_error(&dir.path().join("app/product.toml"));
    assert_eq!(error.file, dir.path().join("app/product.toml"));
    assert_eq!(error.key, "extends");
    assert!(
        error
            .message
            .contains("`../base/product.toml` is not a file"),
        "{error}"
    );
    assert!(error.message.contains("missing"), "{error}");
}

#[test]
fn a_cycle_names_each_file_in_it() {
    let dir = fixture();
    write(
        dir.path(),
        "base/product.toml",
        &BASE.replace(
            "version = 1\n",
            "version = 1\nextends = \"../app/product.toml\"\n",
        ),
    );
    let error = read_error(&dir.path().join("app/product.toml"));
    assert_eq!(error.key, "extends");
    assert!(error.message.contains("cycle"), "{error}");
    assert!(
        error.message.contains("app/product.toml extends"),
        "{error}"
    );
    assert!(
        error.message.contains("base/product.toml extends"),
        "{error}"
    );

    // A product that extends itself is the shortest cycle.
    write(
        dir.path(),
        "self/product.toml",
        "version = 1\nextends = \"product.toml\"\nname = \"self\"\n",
    );
    let error = read_error(&dir.path().join("self/product.toml"));
    assert!(error.message.contains("cycle"), "{error}");
}

#[test]
fn a_component_or_source_the_base_names_too_names_both_files() {
    let dir = fixture();
    let app = dir.path().join("app/product.toml");
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace("d = \"d/component.toml\"", "c = \"d/component.toml\""),
    );
    let error = read_error(&app);
    assert_eq!(error.file, app);
    assert_eq!(error.key, "components.c");
    assert!(
        error
            .message
            .contains(&dir.path().join("base/product.toml").display().to_string()),
        "{error}"
    );

    write(
        dir.path(),
        "app/product.toml",
        &APP.replace(
            "[components]",
            "[sources.buildroot]\ngit = \"https://example.org/other.git\"\nref = \"2\"\n[components]",
        ),
    );
    let error = read_error(&app);
    assert_eq!(error.key, "sources.buildroot");
    assert!(error.message.contains("base/product.toml"), "{error}");
}

#[test]
fn an_image_of_the_base_is_added_to_not_written_again() {
    let dir = fixture();
    let app = dir.path().join("app/product.toml");
    for (field, line) in [
        ("board", "board = \"../base/board.toml\"\n"),
        ("recipe", "recipe = \"r\"\n"),
    ] {
        write(
            dir.path(),
            "app/product.toml",
            &APP.replace("name = \"sys\"\n", &format!("name = \"sys\"\n{line}")),
        );
        let error = read_error(&app);
        assert_eq!(error.key, format!("images[0].{field}"));
        assert!(error.message.contains("adds to it"), "{error}");
    }
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace(
            "os = { fragments",
            "os = { provider = \"buildroot\", fragments",
        ),
    );
    assert_eq!(read_error(&app).key, "images[0].os.provider");
}

#[test]
fn a_new_image_is_written_whole() {
    let dir = fixture();
    let app = dir.path().join("app/product.toml");
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace("board = \"../base/board.toml\"\n", ""),
    );
    let error = read_error(&app);
    assert_eq!(error.key, "images[1].board");
    assert!(error.message.contains("new image"), "{error}");
    // A misspelt image name is a new image too, so it says which.
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace("name = \"sys\"", "name = \"sy\""),
    );
    let error = read_error(&app);
    assert_eq!(error.key, "images[0].board");
    assert!(error.message.contains("`sy`"), "{error}");
}

#[test]
fn an_os_fragment_on_an_image_without_an_os_is_refused() {
    let dir = fixture();
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace("name = \"sys\"", "name = \"plain\"")
            .replace("components = [\"d\"]\n", ""),
    );
    let error = read_error(&dir.path().join("app/product.toml"));
    assert_eq!(error.key, "images[0].os.fragments");
    assert!(error.message.contains("has no OS"), "{error}");
}

#[test]
fn the_merged_product_is_checked_whole() {
    let dir = fixture();
    let app = dir.path().join("app/product.toml");
    // A component no file of the chain names.
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace("components = [\"d\"]", "components = [\"e\"]"),
    );
    let error = read_error(&app);
    assert_eq!(error.file, app);
    assert!(error.message.contains("`e`"), "{error}");
    // An unknown key in an extending file is named, with the one meant.
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace("[components]", "[componets]"),
    );
    let error = read_error(&app);
    assert_eq!(error.key, "componets");
    assert!(error.message.contains("components"), "{error}");
}

#[test]
fn structured_partition_and_component_budgets_merge_across_extends_and_validate() {
    let dir = fixture();
    let app = dir.path().join("app/product.toml");

    // Base sets total + boot partition + c component cap; app merges data partition + d component cap + overrides total.
    write(
        dir.path(),
        "base/product.toml",
        &BASE.replacen(
            "recipe = \"r\"\n",
            "recipe = \"r\"\nbudget = { total = \"256M\", partitions = { boot = \"64M\", root = \"128M\" }, components = { os = \"96M\", c = \"8M\" } }\n",
            1,
        ),
    );
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace(
            "budget = \"1G\"",
            "budget = { total = \"512M\", partitions = { root = \"192M\", data = \"128M\" }, components = { d = \"32M\" } }",
        ),
    );
    let product = Product::read(&app).expect("reads merged structured budget");
    let budget = product.images[0].budget.as_ref().expect("merged budget");
    assert_eq!(budget.total.map(|s| s.0.0), Some(512 * 1024 * 1024));
    assert_eq!(budget.partitions["boot"].0.0, 64 * 1024 * 1024);
    assert_eq!(budget.partitions["root"].0.0, 192 * 1024 * 1024);
    assert_eq!(budget.partitions["data"].0.0, 128 * 1024 * 1024);
    assert_eq!(budget.components["os"].0.0, 96 * 1024 * 1024);
    assert_eq!(budget.components["c"].0.0, 8 * 1024 * 1024);
    assert_eq!(budget.components["d"].0.0, 32 * 1024 * 1024);

    // Scalar base budget merges cleanly with table child adding only component caps.
    write(
        dir.path(),
        "base/product.toml",
        &BASE.replacen("recipe = \"r\"\n", "recipe = \"r\"\nbudget = \"256M\"\n", 1),
    );
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace(
            "budget = \"1G\"",
            "budget = { components = { d = \"32M\" } }",
        ),
    );
    let product = Product::read(&app).expect("scalar base + table child");
    let budget = product.images[0].budget.as_ref().expect("merged budget");
    assert_eq!(budget.total.map(|s| s.0.0), Some(256 * 1024 * 1024));
    assert_eq!(budget.components["d"].0.0, 32 * 1024 * 1024);

    // Fail-closed: empty budget table refused.
    write(dir.path(), "base/product.toml", BASE);
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace("budget = \"1G\"", "budget = {}"),
    );
    let err = read_error(&app);
    assert_eq!(err.key, "images[0].budget");
    assert!(err.message.contains("sets nothing"), "{err}");

    // Fail-closed: unknown key inside budget table reports exact path and suggestion.
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace(
            "budget = \"1G\"",
            "budget = { partitons = { boot = \"64M\" } }",
        ),
    );
    let err = read_error(&app);
    assert!(err.key.contains("budget"), "{err}");
    assert!(err.message.contains("partitions"), "{err}");

    // Fail-closed: component not on the image is refused with closest match.
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace(
            "budget = \"1G\"",
            "budget = { components = { dx = \"4M\" } }",
        ),
    );
    let err = read_error(&app);
    assert_eq!(err.key, "images[0].budget.components.dx");
    assert!(
        err.message.contains("not one of the image's components"),
        "{err}"
    );

    // Fail-closed: `os` component budget on an image with no OS is refused.
    write(
        dir.path(),
        "base/product.toml",
        &BASE.replace(
            "name = \"plain\"\nboard = \"board.toml\"\nrecipe = \"r\"",
            "name = \"plain\"\nboard = \"board.toml\"\nrecipe = \"r\"\nbudget = { components = { os = \"32M\" } }",
        ),
    );
    let err = read_error(&dir.path().join("base/product.toml"));
    assert_eq!(err.key, "images[1].budget.components.os");
    assert!(err.message.contains("has no OS"), "{err}");
}

#[test]
fn os_externals_resolve_merge_across_extends_and_invalidate_digests() {
    let dir = fixture();
    write(dir.path(), "base/ext-a/external.desc", "name: EXT_A\n");
    write(dir.path(), "base/ext-a/external.mk", "");
    write(dir.path(), "base/ext-a/Config.in", "");
    write(dir.path(), "app/ext-b/external.desc", "name: EXT_B\n");
    write(dir.path(), "app/ext-b/external.mk", "");
    write(dir.path(), "app/ext-b/Config.in", "");
    write(
        dir.path(),
        "base/product.toml",
        &BASE.replace(
            "fragments = [\"os.frag\"]",
            "fragments = [\"os.frag\"], externals = [\"ext-a\"]",
        ),
    );
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace(
            "fragments = [\"app.frag\"]",
            "fragments = [\"app.frag\"], externals = [\"ext-b\"]",
        ),
    );
    let app = dir.path().join("app/product.toml");
    let loaded = gaia_describe::Product::load(&app).expect("loads merged externals");
    let os = loaded.product.images[0].os.as_ref().expect("os");
    assert_eq!(os.externals.len(), 2);
    assert_eq!(os.externals[0].path(), dir.path().join("base/ext-a"));
    assert_eq!(os.externals[1].path(), dir.path().join("app/ext-b"));
    let base_digest_before = loaded.product.bases[0].digest.clone();
    let dl_before = loaded
        .wants()
        .into_iter()
        .find(|(k, _)| k == "sys.os.downloads")
        .expect("downloads want");

    // Changing a file inside the base external invalidates both base digest and downloads digest.
    write(dir.path(), "base/ext-a/external.mk", "# changed\n");
    let loaded2 = gaia_describe::Product::load(&app).expect("reloads after external change");
    assert_ne!(loaded2.product.bases[0].digest, base_digest_before);
    let dl_after = loaded2
        .wants()
        .into_iter()
        .find(|(k, _)| k == "sys.os.downloads")
        .expect("downloads want");
    assert_ne!(dl_after, dl_before);

    // An external on an image without an OS is refused.
    write(
        dir.path(),
        "app/product.toml",
        &APP.replace("name = \"sys\"", "name = \"plain\"")
            .replace("components = [\"d\"]\n", "")
            .replace("fragments = [\"app.frag\"]", "externals = [\"ext-b\"]"),
    );
    let err = read_error(&app);
    assert_eq!(err.key, "images[0].os.externals");
    assert!(err.message.contains("has no OS"), "{err}");
}
