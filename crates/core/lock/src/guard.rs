//! One `gaia lock` at a time for a lock, and no build reading it while one
//! runs.
//!
//! The lock's directory is held with `flock`: exclusively by `gaia lock` for
//! its whole run, shared by a build while it reads the lock. The lock file
//! itself is replaced by a rename on every write, so it cannot hold one. A
//! `gaia lock` run also writes `.<lock>.holder` beside it, its pid and
//! command, and removes it at the end, so a refusal can name the run.
//!
//! A build that finds a lock run in progress fails at once and names it. A
//! lock run waits for builds that are reading the lock (they hold it only
//! while they read), and fails at once on another lock run.

use core::mem::DropGuard;
use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;
use std::fs::File;
use std::path::{Path, PathBuf};

/// Held while it lives: the lock's directory, and for a lock run its note.
#[derive(Debug)]
pub struct Guard {
    // Declared before `_dir` so the note file is removed while the directory flock is still held.
    _note: Option<DropGuard<PathBuf, fn(PathBuf)>>,
    _dir: File,
}

/// Where a lock run names itself: `.<lock's name>.holder` beside it.
pub fn holder_path(lock: &Path) -> PathBuf {
    let name = lock
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    lock.with_file_name(format!(".{name}.holder"))
}

fn directory(lock: &Path) -> Result<File, String> {
    let dir = lock
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    File::open(dir).map_err(|e| format!("{}: {e}", dir.display()))
}

/// Who holds it, from its note: `pid N: COMMAND`.
fn holder(lock: &Path) -> Option<String> {
    let text = std::fs::read_to_string(holder_path(lock)).ok()?;
    let (pid, command) = text.split_once('\n')?;
    Some(format!("pid {}: {}", pid.trim(), command.trim()))
}

/// For `gaia lock`: the lock alone, for as long as the guard lives. Another
/// lock run fails it, naming that run; builds reading the lock are waited
/// for. `command` is what the note names this run by.
pub fn write(lock: &Path, command: &str) -> Result<Guard, String> {
    let dir = directory(lock)?;
    match flock(&dir, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(Errno::WOULDBLOCK) => {
            if let Some(who) = holder(lock) {
                return Err(format!(
                    "{}: another `gaia lock` is recording it now ({who}); run this one when it is done",
                    lock.display()
                ));
            }
            // Builds reading it: they hold it only while they read.
            flock(&dir, FlockOperation::LockExclusive)
                .map_err(|e| format!("{}: {e}", lock.display()))?;
        }
        Err(e) => return Err(format!("{}: {e}", lock.display())),
    }
    let note = holder_path(lock);
    std::fs::write(&note, format!("{}\n{command}\n", std::process::id()))
        .map_err(|e| format!("{}: {e}", note.display()))?;
    Ok(Guard {
        _note: Some(DropGuard::new(note, |note| {
            let _ = std::fs::remove_file(note);
        })),
        _dir: dir,
    })
}

/// For a build: the lock read with no lock run in progress. A lock run fails
/// it at once, naming the run.
pub fn read(lock: &Path) -> Result<Guard, String> {
    let dir = directory(lock)?;
    match flock(&dir, FlockOperation::NonBlockingLockShared) {
        Ok(()) => Ok(Guard {
            _note: None,
            _dir: dir,
        }),
        Err(Errno::WOULDBLOCK) => {
            // A run that has just taken it may not have written its note yet.
            let mut who = holder(lock);
            for _ in 0..20 {
                if who.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
                who = holder(lock);
            }
            let who = who.unwrap_or_else(|| "its pid not yet written".into());
            Err(format!(
                "{}: `gaia lock` is recording it now ({who}); build when it is done, with the lock it writes",
                lock.display()
            ))
        }
        Err(e) => Err(format!("{}: {e}", lock.display())),
    }
}
