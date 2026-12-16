//! What `gaia clean` removes of the Buildroot steps' own files in a store:
//! the build records (`buildroot-builds/`, see [`crate::rebuild`]) and the
//! kept make directories (`buildroot-resume/`, see `crate::resume`).
//!
//! A record says why an output's next build starts from nothing, and is
//! overwritten by each build of that output: it goes only when none of the
//! kept builds made the output (its key is not kept), else a removed entry
//! of a kept output would lose its "config changed" lines. A kept make
//! directory is the output's last attempt: it goes with its attempt when
//! the attempt is older than the oldest kept build, and with nothing
//! naming it.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;
use std::time::SystemTime;

/// What [`prune`] removed, or would remove.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Pruned {
    pub records: usize,
    pub kept_dirs: usize,
    pub bytes: u64,
}

/// Removes, from the store at `root`, the records whose key `kept` refuses
/// and the kept make directories whose attempt was made before `since` or
/// that no attempt names. With `apply` false, only counts them.
pub fn prune(
    root: &Path,
    kept: &dyn Fn(&str) -> bool,
    since: SystemTime,
    apply: bool,
) -> io::Result<Pruned> {
    let mut pruned = Pruned::default();
    let remove = |path: &Path, pruned: &mut Pruned| -> io::Result<()> {
        pruned.bytes += gaia_store::used_bytes(path);
        if !apply {
            return Ok(());
        }
        let gone = if path.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        };
        match gone {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    };
    for path in children(&root.join(crate::rebuild::DIR))? {
        if path.extension().is_some_and(|e| e == "json")
            && crate::rebuild::read(&path).is_some_and(|built| !kept(&built.key))
        {
            remove(&path, &mut pruned)?;
            pruned.records += 1;
        }
    }
    let base = root.join(crate::resume::DIR);
    let mut named = BTreeSet::new();
    let attempts: Vec<_> = children(&base)?
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "attempt"))
        .collect();
    for attempt in attempts {
        let key = fs::read_to_string(&attempt).unwrap_or_default();
        let made = fs::metadata(&attempt).and_then(|m| m.modified());
        if made.is_ok_and(|made| made >= since) {
            named.insert(key.trim().to_string());
        } else {
            remove(&attempt, &mut pruned)?;
        }
    }
    for path in children(&base)? {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let key = name.strip_suffix(".ram").unwrap_or(name);
        let is_key = key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit());
        if is_key && !named.contains(key) {
            if path.is_dir() {
                pruned.kept_dirs += 1;
            }
            remove(&path, &mut pruned)?;
        }
    }
    Ok(pruned)
}

fn children(dir: &Path) -> io::Result<Vec<std::path::PathBuf>> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.map(|e| e.map(|e| e.path())).collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rebuild::{Built, write};
    use std::time::Duration;

    fn hex(c: char) -> String {
        std::iter::repeat_n(c, 64).collect()
    }

    #[test]
    fn records_and_kept_dirs_of_builds_no_longer_kept_go() {
        let root = tempfile::tempdir().expect("tempdir");
        let records = root.path().join(crate::rebuild::DIR);
        let base = root.path().join(crate::resume::DIR);
        let built = |key: &str| Built {
            key: key.into(),
            ..Built::default()
        };
        write(&records.join("kept.json"), &built(&hex('a'))).expect("record");
        write(&records.join("old.json"), &built(&hex('b'))).expect("record");
        // A recent attempt (resumable), an old one, and a directory no
        // attempt names.
        fs::create_dir_all(base.join(hex('c')).join("out")).expect("dir");
        fs::write(base.join("recent.attempt"), hex('c')).expect("attempt");
        fs::create_dir_all(base.join(hex('d')).join("out")).expect("dir");
        fs::write(base.join("old.attempt"), hex('d')).expect("attempt");
        fs::create_dir_all(base.join(hex('e')).join("out")).expect("dir");
        fs::write(base.join(format!("{}.ram", hex('f'))), "").expect("mark");
        let since = SystemTime::now() - Duration::from_secs(60);
        let old = fs::File::options()
            .write(true)
            .open(base.join("old.attempt"))
            .expect("open");
        old.set_modified(since - Duration::from_secs(60))
            .expect("mtime");
        let a = hex('a');
        let kept = |key: &str| key == a;
        let said = prune(root.path(), &kept, since, false).expect("dry run");
        assert_eq!((said.records, said.kept_dirs), (1, 2));
        assert!(
            records.join("old.json").is_file(),
            "a dry run removes nothing"
        );
        let done = prune(root.path(), &kept, since, true).expect("prune");
        assert_eq!(done, said);
        assert!(records.join("kept.json").is_file());
        assert!(!records.join("old.json").exists());
        assert!(base.join(hex('c')).is_dir(), "the recent attempt resumes");
        assert!(base.join("recent.attempt").is_file());
        for gone in [
            base.join(hex('d')),
            base.join("old.attempt"),
            base.join(hex('e')),
            base.join(format!("{}.ram", hex('f'))),
        ] {
            assert!(!gone.exists(), "{}", gone.display());
        }
        assert_eq!(
            prune(root.path(), &kept, since, true).expect("again"),
            Pruned::default()
        );
    }
}
