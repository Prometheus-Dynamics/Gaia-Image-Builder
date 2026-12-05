//! `gaia.build.rust.vendor`: the crates a source's `Cargo.lock` names, as
//! the tree `gaia.build.rust` builds from offline.
//!
//! This is a fetch, like a source step: it runs the toolchain's own
//! `cargo vendor --locked` on this host, with the network. Cargo checks
//! every crate against the checksum `Cargo.lock` records, and a git
//! dependency is taken at the commit `Cargo.lock` records, so the tree is a
//! function of `Cargo.lock`. The key is that file's digest and cargo's
//! version: a source change that leaves `Cargo.lock` alone fetches nothing.
//!
//! The tree is what `cargo vendor` writes (one directory per crate), plus
//! `.cargo-config.toml`: the source replacement cargo prints, with the
//! tree's place inside the build sandbox. `gaia.build.rust` uses that file,
//! so git dependencies are replaced as well as crates.io's.
//!
//! A toolchain that has the standard library's source (`rust-src`) has the
//! crates that library itself needs beside it, `library/vendor`. They are
//! added to the tree, so a build with `build_std` finds them offline: cargo
//! resolves the library's own workspace through the same source
//! replacement. The key then takes the library's `Cargo.lock` as well.

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store, Stream, Tool};
use gaia_store::file_digest;
use gaia_types::Tree;
use std::path::Path;
use std::sync::{Arc, Mutex};

const NAME: &str = "gaia.build.rust.vendor";
/// The source replacement, in the vendored tree. Cargo skips a dot file in
/// a directory source.
pub(crate) const CONFIG: &str = ".cargo-config.toml";
/// What the directory's place is written as before it is known.
const PLACE: &str = "@vendor@";
/// In a sysroot with the standard library's source: the crates that library
/// needs, one directory each as `cargo vendor --versioned-dirs` names them,
/// and the lock file that pins them.
const STD_CRATES: &str = "lib/rustlib/src/rust/library/vendor";
const STD_LOCK: &str = "lib/rustlib/src/rust/library/Cargo.lock";
/// The source replacement `cargo vendor` prints, for a tree it printed none
/// for (a workspace with no dependencies) that has the library's crates.
const REPLACEMENT: &str = "[source.crates-io]\nreplace-with = \"vendored-sources\"\n\n[source.vendored-sources]\ndirectory = \"@vendor@\"\n";

/// The crates `source`'s `Cargo.lock` names, fetched by the cargo of
/// `toolchain` (a stored sysroot: `gaia.build.rust.toolchain`'s).
#[node(
    id = "gaia.build.rust.vendor",
    inputs(store, toolchain, source),
    outputs(vendor)
)]
pub fn vendor(store: &str, toolchain: Tree, source: Tree, cx: &Ctx) -> Result<Tree, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |message: String| StepError::body(NAME, message);
    let toolchain = toolchain
        .object
        .object_ref()
        .map(|object| store.path(&object))
        .ok_or_else(|| fail("the toolchain is not in the store".into()))?;
    let object = source
        .object
        .object_ref()
        .ok_or_else(|| fail("the source is not in the store".into()))?;
    let source_dir = store.path(&object);
    let lock = source_dir.join("Cargo.lock");
    if !lock.is_file() {
        return Err(fail(
            "the source has no Cargo.lock: commit it, so what is built is what its own tests built"
                .into(),
        ));
    }
    let cargo = toolchain.join("bin/cargo");
    if !cargo.is_file() {
        return Err(fail(format!("no cargo at {}", cargo.display())));
    }
    let version = std::process::Command::new(&cargo)
        .arg("-V")
        .env_clear()
        .output()
        .map_err(|e| fail(format!("cargo -V: {e}")))?;
    let lock_digest = file_digest(&lock).map_err(|e| fail(format!("Cargo.lock: {e}")))?;
    let mut key = KeyBuilder::new(NAME, 1)
        .config("cargo", String::from_utf8_lossy(&version.stdout).trim())
        .input("Cargo.lock", lock_digest);
    // The standard library's crates, when the toolchain has them: a
    // toolchain without them has the key it had.
    let std_crates = toolchain.join(STD_CRATES);
    let std_crates = std_crates.is_dir().then_some(std_crates);
    if std_crates.is_some() {
        let std_lock = file_digest(&toolchain.join(STD_LOCK))
            .map_err(|e| fail(format!("the standard library's Cargo.lock: {e}")))?;
        key = key.input("the standard library's Cargo.lock", std_lock);
    }
    let key = key.finish();
    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[("vendor", Path::new("vendor"))],
        |work| {
            let dir = work.dir().to_path_buf();
            let out = dir.join("vendor");
            let home = dir.join("cargo-home");
            std::fs::create_dir_all(&home).map_err(|e| fail(e.to_string()))?;
            let printed = Arc::new(Mutex::new(String::new()));
            let sink = printed.clone();
            let tool = Tool::new(&cargo)
                .args(["vendor", "--locked", "--versioned-dirs", "--manifest-path"])
                .arg(source_dir.join("Cargo.toml"))
                .arg(&out)
                .env("CARGO_HOME", home.display().to_string())
                .env("HOME", dir.display().to_string())
                .env("PATH", format!("{}/bin:/usr/bin:/bin", toolchain.display()))
                .env("CARGO_TERM_COLOR", "never")
                .env("CARGO_NET_GIT_FETCH_WITH_CLI", "false")
                .on_line(move |stream, line| {
                    if stream == Stream::Stdout
                        && let Ok(mut text) = sink.lock()
                    {
                        text.push_str(line);
                        text.push('\n');
                    }
                });
            work.run(&tool)?;
            // A workspace with no dependencies vendors nothing.
            std::fs::create_dir_all(&out).map_err(|e| fail(e.to_string()))?;
            let printed = printed.lock().map(|text| text.clone()).unwrap_or_default();
            let mut config = config_for(&printed, &out);
            if let Some(std_crates) = &std_crates {
                add_crates(std_crates, &out).map_err(fail)?;
                if config.trim().is_empty() {
                    config = REPLACEMENT.to_string();
                }
            }
            std::fs::write(out.join(CONFIG), config).map_err(|e| fail(e.to_string()))?;
            std::fs::remove_dir_all(&home).map_err(|e| fail(e.to_string()))
        },
    )?;
    Ok(Tree {
        object: made.outputs["vendor"].into(),
        entries: Vec::new(),
    })
}

/// Adds each crate directory of `from` to the vendored tree `out`. One
/// `out` already has under the same name is the same crate at the same
/// version (the name is `<crate>-<version>`), and is left as it is.
fn add_crates(from: &Path, out: &Path) -> Result<(), String> {
    let io = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let mut entries: Vec<_> = std::fs::read_dir(from)
        .map_err(|e| io(from, e))?
        .collect::<Result<_, _>>()
        .map_err(|e| io(from, e))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let (src, dst) = (entry.path(), out.join(entry.file_name()));
        if src.is_dir() && !dst.exists() {
            copy_dir(&src, &dst)?;
        }
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    let io = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    std::fs::create_dir_all(to).map_err(|e| io(to, e))?;
    for entry in std::fs::read_dir(from).map_err(|e| io(from, e))? {
        let entry = entry.map_err(|e| io(from, e))?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if entry.file_type().map_err(|e| io(&src, e))?.is_dir() {
            copy_dir(&src, &dst)?;
        } else {
            gaia_store::copy_file(&src, &dst).map_err(|e| io(&src, e))?;
        }
    }
    Ok(())
}

/// What `cargo vendor` printed, with the directory it wrote to as `@vendor@`.
fn config_for(printed: &str, out: &Path) -> String {
    printed.replace(&out.display().to_string(), PLACE)
}

/// The vendored tree's own source replacement, with the tree at `at`.
/// None for a tree with no such file (one made by hand).
pub(crate) fn config_in(vendor: &Path, at: &str) -> Option<String> {
    std::fs::read_to_string(vendor.join(CONFIG))
        .ok()
        .map(|text| text.replace(PLACE, at))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_printed_config_names_the_tree_by_its_place_in_the_sandbox() {
        let printed = "[source.crates-io]\nreplace-with = \"vendored-sources\"\n\n[source.vendored-sources]\ndirectory = \"/s/scratch/1/vendor\"\n";
        let config = config_for(printed, Path::new("/s/scratch/1/vendor"));
        assert!(config.contains("directory = \"@vendor@\""), "{config}");
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(CONFIG), &config).expect("write");
        let used = config_in(dir.path(), "/vendor").expect("a config");
        assert!(used.contains("directory = \"/vendor\""), "{used}");
        assert!(used.contains("[source.crates-io]"));
        assert_eq!(config_in(Path::new("/nonexistent"), "/vendor"), None);
    }

    /// The standard library's crates are added beside the source's own; one
    /// the source already vendored at that version is kept as it is.
    #[test]
    fn the_standard_librarys_crates_are_added_and_one_already_there_is_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let write = |path: &str, text: &str| {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, text).expect("write");
        };
        write("std/cfg-if-1.0.4/Cargo.toml", "std's");
        write("std/hashbrown-0.16.1/src/lib.rs", "hashbrown");
        write("std/hashbrown-0.16.1/.cargo-checksum.json", "{}");
        write("out/cfg-if-1.0.4/Cargo.toml", "the source's");
        write("out/.cargo-config.toml", "config");
        add_crates(&dir.path().join("std"), &dir.path().join("out")).expect("added");
        let read = |path: &str| std::fs::read_to_string(dir.path().join(path)).expect(path);
        assert_eq!(read("out/cfg-if-1.0.4/Cargo.toml"), "the source's");
        assert_eq!(read("out/hashbrown-0.16.1/src/lib.rs"), "hashbrown");
        assert_eq!(read("out/hashbrown-0.16.1/.cargo-checksum.json"), "{}");
        let used = config_in(dir.path(), "/vendor");
        assert_eq!(used, None);
        std::fs::write(dir.path().join(CONFIG), REPLACEMENT).expect("write");
        let used = config_in(dir.path(), "/vendor").expect("a config");
        assert!(used.contains("directory = \"/vendor\""), "{used}");
    }
}
