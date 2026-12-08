//! Content digests of files and directory trees.
//!
//! A file's digest is the SHA-256 of its bytes, the value `sha256sum` prints.
//! A tree's digest is the SHA-256 of a listing of every entry under the root,
//! sorted by path: its kind, its path relative to the root, a directory's or
//! file's permission bits, a file's content digest and a link's target. The
//! listing never holds a timestamp, an owner, an inode or where the tree sits,
//! so the same tree digests the same in any directory on any machine. The
//! root directory's own mode is left out: it belongs to wherever the tree was
//! made, not to the tree. A source directory is digested with the modes git
//! keeps instead ([`source_tree_digest`]), so a checkout's umask is not part
//! of it.

use crate::{Error, Result};
use sha2::{Digest as _, Sha256};
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Bumped when the tree listing's encoding changes, which changes every tree
/// digest.
const TREE_ENCODING: &[u8] = b"gaia-tree\0v1\0";

const READ_BUFFER: usize = 128 * 1024;
const HASH_BATCH_CAPACITY: usize = 64 * 1024;
/// Trees with at least this many regular files and bytes hash files across
/// worker threads; smaller trees hash inline to avoid thread-spawn overhead.
const PARALLEL_MIN_FILES: usize = 16;
const PARALLEL_MIN_BYTES: u64 = 256 * 1024;
const PARALLEL_MAX_THREADS: usize = 8;

/// A SHA-256 digest. Written as `sha256:<64 hex digits>`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Digest([u8; 32]);

impl Digest {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Encodes the 64 lowercase hex ASCII bytes into `buf` with no heap allocation.
    pub(crate) fn hex_str<'a>(&self, buf: &'a mut [u8; 64]) -> &'a str {
        for (i, &byte) in self.0.iter().enumerate() {
            buf[i * 2] = HEX[usize::from(byte >> 4)];
            buf[i * 2 + 1] = HEX[usize::from(byte & 0x0f)];
        }
        std::str::from_utf8(buf).expect("HEX table is ASCII")
    }

    /// The 64 lowercase hex digits, without the `sha256:` prefix.
    pub fn hex(&self) -> String {
        let mut buf = [0u8; 64];
        self.hex_str(&mut buf).to_owned()
    }

    /// Reads `sha256:<hex>` or bare `<hex>`.
    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix("sha256:").unwrap_or(text);
        if hex.len() != 64 {
            return None;
        }
        let mut bytes = [0_u8; 32];
        let (pairs, _) = hex.as_bytes().as_chunks::<2>();
        for (index, &[hi, lo]) in pairs.iter().enumerate() {
            bytes[index] = (nibble(hi)? << 4) | nibble(lo)?;
        }
        Some(Self(bytes))
    }

    /// The digest of `bytes`.
    pub fn of_bytes(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut buf = [0u8; 64];
        f.write_str("sha256:")?;
        f.write_str(self.hex_str(&mut buf))
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// The digest of a regular file's bytes, read in place.
pub fn file_digest(path: &Path) -> Result<Digest> {
    let mut buffer = [0_u8; READ_BUFFER];
    file_digest_with(path, &mut buffer)
}

fn file_digest_with(path: &Path, buffer: &mut [u8]) -> Result<Digest> {
    let mut file = File::open(path).map_err(|e| Error::io("read", path, e))?;
    let mut hasher = Sha256::new();
    loop {
        let read = file.read(buffer).map_err(|e| Error::io("read", path, e))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(Digest(hasher.finalize().into()))
}

/// The digest of the directory tree at `root` (see the module docs). A
/// device, socket or pipe in the tree is an error: it cannot be stored.
pub fn tree_digest(root: &Path) -> Result<Digest> {
    let entries = collect_entries(root, true)?;
    Ok(listing_digest(entries))
}

/// The digest of a source directory at `root`: [`tree_digest`] of the tree
/// with the modes git keeps, directories 0755 and files 0755 when any
/// execute bit is set, else 0644. The umask a checkout was made under, and a
/// setuid, setgid or sticky bit, do not change it; a file made executable
/// does. A path source is stored with those modes, so its stored tree's
/// [`tree_digest`] is this.
pub fn source_tree_digest(root: &Path) -> Result<Digest> {
    let mut entries = collect_entries(root, true)?;
    for listed in &mut entries {
        match &mut listed.kind {
            Entry::Dir { mode } => *mode = 0o755,
            Entry::File { mode, .. } => *mode = if *mode & 0o111 != 0 { 0o755 } else { 0o644 },
            Entry::Link { .. } => {}
        }
    }
    Ok(listing_digest(entries))
}

fn listing_digest(mut entries: Vec<Listed>) -> Digest {
    entries.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    let mut hasher = Sha256::new();
    let mut batch = Vec::with_capacity(HASH_BATCH_CAPACITY);
    batch.extend_from_slice(TREE_ENCODING);
    let push_field = |batch: &mut Vec<u8>, bytes: &[u8]| {
        batch.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        batch.extend_from_slice(bytes);
    };
    for entry in &entries {
        match &entry.kind {
            Entry::Dir { mode } => {
                batch.push(b'd');
                push_field(&mut batch, &entry.path);
                batch.extend_from_slice(&mode.to_le_bytes());
            }
            Entry::File { mode, digest } => {
                batch.push(b'f');
                push_field(&mut batch, &entry.path);
                batch.extend_from_slice(&mode.to_le_bytes());
                batch.extend_from_slice(digest.as_bytes());
            }
            Entry::Link { target } => {
                batch.push(b'l');
                push_field(&mut batch, &entry.path);
                push_field(&mut batch, target);
            }
        }
        if batch.len() >= HASH_BATCH_CAPACITY {
            hasher.update(&batch);
            batch.clear();
        }
    }
    if !batch.is_empty() {
        hasher.update(&batch);
    }
    Digest(hasher.finalize().into())
}

struct Listed {
    /// Relative path, components joined by `/`.
    path: Vec<u8>,
    kind: Entry,
}

enum Entry {
    Dir { mode: u32 },
    File { mode: u32, digest: Digest },
    Link { target: Vec<u8> },
}

struct PendingFile {
    path: Vec<u8>,
    mode: u32,
}

fn root_prefix_bytes(root: &Path) -> Vec<u8> {
    let raw = root.as_os_str().as_bytes();
    let mut buf = Vec::with_capacity(raw.len() + 128);
    buf.extend_from_slice(raw);
    if !buf.is_empty() && !buf.ends_with(b"/") {
        buf.push(b'/');
    }
    buf
}

fn collect_entries(root: &Path, allow_parallel: bool) -> Result<Vec<Listed>> {
    let mut entries = Vec::new();
    let mut files = Vec::new();
    let mut total_bytes = 0_u64;
    let mut fs_buf = root_prefix_bytes(root);
    let base_len = fs_buf.len();
    walk(
        root,
        &mut fs_buf,
        base_len,
        &mut entries,
        &mut files,
        &mut total_bytes,
    )?;
    entries.reserve(files.len());

    let workers =
        if allow_parallel && files.len() >= PARALLEL_MIN_FILES && total_bytes >= PARALLEL_MIN_BYTES
        {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(PARALLEL_MAX_THREADS)
                .min(files.len())
        } else {
            1
        };

    if workers <= 1 {
        let mut buffer = [0_u8; READ_BUFFER];
        for file in files {
            fs_buf.truncate(base_len);
            fs_buf.extend_from_slice(&file.path);
            let fs_path = Path::new(OsStr::from_bytes(&fs_buf));
            let digest = file_digest_with(fs_path, &mut buffer)?;
            entries.push(Listed {
                path: file.path,
                kind: Entry::File {
                    mode: file.mode,
                    digest,
                },
            });
        }
        return Ok(entries);
    }

    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let root_bytes = &fs_buf[..base_len];
    let parts: Vec<Result<Vec<(usize, Digest)>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let files = &files;
                let next = &next;
                let failed = &failed;
                scope.spawn(move || {
                    let mut buffer = [0_u8; READ_BUFFER];
                    let mut path_buf = Vec::with_capacity(root_bytes.len() + 128);
                    path_buf.extend_from_slice(root_bytes);
                    let mut local = Vec::new();
                    loop {
                        if failed.load(Ordering::Relaxed) {
                            break;
                        }
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(file) = files.get(index) else {
                            break;
                        };
                        path_buf.truncate(root_bytes.len());
                        path_buf.extend_from_slice(&file.path);
                        let fs_path = Path::new(OsStr::from_bytes(&path_buf));
                        match file_digest_with(fs_path, &mut buffer) {
                            Ok(digest) => local.push((index, digest)),
                            Err(error) => {
                                failed.store(true, Ordering::Relaxed);
                                return Err(error);
                            }
                        }
                    }
                    Ok(local)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("digest worker panicked"))
            .collect()
    });

    for part in parts {
        for (index, digest) in part? {
            entries.push(Listed {
                path: std::mem::take(&mut files[index].path),
                kind: Entry::File {
                    mode: files[index].mode,
                    digest,
                },
            });
        }
    }
    Ok(entries)
}

fn walk(
    dir: &Path,
    fs_buf: &mut Vec<u8>,
    base_len: usize,
    out: &mut Vec<Listed>,
    files: &mut Vec<PendingFile>,
    total_bytes: &mut u64,
) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|e| Error::io("list", dir, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("list", dir, e))?;
        let start = fs_buf.len();
        if start > base_len {
            fs_buf.push(b'/');
        }
        fs_buf.extend_from_slice(entry.file_name().as_bytes());
        let rel_path = &fs_buf[base_len..];
        let path = Path::new(OsStr::from_bytes(fs_buf));
        let file_type = entry.file_type().map_err(|e| Error::io("stat", path, e))?;
        if file_type.is_symlink() {
            let target = fs::read_link(path).map_err(|e| Error::io("read link", path, e))?;
            out.push(Listed {
                path: rel_path.to_vec(),
                kind: Entry::Link {
                    target: target.as_os_str().as_bytes().to_vec(),
                },
            });
        } else if file_type.is_dir() {
            let metadata = fs::symlink_metadata(path).map_err(|e| Error::io("stat", path, e))?;
            let mode = metadata.permissions().mode() & 0o7777;
            out.push(Listed {
                path: rel_path.to_vec(),
                kind: Entry::Dir { mode },
            });
            let sub = path.to_path_buf();
            walk(&sub, fs_buf, base_len, out, files, total_bytes)?;
        } else if file_type.is_file() {
            let metadata = fs::symlink_metadata(path).map_err(|e| Error::io("stat", path, e))?;
            let mode = metadata.permissions().mode() & 0o7777;
            *total_bytes = total_bytes.saturating_add(metadata.len());
            files.push(PendingFile {
                path: rel_path.to_vec(),
                mode,
            });
        } else {
            return Err(Error::Unsupported(path.to_path_buf()));
        }
        fs_buf.truncate(start);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn parallel_tree_digest_matches_serial_digest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::create_dir_all(root.join("bin")).expect("mkdir");
        fs::create_dir_all(root.join("lib")).expect("mkdir");
        // Exceed PARALLEL_MIN_FILES (16) and PARALLEL_MIN_BYTES (256 KiB).
        for i in 0..32_u32 {
            let mut body = vec![(i as u8).wrapping_mul(31); 16 * 1024];
            body[0] = i as u8;
            let file = root.join(format!("lib/part-{i:02}.bin"));
            fs::write(&file, &body).expect("write");
            if i % 3 == 0 {
                fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("chmod");
            }
        }
        symlink("../lib/part-00.bin", root.join("bin/main")).expect("symlink");

        let parallel = listing_digest(collect_entries(root, true).expect("parallel"));
        let serial = listing_digest(collect_entries(root, false).expect("serial"));
        assert_eq!(parallel, serial);
        assert_eq!(tree_digest(root).expect("tree_digest"), serial);
    }
}
