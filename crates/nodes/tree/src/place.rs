//! `gaia.tree.place`: install entries placed with their modes and owners.
//!
//! An entry's `from` is one file, or a directory: the directory is placed
//! whole, with everything in it. Its owner and group are then the owner and
//! group of every path in it, and its mode is the directory's own: what is
//! in it keeps the mode it has.

use crate::walk::{Found, copy, inside, list, make_dirs, set_mode};
use crate::{entries_text, tree_input};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{FileEntry, Layer, Placement, Placements, Tree};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const NAME: &str = "gaia.tree.place";

/// `owner`'s layer: each placement's `from` in `from`, at its `to`.
#[node(
    id = "gaia.tree.place",
    inputs(store, owner, from, placements),
    outputs(layer)
)]
pub fn tree_place(
    store: &str,
    owner: &str,
    from: Tree,
    placements: &Placements,
    cx: &Ctx,
) -> Result<Layer, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let src = from
        .object
        .path_in(&store)
        .ok_or_else(|| StepError::body(NAME, "the source tree is not in the store"))?;
    let mut checked = Vec::new();
    for placement in &placements.entries {
        let from_path = inside(&placement.from).map_err(|e| StepError::body(NAME, e))?;
        let to_path = inside(&placement.to).map_err(|e| StepError::body(NAME, e))?;
        let Ok(meta) = std::fs::symlink_metadata(src.join(&from_path)) else {
            return Err(StepError::body(
                NAME,
                format!("{owner}: {} is not in its source", placement.from),
            ));
        };
        // A directory: every path in it, relative to it, with its mode.
        let within = if meta.is_dir() {
            Some(
                list(&src.join(&from_path))
                    .map_err(|e| StepError::body(NAME, format!("{}: {e}", placement.from)))?,
            )
        } else {
            None
        };
        checked.push(Checked {
            from_path,
            to_path,
            within,
            placement,
        });
    }
    // No path is put there twice: not by two entries, and not by an entry
    // and what a directory holds.
    let mut targets = BTreeSet::new();
    for c in &checked {
        let below = c.within.iter().flat_map(|found| found.keys());
        for to in std::iter::once(c.to_path.clone())
            .chain(below.map(|path| format!("{}/{path}", c.to_path)))
        {
            if !targets.insert(to.clone()) {
                return Err(StepError::body(
                    NAME,
                    format!("{owner}: two entries put a file at /{to}"),
                ));
            }
        }
    }
    let mut key = KeyBuilder::new(NAME, 1)
        .config("owner", owner)
        .config("source entries", entries_text(&from))
        .input("source", tree_input(&from, NAME)?);
    for (i, c) in checked.iter().enumerate() {
        let p = c.placement;
        key = key.config(
            &format!("placement {i}"),
            format!(
                "{} {} {:?} {} {}",
                c.from_path, c.to_path, p.mode, p.uid, p.gid
            ),
        );
    }
    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[("tree", Path::new("tree"))],
        |work| {
            let out = work.dir().join("tree");
            make_dirs(&out).map_err(|e| StepError::body(NAME, e))?;
            for c in &checked {
                let p = c.placement;
                let dst = out.join(&c.to_path);
                let parent = dst.parent().unwrap_or(&out);
                make_dirs(parent).map_err(|e| StepError::body(NAME, e))?;
                let from = src.join(&c.from_path);
                // A directory another entry already put a file under is
                // there: this one's paths are laid into it.
                let placed = if c.within.is_some() {
                    copy_into(&from, &dst)
                } else {
                    copy(&from, &dst)
                };
                placed.map_err(|e| StepError::body(NAME, format!("{}: {e}", p.from)))?;
                if let Some(mode) = p.mode {
                    set_mode(&dst, mode).map_err(|e| StepError::body(NAME, e))?;
                }
            }
            Ok(())
        },
    )?;
    let object = made.outputs["tree"];
    let placed = store.path(&object);
    let mut entries = Vec::new();
    // A path's attributes are its own: they move with it.
    let xattrs_of = |from_path: &str| {
        from.entries
            .iter()
            .find(|entry| entry.path == from_path)
            .map(|entry| entry.xattrs.clone())
            .unwrap_or_default()
    };
    for c in &checked {
        let p = c.placement;
        let mode = match p.mode {
            Some(mode) => mode & 0o7777,
            None => stored_mode(&placed.join(&c.to_path)).map_err(|e| StepError::body(NAME, e))?,
        };
        entries.push(FileEntry {
            path: c.to_path.clone(),
            mode,
            uid: p.uid,
            gid: p.gid,
            xattrs: xattrs_of(&c.from_path),
        });
        // What a directory holds: the entry's owner and group, and the
        // mode each path has.
        for (path, Found { mode, .. }) in c.within.iter().flatten() {
            entries.push(FileEntry {
                path: format!("{}/{path}", c.to_path),
                mode: *mode,
                uid: p.uid,
                gid: p.gid,
                xattrs: xattrs_of(&format!("{}/{path}", c.from_path)),
            });
        }
    }
    entries.sort();
    Ok(Layer {
        owner: owner.to_string(),
        tree: Tree {
            object: object.into(),
            entries,
        },
        replaces: Vec::new(),
    })
}

/// One install entry, checked against its source.
struct Checked<'a> {
    from_path: String,
    to_path: String,
    /// For a directory: every path in it, relative to it.
    within: Option<BTreeMap<String, Found>>,
    placement: &'a Placement,
}

/// Copies the directory `from` to `to`, which may be there already with
/// other files in it: each path of `from` is laid into it, and `to` takes
/// `from`'s mode.
fn copy_into(from: &Path, to: &Path) -> std::io::Result<()> {
    if !to.is_dir() {
        return copy(from, to);
    }
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if entry.file_type()?.is_dir() {
            copy_into(&src, &dst)?;
        } else {
            copy(&src, &dst)?;
        }
    }
    std::fs::set_permissions(to, std::fs::metadata(from)?.permissions())
}

fn stored_mode(path: &Path) -> std::io::Result<u32> {
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::symlink_metadata(path)?;
    Ok(if meta.file_type().is_symlink() {
        0
    } else {
        meta.permissions().mode() & 0o7777
    })
}
