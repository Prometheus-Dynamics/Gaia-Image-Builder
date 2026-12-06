//! File trees for an image: each component's files placed with their modes
//! and owners, the files generated from descriptions, and all of it merged
//! with an owner named for every path.
//!
//! - **`gaia.tree.place`**: a component's install entries, taken from a
//!   tree (its build output or its files) and placed at their paths in the
//!   image with their modes and owners. Gives the component's
//!   [`Layer`](gaia_types::Layer).
//! - **`gaia.tree.accounts`**: the users and groups components need, added
//!   to the base's `/etc/passwd`, `/etc/group` and `/etc/shadow` (a locked
//!   `*` shadow entry each, as mkusers writes a system user's). Ids not
//!   given are the lowest free from 100 to 999 (mkusers' system range)
//!   after the base's and the fixed ones: groups by name, then users by
//!   name, a user's own group taking its uid when that is free. A fixed id
//!   another name has, a missing group, or a name declared two ways is an
//!   error naming both. Gives a layer that replaces those three files.
//! - **`gaia.tree.services`**: the units components enable, as the links
//!   `systemctl enable` makes, read from each unit's `[Install]` section in
//!   the tree the other layers merge into.
//! - **`gaia.tree.assemble`**: one file made of several owners' parts
//!   (the OS's file, components' fragments) in a stated order, refusing two
//!   rules of one name. Gives a layer that replaces the OS's file.
//! - **`gaia.tree.merge`**: layers into one tree, in order. The node takes
//!   them as a fan-in (`layers0`, `layers1`, ...), one edge per layer;
//!   [`merge_layers`] takes a slice. Two layers
//!   claiming one path is an error naming both, unless the later one says it
//!   replaces that path (and only one may). A directory may be shared when
//!   both give it the same mode and owner. Every path of the result has an
//!   entry: its mode, its owner ids, and the layers that own it.
//!
//! - **`gaia.tree.select`**: declared files of a build's output (`path` or
//!   `path=to`) added to a tree: a boot directory's device trees and
//!   overlays, at the paths the firmware reads.
//! - **`gaia.tree.text`**: a text file written from a setting (a firmware's
//!   config.txt, a command line) added to a tree.
//!
//! The store keeps modes but never owners, so a tree's owners are in
//! [`Tree::entries`]. [`owned_digest`](gaia_types::owned_digest) is the digest of a tree with its
//! entries: what a later step keys on so an owner change reaches it.

mod accounts;
mod artifact;
mod assemble;
mod by_role;
mod cmdline;
mod file;
mod generate;
mod generate_image;
mod layer;
mod links;
mod merge;
mod overlay;
mod pick;
mod place;
mod role;
mod select;
mod services;
pub mod slot_signature;
mod text;
mod under;
mod walk;

pub use accounts::tree_accounts;
pub use assemble::{OS_PART, OWNER as ASSEMBLED_OWNER, assemble, tree_assemble};
pub use by_role::{Record, RecordRole, placements, records, tree_by_role};
pub use cmdline::{
    assemble as cmdline_assemble, cmdline, names_slot as cmdline_names_slot, root_hash_of,
};
pub use file::tree_file;
pub use generate::{TOKENS, generate, unknown_tokens};
pub use generate_image::{
    Runs as ImageRuns, TOKENS as IMAGE_TOKENS, generate_image, generate_tree,
    unknown_tokens as unknown_image_tokens,
};
pub use layer::tree_layer;
pub use links::tree_links;
pub use merge::{merge_layers, tree_merge};
pub use overlay::{
    compiler as overlay_compiler, devicetree_overlay, version_of as overlay_version_of,
};
pub use pick::{tree_pick, tree_pick_file};
pub use place::tree_place;
pub use role::tree_role;
pub use select::tree_select;
pub use services::{enable_units, tree_services, undeclared};
pub use text::tree_text;
pub use under::tree_under;

use daedalus::prelude::*;
use gaia_store::Digest;
use gaia_types::Tree;

/// The nodes, for a registry.
pub const NODES: [&NodeRecord; 21] = [
    &artifact::TREE_ARTIFACT_NODE,
    &generate_image::GENERATE_IMAGE_NODE,
    &generate_image::GENERATE_TREE_NODE,
    &role::TREE_ROLE_NODE,
    &by_role::TREE_BY_ROLE_NODE,
    &generate::GENERATE_NODE,
    &cmdline::CMDLINE_NODE,
    &overlay::DEVICETREE_OVERLAY_NODE,
    &pick::TREE_PICK_NODE,
    &pick::TREE_PICK_FILE_NODE,
    &under::TREE_UNDER_NODE,
    &place::TREE_PLACE_NODE,
    &file::TREE_FILE_NODE,
    &select::TREE_SELECT_NODE,
    &text::TREE_TEXT_NODE,
    &layer::TREE_LAYER_NODE,
    &links::TREE_LINKS_NODE,
    &accounts::TREE_ACCOUNTS_NODE,
    &services::TREE_SERVICES_NODE,
    &assemble::TREE_ASSEMBLE_NODE,
    &merge::TREE_MERGE_NODE,
];

/// A tree's digest, for a key.
pub(crate) fn tree_input(tree: &Tree, name: &str) -> Result<Digest, gaia_step::StepError> {
    tree.object
        .object_ref()
        .map(|object| object.digest)
        .ok_or_else(|| gaia_step::StepError::body(name, "a tree that is not in the store"))
}

/// A tree's entries, for a key.
pub(crate) fn entries_text(tree: &Tree) -> String {
    let mut entries = tree.entries.clone();
    entries.sort();
    entries
        .iter()
        .flat_map(|e| {
            let mut lines = vec![format!("{} {:o} {} {}", e.path, e.mode, e.uid, e.gid)];
            // An attribute's value, in hex, for each one the path has.
            for (name, value) in &e.xattrs {
                let hex: String = value.iter().map(|byte| format!("{byte:02x}")).collect();
                lines.push(format!("{} xattr {name} {hex}", e.path));
            }
            lines
        })
        .collect::<Vec<_>>()
        .join("\n")
}
