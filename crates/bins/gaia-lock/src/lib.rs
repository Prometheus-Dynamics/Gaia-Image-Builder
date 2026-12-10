//! `gaia lock`: resolves every source a product's descriptions name and
//! writes the product's lock. Nothing else writes the lock.
//!
//! - A source already locked for what its description names keeps its
//!   entry: running it again moves nothing.
//! - A source new to the lock, or locked for another URL, ref, reference or
//!   path, is resolved.
//! - `--update <source>` resolves that one again, whatever the lock holds.
//! - A directory is hashed every time; its entry changes only when its
//!   contents did. Its path is recorded relative to the product.
//! - A product the product extends (`extends`, at any depth) is recorded
//!   as `extends.<its name>`: its path relative to the product and the
//!   digest of its description files, so a change to the base is a change
//!   to the lock.
//! - An image built from a Dockerfile (`image = { dockerfile, context }`)
//!   is recorded as kind `dockerfile`: the Dockerfile's path relative to
//!   the product and the digest of its build inputs. Nothing is asked of a
//!   registry; a change to an input is a change to the lock.
//! - A component's prefetch (`[prefetch]`, the one step on the network) is
//!   recorded as `<component>.prefetch`, kind `fixed`: the digest of its
//!   description and of the tree it made. A missing entry, one recorded for
//!   another description, or one named with `--update` is recorded by
//!   running the step (the [`Recorder`] the gaia program gives), after
//!   every other entry is resolved; `--check` compares the description
//!   alone and runs nothing.
//! - Entries no description uses are dropped.
//!
//! A git ref resolves to its commit (an annotated tag to the commit it
//! tags), a download to the digest of its bytes, an image tag to its
//! manifest digest, asked anonymously. A ref that is a full commit, and an
//! image written with its `@sha256:` digest, are recorded as written: no
//! request is made for them. Once locked, a source is not asked again unless
//! `--update` names it or its description changes what it asks for.

pub mod command;
mod resolve;

pub use resolve::{Tools, local_url, relative, resolve};

use gaia_lock::{Entry, Lock, Want};
use std::path::{Path, PathBuf};

/// What `gaia lock` was asked.
#[derive(Debug, Clone)]
pub struct Options {
    pub product: PathBuf,
    /// The lock; `gaia.lock` beside the product when not given.
    pub lock: Option<PathBuf>,
    /// Sources to resolve again.
    pub update: Vec<String>,
    pub tools: Tools,
    /// Where downloads and manifests are fetched to be hashed.
    pub scratch: PathBuf,
}

/// An entry recorded by running steps (a component's prefetch, an image's
/// Buildroot downloads): the product, the entry's name and want, the entry
/// it had (which a recorder may reuse parts of), the lock as resolved so
/// far (every entry but these), and the tools and store `--tool` and
/// `--store` gave.
pub struct Record<'a> {
    pub product: &'a Path,
    pub name: &'a str,
    pub want: &'a Want,
    pub old: Option<&'a Entry>,
    pub lock: &'a Lock,
    pub tools: &'a std::collections::BTreeMap<String, String>,
    pub store: Option<&'a Path>,
    /// `--git-local URL=PATH`, in the order given: clones a prefetch's git
    /// sources may be fetched from.
    pub git_local: &'a [(String, String)],
    /// Fetches a URL as `gaia lock` fetches a download, and gives its
    /// `sha256:<hex>`.
    pub fetch: &'a dyn Fn(&str) -> Result<String, String>,
}

impl std::fmt::Debug for Record<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Record")
            .field("product", &self.product)
            .field("name", &self.name)
            .field("want", &self.want)
            .field("old", &self.old)
            .field("lock", &self.lock)
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

/// Runs the steps of a [`Record`] and gives its entry.
pub type Recorder<'a> = &'a dyn Fn(&Record<'_>) -> Result<Entry, String>;

/// The recorder of a lock that cannot run steps: it says which program
/// can.
pub fn no_recorder(record: &Record<'_>) -> Result<Entry, String> {
    let what = match record.want {
        Want::Downloads { .. } => "an image's Buildroot downloads",
        _ => "a prefetch",
    };
    Err(format!(
        "{} is {what}, recorded by running steps, which `gaia lock` does",
        record.name
    ))
}

/// One entry that changed: none before means added, none after removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub name: String,
    pub before: Option<Entry>,
    pub after: Option<Entry>,
}

/// The lock's path for `options`.
pub fn lock_path(options: &Options) -> PathBuf {
    options
        .lock
        .clone()
        .unwrap_or_else(|| product_dir(&options.product).join("gaia.lock"))
}

/// The directory of the product file: `.` for a bare file name.
fn product_dir(product: &Path) -> &Path {
    product
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// What the descriptions ask for, a directory's or a base product's path
/// relative to the product's directory (`../../components/app` for one
/// beside it).
pub fn wants(product: &Path) -> Result<Vec<(String, Want)>, String> {
    let loaded = gaia_describe::Product::load(product).map_err(|e| e.to_string())?;
    let base = product_dir(product);
    Ok(loaded
        .wants()
        .into_iter()
        .map(|(name, want)| match want {
            Want::Tree { path } => (
                name,
                Want::Tree {
                    path: relative(Path::new(&path), base),
                },
            ),
            Want::Product { path, digest } => (
                name,
                Want::Product {
                    path: relative(Path::new(&path), base),
                    digest,
                },
            ),
            Want::Dockerfile { path, digest } => (
                name,
                Want::Dockerfile {
                    path: relative(Path::new(&path), base),
                    digest,
                },
            ),
            // A repository on this machine: by its place relative to the
            // lock, as a tree is, so the lock holds no path of this checkout.
            Want::Git { url, reference } if gaia_describe::local_git(&url).is_some() => (
                name,
                Want::Git {
                    url: local_url(Path::new(&url), base),
                    reference,
                },
            ),
            other => (name, other),
        })
        .collect())
}

/// Each directory source the lock has for the path the descriptions name,
/// whose files are no longer what the lock records: its name, the digest
/// locked and the digest now. A directory is local, so hashing it is cheap;
/// this is what `--check` adds to comparing the lock with the descriptions.
pub fn changed_trees(
    lock: &Lock,
    wants: &[(String, Want)],
    product: &Path,
) -> Result<Vec<(String, String, String)>, String> {
    let base = product_dir(product);
    let mut changed = Vec::new();
    for (name, want) in wants {
        let Want::Tree { path } = want else {
            continue;
        };
        let Some(entry) = lock.entries.get(name).filter(|e| want.matches(e)) else {
            continue;
        };
        let at = base.join(path);
        let now = gaia_store::source_tree_digest(&at)
            .map_err(|e| format!("{name}: {}: {e}", at.display()))?
            .to_string();
        if now != entry.resolved() {
            changed.push((name.clone(), entry.resolved().to_string(), now));
        }
    }
    Ok(changed)
}

/// Resolves what needs it and returns the new lock and what changed. Writes
/// nothing.
pub fn lock(options: &Options) -> Result<(Lock, Vec<Change>), String> {
    lock_recording(options, &no_recorder, &Default::default(), None, &[])
}

/// [`lock`], running each prefetch that needs recording with `recorder`,
/// given `tools`, `store` and the local clones `git_local`.
pub fn lock_recording(
    options: &Options,
    recorder: Recorder<'_>,
    tools: &std::collections::BTreeMap<String, String>,
    store: Option<&Path>,
    git_local: &[(String, String)],
) -> Result<(Lock, Vec<Change>), String> {
    let base = product_dir(&options.product);
    let wants = wants(&options.product)?;
    for name in &options.update {
        if !wants.iter().any(|(n, _)| n == name) {
            let names: Vec<&str> = wants.iter().map(|(n, _)| n.as_str()).collect();
            return Err(format!(
                "no source `{name}`; the descriptions name: {}",
                names.join(", ")
            ));
        }
    }
    let path = lock_path(options);
    let old = if path.exists() {
        Lock::read(&path).map_err(|e| e.to_string())?
    } else {
        Lock::default()
    };
    let mut new = Lock::default();
    let mut errors = Vec::new();
    // The recorded entries last: each runs over the lock of everything else.
    let (recorded, wants): (Vec<_>, Vec<_>) = wants
        .iter()
        .partition(|(_, want)| matches!(want, Want::Fixed { .. } | Want::Downloads { .. }));
    for (name, want) in wants {
        if let (Want::Promise { level, libs }, Some(had)) = (want, old.get(name))
            && let Some(why) = gaia_lock::promise_refused(had, level, libs)
        {
            errors.push(format!("{name}: {why}"));
            continue;
        }
        let keep = old
            .get(name)
            .filter(|entry| !options.update.contains(name) && locked_for(entry, want))
            .filter(|_| !matches!(want, Want::Tree { .. }));
        let entry = match keep {
            Some(entry) => entry.clone(),
            None => {
                // A tree's path is relative to the product; hash it there.
                let want = match want {
                    Want::Tree { path } => Want::Tree {
                        path: base.join(path).display().to_string(),
                    },
                    other => other.clone(),
                };
                match resolve(&want, base, &options.tools, &options.scratch) {
                    Ok(entry) => entry,
                    Err(e) => {
                        errors.push(format!("{name}: {e}"));
                        continue;
                    }
                }
            }
        };
        new.insert(name, entry);
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    let fetch = |url: &str| -> Result<String, String> {
        let want = Want::Download {
            url: url.to_string(),
        };
        match resolve(&want, base, &options.tools, &options.scratch)? {
            Entry::Download { digest, .. } => Ok(digest),
            other => Err(format!("{url}: resolved as a {}", other.kind())),
        }
    };
    for (name, want) in recorded {
        let had = old.get(name);
        let keep = had.filter(|entry| !options.update.contains(name) && locked_for(entry, want));
        let entry = match keep {
            Some(entry) => entry.clone(),
            None => recorder(&Record {
                product: &options.product,
                name,
                want,
                old: had,
                lock: &new,
                tools,
                store,
                git_local,
                fetch: &fetch,
            })
            .map_err(|e| format!("{name}: {e}"))?,
        };
        if !locked_for(&entry, want) {
            return Err(format!(
                "{name}: the recorder gave an entry for something else"
            ));
        }
        new.insert(name, entry);
    }
    let mut changes = Vec::new();
    let names: std::collections::BTreeSet<&String> =
        old.entries.keys().chain(new.entries.keys()).collect();
    for name in names {
        let (before, after) = (old.get(name), new.get(name));
        if before != after {
            changes.push(Change {
                name: name.clone(),
                before: before.cloned(),
                after: after.cloned(),
            });
        }
    }
    Ok((new, changes))
}

/// Whether `entry` was recorded for `want`.
fn locked_for(entry: &Entry, want: &Want) -> bool {
    want.matches(entry)
}

/// `changes` as lines: `+ name kind resolved`, `~ name old -> new`,
/// `- name`.
pub fn describe(changes: &[Change]) -> Vec<String> {
    changes
        .iter()
        .map(|change| match (&change.before, &change.after) {
            (None, Some(after)) => {
                format!("+ {}  {}  {}", change.name, after.kind(), after.resolved())
            }
            (Some(before), Some(after)) => format!(
                "~ {}  {} -> {}",
                change.name,
                before.resolved(),
                after.resolved()
            ),
            (Some(_), None) => format!("- {}", change.name),
            (None, None) => String::new(),
        })
        .collect()
}
