//! A git source's `objects`: read on a component's git source, off unless
//! written, and refused on other kinds and on a board.

use gaia_describe::{Board, Component, Source};

fn write(dir: &std::path::Path, path: &str, text: &str) -> std::path::PathBuf {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&path, text).expect("write");
    path
}

fn component(source: &str) -> Result<Component, gaia_describe::Error> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write(
        dir.path(),
        "c/component.toml",
        &format!(
            "version = 1\nname = \"c\"\n[sources.src]\npath = \"src\"\n[sources.dep]\n{source}\n[sources.root]\npath = \"root\"\n[build]\nbuilder = \"make\"\nsource = \"src\"\n"
        ),
    );
    Component::read(&path)
}

#[test]
fn a_git_source_reads_objects_and_is_without_them_unless_written() {
    let read = |text: &str| match component(text).expect("reads").sources["dep"].clone() {
        Source::Git { objects, .. } => objects,
        other => panic!("a git source: {other:?}"),
    };
    assert!(read(
        "git = \"https://example.org/dep.git\"\nref = \"main\"\nobjects = true"
    ));
    assert!(!read(
        "git = \"https://example.org/dep.git\"\nref = \"main\"\nobjects = false"
    ));
    assert!(!read(
        "git = \"https://example.org/dep.git\"\nref = \"main\""
    ));
}

#[test]
fn objects_on_another_kind_are_refused() {
    for source in [
        "download = \"https://example.org/a.tar\"\nobjects = true",
        "path = \"dep\"\nobjects = true",
        "image = \"registry.example/x:1\"\nobjects = true",
    ] {
        let error = component(source).expect_err("refused");
        println!("{error}");
        assert!(
            error.message.contains("only a git source has `objects`"),
            "{error}"
        );
    }
}

#[test]
fn objects_on_a_boards_source_are_refused_at_their_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write(
        dir.path(),
        "b/board.toml",
        "version = 1\nname = \"b\"\n[target]\narch = \"aarch64\"\n[sources.x]\ngit = \"u\"\nref = \"v\"\nobjects = true\n",
    );
    let error = Board::read(path).expect_err("refused");
    println!("{error}");
    assert_eq!(error.key, "sources.x.objects", "{error}");
}
