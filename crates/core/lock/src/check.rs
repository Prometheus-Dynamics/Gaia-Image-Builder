//! Comparing a lock with what the descriptions ask for.

use crate::{Entry, Lock, redact};
use std::fmt;

/// What a description asks for: a source by name, before it is resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    Git {
        url: String,
        reference: String,
    },
    Download {
        url: String,
    },
    Image {
        reference: String,
    },
    Tree {
        path: String,
    },
    /// A base product: its path and the digest of its description files,
    /// both known from the descriptions, so a base that changed is an entry
    /// locked for something else.
    Product {
        path: String,
        digest: String,
    },
    /// An image built from a Dockerfile: the Dockerfile's path and the
    /// digest of its build inputs, both known from the descriptions.
    Dockerfile {
        path: String,
        digest: String,
    },
    /// A component's prefetch: the digest of its description. What it
    /// made is known only by running it, which `gaia lock` does; a check
    /// compares the description alone.
    Fixed {
        inputs: String,
    },
    /// An image's Buildroot downloads: the digest of its OS description.
    /// The files are known only by asking Buildroot, which `gaia lock`
    /// does; a check compares the description alone.
    Downloads {
        inputs: String,
    },
    /// An image's promise: its level and libraries (see
    /// [`crate::promise_libs`]), and the level last released, all from the
    /// description.
    Promise {
        level: String,
        libs: String,
        released: Option<String>,
    },
}

impl Want {
    /// Whether `entry` was recorded for this. A ref that is a commit, and an
    /// image named by its digest, say themselves what they resolve to: an
    /// entry that has another was not recorded for it.
    pub fn matches(&self, entry: &Entry) -> bool {
        match (self, entry) {
            (
                Self::Git { url, reference },
                Entry::Git {
                    url: u,
                    reference: r,
                    commit,
                },
            ) => {
                redact(url) == *u
                    && reference == r
                    && (!is_commit(reference) || reference.eq_ignore_ascii_case(commit))
            }
            (Self::Download { url }, Entry::Download { url: u, .. }) => redact(url) == *u,
            (
                Self::Image { reference },
                Entry::Image {
                    reference: r,
                    digest,
                },
            ) => {
                reference == r
                    && reference
                        .split_once('@')
                        .is_none_or(|(_, named)| named == digest)
            }
            (Self::Tree { path }, Entry::Tree { path: p, .. }) => path == p,
            (Self::Product { path, digest }, Entry::Product { path: p, digest: d })
            | (Self::Dockerfile { path, digest }, Entry::Dockerfile { path: p, digest: d }) => {
                path == p && digest == d
            }
            (Self::Fixed { inputs }, Entry::Fixed { inputs: i, .. })
            | (Self::Downloads { inputs }, Entry::Downloads { inputs: i, .. }) => inputs == i,
            (
                Self::Promise {
                    level,
                    libs,
                    released,
                },
                Entry::Promise {
                    level: l,
                    libs: b,
                    released: r,
                },
            ) => level == l && libs == b && released == r,
            _ => false,
        }
    }
}

/// Whether a git ref is a full commit, which names only itself.
fn is_commit(reference: &str) -> bool {
    matches!(reference.len(), 40 | 64) && reference.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockError {
    /// The lock does not match the descriptions. Each list is sorted.
    Mismatch {
        /// Sources the descriptions use that the lock lacks.
        missing: Vec<String>,
        /// Lock entries no description uses.
        unused: Vec<String>,
        /// Entries recorded for another URL, ref, reference or path than the
        /// description now names.
        changed: Vec<String>,
    },
    /// A promise the descriptions make that drops a library the lock's
    /// promise of the same level holds: each by its name, with the reason.
    Promise(Vec<String>),
    Parse(String),
    Io {
        path: String,
        reason: String,
    },
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mismatch {
                missing,
                unused,
                changed,
            } => {
                f.write_str("the lock does not match the descriptions; run `gaia lock`")?;
                for (what, names) in [
                    ("not in the lock", missing),
                    ("in the lock but used by nothing", unused),
                    ("locked for something else", changed),
                ] {
                    if !names.is_empty() {
                        write!(f, "\n  {what}: {}", names.join(", "))?;
                    }
                }
                Ok(())
            }
            Self::Promise(why) => {
                f.write_str("a promise would break")?;
                for line in why {
                    write!(f, "\n  {line}")?;
                }
                Ok(())
            }
            Self::Parse(reason) => write!(f, "the lock does not read: {reason}"),
            Self::Io { path, reason } => write!(f, "{path}: {reason}"),
        }
    }
}

impl std::error::Error for LockError {}

impl Lock {
    /// Checks the lock against every source the descriptions use, by name.
    /// Every name that is missing, unused or changed is reported at once.
    pub fn check<'a>(
        &self,
        wants: impl IntoIterator<Item = (&'a str, &'a Want)>,
    ) -> Result<(), LockError> {
        let mut missing = Vec::new();
        let mut changed = Vec::new();
        let mut broken = Vec::new();
        let mut used = std::collections::BTreeSet::new();
        for (name, want) in wants {
            used.insert(name);
            if let Some(entry) = self.entries.get(name)
                && let Some(why) = crate::promise_refused(entry, want)
            {
                broken.push(format!("{name}: {why}"));
            }
            match self.entries.get(name) {
                None => missing.push(name.to_string()),
                Some(entry) if !want.matches(entry) => changed.push(name.to_string()),
                Some(_) => {}
            }
        }
        let unused: Vec<String> = self
            .entries
            .keys()
            .filter(|name| !used.contains(name.as_str()))
            .cloned()
            .collect();
        if !broken.is_empty() {
            return Err(LockError::Promise(broken));
        }
        missing.sort();
        missing.dedup();
        changed.sort();
        changed.dedup();
        if missing.is_empty() && unused.is_empty() && changed.is_empty() {
            Ok(())
        } else {
            Err(LockError::Mismatch {
                missing,
                unused,
                changed,
            })
        }
    }
}
