//! What keeps a tool from writing into the store's objects.
//!
//! An object is named by its content, and the next step that takes it trusts
//! the name. A tool runs with the paths of objects in its arguments and, for
//! some, its working directory inside one, so one that writes beside its
//! source (a `make` that makes its download directory there) changes what
//! every later build is made from. So a tool runs in a Landlock domain that
//! may write anywhere it could before, but not below `objects/`: the write
//! fails, whatever the object's own mode, and reading is as it was.
//!
//! A Landlock domain is a list of what is allowed, so it is made of
//! everything beside the path to `objects/`: for each directory from `/`
//! down to it, every entry but the one on that path. So a tool also cannot
//! add an entry to one of those directories themselves, the store's parents,
//! which no step has a reason to: it writes in its output directory. One kind
//! of parent a tool does add to: a directory for everyone's temporary files,
//! such as `/tmp`. A store below one is a passing one, and is not guarded.
//!
//! The domain is the thread's that starts the tool, and its children's. It
//! mounts nothing, so a tool that does (`bwrap`, `podman`) is not run in one:
//! its own read-only binds keep the objects (see [`crate::Tool::own_root`]
//! and [`crate::Tool::host_root`]). A kernel without Landlock runs the tool
//! without it.

use landlock::{ABI, AccessFs, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr};
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

/// The kernel interface asked for: the writes it knows, and no later one
/// that an older kernel would not enforce. Truncation is in it.
const INTERFACE: ABI = ABI::V3;

/// Starts `command` so that it, and everything it starts, cannot write
/// below `objects`.
pub(crate) fn spawn(command: &mut Command, objects: &Path) -> io::Result<Child> {
    // A thread of its own takes the domain, so nothing else of this process
    // is in it. The child is the process's all the same.
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                close(objects)?;
                command.spawn()
            })
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the thread that starts the tool died")))
    })
}

/// Puts this thread in a domain that cannot write below `objects`.
fn close(objects: &Path) -> io::Result<()> {
    let objects = std::fs::canonicalize(objects)?;
    if objects.ancestors().any(for_everyone) {
        return Ok(());
    }
    let writes = AccessFs::from_write(INTERFACE);
    let on_file = writes & AccessFs::from_file(INTERFACE);
    let mut domain = Ruleset::default()
        .handle_access(writes)
        .and_then(Ruleset::create)
        .map_err(io::Error::other)?;
    for path in beside(&objects)?.into_iter().chain(job_pipes()) {
        let Some((opened, directory)) = open(&path) else {
            continue;
        };
        let allowed = if directory { writes } else { on_file };
        domain = domain
            .add_rule(PathBeneath::new(opened, allowed))
            .map_err(io::Error::other)?;
    }
    domain.restrict_self().map_err(io::Error::other)?;
    Ok(())
}

/// Whether anyone may make a file in `directory` and only its owner remove
/// it: a place for temporary files.
fn for_everyone(directory: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(directory)
        .is_ok_and(|meta| meta.is_dir() && meta.permissions().mode() & 0o1002 == 0o1002)
}

/// `path` opened for a rule, and whether it is a directory. `None` for what
/// cannot be opened, which the tool cannot open either, and for what has no
/// name in a file system, which takes no rule. What was opened is asked, not
/// the path: it may be another thing by now, as a number in `/proc/self/fd`
/// is when a thread closes one file and opens the next.
fn open(path: &Path) -> Option<(PathFd, bool)> {
    let opened = PathFd::new(path).ok()?;
    let name = format!("/proc/self/fd/{}", opened.as_fd().as_raw_fd());
    if !std::fs::read_link(&name).ok()?.is_absolute() {
        return None;
    }
    let directory = std::fs::metadata(&name).ok()?.is_dir();
    Some((opened, directory))
}

/// The named pipes this process has open, by the names a tool opens them by:
/// a job pool's (see [`crate::jobs::Pool::fifo`]), whose own name is gone
/// from its directory, so no directory's rule covers it.
fn job_pipes() -> Vec<PathBuf> {
    use std::os::unix::fs::FileTypeExt;
    std::fs::read_dir("/proc/self/fd")
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            // A pipe without a name is `pipe:[…]`, and needs no rule.
            std::fs::read_link(path).is_ok_and(|to| to.is_absolute())
                && std::fs::metadata(path).is_ok_and(|meta| meta.file_type().is_fifo())
        })
        .collect()
}

/// Every entry, of every directory from `/` to `path`'s own, that is not on
/// the way to `path`. A link is left out: where it goes is under another
/// entry, or under `path`.
fn beside(path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for on_the_way in path.ancestors() {
        let Some(parent) = on_the_way.parent() else {
            continue;
        };
        // One that cannot be listed allows nothing beside the way.
        for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
            let link = entry.file_type().is_ok_and(|kind| kind.is_symlink());
            if entry.path() != on_the_way && !link {
                found.push(entry.path());
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beside_a_path_is_everything_but_the_way_to_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("path");
        for made in ["store/objects/tree", "store/scratch", "other"] {
            std::fs::create_dir_all(root.join(made)).expect("mkdir");
        }
        std::fs::write(root.join("file"), "f").expect("file");
        std::os::unix::fs::symlink("store/objects", root.join("link")).expect("link");
        let found = beside(&root.join("store/objects")).expect("beside");
        let mut here: Vec<_> = found.iter().filter(|p| p.starts_with(&root)).collect();
        here.sort();
        assert_eq!(
            here,
            [
                &root.join("file"),
                &root.join("other"),
                &root.join("store/scratch")
            ]
        );
        assert!(found.contains(&PathBuf::from("/usr")));
        assert!(
            !found.iter().any(|p| root.starts_with(p)),
            "no directory the objects are below: {found:?}"
        );
    }

    /// A number in `/proc/self/fd` that was a job pool's pipe when listed
    /// and is another thread's by the time it is opened: no rule, where one
    /// failed and the tool with it.
    #[test]
    fn a_pipe_without_a_name_takes_no_rule() {
        let (read, _write) = std::io::pipe().expect("pipe");
        let path = format!("/proc/self/fd/{}", read.as_raw_fd());
        assert!(PathFd::new(&path).is_ok(), "it opens");
        assert!(open(Path::new(&path)).is_none());
        assert!(open(Path::new("/usr")).is_some_and(|(_, directory)| directory));
        assert!(open(Path::new("/dev/null")).is_some_and(|(_, directory)| !directory));
    }
}
