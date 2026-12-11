//! The system a Buildroot make runs in.
//!
//! Buildroot compiles its host tools with the compiler, the linker and the C
//! library of the machine it runs on. Left to the machine, the same inputs
//! make other host tools on another machine, and on this one after an
//! update, under the same key.
//!
//! So every make runs in one pinned root filesystem, the same on every
//! machine: `gaia.os.buildroot.root` makes it from the Dockerfile in this
//! crate (`root/Dockerfile`), whose base image is pinned by digest and whose
//! packages are Debian's as of one date. The makes' steps take it as their
//! `root`, with its digest in their keys. Of the machine they see the
//! store's objects (read-only), their output directory, the downloads, the
//! compiler cache and no network.
//!
//! A step given no `root` (`GAIA_BUILDROOT_ROOT=machine`, for a machine that
//! has no podman) runs on the machine's own root, and its key has what the
//! machine compiles with instead ([`machine`]): another compiler is another
//! key.
use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, StepError, Store, Tool};
use gaia_types::{BuildrootHost, Tree};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const NAME: &str = "gaia.os.buildroot.root";
/// The root's Dockerfile, the whole of what it is made from.
const DOCKERFILE: &str = include_str!("../root/Dockerfile");

/// The root filesystem the makes run in, from this crate's Dockerfile: built
/// once, with podman, and kept in the store.
#[node(id = "gaia.os.buildroot.root", inputs(store, podman), outputs(rootfs))]
pub fn os_buildroot_root(store: &str, podman: &str, cx: &Ctx) -> Result<Tree, StepError> {
    let fail = |why: String| StepError::body(NAME, why);
    let at = Store::open(store).map_err(StepError::store(NAME))?;
    let scratch = at.scratch().map_err(StepError::store(NAME))?;
    let dir = scratch.path().join("context");
    std::fs::create_dir(&dir).map_err(|e| fail(e.to_string()))?;
    std::fs::write(dir.join("Dockerfile"), DOCKERFILE).map_err(|e| fail(e.to_string()))?;
    let context = at.path(&at.put_tree(&dir).map_err(StepError::store(NAME))?);
    let (rootfs, _) = gaia_source_oci::build(
        store,
        podman,
        &context.join("Dockerfile").display().to_string(),
        &context.display().to_string(),
        "",
        &Digest::of_bytes(DOCKERFILE.as_bytes()).to_string(),
        cx,
    )?;
    Ok(rootfs)
}

/// `host` for a step given `root`: its makes run there, and make is the
/// root's own. Unchanged without one.
pub fn rooted(
    store: &Store,
    host: &BuildrootHost,
    root: Option<&Tree>,
) -> Result<BuildrootHost, String> {
    let Some(root) = root else {
        return Ok(host.clone());
    };
    if host.bwrap.is_empty() {
        return Err("a Buildroot make in a root of its own needs bwrap (bubblewrap)".into());
    }
    let object = root
        .object
        .object_ref()
        .ok_or("the root the make runs in is not in the store")?;
    Ok(BuildrootHost {
        root: store.path(&object).display().to_string(),
        make: "/usr/bin/make".into(),
        taskset: "/usr/bin/taskset".into(),
        ..host.clone()
    })
}

/// `key` with what `host`'s makes compile with: their root's digest, or
/// what this machine has.
pub fn keyed(key: KeyBuilder, host: &BuildrootHost) -> KeyBuilder {
    match digest(host) {
        Some(digest) => key.input("root", digest),
        None => key.config("machine", this_machine()),
    }
}

/// What this machine compiles with, asked once.
fn this_machine() -> String {
    #[cfg(test)]
    if let Some(path) = tests::PATH.with_borrow(Clone::clone) {
        return machine(&path);
    }
    static MACHINE: OnceLock<String> = OnceLock::new();
    MACHINE.get_or_init(|| machine(crate::PATH)).clone()
}

/// The digest of the root `host`'s makes run in, the last part of its path.
fn digest(host: &BuildrootHost) -> Option<Digest> {
    Digest::parse(Path::new(&host.root).file_name()?.to_str()?)
}

/// The root's digest, or `machine`: what a person reads of it.
pub(crate) fn name(host: &BuildrootHost) -> String {
    digest(host).map_or_else(|| "machine".to_string(), |digest| digest.hex())
}

/// What the machine compiles host tools with, by the programs on `path`: each
/// compiler's and linker's version, and the C library's (`ldd`'s).
pub fn machine(path: &str) -> String {
    ["gcc", "g++", "as", "ld", "ldd"]
        .iter()
        .map(|name| {
            let found = path
                .split(':')
                .map(|dir| Path::new(dir).join(name))
                .find(|path| path.is_file());
            let said = found
                .and_then(|program| Command::new(program).arg("--version").output().ok())
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
                .unwrap_or_default();
            format!("{name}: {}\n", said.lines().next().unwrap_or("none"))
        })
        .collect()
}

/// The first words of a `bwrap` that runs a command on `root` (the machine's
/// own, when empty).
///
/// A root of its own is a fresh one with the `/usr` and `/etc` of `root`,
/// read-only, and its links into them (`/bin`): what programs are. Its other
/// directories are for what a machine keeps, and stay out, so the store's
/// objects, which `root` is one of, can be where they are outside.
pub fn mounts(bwrap: &str, root: &str) -> Vec<String> {
    let mut words: Vec<String> = vec![bwrap.into()];
    let mut push = |parts: &[&dyn std::fmt::Display]| {
        words.extend(parts.iter().map(ToString::to_string));
    };
    if root.is_empty() {
        push(&[&"--dev-bind", &"/", &"/"]);
        return words;
    }
    push(&[&"--unshare-net", &"--tmpfs", &"/"]);
    let mut entries: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for entry in entries {
        let name = entry.file_name().unwrap_or_default().to_string_lossy();
        match std::fs::read_link(&entry) {
            Ok(target) => push(&[&"--symlink", &target.display(), &format!("/{name}")]),
            Err(_) if matches!(&*name, "usr" | "etc") => {
                push(&[&"--ro-bind", &entry.display(), &format!("/{name}")]);
            }
            Err(_) => {}
        }
    }
    push(&[&"--proc", &"/proc", &"--dev", &"/dev"]);
    push(&[&"--dir", &"/tmp", &"--dir", &"/var/tmp"]);
    // `<store>/objects/tree/<2 hex>/<digest>`.
    if let Some(objects) = Path::new(root).ancestors().nth(3) {
        push(&[&"--ro-bind", &objects.display(), &objects.display()]);
    }
    words
}

/// `tool`, a `bwrap` that starts with the [`mounts`] of `root`.
pub fn kept(tool: Tool, root: &str) -> Tool {
    if root.is_empty() {
        tool.host_root()
    } else {
        tool.own_root()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;

    thread_local! {
        /// Where a test's machine has its compilers.
        pub(super) static PATH: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// The keys of the host tools, and of a step over the configuration, on
    /// a machine with the programs of `path`.
    fn keys(host: &BuildrootHost, path: &str) -> [String; 2] {
        PATH.set(Some(path.into()));
        let prepared = crate::prepared_for_test(Vec::new(), Vec::new());
        let config = gaia_types::OsConfig::default();
        let keys = [
            crate::host::seed_key(&prepared, host, "host-dtc", "values"),
            prepared.key("test", 1, &config, host),
        ]
        .map(|key| key.finish().0.hex());
        PATH.set(None);
        keys
    }

    /// A directory with a `gcc` that says it is `version`.
    fn compiler(dir: &Path, version: &str) -> String {
        std::fs::create_dir(dir).expect("mkdir");
        let gcc = dir.join("gcc");
        std::fs::write(&gcc, format!("#!/bin/sh\necho 'gcc (GNU) {version}'\n")).expect("write");
        std::fs::set_permissions(&gcc, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        dir.display().to_string()
    }

    /// The same step on the machine's own root, under two compilers: two keys.
    #[test]
    fn two_compilers_are_two_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = crate::place::tests::host("/usr/bin/bwrap");
        let before = compiler(&dir.path().join("a"), "16.2.1 20260819");
        let after = compiler(&dir.path().join("b"), "16.2.1 20261029");
        let said = machine(&before);
        assert!(said.contains("gcc: gcc (GNU) 16.2.1 20260819\n"), "{said}");
        assert!(said.contains("ld: none\n"), "{said}");
        let (one, other) = (keys(&host, &before), keys(&host, &after));
        assert_ne!(one[0], other[0], "the host tools");
        assert_ne!(one[1], other[1], "the configuration's steps");
        assert_eq!(one, keys(&host, &before));
    }

    /// In a root, the machine's compiler is in no key, and the root is.
    #[test]
    fn a_root_takes_the_machines_place_in_the_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let before = compiler(&dir.path().join("a"), "15");
        let after = compiler(&dir.path().join("b"), "16");
        let root = |byte: &[u8]| BuildrootHost {
            root: format!("/store/objects/tree/ab/{}", Digest::of_bytes(byte).hex()),
            ..crate::place::tests::host("/usr/bin/bwrap")
        };
        let one = keys(&root(b"a"), &before);
        assert_eq!(one, keys(&root(b"a"), &after));
        let other = keys(&root(b"b"), &before);
        assert_ne!(one[0], other[0], "the host tools");
        assert_ne!(one[1], other[1], "the configuration's steps");
    }

    /// What a command sees of a root of its own: its entries read-only, the
    /// store's objects where they are, and no network.
    #[test]
    fn a_root_is_bound_read_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let objects = dir.path().join("objects");
        let root = objects.join("tree/ab/abcd");
        std::fs::create_dir_all(root.join("usr")).expect("mkdir");
        for dir in ["etc", "mnt", "proc", "var"] {
            std::fs::create_dir(root.join(dir)).expect("mkdir");
        }
        std::os::unix::fs::symlink("usr/bin", root.join("bin")).expect("link");
        let words = mounts("/usr/bin/bwrap", &root.display().to_string()).join(" ");
        let (root, objects) = (root.display(), objects.display());
        assert_eq!(
            words,
            format!(
                "/usr/bin/bwrap --unshare-net --tmpfs / --symlink usr/bin /bin \
                 --ro-bind {root}/etc /etc --ro-bind {root}/usr /usr \
                 --proc /proc --dev /dev --dir /tmp --dir /var/tmp \
                 --ro-bind {objects} {objects}"
            )
        );
    }
}
