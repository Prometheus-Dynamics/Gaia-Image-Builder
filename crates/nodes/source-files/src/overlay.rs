//! `gaia.source.overlay`: a source tree with chosen files of another tree
//! copied over it.

use crate::files::copy_tree;
use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::Tree;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

const NAME: &str = "gaia.source.overlay";
/// The work directory this step expects when no earlier run recorded its
/// size (see `gaia_step::Step::ram_work`).
const WORK_BYTES: u64 = 2 << 30;
/// Changes when how the overlay is laid on changes.
const RECIPE_VERSION: u32 = 1;
/// The step detail the kept files are recorded under.
const DETAIL: &str = "overlay";

/// `source` with the files of `overlay` (under `path` in it; empty: the
/// whole tree) that the keep list `keep` names copied over it, each at its
/// path relative to `path`, replacing what is there. Nothing else of the
/// overlay is used.
///
/// `keep` is text: one pattern per line, `#` to the end of a line a
/// comment, blank lines skipped. A pattern is a path relative to `path`:
/// `*` and `?` match within one component, `**` any number of components.
/// A pattern that matches no file fails the step, naming its line, so a
/// list that went stale says so. Files and symlinks are kept (a symlink as
/// a link); their directories are made as needed, mode 0755.
///
/// The key holds the source's digest, the overlay's, the path and the keep
/// list's text.
#[node(
    id = "gaia.source.overlay",
    inputs(store, source, overlay, path, keep),
    outputs(tree)
)]
pub fn source_overlay(
    store: &str,
    source: Tree,
    overlay: Tree,
    path: &str,
    keep: &str,
    cx: &Ctx,
) -> Result<Tree, StepError> {
    let fail = |why: String| StepError::body(NAME, why);
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let in_store = |tree: &Tree, what: &str| {
        tree.object
            .object_ref()
            .ok_or_else(|| fail(format!("{what} is not in the store")))
    };
    let source_object = in_store(&source, "the source")?;
    let overlay_object = in_store(&overlay, "the overlay")?;
    let patterns = patterns(keep).map_err(fail)?;
    let root = store.path(&overlay_object);
    let base = if path.is_empty() {
        root.clone()
    } else {
        root.join(inside(path).map_err(fail)?)
    };
    if !base.is_dir() {
        return Err(fail(format!(
            "the overlay has no directory `{path}`; its source's path is wrong"
        )));
    }
    let kept = kept(&base, &patterns).map_err(fail)?;
    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .input("source", source_object.digest)
        .input("overlay", overlay_object.digest)
        .config("path", path)
        .input("keep", Digest::of_bytes(keep.as_bytes()))
        .finish();
    let src = store.path(&source_object);
    let made = Step::new(&store, cx, NAME, key)
        .ram_work(WORK_BYTES)
        .look_up_or_make(&[("tree", Path::new("tree"))], |work| {
            let tree = work.dir().join("tree");
            copy_tree(&src, &tree).map_err(|e| fail(e.to_string()))?;
            for file in &kept {
                lay(&base.join(file), &tree, file).map_err(|e| fail(format!("{file}: {e}")))?;
            }
            work.detail(
                DETAIL,
                serde_json::json!({ "kept": kept.len(), "files": kept }),
            );
            eprintln!(
                "overlay: {} file{} kept of {}",
                kept.len(),
                if kept.len() == 1 { "" } else { "s" },
                if path.is_empty() { "the overlay" } else { path }
            );
            Ok(())
        })?;
    Ok(Tree {
        object: made.outputs["tree"].into(),
        entries: Vec::new(),
    })
}

/// The keep list's patterns, each with its line number.
fn patterns(text: &str) -> Result<Vec<(usize, String)>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('/').collect();
        if line.starts_with('/')
            || parts
                .iter()
                .any(|p| p.is_empty() || *p == "." || *p == "..")
        {
            return Err(format!(
                "keep list line {}: `{line}` is not a path inside the overlay",
                n + 1
            ));
        }
        out.push((n + 1, line.to_string()));
    }
    if out.is_empty() {
        return Err("the keep list names no file".into());
    }
    Ok(out)
}

/// Every file and symlink under `base`, relative, that a pattern matches;
/// an error naming each pattern that matches none.
fn kept(base: &Path, patterns: &[(usize, String)]) -> Result<BTreeSet<String>, String> {
    let mut files = Vec::new();
    walk(base, "", &mut files).map_err(|e| format!("the overlay: {e}"))?;
    let mut kept = BTreeSet::new();
    let mut unmatched = Vec::new();
    for (line, pattern) in patterns {
        let pattern_parts: Vec<&str> = pattern.split('/').collect();
        let mut any = false;
        for file in &files {
            let parts: Vec<&str> = file.split('/').collect();
            if matches(&pattern_parts, &parts) {
                any = true;
                kept.insert(file.clone());
            }
        }
        if !any {
            unmatched.push(format!("line {line} `{pattern}`"));
        }
    }
    if !unmatched.is_empty() {
        return Err(format!(
            "the keep list names what the overlay does not have (remove or fix these lines): {}",
            unmatched.join(", ")
        ));
    }
    Ok(kept)
}

/// The files and symlinks under `dir`, as paths relative to the walk's start.
fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(&entry.path(), &relative, out)?;
        } else if kind.is_file() || kind.is_symlink() {
            out.push(relative);
        }
    }
    Ok(())
}

/// Whether `path`'s components match `pattern`'s: `**` takes any number
/// of components, and each other component is matched by [`component`].
fn matches(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| matches(rest, &path[skip..])),
        Some((first, rest)) => path.split_first().is_some_and(|(name, tail)| {
            component(first.as_bytes(), name.as_bytes()) && matches(rest, tail)
        }),
    }
}

/// One component against a glob: `*` any run of bytes, `?` one byte.
fn component(glob: &[u8], name: &[u8]) -> bool {
    match glob.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => (0..=name.len()).any(|skip| component(rest, &name[skip..])),
        Some((b'?', rest)) => !name.is_empty() && component(rest, &name[1..]),
        Some((c, rest)) => name.first() == Some(c) && component(rest, &name[1..]),
    }
}

/// Copies `from` (a file or a symlink) to `relative` under `tree`,
/// replacing a file or symlink there; a directory there is an error.
fn lay(from: &Path, tree: &Path, relative: &str) -> std::io::Result<()> {
    let to = tree.join(relative);
    if let Some(parent) = to.parent() {
        make_dirs(tree, parent)?;
    }
    match fs::symlink_metadata(&to) {
        Ok(meta) if meta.is_dir() => {
            return Err(std::io::Error::other(
                "the source has a directory where the overlay has a file",
            ));
        }
        Ok(_) => fs::remove_file(&to)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if fs::symlink_metadata(from)?.file_type().is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(from)?, &to)
    } else {
        gaia_store::copy_file(from, &to)
    }
}

/// `dir` and its parents up to `tree`, each a real directory (0755 when
/// made); a file or symlink in the way is an error.
fn make_dirs(tree: &Path, dir: &Path) -> std::io::Result<()> {
    if dir == tree {
        return Ok(());
    }
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(std::io::Error::other(format!(
            "{} is not a directory in the source",
            dir.strip_prefix(tree).unwrap_or(dir).display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent() {
                make_dirs(tree, parent)?;
            }
            fs::create_dir(dir)?;
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755))
        }
        Err(e) => Err(e),
    }
}

/// `path` as a relative path with no `..`, or why not.
fn inside(path: &str) -> Result<String, String> {
    let parts: Vec<&str> = path
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if path.starts_with('/') || parts.is_empty() || parts.contains(&"..") {
        return Err(format!("`{path}` is not a path inside the overlay"));
    }
    Ok(parts.join("/"))
}
