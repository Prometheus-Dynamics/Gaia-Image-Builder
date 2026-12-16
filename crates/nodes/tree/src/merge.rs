//! `gaia.tree.merge`: layers into one tree, every path owned.

use crate::walk::{Found, Node, inside, list, make_dirs, set_mode};
use crate::{entries_text, tree_input};
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind, FileEntry, Layer, Owned, Tree};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const NAME: &str = "gaia.tree.merge";

/// Who has a path in the merged tree, and where it comes from.
struct Claim {
    node: Node,
    mode: u32,
    /// The file mode stored on disk in `from`, so `write` skips redundant chmods.
    src_mode: u32,
    uid: u32,
    gid: u32,
    /// The extended attributes the layer gives the path, if any.
    xattrs: BTreeMap<String, Vec<u8>>,
    owners: Vec<String>,
    /// The layer's stored tree the path is copied from.
    from: PathBuf,
    /// The layer that replaced it, once one has.
    replaced_by: Option<String>,
    /// For a directory: whether a layer chose its mode and owner (an entry
    /// for it, or a stored mode that is not the plain 0755). A directory a
    /// layer has only because a file is under it is not chosen.
    chosen: bool,
}

/// The mode a directory has when nothing chose one.
const PLAIN_DIR: u32 = 0o755;

/// The node: any number of layers, on ports `layers0`, `layers1` and so
/// on, merged in port order.
#[node(id = "gaia.tree.merge", inputs(store, layers), outputs(tree, owners))]
pub fn tree_merge(
    store: &str,
    layers: FanIn<'_, Layer>,
    cx: &Ctx,
) -> Result<(Tree, Artifact), StepError> {
    let layers: Vec<Layer> = layers.iter().map(|layer| (*layer).clone()).collect();
    merge_layers(store, &layers, cx)
}

/// The merged tree, and `owners.json`: every path with its mode, owner ids
/// and the layers that claim it.
pub fn merge_layers(
    store: &str,
    layers: &[Layer],
    cx: &Ctx,
) -> Result<(Tree, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let mut key = KeyBuilder::new(NAME, 1);
    for (i, layer) in layers.iter().enumerate() {
        key = key
            .config(&format!("layer {i} owner"), &layer.owner)
            .config(&format!("layer {i} entries"), entries_text(&layer.tree))
            .config(&format!("layer {i} replaces"), layer.replaces.join("\n"))
            .input(&format!("layer {i}"), tree_input(&layer.tree, NAME)?);
    }
    let mut built_entries: Option<Vec<FileEntry>> = None;
    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("tree", Path::new("tree")),
            ("owners", Path::new("owners.json")),
        ],
        |work| {
            let claims = claim(&store, layers)?;
            let out = work.dir().join("tree");
            write(&out, &claims).map_err(|e| StepError::body(NAME, e))?;
            let mut owned = Vec::with_capacity(claims.len());
            let mut entries = Vec::with_capacity(claims.len());
            for (path, c) in claims {
                owned.push(Owned {
                    path: path.clone(),
                    mode: c.mode,
                    uid: c.uid,
                    gid: c.gid,
                    xattrs: c.xattrs.clone(),
                    owners: c.owners,
                });
                entries.push(FileEntry {
                    path,
                    mode: c.mode,
                    uid: c.uid,
                    gid: c.gid,
                    xattrs: c.xattrs,
                });
            }
            let text = serde_json::to_vec_pretty(&owned).map_err(|e| StepError::body(NAME, e))?;
            std::fs::write(work.dir().join("owners.json"), text)
                .map_err(|e| StepError::body(NAME, e))?;
            built_entries = Some(entries);
            Ok(())
        },
    )?;
    let owners_ref = made.outputs["owners"];
    let entries = match built_entries {
        Some(entries) => entries,
        None => {
            let owned: Vec<Owned> = serde_json::from_slice(
                &std::fs::read(store.path(&owners_ref)).map_err(|e| StepError::body(NAME, e))?,
            )
            .map_err(|e| StepError::body(NAME, e))?;
            owned
                .into_iter()
                .map(|o| FileEntry {
                    path: o.path,
                    mode: o.mode,
                    uid: o.uid,
                    gid: o.gid,
                    xattrs: o.xattrs,
                })
                .collect()
        }
    };
    Ok((
        Tree {
            object: made.outputs["tree"].into(),
            entries,
        },
        Artifact {
            kind: ArtifactKind::parse("owners"),
            object: owners_ref.into(),
        },
    ))
}

/// Every path of every layer, claimed in order.
fn claim(store: &Store, layers: &[Layer]) -> Result<BTreeMap<String, Claim>, StepError> {
    let mut claims: BTreeMap<String, Claim> = BTreeMap::new();
    let mut has_links = false;
    for layer in layers {
        let owner = &layer.owner;
        let root = layer.tree.object.path_in(store).ok_or_else(|| {
            StepError::body(NAME, format!("{owner}: its tree is not in the store"))
        })?;
        let found = list(&root).map_err(|e| StepError::body(NAME, format!("{owner}: {e}")))?;
        let mut set: BTreeMap<&str, &gaia_types::FileEntry> = BTreeMap::new();
        for entry in &layer.tree.entries {
            if !found.contains_key(&entry.path) {
                return Err(StepError::body(
                    NAME,
                    format!(
                        "{owner}: an owner is set for {}, which it does not have",
                        entry.path
                    ),
                ));
            }
            set.insert(&entry.path, entry);
        }
        let replaces: BTreeSet<String> = layer
            .replaces
            .iter()
            .map(|path| inside(path))
            .collect::<Result<_, _>>()
            .map_err(|e| StepError::body(NAME, format!("{owner}: {e}")))?;
        for path in &replaces {
            if !found.contains_key(path) {
                return Err(StepError::body(
                    NAME,
                    format!("{owner}: it replaces {path}, which it does not have"),
                ));
            }
        }
        for (
            path,
            Found {
                node,
                mode: src_mode,
            },
        ) in found
        {
            // A path through a directory that an earlier layer made a link
            // to another directory of the image (`/lib` to `usr/lib`) is
            // the path under that directory: one tree with a merged `/usr`
            // and another that writes `/lib/modules` mean the same place.
            let redirected = if has_links {
                redirect(&claims, &path, node == Node::Dir)
            } else {
                None
            };
            if let Some(ref through) = redirected
                && node == Node::Dir
                && claims.contains_key(through)
            {
                // The directory itself is the one the link names: nothing
                // of this layer's to add but its name as an owner.
                if let Some(old) = claims.get_mut(through)
                    && old.node == Node::Dir
                    && !old.owners.contains(owner)
                {
                    old.owners.push(owner.clone());
                }
                continue;
            }
            let from = root.join(&path);
            let is_link = matches!(node, Node::Link(_));
            let chosen = set.contains_key(path.as_str()) || src_mode != PLAIN_DIR;
            let (mode, uid, gid, xattrs) = match set.get(path.as_str()) {
                Some(entry) => (
                    entry.mode & 0o7777,
                    entry.uid,
                    entry.gid,
                    entry.xattrs.clone(),
                ),
                None => (src_mode, 0, 0, BTreeMap::new()),
            };
            let new = Claim {
                chosen,
                node,
                mode,
                src_mode,
                uid,
                gid,
                xattrs,
                owners: vec![owner.clone()],
                from,
                replaced_by: None,
            };
            let path = redirected.unwrap_or(path);
            let Some(old) = claims.get_mut(&path) else {
                has_links |= is_link;
                claims.insert(path, new);
                continue;
            };
            let same = (old.mode, old.uid, old.gid, &old.xattrs)
                == (new.mode, new.uid, new.gid, &new.xattrs);
            if old.node == Node::Dir && new.node == Node::Dir && same {
                old.owners.push(owner.clone());
                old.chosen |= new.chosen;
                continue;
            }
            // A directory one layer chose a mode and owner for, and another
            // has only as the parent of its files: the choice stands. Two
            // different choices are still a conflict.
            if old.node == Node::Dir && new.node == Node::Dir && old.chosen != new.chosen {
                let mut owners = std::mem::take(&mut old.owners);
                owners.push(owner.clone());
                if new.chosen {
                    *old = Claim { owners, ..new };
                } else {
                    old.owners = owners;
                }
                continue;
            }
            if replaces.contains(&path) {
                if let Some(first) = &old.replaced_by {
                    return Err(StepError::body(
                        NAME,
                        format!("/{path}: replaced by both {first} and {owner}"),
                    ));
                }
                has_links |= is_link;
                *old = Claim {
                    replaced_by: Some(owner.clone()),
                    ..new
                };
                continue;
            }
            let theirs = old.owners.join(", ");
            let why = if old.node != new.node {
                format!(
                    "{} in {theirs}, {} in {owner}",
                    old.node.name(),
                    new.node.name()
                )
            } else if old.node == Node::Dir
                && (old.mode, old.uid, old.gid) == (new.mode, new.uid, new.gid)
            {
                format!("different extended attributes in {theirs} and in {owner}")
            } else if old.node == Node::Dir {
                format!(
                    "{:o} {}:{} in {theirs}, {:o} {}:{} in {owner}",
                    old.mode, old.uid, old.gid, new.mode, new.uid, new.gid
                )
            } else {
                format!("claimed by both {theirs} and {owner}")
            };
            return Err(StepError::body(NAME, format!("/{path}: {why}")));
        }
    }
    // A path under something that is not a directory, from another layer.
    for path in claims.keys() {
        if let Some((parent, _)) = path.rsplit_once('/')
            && claims.get(parent).is_some_and(|c| c.node != Node::Dir)
        {
            let (a, b) = (&claims[parent], &claims[path]);
            return Err(StepError::body(
                NAME,
                format!(
                    "/{path}: in {}, under /{parent}, {} in {}",
                    b.owners.join(", "),
                    a.node.name(),
                    a.owners.join(", ")
                ),
            ));
        }
    }
    Ok(claims)
}

/// `path` with every leading directory that an earlier layer claimed as a
/// link to a directory inside the image replaced by that directory; and the
/// path itself too, when it is a directory here (`whole`). Returns `None`
/// without allocating when no prefix matches a symlink.
fn redirect(claims: &BTreeMap<String, Claim>, path: &str, whole: bool) -> Option<String> {
    let mut owned: Option<String> = None;
    // Links to links end; a loop of them is cut off.
    for _ in 0..16 {
        let cur = owned.as_deref().unwrap_or(path);
        let mut moved = None;
        let bytes = cur.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'/'
                && let Some(next) = try_redirect_prefix(claims, cur, i)
            {
                moved = Some(next);
                break;
            }
        }
        if moved.is_none() && whole {
            moved = try_redirect_prefix(claims, cur, cur.len());
        }
        match moved {
            Some(next) => owned = Some(next),
            None => break,
        }
    }
    owned
}

fn try_redirect_prefix(claims: &BTreeMap<String, Claim>, cur: &str, end: usize) -> Option<String> {
    let prefix = &cur[..end];
    let Claim {
        node: Node::Link(target),
        ..
    } = claims.get(prefix)?
    else {
        return None;
    };
    let mut at: Vec<&str> = if target.is_absolute() {
        Vec::new()
    } else if let Some((parent, _)) = prefix.rsplit_once('/') {
        parent.split('/').collect()
    } else {
        Vec::new()
    };
    let mut inside = true;
    for part in target.components() {
        match part {
            std::path::Component::Normal(name) => match name.to_str() {
                Some(name) => at.push(name),
                None => inside = false,
            },
            std::path::Component::ParentDir => inside &= at.pop().is_some(),
            _ => {}
        }
    }
    let to = at.join("/");
    // To a directory of the image, or to another link (followed
    // the next time round).
    if !inside || !claims.get(&to).is_some_and(|c| c.node != Node::File) {
        return None;
    }
    let rest = cur.get(end + 1..).unwrap_or("");
    Some(if rest.is_empty() {
        to
    } else {
        format!("{to}/{rest}")
    })
}

/// Writes the claimed paths, parents first, then sets each mode (deepest
/// first, so a read-only directory is set after what it holds).
fn write(out: &Path, claims: &BTreeMap<String, Claim>) -> std::io::Result<()> {
    make_dirs(out)?;
    for (path, claim) in claims {
        let dst = out.join(path);
        match &claim.node {
            Node::Dir => std::fs::create_dir(&dst)?,
            Node::File => {
                gaia_store::copy_file(&claim.from, &dst)?;
            }
            Node::Link(target) => std::os::unix::fs::symlink(target, &dst)?,
        }
    }
    for (path, claim) in claims.iter().rev() {
        match claim.node {
            Node::Dir => set_mode(&out.join(path), claim.mode)?,
            Node::File if claim.mode != claim.src_mode => set_mode(&out.join(path), claim.mode)?,
            Node::File | Node::Link(_) => {}
        }
    }
    Ok(())
}
