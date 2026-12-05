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
//! A git dependency's repository may be on this machine: a clone named for
//! its URL (`--git-local URL=PATH`, the user config's `[git.local]`), as a
//! component's own git source may be. The commit `Cargo.lock` records is
//! then taken from the first such clone that has it, by this machine's git
//! with no credentials and no user configuration, and from the URL when
//! none has. A repository the URL does not give without credentials (a
//! private one) is vendored this way. The tree is the same wherever the
//! commit came from, so the clones are not in the key.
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
///
/// `git_local` is the clones on this machine by the URL each is of: a JSON
/// object, each URL with its paths in the order they are asked. Empty or
/// absent, every git dependency is fetched from its URL.
#[node(
    id = "gaia.build.rust.vendor",
    inputs(store, toolchain, source, git_local),
    outputs(vendor)
)]
pub fn vendor(
    store: &str,
    toolchain: Tree,
    source: Tree,
    git_local: Option<&String>,
    cx: &Ctx,
) -> Result<Tree, StepError> {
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
    let lock_text = std::fs::read_to_string(&lock).map_err(|e| fail(format!("Cargo.lock: {e}")))?;
    let locked = locked_git(&lock_text);
    let clones =
        clones_for(&locked, git_local.map(String::as_str).unwrap_or_default()).map_err(fail)?;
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
            let mut tool = Tool::new(&cargo)
                .args(["vendor", "--locked", "--versioned-dirs", "--manifest-path"])
                .arg(source_dir.join("Cargo.toml"))
                .arg(&out)
                .env("CARGO_HOME", home.display().to_string())
                .env("HOME", dir.display().to_string())
                .env("PATH", format!("{}/bin:/usr/bin:/bin", toolchain.display()))
                .env("CARGO_TERM_COLOR", "never")
                .env(
                    "CARGO_NET_GIT_FETCH_WITH_CLI",
                    if clones.is_empty() { "false" } else { "true" },
                );
            // Cargo's own git cannot be told that a URL is a clone here;
            // git can, by its configuration, given in the environment.
            for (name, value) in git_env(&clones, locked.keys()) {
                tool = tool.env(&name, value);
            }
            let tool = tool.on_line(move |stream, line| {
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

/// The git dependencies `Cargo.lock` records: each repository's URL with
/// the commits taken from it (`source = "git+<url>?...#<commit>"`).
fn locked_git(lock: &str) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut found: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for line in lock.lines() {
        let Some(source) = line
            .trim()
            .strip_prefix("source = \"git+")
            .and_then(|rest| rest.strip_suffix('"'))
        else {
            continue;
        };
        let Some((before, commit)) = source.rsplit_once('#') else {
            continue;
        };
        let url = before.split('?').next().unwrap_or(before).to_string();
        let commits = found.entry(url).or_default();
        if !commits.iter().any(|c| c == commit) {
            commits.push(commit.to_string());
        }
    }
    found
}

/// For each locked repository that `git_local` (a JSON object: URL to paths)
/// names clones for: the first clone that has every commit taken from it.
/// A repository none of whose clones has them is left to its URL.
fn clones_for(
    locked: &std::collections::BTreeMap<String, Vec<String>>,
    git_local: &str,
) -> Result<Vec<(String, String)>, String> {
    if git_local.trim().is_empty() {
        return Ok(Vec::new());
    }
    let given: std::collections::BTreeMap<String, Vec<String>> = serde_json::from_str(git_local)
        .map_err(|e| format!("git_local is not a JSON object of URL to paths: {e}"))?;
    let mut clones = Vec::new();
    for (url, commits) in locked {
        let Some(paths) = given.get(url) else {
            continue;
        };
        let has_all = |path: &String| {
            commits.iter().all(|commit| {
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(path)
                    .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
            })
        };
        if let Some(path) = paths.iter().find(|path| has_all(path)) {
            clones.push((url.clone(), path.clone()));
        }
    }
    Ok(clones)
}

/// Git's configuration for a fetch that takes each of `clones` (URL, path)
/// in place of its URL: no system or user configuration, no prompt, and a
/// commit asked for by its id given by a clone whatever its branches are.
/// Nothing when there is no clone.
///
/// Git replaces the start of a URL, so a clone's URL would also stand for
/// every longer one (`…/lib` for `…/lib-tools`). Each of `locked`, the
/// URLs `Cargo.lock` names, that has no clone is therefore given as itself:
/// the longest start is the one git takes.
fn git_env<'a>(
    clones: &[(String, String)],
    locked: impl Iterator<Item = &'a String>,
) -> Vec<(String, String)> {
    if clones.is_empty() {
        return Vec::new();
    }
    let mut config: Vec<(String, String)> = clones
        .iter()
        .map(|(url, path)| (format!("url.{path}.insteadOf"), url.clone()))
        .collect();
    for url in locked {
        if !clones.iter().any(|(cloned, _)| cloned == url) {
            config.push((format!("url.{url}.insteadOf"), url.clone()));
        }
    }
    config.push(("uploadpack.allowAnySHA1InWant".into(), "true".into()));
    let mut env = vec![
        ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
        ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
        ("GIT_CONFIG_COUNT".to_string(), config.len().to_string()),
    ];
    for (n, (key, value)) in config.into_iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{n}"), key));
        env.push((format!("GIT_CONFIG_VALUE_{n}"), value));
    }
    env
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

    #[test]
    fn the_locks_git_sources_are_read_and_a_clone_is_git_configuration() {
        let lock = "[[package]]\nname = \"a\"\nversion = \"0.1.0\"\nsource = \"git+https://example.org/org/a.git?rev=1111#1111\"\n\n[[package]]\nname = \"b\"\nversion = \"0.1.0\"\nsource = \"git+https://example.org/org/a.git?rev=1111#1111\"\n\n[[package]]\nname = \"c\"\nversion = \"1.0.0\"\nsource = \"git+https://example.org/org/c?branch=main#2222\"\n\n[[package]]\nname = \"d\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
        let locked = locked_git(lock);
        assert_eq!(
            locked.clone().into_iter().collect::<Vec<_>>(),
            [
                (
                    "https://example.org/org/a.git".to_string(),
                    vec!["1111".to_string()]
                ),
                (
                    "https://example.org/org/c".to_string(),
                    vec!["2222".to_string()]
                ),
            ]
        );
        assert!(git_env(&[], locked.keys()).is_empty());
        let env = git_env(
            &[("https://example.org/org/a.git".into(), "/clones/a".into())],
            locked.keys(),
        );
        let get = |name: &str| {
            env.iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str())
                .unwrap_or_else(|| panic!("no {name}"))
        };
        assert_eq!(get("GIT_CONFIG_COUNT"), "3");
        assert_eq!(get("GIT_CONFIG_KEY_0"), "url./clones/a.insteadOf");
        assert_eq!(get("GIT_CONFIG_VALUE_0"), "https://example.org/org/a.git");
        // The URL with no clone stands for itself.
        assert_eq!(
            get("GIT_CONFIG_KEY_1"),
            "url.https://example.org/org/c.insteadOf"
        );
        assert_eq!(get("GIT_CONFIG_VALUE_1"), "https://example.org/org/c");
        assert_eq!(get("GIT_CONFIG_KEY_2"), "uploadpack.allowAnySHA1InWant");
        assert_eq!(get("GIT_CONFIG_GLOBAL"), "/dev/null");
        assert_eq!(get("GIT_TERMINAL_PROMPT"), "0");
        // No clone is given: nothing is asked of git.
        assert_eq!(clones_for(&locked_git(lock), "").expect("none"), []);
        let why = clones_for(&locked_git(lock), "[1]").expect_err("not an object");
        assert!(why.contains("git_local is not a JSON object"), "{why}");
    }

    /// A clone named for one URL does not stand for a longer URL that
    /// starts the same: git is asked, with the configuration the step gives
    /// it, for a repository whose URL only begins like the cloned one.
    #[test]
    fn a_clone_does_not_stand_for_a_longer_url() {
        let dir = tempfile::tempdir().expect("tempdir");
        let remote = dir.path().join("remote/lib-tools");
        std::fs::create_dir_all(&remote).expect("mkdir");
        let git = |args: &[&str], env: &[(String, String)]| {
            let mut command = std::process::Command::new("git");
            command
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1");
            for (name, value) in env {
                command.env(name, value);
            }
            command.output().expect("git")
        };
        let made = git(
            &[
                "-C",
                &remote.display().to_string(),
                "-c",
                "user.name=gaia",
                "-c",
                "user.email=gaia@example.invalid",
                "-c",
                "init.defaultBranch=main",
                "init",
                "--quiet",
            ],
            &[],
        );
        assert!(made.status.success());
        let cloned = format!("file://{}/remote/lib", dir.path().display());
        let longer = format!("{cloned}-tools");
        let clones = [(
            cloned.clone(),
            dir.path().join("clones/lib").display().to_string(),
        )];
        let locked = [cloned, longer.clone()];
        let asked = git(&["ls-remote", &longer], &git_env(&clones, locked.iter()));
        assert!(
            asked.status.success(),
            "{}",
            String::from_utf8_lossy(&asked.stderr)
        );
        // Without the longer URL given as itself, the clone's path is put
        // at its start, and there is no such repository.
        let asked = git(
            &["ls-remote", &longer],
            &git_env(&clones, locked[..1].iter()),
        );
        assert!(!asked.status.success());
        let why = String::from_utf8_lossy(&asked.stderr).to_string();
        assert!(why.contains("clones/lib-tools"), "{why}");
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
