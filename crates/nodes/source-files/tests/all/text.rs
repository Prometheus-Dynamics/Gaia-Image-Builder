//! `gaia.source.text`: a text Gaia carries as a one-file tree under its
//! name, keyed on the text and the name.

use gaia_source_files::source_text;
use gaia_step::Ctx;
use gaia_store::Store;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn stored(root: &Path, text: &str, name: &str) -> std::path::PathBuf {
    let tree = source_text(
        &root.join("store").display().to_string(),
        text,
        name,
        &Ctx::new(),
    )
    .expect("stores");
    let object = tree.object.object_ref().expect("object");
    Store::open(root.join("store"))
        .expect("store")
        .path(&object)
}

#[test]
fn the_text_is_one_file_in_the_tree_under_its_name() {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = stored(root.path(), "CONFIG_A=y\n", "a.fragment");
    let names: Vec<String> = std::fs::read_dir(&dir)
        .expect("tree")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["a.fragment"]);
    let file = dir.join("a.fragment");
    assert_eq!(
        std::fs::read_to_string(&file).expect("text"),
        "CONFIG_A=y\n"
    );
    let mode = std::fs::metadata(&file).expect("meta").permissions().mode() & 0o7777;
    assert_eq!(mode, 0o644);
    // Another text, or another name, is another tree.
    assert_ne!(stored(root.path(), "CONFIG_A=n\n", "a.fragment"), dir);
    assert_ne!(stored(root.path(), "CONFIG_A=y\n", "b.fragment"), dir);
    assert_eq!(stored(root.path(), "CONFIG_A=y\n", "a.fragment"), dir);
}

#[test]
fn a_name_with_a_slash_is_refused() {
    let root = tempfile::tempdir().expect("tempdir");
    let error = source_text(
        &root.path().join("store").display().to_string(),
        "x",
        "../x",
        &Ctx::new(),
    )
    .expect_err("refused");
    assert!(error.to_string().contains("is not a file name"), "{error}");
}
