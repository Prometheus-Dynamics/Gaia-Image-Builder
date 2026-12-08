//! A record that an object's content was read and matched its digest, so a
//! later lookup does not read it all again.
//!
//! Hashing a large tree (a kernel's source) takes minutes; a lookup that
//! does it every time is not a lookup. When [`Check::Digest`](crate::Check)
//! has hashed an object and it matched, the store records the object's
//! *state*: a hash over every entry's path, type, size, mode and
//! modification time, read with `stat` alone. The next check takes the
//! state again, which reads no file, and accepts the object when the state
//! is the one recorded. Any other state means the object was touched since,
//! and it is hashed in full again.
//!
//! What this trusts: that a file's content does not change without its size
//! or modification time changing. A write through the filesystem moves the
//! time; damage beneath the filesystem does not, and is not seen until the
//! record is gone. The store's objects are written once and never edited,
//! so this is the check that fits them. Removing `verified/` makes every
//! object hash again.

use crate::{Digest, ObjectRef, Store};
use sha2::{Digest as _, Sha256};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const STATE_ENCODING: &[u8] = b"gaia-state\0v1\0";
const HASH_BATCH_CAPACITY: usize = 64 * 1024;

/// The state of what is at `path`: a hash over each entry's relative path,
/// type, size, mode and modification time, sorted by path. No file is read.
pub(crate) fn state(path: &Path) -> io::Result<String> {
    let mut entries: Vec<(Vec<u8>, [u8; 33])> = Vec::new();
    let raw = path.as_os_str().as_bytes();
    let mut fs_buf = Vec::with_capacity(raw.len() + 128);
    fs_buf.extend_from_slice(raw);
    let root_end = fs_buf.len();
    walk_root(&mut fs_buf, root_end, &mut entries)?;
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    let mut batch = Vec::with_capacity(HASH_BATCH_CAPACITY);
    batch.extend_from_slice(STATE_ENCODING);
    for (name, fields) in &entries {
        batch.extend_from_slice(&(name.len() as u64).to_le_bytes());
        batch.extend_from_slice(name);
        batch.extend_from_slice(fields);
        if batch.len() >= HASH_BATCH_CAPACITY {
            hasher.update(&batch);
            batch.clear();
        }
    }
    if !batch.is_empty() {
        hasher.update(&batch);
    }
    Ok(Digest::from_bytes(hasher.finalize().into()).hex())
}

fn walk_root(
    fs_buf: &mut Vec<u8>,
    root_end: usize,
    out: &mut Vec<(Vec<u8>, [u8; 33])>,
) -> io::Result<()> {
    let path = Path::new(OsStr::from_bytes(fs_buf));
    let meta = fs::symlink_metadata(path)?;
    let kind = record_meta(&meta, &[], out);
    if kind == b'd' {
        if !fs_buf.is_empty() && !fs_buf.ends_with(b"/") {
            fs_buf.push(b'/');
        }
        let base_len = fs_buf.len();
        let dir = Path::new(OsStr::from_bytes(&fs_buf[..root_end])).to_path_buf();
        walk_children(&dir, fs_buf, base_len, out)?;
    }
    Ok(())
}

fn walk_children(
    dir: &Path,
    fs_buf: &mut Vec<u8>,
    base_len: usize,
    out: &mut Vec<(Vec<u8>, [u8; 33])>,
) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let start = fs_buf.len();
        if start > base_len {
            fs_buf.push(b'/');
        }
        fs_buf.extend_from_slice(entry.file_name().as_bytes());
        let path = Path::new(OsStr::from_bytes(fs_buf));
        let meta = fs::symlink_metadata(path)?;
        let kind = record_meta(&meta, &fs_buf[base_len..], out);
        if kind == b'd' {
            let sub = path.to_path_buf();
            walk_children(&sub, fs_buf, base_len, out)?;
        }
        fs_buf.truncate(start);
    }
    Ok(())
}

fn record_meta(meta: &fs::Metadata, rel: &[u8], out: &mut Vec<(Vec<u8>, [u8; 33])>) -> u8 {
    let kind = if meta.is_dir() {
        b'd'
    } else if meta.file_type().is_symlink() {
        b'l'
    } else {
        b'f'
    };
    let mut fields = [0u8; 33];
    fields[0] = kind;
    // A directory's own size and time move when an entry is added or
    // removed, and its entries are listed anyway: its mode is what counts.
    let (size, sec, nsec) = if kind == b'd' {
        (0, 0, 0)
    } else {
        (meta.size(), meta.mtime(), meta.mtime_nsec())
    };
    fields[1..9].copy_from_slice(&size.to_le_bytes());
    fields[9..17].copy_from_slice(&sec.to_le_bytes());
    fields[17..25].copy_from_slice(&nsec.to_le_bytes());
    fields[25..33].copy_from_slice(&u64::from(meta.mode()).to_le_bytes());
    out.push((rel.to_vec(), fields));
    kind
}

impl Store {
    pub(crate) fn verified_path(&self, object: &ObjectRef) -> PathBuf {
        let mut hex_buf = [0u8; 64];
        let hex = object.digest.hex_str(&mut hex_buf);
        let root_os = self.root().as_os_str();
        let kind_dir = object.kind.dir_name();
        let mut out = OsString::with_capacity(root_os.len() + 11 + kind_dir.len() + 1 + 2 + 1 + 64);
        out.push(root_os);
        if !root_os.as_encoded_bytes().ends_with(b"/") {
            out.push("/");
        }
        out.push("verified/");
        out.push(kind_dir);
        out.push("/");
        out.push(&hex[..2]);
        out.push("/");
        out.push(hex);
        PathBuf::from(out)
    }

    /// Whether `object` is in the state recorded when its digest last
    /// matched. False with no record, or when anything was touched since.
    pub(crate) fn still_verified(&self, object: &ObjectRef) -> bool {
        let Ok(recorded) = fs::read_to_string(self.verified_path(object)) else {
            return false;
        };
        state(&self.path(object)).is_ok_and(|now| now == recorded.trim())
    }

    /// Removes the record of `object`, if it has one.
    pub(crate) fn remove_record(&self, object: &ObjectRef) {
        let _ = fs::remove_file(self.verified_path(object));
    }

    /// Records `object`'s state, after its digest matched. A record that
    /// cannot be written costs only the next lookup its time.
    pub(crate) fn record_verified(&self, object: &ObjectRef) {
        let Ok(now) = state(&self.path(object)) else {
            return;
        };
        let path = self.verified_path(object);
        let Some(dir) = path.parent() else { return };
        if fs::create_dir_all(dir).is_err() {
            return;
        }
        let temp = dir.join(format!(".{}.{}", object.digest.hex(), std::process::id()));
        if fs::write(&temp, now).is_ok() && fs::rename(&temp, &path).is_err() {
            let _ = fs::remove_file(&temp);
        }
    }
}
