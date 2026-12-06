//! `gaia.tree.pick`: one file of a tree, as a tree of its own.

use crate::walk::inside;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind, Tree};
use std::path::Path;

const NAME: &str = "gaia.tree.pick";

/// The file at `path` in `tree`, alone in a new tree at the same path.
///
/// For a step that reads one file of a large source: given the whole
/// source it would run again on any change to it; given this, only when
/// the file changes.
#[node(id = "gaia.tree.pick", inputs(store, tree, path), outputs(tree))]
pub fn tree_pick(store: &str, tree: Tree, path: &str, cx: &Ctx) -> Result<Tree, StepError> {
    let fail = |why: String| StepError::body(NAME, why);
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let relative = inside(path).map_err(fail)?;
    let object = tree
        .object
        .object_ref()
        .ok_or_else(|| fail("a tree that is not in the store".into()))?;
    let src = store.path(&object).join(&relative);
    if !src.is_file() {
        return Err(fail(format!("the tree has no file {relative}")));
    }
    let key = KeyBuilder::new(NAME, 1)
        .config("path", &relative)
        .input("tree", object.digest)
        .finish();
    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[("tree", Path::new("tree"))],
        |work| {
            let io = |e: std::io::Error| StepError::body(NAME, e.to_string());
            let to = work.dir().join("tree").join(&relative);
            std::fs::create_dir_all(to.parent().unwrap_or(work.dir())).map_err(io)?;
            gaia_store::copy_file(&src, &to).map_err(io)?;
            Ok(())
        },
    )?;
    Ok(Tree {
        object: made.outputs["tree"].into(),
        entries: Vec::new(),
    })
}

const FILE_NAME: &str = "gaia.tree.pick-file";

/// The file at `path` in `tree`, as an artifact of its own: for a step that
/// takes one file (a partition table, a bootloader) from a source. Its kind
/// is the file's extension (`file` without one). A step it feeds keys on
/// the file's content, so a change elsewhere in the tree changes nothing.
#[node(
    id = "gaia.tree.pick-file",
    inputs(store, tree, path),
    outputs(artifact)
)]
pub fn tree_pick_file(
    store: &str,
    tree: Tree,
    path: &str,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let fail = |why: String| StepError::body(FILE_NAME, why);
    let store = Store::open(store).map_err(StepError::store(FILE_NAME))?;
    let relative = inside(path).map_err(fail)?;
    let object = tree
        .object
        .object_ref()
        .ok_or_else(|| fail("a tree that is not in the store".into()))?;
    let src = store.path(&object).join(&relative);
    if !src.is_file() {
        return Err(fail(format!("the tree has no file {relative}")));
    }
    let key = KeyBuilder::new(FILE_NAME, 1)
        .config("path", &relative)
        .input("tree", object.digest)
        .finish();
    let made = Step::new(&store, cx, FILE_NAME, key).look_up_or_make(
        &[("artifact", Path::new("file"))],
        |work| {
            let io = |e: std::io::Error| StepError::body(FILE_NAME, e.to_string());
            gaia_store::copy_file(&src, work.dir().join("file")).map_err(io)?;
            Ok(())
        },
    )?;
    let kind = Path::new(&relative)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("file");
    Ok(Artifact {
        kind: ArtifactKind::parse(kind),
        object: made.outputs["artifact"].into(),
    })
}
