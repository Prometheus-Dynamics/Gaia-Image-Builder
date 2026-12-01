//! `gaia.source.text`: a file Gaia itself carries (a patch, a config
//! fragment), given as its text, as a stored tree that holds that one file
//! under its name.

use daedalus::prelude::*;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store};
use gaia_types::Tree;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const NAME: &str = "gaia.source.text";

/// Stores `text` as the file `name` (0644) in a tree, keyed on the text's
/// digest and `name`.
#[node(id = "gaia.source.text", inputs(store, text, name), outputs(tree))]
pub fn source_text(store: &str, text: &str, name: &str, cx: &Ctx) -> Result<Tree, StepError> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return Err(StepError::body(
            NAME,
            format!("`{name}` is not a file name"),
        ));
    }
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let key = KeyBuilder::new(NAME, 1)
        .input("text", Digest::of_bytes(text.as_bytes()))
        .config("name", name)
        .finish();
    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[("tree", Path::new("tree"))],
        |work| {
            let dir = work.dir().join("tree");
            std::fs::create_dir(&dir).map_err(|e| StepError::body(NAME, e))?;
            let file = dir.join(name);
            std::fs::write(&file, text).map_err(|e| StepError::body(NAME, e))?;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))
                .map_err(|e| StepError::body(NAME, e))
        },
    )?;
    Ok(Tree {
        object: made.outputs["tree"].into(),
        entries: Vec::new(),
    })
}
