//! The lock: one file per product, naming every source the build uses and
//! what it resolved to.
//!
//! - a git source, by its commit;
//! - a download, by the digest of its bytes;
//! - a container image, by its manifest digest;
//! - a tree (a local directory or an unpacked archive), by its tree digest;
//! - a product another one extends, by the digest of its description files;
//! - an image's promise to what is installed onto it, by its level and the
//!   libraries promised: within a level a promise only grows.
//!
//! The text is sorted by name and written the same way every time, so
//! reading a lock and writing it again gives the same bytes. Only `gaia lock`
//! writes it.
//!
//! [`Lock::check`] compares a lock with what the descriptions ask for. A
//! source the lock lacks, a lock entry no description uses, and an entry
//! recorded for another URL, ref or reference each fail, by name.
//!
//! ```toml
//! # Written by `gaia lock`. Do not edit.
//! version = 1
//!
//! [source."kernel"]
//! kind = "git"
//! url = "https://example.org/linux.git"
//! ref = "v7.3.3"
//! commit = "0123456789abcdef0123456789abcdef01234567"
//! ```

mod check;
pub mod guard;
mod text;

pub use check::{LockError, Want};

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

/// The lock format's version.
pub const VERSION: u32 = 1;

/// What one source resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// A git repository at a ref, resolved to a commit (40 or 64 hex digits).
    Git {
        url: String,
        reference: String,
        commit: String,
    },
    /// A file fetched from a URL, by the digest of its bytes.
    Download { url: String, digest: String },
    /// A container image, by the digest of its manifest.
    Image { reference: String, digest: String },
    /// A directory or an unpacked archive, by its tree digest.
    Tree { path: String, digest: String },
    /// A product file another product extends, by the digest of its
    /// description files (see `gaia_describe::Base`).
    Product { path: String, digest: String },
    /// A container image built from a Dockerfile, by the digest of its
    /// build inputs (see `gaia_describe::Source::Dockerfile`): the path is
    /// the Dockerfile's.
    Dockerfile { path: String, digest: String },
    /// A component's prefetch, the one step that reaches the network: the
    /// digest of what it is made from (its description) and of the tree
    /// it made, recorded by `gaia lock` running it. A build checks the
    /// tree it makes against `digest`.
    Fixed { inputs: String, digest: String },
    /// Every file Buildroot downloads for one image's OS config: the
    /// digest of what the config is made from (its description), and each
    /// file by its digest, recorded by `gaia lock` asking Buildroot. A
    /// build fetches them and Buildroot fetches nothing.
    Downloads {
        inputs: String,
        files: Vec<DownloadFile>,
    },
    /// The libraries an image's root promises to what is installed onto
    /// it (`[images.base_libs]`): the promise's level, and the libraries,
    /// sorted and joined by `,`, and the level last in a release
    /// (`released`, none before the first). Written from the description;
    /// once its level is released, `gaia lock` refuses to record a library
    /// leaving at that level.
    Promise {
        level: String,
        libs: String,
        released: Option<String>,
    },
}

/// The libraries of a promise as the lock writes them: sorted, unique,
/// joined by `,`.
/// Whether `name` may be in a promise: a library's name (`lib` and its
/// stem, `libstdc++`) or the dynamic loader's (`ld-` and its stem,
/// `ld-linux-aarch64`), with no `.so`, no version and no `,`.
pub fn is_promise_name(name: &str) -> bool {
    name.len() > 3
        && (name.starts_with("lib") || name.starts_with("ld-"))
        && !name.contains(".so")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'.'))
}

pub fn promise_libs<S: AsRef<str>>(libs: &[S]) -> String {
    let set: std::collections::BTreeSet<&str> = libs.iter().map(AsRef::as_ref).collect();
    set.into_iter().collect::<Vec<_>>().join(",")
}

/// Why the promise `want` cannot follow `old`, a promise the lock records,
/// or `None`. Before a release the list changes freely; once the lock
/// records its level as released, a library may leave only with a new
/// level, and `released` never goes back.
pub fn promise_refused(old: &Entry, want: &Want) -> Option<String> {
    let (
        Entry::Promise {
            level: old_level,
            libs: old_libs,
            released: old_released,
        },
        Want::Promise {
            level,
            libs,
            released,
        },
    ) = (old, want)
    else {
        return None;
    };
    let number = |text: &Option<String>| text.as_deref().and_then(|t| t.parse::<u32>().ok());
    if let Some(was) = number(old_released)
        && number(released).is_none_or(|now| now < was)
    {
        return Some(format!(
            "the lock records level {was} as released, and a release is not taken back: keep `released = {was}` or raise it"
        ));
    }
    let armed = old_released.as_deref() == Some(old_level.as_str());
    let now: std::collections::BTreeSet<&str> = libs.split(',').collect();
    let gone: Vec<&str> = old_libs.split(',').filter(|l| !now.contains(l)).collect();
    if !armed || gone.is_empty() || old_level != level {
        return None;
    }
    Some(format!(
        "level {level} is released and promised {}, and {} would leave it at the same level: what is installed onto the image links them. A library leaves a released promise only with a new level (raise `level`)",
        old_libs.replace(',', ", "),
        gone.join(", ")
    ))
}

/// One file of a [`Entry::Downloads`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadFile {
    /// Under Buildroot's download directory: `<package dir>/<file>`.
    pub path: String,
    /// Every http(s) place Buildroot gives for it, upstream first: tried in
    /// order, the digest decides.
    pub urls: Vec<String>,
    pub digest: String,
    /// Where the digest came from.
    pub hashed: Hashed,
}

/// Where a download's digest came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hashed {
    /// A `sha256` line of Buildroot's own `.hash` files.
    HashFile,
    /// No `.hash` line: the file as first fetched by `gaia lock`.
    FirstFetch,
}

impl Hashed {
    pub fn as_str(self) -> &'static str {
        match self {
            Hashed::HashFile => "hash-file",
            Hashed::FirstFetch => "first-fetch",
        }
    }
}

impl Entry {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Git { .. } => "git",
            Self::Download { .. } => "download",
            Self::Image { .. } => "image",
            Self::Tree { .. } => "tree",
            Self::Product { .. } => "product",
            Self::Dockerfile { .. } => "dockerfile",
            Self::Fixed { .. } => "fixed",
            Self::Downloads { .. } => "downloads",
            Self::Promise { .. } => "promise",
        }
    }

    /// The commit or digest the source resolved to (for a downloads entry,
    /// the digest of its inputs: its files are resolved each by its own).
    pub fn resolved(&self) -> &str {
        match self {
            Self::Downloads { inputs, .. } => inputs,
            Self::Promise { level, .. } => level,
            Self::Git { commit, .. } => commit,
            Self::Download { digest, .. }
            | Self::Image { digest, .. }
            | Self::Tree { digest, .. }
            | Self::Product { digest, .. }
            | Self::Dockerfile { digest, .. }
            | Self::Fixed { digest, .. } => digest,
        }
    }
}

/// A product's lock: source name to what it resolved to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lock {
    pub entries: BTreeMap<String, Entry>,
}

impl Lock {
    /// Reads a lock's text. Anything not written by [`Lock::render`] in form
    /// (an unknown field, a bad commit or digest, another version) is an
    /// error.
    pub fn parse(text: &str) -> Result<Self, LockError> {
        text::parse(text)
    }

    /// The lock's text: sorted, the same bytes for the same entries.
    pub fn render(&self) -> String {
        text::render(self)
    }

    pub fn read(path: &Path) -> Result<Self, LockError> {
        let text = fs::read_to_string(path).map_err(|error| LockError::Io {
            path: path.display().to_string(),
            reason: error.to_string(),
        })?;
        Self::parse(&text)
    }

    /// Writes the lock to `path` whole: a temporary file, synced, renamed
    /// into place.
    pub fn write(&self, path: &Path) -> Result<(), LockError> {
        let io = |error: std::io::Error| LockError::Io {
            path: path.display().to_string(),
            reason: error.to_string(),
        };
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let temporary = path.with_file_name(format!(".{}.tmp", name.unwrap_or_default()));
        let mut file = fs::File::create(&temporary).map_err(io)?;
        file.write_all(self.render().as_bytes()).map_err(io)?;
        file.sync_all().map_err(io)?;
        fs::rename(&temporary, path).map_err(io)
    }

    pub fn get(&self, name: &str) -> Option<&Entry> {
        self.entries.get(name)
    }

    /// Records `entry` for `name`. A URL's user and password are never
    /// recorded.
    pub fn insert(&mut self, name: &str, entry: Entry) {
        let entry = match entry {
            Entry::Git {
                url,
                reference,
                commit,
            } => Entry::Git {
                url: redact(&url),
                reference,
                commit,
            },
            Entry::Download { url, digest } => Entry::Download {
                url: redact(&url),
                digest,
            },
            other => other,
        };
        self.entries.insert(name.to_string(), entry);
    }
}

/// `url` without a `user:password@` part.
pub fn redact(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let authority_end = rest.find('/').unwrap_or(rest.len());
    match rest[..authority_end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => url.to_string(),
    }
}
