//! The download pool: Buildroot's downloads kept by their sha256, shared by
//! every store and every key on the machine, so a new store or a new key
//! does not fetch again what one fetched before.
//!
//! Buildroot reads a source at `<download dir>/<package>/<file>` and checks
//! it against a `sha256 <hex> <file>` line of the package's `.hash` file.
//! The pool is a flat directory of such files named by that hex. Before a
//! step's makes run, every file a `.hash` line of the Buildroot tree names
//! that the pool has and the download directory does not is linked (or,
//! across file systems, copied) into the download directory; Buildroot then
//! finds it and checks it as it would a file it fetched. After the makes,
//! and before them for what an earlier step left, every such file in the
//! download directory the pool does not have is hashed and, when the hash
//! is its line's, linked into the pool. A file is never put in the pool
//! under a hash it does not have.
//!
//! A package's download subdirectory is taken to be its `.hash` file's name
//! (`package/gcc/14.2.0/gcc.hash` is `gcc`), which is Buildroot's rule but
//! for the few packages that name another; for those the pool does nothing
//! and Buildroot fetches as before.
//!
//! A download that fails Buildroot's hash check is named in the step's error
//! with the hashes Buildroot printed ([`Mismatches`]); Buildroot removes the
//! file, so nothing wrong is left in the download directory or the pool.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// The step detail the pool's work is recorded under.
pub(crate) const DETAIL: &str = "download-pool";
/// The detail for what a step's own make fetched, kept after it.
pub(crate) const AFTER: &str = "download-pool-after";

/// What the `.hash` files of a Buildroot tree name: for each download
/// subdirectory and file, the sha256 hashes it may have.
#[derive(Debug, Default)]
pub(crate) struct Wanted {
    files: BTreeMap<(String, String), BTreeSet<String>>,
}

/// Reads every `*.hash` file under `src`.
pub(crate) fn wanted(src: &Path) -> io::Result<Wanted> {
    let mut wanted = Wanted::default();
    let mut dirs = vec![src.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| at(e, "read", &dir, &dir))? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_dir() {
                if !name.starts_with('.') {
                    dirs.push(entry.path());
                }
                continue;
            }
            let Some(package) = name.strip_suffix(".hash") else {
                continue;
            };
            if !kind.is_file() || package.is_empty() {
                continue;
            }
            let text = fs::read_to_string(entry.path())?;
            for line in text.lines() {
                let words: Vec<&str> = line.split_whitespace().collect();
                if let ["sha256", hex, file] = words.as_slice()
                    && hex.len() == 64
                    && hex.bytes().all(|b| b.is_ascii_hexdigit())
                    && !file.contains('/')
                    && !file.starts_with('.')
                {
                    wanted
                        .files
                        .entry((package.to_string(), file.to_string()))
                        .or_default()
                        .insert(hex.to_ascii_lowercase());
                }
            }
        }
    }
    Ok(wanted)
}

/// What one pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Moved {
    pub files: u32,
    pub bytes: u64,
}

impl Moved {
    fn add(&mut self, path: &Path) {
        self.files += 1;
        self.bytes += fs::metadata(path).map_or(0, |m| m.len());
    }
}

/// Puts the download directory's files the pool lacks into the pool, each
/// under the hash it has when that is one its line names.
pub(crate) fn harvest(wanted: &Wanted, dl: &Path, pool: &Path) -> io::Result<Moved> {
    let mut moved = Moved::default();
    for ((package, file), hexes) in &wanted.files {
        let path = dl.join(package).join(file);
        if hexes.iter().any(|hex| pool.join(hex).exists()) || !path.is_file() {
            continue;
        }
        let Ok(digest) = gaia_store::file_digest(&path) else {
            continue;
        };
        let hex = digest.hex();
        if hexes.contains(&hex) {
            fs::create_dir_all(pool)?;
            if put(&path, &pool.join(&hex))? {
                moved.add(&path);
            }
        }
    }
    Ok(moved)
}

/// Puts the pool's files the download directory lacks into it.
pub(crate) fn seed(wanted: &Wanted, dl: &Path, pool: &Path) -> io::Result<Moved> {
    let mut moved = Moved::default();
    for ((package, file), hexes) in &wanted.files {
        let path = dl.join(package).join(file);
        if fs::symlink_metadata(&path).is_ok() {
            continue;
        }
        let Some(from) = hexes.iter().map(|hex| pool.join(hex)).find(|p| p.is_file()) else {
            continue;
        };
        fs::create_dir_all(dl.join(package))?;
        if put(&from, &path)? {
            moved.add(&path);
        }
    }
    Ok(moved)
}

/// The line to print when the download directory and the pool are on
/// different file systems: each file is then copied, and takes its room
/// twice, which on a full disk matters. Two subvolumes of one btrfs file
/// system have different device numbers, yet a copy between them is a
/// reflink that shares the blocks: no note for those.
pub(crate) fn copy_note(dl: &Path, pool: &Path) -> io::Result<Option<String>> {
    use std::os::unix::fs::MetadataExt;
    let same = fs::metadata(dl)?.dev() == fs::metadata(pool)?.dev();
    let copied = !same && !gaia_store::reflinks(pool, dl);
    Ok(copied.then(|| {
        format!(
            "note: the download pool {} and the download directory {} are on different \
             file systems: downloads are copied between them, not linked \
             (GAIA_BUILDROOT_DL_POOL sets the pool)",
            pool.display(),
            dl.display()
        )
    }))
}

/// Links `from` at `to`, or copies it there (through a temporary name, so
/// `to` is whole or absent) when they are on different file systems. False
/// when `to` was there already. The temporary name is this call's own (the
/// process and a count): two steps of one build put the same file at once,
/// and a name of the process alone had one remove the other's copy before
/// it was linked (`No such file or directory`).
fn put(from: &Path, to: &Path) -> io::Result<bool> {
    match fs::hard_link(from, to) {
        Ok(()) => return Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) if e.kind() != io::ErrorKind::CrossesDevices => {
            return Err(at(e, "link", from, to));
        }
        Err(_) => {}
    }
    let name = to
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    static COPIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let copy = COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp: PathBuf = to.with_file_name(format!(".{name}.{}.{copy}", std::process::id()));
    gaia_store::copy_file(from, &temp).map_err(|e| at(e, "copy", from, &temp))?;
    match fs::hard_link(&temp, to) {
        Ok(()) => {
            fs::remove_file(&temp).map_err(|e| at(e, "remove", &temp, &temp))?;
            Ok(true)
        }
        Err(e) => {
            let _ = fs::remove_file(&temp);
            if e.kind() == io::ErrorKind::AlreadyExists {
                Ok(false)
            } else {
                Err(at(e, "link", &temp, to))
            }
        }
    }
}

/// `e`, saying what was being done to which file: a pool pass's error is
/// otherwise reported by the pool's path alone, whichever file it was.
fn at(e: io::Error, doing: &str, from: &Path, to: &Path) -> io::Error {
    let what = if from == to {
        format!("{doing} {}", from.display())
    } else {
        format!("{doing} {} to {}", from.display(), to.display())
    };
    io::Error::new(e.kind(), format!("{what}: {e}"))
}

/// Before a step's makes: what the download directory has that the pool
/// lacks into the pool (an earlier step's downloads), then the pool's files
/// it lacks into it. Nothing without a pool.
pub(crate) fn before(
    step: &'static str,
    work: &mut gaia_step::Work<'_>,
    src: &Path,
    host: &gaia_types::BuildrootHost,
) -> Result<(), gaia_step::StepError> {
    if host.download_pool.is_empty() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    let (dl, pool) = (
        Path::new(&host.download_dir),
        Path::new(&host.download_pool),
    );
    let fail = |e: io::Error| {
        gaia_step::StepError::body(step, format!("the download pool {}: {e}", pool.display()))
    };
    made_dir(pool).map_err(fail)?;
    made_dir(dl).map_err(fail)?;
    if let Some(note) = copy_note(dl, pool).map_err(fail)? {
        // Once a process: every step of a build would say the same.
        static SAID: Mutex<BTreeSet<(PathBuf, PathBuf)>> = Mutex::new(BTreeSet::new());
        if SAID
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((dl.to_path_buf(), pool.to_path_buf()))
        {
            eprintln!("{note}");
        }
    }
    let wanted = wanted(src).map_err(fail)?;
    let harvested = harvest(&wanted, dl, pool).map_err(fail)?;
    let seeded = seed(&wanted, dl, pool).map_err(fail)?;
    work.detail(
        DETAIL,
        serde_json::json!({
            "seeded": seeded.files,
            "seeded_bytes": seeded.bytes,
            "kept": harvested.files,
            "kept_bytes": harvested.bytes,
            "seconds": started.elapsed().as_secs_f64(),
        }),
    );
    Ok(())
}

/// After a step's make: its downloads into the pool, and, when the make
/// failed, the downloads Buildroot's hash check refused named in its error.
pub(crate) fn after<T>(
    step: &'static str,
    work: &mut gaia_step::Work<'_>,
    src: &Path,
    host: &gaia_types::BuildrootHost,
    seen: &Mismatches,
    made: Result<T, gaia_step::StepError>,
) -> Result<T, gaia_step::StepError> {
    let made = made.map_err(|error| match seen.named() {
        Some(named) => gaia_step::StepError::body(step, format!("{named}\n{error}")),
        None => error,
    });
    if host.download_pool.is_empty() {
        return made;
    }
    let started = std::time::Instant::now();
    let (dl, pool) = (
        Path::new(&host.download_dir),
        Path::new(&host.download_pool),
    );
    let kept = wanted(src).and_then(|wanted| harvest(&wanted, dl, pool));
    match kept {
        Ok(kept) => work.detail(
            AFTER,
            serde_json::json!({
                "kept": kept.files,
                "kept_bytes": kept.bytes,
                "seconds": started.elapsed().as_secs_f64(),
            }),
        ),
        // The make's own failure is the one to report.
        Err(e) if made.is_ok() => {
            return Err(gaia_step::StepError::body(
                step,
                format!("the download pool {}: {e}", pool.display()),
            ));
        }
        Err(_) => {}
    }
    made
}

/// The lines of Buildroot's hash check failing, from a make's output.
#[derive(Clone, Debug, Default)]
pub(crate) struct Mismatches(Arc<Mutex<Vec<String>>>);

impl Mismatches {
    /// Takes one line the make printed.
    pub(crate) fn line(&self, line: &str) {
        let Some(at) = line.find("ERROR: ") else {
            return;
        };
        let text = line[at + "ERROR: ".len()..].trim();
        let wanted = text.contains("has wrong sha256 hash")
            || text.starts_with("expected:")
            || text.starts_with("got ")
            || text.starts_with("got:");
        if wanted {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(text.to_string());
        }
    }

    /// What to add to a failed make's error: the files Buildroot refused,
    /// with the hashes, or nothing.
    pub(crate) fn named(&self) -> Option<String> {
        let lines = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        (!lines.is_empty()).then(|| {
            format!(
                "a download failed Buildroot's hash check (the site served another file; \
                 Buildroot removed it, and nothing was kept):\n  {}",
                lines.join("\n  ")
            )
        })
    }
}

/// `fs::create_dir_all`, except that a path through a link to nothing (the
/// link left behind when its target was removed) is named with its target,
/// where the system's error says only that the file exists.
fn made_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path).map_err(|e| {
        let dangling = path.ancestors().find_map(|at| {
            let link = fs::symlink_metadata(at).ok()?.file_type().is_symlink();
            (link && fs::metadata(at).is_err())
                .then(|| fs::read_link(at).ok().map(|to| (at.to_path_buf(), to)))
                .flatten()
        });
        match dangling {
            Some((at, to)) => io::Error::new(
                e.kind(),
                format!(
                    "{} is a link to {}, which does not exist",
                    at.display(),
                    to.display()
                ),
            ),
            None => e,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_of(bytes: &[u8]) -> String {
        gaia_store::Digest::of_bytes(bytes).hex()
    }

    fn tree(root: &Path, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(path, text).expect("write");
        }
    }

    /// A file fetched in one store is in the next store's download
    /// directory before its make runs; one whose bytes are not its line's
    /// never reaches the pool.
    #[test]
    fn a_download_reaches_another_store_through_the_pool_by_its_hash() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (src, pool) = (dir.path().join("buildroot"), dir.path().join("pool"));
        let (one, two) = (dir.path().join("one/dl"), dir.path().join("two/dl"));
        let good = hex_of(b"zlib source");
        tree(
            &src,
            &[
                (
                    "package/zlib/zlib.hash",
                    &format!(
                        "# comment\nsha256  {good}  zlib-1.3.tar.xz\nsha256  {}  LICENSE\n",
                        hex_of(b"license")
                    ),
                ),
                (
                    "package/gcc/14.2.0/gcc.hash",
                    &format!(
                        "sha256  {}  gcc-14.2.0.tar.xz\nmd5 abc gcc.tar\n",
                        hex_of(b"gcc")
                    ),
                ),
                (
                    "package/bad/bad.hash",
                    &format!("sha256  {}  bad-1.tar.gz\n", "a".repeat(64)),
                ),
            ],
        );
        tree(
            &one,
            &[
                ("zlib/zlib-1.3.tar.xz", "zlib source"),
                ("gcc/gcc-14.2.0.tar.xz", "gcc"),
                ("bad/bad-1.tar.gz", "not what its line says"),
                ("other/unlisted.tar", "x"),
            ],
        );
        let wanted = wanted(&src).expect("reads");
        let harvested = harvest(&wanted, &one, &pool).expect("harvest");
        assert_eq!(harvested.files, 2);
        let mut pooled: Vec<String> = fs::read_dir(&pool)
            .expect("pool")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        pooled.sort();
        let mut want = vec![good.clone(), hex_of(b"gcc")];
        want.sort();
        assert_eq!(pooled, want, "by hash, and the bad file is not there");
        assert_eq!(harvest(&wanted, &one, &pool).expect("again").files, 0);

        let seeded = seed(&wanted, &two, &pool).expect("seed");
        assert_eq!(seeded.files, 2);
        assert_eq!(
            fs::read(two.join("zlib/zlib-1.3.tar.xz")).expect("seeded"),
            b"zlib source"
        );
        assert_eq!(
            fs::read(two.join("gcc/gcc-14.2.0.tar.xz")).expect("seeded"),
            b"gcc"
        );
        assert!(!two.join("bad").exists());
        assert!(!two.join("zlib/LICENSE").exists(), "only what the pool has");
        assert_eq!(seed(&wanted, &two, &pool).expect("again").files, 0);
    }

    /// Across file systems a file is copied, whole, and said to be.
    #[test]
    fn a_pool_on_another_file_system_copies_and_says_so() {
        let Ok(shm) = tempfile::Builder::new().tempdir_in("/dev/shm") else {
            return;
        };
        let disk = tempfile::tempdir().expect("tempdir");
        let (dl, pool) = (disk.path().join("dl"), shm.path().join("pool"));
        fs::create_dir_all(&dl).expect("dl");
        fs::create_dir_all(&pool).expect("pool");
        let dev = |p: &Path| std::os::unix::fs::MetadataExt::dev(&fs::metadata(p).expect("meta"));
        if dev(&dl) == dev(&pool) {
            return;
        }
        let note = copy_note(&dl, &pool).expect("reads").expect("a note");
        assert!(
            note.contains(&pool.display().to_string()) && note.contains("copied"),
            "{note}"
        );
        assert!(copy_note(&dl, &dl).expect("reads").is_none());
        let src = disk.path().join("buildroot");
        let hex = hex_of(b"zlib source");
        tree(
            &src,
            &[(
                "package/zlib/zlib.hash",
                &format!("sha256  {hex}  zlib-1.3.tar.xz\n"),
            )],
        );
        tree(&dl, &[("zlib/zlib-1.3.tar.xz", "zlib source")]);
        let wanted = wanted(&src).expect("reads");
        assert_eq!(harvest(&wanted, &dl, &pool).expect("harvest").files, 1);
        assert_eq!(fs::read(pool.join(&hex)).expect("copied"), b"zlib source");
        let other = disk.path().join("dl-two");
        assert_eq!(seed(&wanted, &other, &pool).expect("seed").files, 1);
        assert_eq!(
            fs::read(other.join("zlib/zlib-1.3.tar.xz")).expect("copied"),
            b"zlib source"
        );
        let names: Vec<String> = fs::read_dir(other.join("zlib"))
            .expect("dir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["zlib-1.3.tar.xz"], "no temporary copy is left");
    }

    /// Two steps of one build put the same download into a pool on another
    /// file system at once (the host plan's and the sources' pool passes run
    /// side by side): each copies through a temporary name of its own, so
    /// neither removes the other's copy before it is linked.
    #[test]
    fn steps_putting_one_download_into_the_pool_at_once_all_succeed() {
        let Ok(shm) = tempfile::Builder::new().tempdir_in("/dev/shm") else {
            return;
        };
        let disk = tempfile::tempdir().expect("tempdir");
        let (dl, pool) = (disk.path().join("dl"), shm.path().join("pool"));
        fs::create_dir_all(&pool).expect("pool");
        let body = vec![7u8; 1 << 20];
        fs::create_dir_all(dl.join("zlib")).expect("dl");
        fs::write(dl.join("zlib/zlib-1.3.tar.xz"), &body).expect("download");
        let dev = |p: &Path| std::os::unix::fs::MetadataExt::dev(&fs::metadata(p).expect("meta"));
        if dev(&dl) == dev(&pool) {
            return;
        }
        let hex = gaia_store::file_digest(&dl.join("zlib/zlib-1.3.tar.xz"))
            .expect("digest")
            .hex();
        let src = disk.path().join("buildroot");
        tree(
            &src,
            &[(
                "package/zlib/zlib.hash",
                &format!("sha256  {hex}  zlib-1.3.tar.xz\n"),
            )],
        );
        let wanted = wanted(&src).expect("reads");
        for round in 0..50 {
            let _ = fs::remove_file(pool.join(&hex));
            let start = std::sync::Barrier::new(8);
            let results: Vec<io::Result<Moved>> = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..8)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            harvest(&wanted, &dl, &pool)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("thread"))
                    .collect()
            });
            for result in &results {
                assert!(result.is_ok(), "round {round}: {result:?}");
            }
            let moved: u32 = results
                .iter()
                .map(|r| r.as_ref().map_or(0, |m| m.files))
                .sum();
            assert_eq!(moved, 1, "round {round}: one pass puts it");
            assert_eq!(fs::read(pool.join(&hex)).expect("in the pool"), body);
        }
        let left: Vec<String> = fs::read_dir(&pool)
            .expect("pool")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name != &hex)
            .collect();
        assert!(left.is_empty(), "temporary copies left: {left:?}");
    }

    /// A pool under a link whose target was removed is named with the link
    /// and its target, not as "File exists"; the same path once the target
    /// is back is made.
    #[test]
    fn a_pool_under_a_link_to_nothing_names_the_link() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (link, gone) = (dir.path().join("cache"), dir.path().join("gone"));
        std::os::unix::fs::symlink(&gone, &link).expect("link");
        let pool = link.join("gaia/pool");
        let why = made_dir(&pool).expect_err("a dangling link").to_string();
        assert_eq!(
            why,
            format!(
                "{} is a link to {}, which does not exist",
                link.display(),
                gone.display()
            )
        );
        fs::create_dir(&gone).expect("the target back");
        made_dir(&pool).expect("made");
        assert!(gone.join("gaia/pool").is_dir());
    }

    #[test]
    fn a_wrong_hash_is_named() {
        let seen = Mismatches::default();
        for line in [
            ">>> foo 1.0 Downloading",
            "ERROR: while checking hashes from package/foo/foo.hash",
            "ERROR: foo-1.0.tar.gz has wrong sha256 hash:",
            "ERROR: expected: 1111",
            "ERROR: got     : 2222",
            "ERROR: Incomplete download, or man-in-the-middle (MITM) attack",
        ] {
            seen.line(line);
        }
        let named = seen.named().expect("named");
        println!("{named}");
        assert!(
            named.contains(
                "foo-1.0.tar.gz has wrong sha256 hash:\n  expected: 1111\n  got     : 2222"
            )
        );
        assert!(Mismatches::default().named().is_none());
    }

    /// A pool pass's error says which file and what was being done to it:
    /// the step reports it under the pool's path, which alone named no file.
    #[test]
    fn a_pool_error_names_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (from, to) = (dir.path().join("gone"), dir.path().join("pool-file"));
        let e = put(&from, &to).expect_err("no source");
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        assert!(
            e.to_string()
                .starts_with(&format!("link {} to {}: ", from.display(), to.display())),
            "{e}"
        );
        let src = dir.path().join("no-buildroot");
        let e = wanted(&src).expect_err("no tree");
        assert!(
            e.to_string()
                .starts_with(&format!("read {}: ", src.display())),
            "{e}"
        );
    }
}
