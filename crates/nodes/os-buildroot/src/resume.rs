//! Resume: a Buildroot make on the store's disk keeps its output directory
//! when its step fails or is killed, and the next build of the same inputs
//! continues it.
//!
//! A make runs in RAM when it fits (see `gaia_store::Store::scratch_for`),
//! which is the faster place, and a RAM directory does not outlive its step:
//! such a build is not resumable, and the next one says so
//! (`not resumable: built in RAM`). A make on the disk runs in a directory
//! kept beside the store's steps, named by the step's key
//! (`buildroot-resume/<key>/out`), so only a build of the very same inputs
//! ever continues it. Its leftovers are removed when the output is built
//! with another key (a lock or config change), and when it succeeds.
//!
//! A kept directory is continued when it was configured (`.gaia-configured`
//! holds the resolved config): a make that was killed has the packages it
//! was in the middle of removed and built again from the start, by
//! [`crate::interrupted`]'s rules, and one that stopped with an error goes
//! on from Buildroot's stamps. The mark is taken away once the make has
//! succeeded, before what follows moves the trees out: a step killed after
//! that starts fresh.

use crate::interrupted;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The store's directory of kept make directories.
pub(crate) const DIR: &str = "buildroot-resume";
/// In a kept output directory: the resolved config, once configured.
const CONFIGURED: &str = ".gaia-configured";

/// The kept directory of one build's key, for one output.
pub(crate) struct Kept {
    base: PathBuf,
    key: String,
    /// The output's last attempted key.
    attempt: PathBuf,
}

/// Where a make starts.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// In an empty directory. `lost_in_ram`: the last build of these inputs
    /// ran in RAM and did not finish.
    Fresh { lost_in_ram: bool },
    /// In the kept directory of the last build of these inputs, configured
    /// with `resolved`. `redone`: the packages of a killed make built again
    /// from the start.
    Resumed {
        resolved: String,
        killed: bool,
        redone: Vec<String>,
    },
}

impl Kept {
    /// The kept directory of `key` in the store at `root`, for the output
    /// whose build record is `record` (see `crate::rebuild::record_path`).
    pub fn new(root: &Path, record: &Path, key: &gaia_step::StepKey) -> Self {
        let base = root.join(DIR);
        let stem = record
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        Kept {
            attempt: base.join(format!("{stem}.attempt")),
            key: key.0.hex(),
            base,
        }
    }

    fn dir(&self) -> PathBuf {
        self.base.join(&self.key)
    }

    fn ram_mark(&self) -> PathBuf {
        self.base.join(format!("{}.ram", self.key))
    }

    /// Before a build of this key: what the output's build of another key
    /// left is removed (the inputs changed), and this key is the output's
    /// attempt.
    pub fn begin(&self) -> io::Result<()> {
        fs::create_dir_all(&self.base)?;
        if let Ok(old) = fs::read_to_string(&self.attempt) {
            let old = old.trim();
            let named = old.len() == 64 && old.bytes().all(|b| b.is_ascii_hexdigit());
            if named && old != self.key {
                remove_dir(&self.base.join(old))?;
                remove_file(&self.base.join(format!("{old}.ram")))?;
            }
        }
        let temp = self
            .base
            .join(format!(".attempt.{}.{}", std::process::id(), unique()));
        fs::write(&temp, &self.key)?;
        fs::rename(&temp, &self.attempt)
    }

    /// Where the make of a build whose work directory is `work` runs, and
    /// how it starts. `ram_root`: the store's RAM work directories.
    pub fn start(&self, work: &Path, ram_root: &Path) -> io::Result<(PathBuf, Start)> {
        if work.starts_with(ram_root) {
            let lost_in_ram = self.ram_mark().exists();
            fs::write(self.ram_mark(), "")?;
            return Ok((work.join("out"), Start::Fresh { lost_in_ram }));
        }
        let out = self.dir().join("out");
        if let Ok(resolved) = fs::read_to_string(out.join(CONFIGURED)) {
            let killed = interrupted::was_killed(&out);
            let redone = interrupted::redo(&out)?;
            return Ok((
                out,
                Start::Resumed {
                    resolved,
                    killed,
                    redone,
                },
            ));
        }
        remove_dir(&self.dir())?;
        Ok((out, Start::Fresh { lost_in_ram: false }))
    }

    /// After a build of this key succeeded: nothing of it is kept.
    pub fn done(&self) -> io::Result<()> {
        remove_dir(&self.dir())?;
        remove_file(&self.ram_mark())?;
        remove_file(&self.attempt)
    }
}

/// Marks `out` configured with `resolved`: a later build of the same inputs
/// continues it.
pub(crate) fn configured(out: &Path, resolved: &str) -> io::Result<()> {
    fs::write(out.join(CONFIGURED), resolved)
}

/// Takes the mark away: what follows the make changes the directory, so a
/// build stopped there starts fresh.
pub(crate) fn unmark(out: &Path) -> io::Result<()> {
    remove_file(&out.join(CONFIGURED))
}

/// The lines that say how a build that misses starts: `clean`, why it
/// builds from nothing, for a fresh one.
pub(crate) fn lines(start: &Start, clean: &[String]) -> Vec<String> {
    match start {
        Start::Fresh { lost_in_ram: false } => clean.to_vec(),
        Start::Fresh { lost_in_ram: true } => {
            let mut lines = vec![
                "not resumable: built in RAM (the last build of these inputs ran in RAM and \
                 did not finish)"
                    .to_string(),
            ];
            lines.extend(clean.iter().cloned());
            lines
        }
        Start::Resumed {
            killed: true,
            redone,
            ..
        } if redone.is_empty() => vec![
            "resumed: the last make of these inputs was killed between packages; nothing \
             to redo"
                .into(),
        ],
        Start::Resumed {
            killed: true,
            redone,
            ..
        } => vec![format!(
            "resumed: the last make of these inputs was killed; built again from the start: \
             {}; finished packages kept",
            redone.join(", ")
        )],
        Start::Resumed { killed: false, .. } => vec![
            "resumed: the last make of these inputs stopped with an error; it goes on from \
             Buildroot's stamps"
                .into(),
        ],
    }
}

fn unique() -> u64 {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn remove_dir(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gaia_step::{Digest, StepKey};

    fn key(text: &str) -> StepKey {
        StepKey(Digest::of_bytes(text.as_bytes()))
    }

    #[test]
    fn a_disk_build_is_kept_and_continued_with_the_same_key_only() {
        let root = tempfile::tempdir().expect("tempdir");
        let ram = root.path().join("ram");
        let work = root.path().join("scratch/work-1");
        let record = root.path().join("buildroot-builds/abc.json");
        let one = Kept::new(root.path(), &record, &key("one"));
        one.begin().expect("begin");
        let (out, start) = one.start(&work, &ram).expect("start");
        assert_eq!(start, Start::Fresh { lost_in_ram: false });
        assert!(out.starts_with(root.path().join(DIR)), "{}", out.display());
        // Configured, then killed in the middle of busybox, after zlib.
        fs::create_dir_all(out.join("build/zlib-1.3")).expect("zlib");
        fs::write(out.join("build/zlib-1.3/.stamp_installed"), "").expect("stamp");
        fs::create_dir_all(out.join("build/busybox-1.37.0")).expect("busybox");
        fs::write(out.join("build/busybox-1.37.0/.stamp_extracted"), "").expect("stamp");
        configured(&out, "BR2_x=y\n").expect("configured");
        interrupted::start(&out).expect("marker");
        // The same key again: continued, busybox redone, zlib kept.
        let again = Kept::new(root.path(), &record, &key("one"));
        again.begin().expect("begin");
        let (same, start) = again.start(&work, &ram).expect("start");
        assert_eq!(same, out);
        assert_eq!(
            start,
            Start::Resumed {
                resolved: "BR2_x=y\n".into(),
                killed: true,
                redone: vec!["busybox-1.37.0".into()],
            }
        );
        assert!(out.join("build/zlib-1.3/.stamp_installed").is_file());
        assert!(!out.join("build/busybox-1.37.0").exists());
        assert!(
            lines(&start, &[])[0].starts_with("resumed: "),
            "{:?}",
            lines(&start, &[])
        );
        // Another key of the same output: the kept directory is gone.
        let other = Kept::new(root.path(), &record, &key("two"));
        other.begin().expect("begin");
        assert!(!out.exists(), "the old key's directory is removed");
        let (_, start) = other.start(&work, &ram).expect("start");
        assert_eq!(start, Start::Fresh { lost_in_ram: false });
        other.done().expect("done");
        let left: Vec<_> = fs::read_dir(root.path().join(DIR))
            .expect("dir")
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(left.is_empty(), "nothing is kept after a success: {left:?}");
    }

    #[test]
    fn a_configured_directory_whose_make_stopped_with_an_error_goes_on() {
        let root = tempfile::tempdir().expect("tempdir");
        let record = root.path().join("buildroot-builds/abc.json");
        let kept = Kept::new(root.path(), &record, &key("one"));
        kept.begin().expect("begin");
        let work = root.path().join("scratch/w");
        let (out, _) = kept.start(&work, &root.path().join("ram")).expect("start");
        fs::create_dir_all(&out).expect("out");
        configured(&out, "c").expect("configured");
        interrupted::start(&out).expect("marker");
        interrupted::finish(&out).expect("exited on its own");
        let (_, start) = kept.start(&work, &root.path().join("ram")).expect("start");
        assert_eq!(
            start,
            Start::Resumed {
                resolved: "c".into(),
                killed: false,
                redone: Vec::new()
            }
        );
        // Unmarked (the make succeeded, the trees are moving out): fresh.
        unmark(&out).expect("unmark");
        let (_, start) = kept.start(&work, &root.path().join("ram")).expect("start");
        assert_eq!(start, Start::Fresh { lost_in_ram: false });
    }

    #[test]
    fn a_ram_build_is_not_kept_and_a_lost_one_says_so() {
        let root = tempfile::tempdir().expect("tempdir");
        let ram = root.path().join("ram");
        let work = ram.join("work-1");
        let record = root.path().join("buildroot-builds/abc.json");
        let kept = Kept::new(root.path(), &record, &key("one"));
        kept.begin().expect("begin");
        let (out, start) = kept.start(&work, &ram).expect("start");
        assert_eq!(out, work.join("out"));
        assert_eq!(start, Start::Fresh { lost_in_ram: false });
        // That build was lost; the next one of the same inputs says so.
        let (_, start) = kept.start(&ram.join("work-2"), &ram).expect("start");
        assert_eq!(start, Start::Fresh { lost_in_ram: true });
        let said = lines(&start, &["config changed: BR2_x unset -> y".into()]);
        assert!(
            said[0].starts_with("not resumable: built in RAM"),
            "{said:?}"
        );
        assert_eq!(said[1], "config changed: BR2_x unset -> y");
        kept.done().expect("done");
        let (_, start) = kept.start(&ram.join("work-3"), &ram).expect("start");
        assert_eq!(start, Start::Fresh { lost_in_ram: false });
    }
}
