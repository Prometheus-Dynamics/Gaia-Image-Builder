//! The types that cross Gaia's node ports.
//!
//! Each is a structured Daedalus type (`#[derive(Type)]`) under a pinned key,
//! so the planner sees its fields and nothing at a port is opaque:
//!
//! | Key | Type |
//! |---|---|
//! | `gaia:object` | [`StoreRef`]: a file or tree in the content store |
//! | `gaia:artifact` | [`Artifact`]: something a step made, with its kind |
//! | `gaia:tree` | [`Tree`]: a stored tree plus owners and modes for its paths |
//! | `gaia:file-entry` | [`FileEntry`]: one path's mode and owner |
//! | `gaia:image` | [`Image`]: an image, its size and its partitions |
//! | `gaia:partition` | [`Partition`]: one partition of an image |
//! | `gaia:target` | [`Target`]: architecture, CPU and OS |
//! | `gaia:size` | [`Size`]: a size in bytes |
//! | `gaia:layer` | [`Layer`]: one owner's tree in an image |
//! | `gaia:placement` | [`Placement`]: one install entry of a component |
//! | `gaia:placements` | [`Placements`]: a component's install entries from one tree |
//! | `gaia:account` | [`Account`]: a user a component needs |
//! | `gaia:account-group` | [`AccountGroup`]: a group a component needs |
//! | `gaia:package-control` | [`Control`]: what a package says about itself |
//! | `gaia:disk-layout` | [`DiskLayout`]: a disk's table and the board's partitions |
//! | `gaia:disk-table` | [`DiskTable`]: a partition table's scheme and bounds |
//! | `gaia:disk-partition` | [`DiskPartition`]: one partition of a disk |
//! | `gaia:raw-blob` | [`RawBlob`]: bytes written at a fixed offset |
//! | `gaia:os-config` | [`OsConfig`]: an OS build's fragments, input trees and overrides |
//! | `gaia:buildroot-fragment` | [`ConfigFragment`]: a block of Buildroot config |
//! | `gaia:buildroot-host` | [`BuildrootHost`]: make, CPUs, jobs and the download cache |
//! | `gaia:kernel-contract` | [`KernelContract`]: what a kernel must have built in, by a file in an input tree |
//! | `gaia:source-override` | [`SourceOverride`]: a package built from an input tree |
//!
//! Kinds are open ([`ArtifactKind`], [`ImageKind`], [`PartitionRole`],
//! [`Arch`], [`Os`]): a known name, or `Other` with any name, so a `.uf2` or
//! `.ipk` output needs no type change.
//!
//! Artifacts, images and trees fan out: each has a copy conversion
//! ([`NODES`]) the planner inserts where several nodes take one by value.
//!
//! Every type is `serde` serializable: that is its value form for reports
//! and for anything stored. An open kind serializes as its plain name.

mod copies;
mod disk;
mod image;
mod kind;
mod layer;
mod object;
mod os;
mod package;
mod target;

pub use disk::{DiskLayout, DiskPartition, DiskTable, RawBlob, TableScheme};
pub use image::{Image, ImageKind, Partition, PartitionRole, Size};
pub use layer::{
    Account, AccountGroup, Layer, Owned, Placement, Placements, owned_digest, xattrs_not_kept,
};
pub use object::{Artifact, ArtifactKind, FileEntry, ObjectKind, StoreRef, Tree};
pub use os::{
    BuildrootHost, ConfigFragment, KernelContract, OsConfig, SourceOverride, UBOOT_FORMATS,
};
pub use package::{Control, Icon, Member, icon_check, icon_name_ok, member_name_ok};
pub use target::{Arch, Os, Target};

/// The copy conversions of the port types (see `copies`), for a registry.
pub const NODES: [&daedalus::prelude::NodeRecord; 4] = [
    &copies::COPY_ARTIFACT_NODE,
    &copies::COPY_IMAGE_NODE,
    &copies::COPY_TREE_NODE,
    &copies::COPY_CONTROL_NODE,
];

/// Every type's key, port types first, then the kinds and enums inside them.
pub const KEYS: [&str; 32] = [
    "gaia:object",
    "gaia:artifact",
    "gaia:tree",
    "gaia:file-entry",
    "gaia:image",
    "gaia:partition",
    "gaia:target",
    "gaia:size",
    "gaia:layer",
    "gaia:placement",
    "gaia:placements",
    "gaia:account",
    "gaia:account-group",
    "gaia:package-control",
    "gaia:package-member",
    "gaia:package-icon",
    "gaia:disk-layout",
    "gaia:disk-table",
    "gaia:disk-partition",
    "gaia:raw-blob",
    "gaia:os-config",
    "gaia:buildroot-fragment",
    "gaia:buildroot-host",
    "gaia:source-override",
    "gaia:kernel-contract",
    "gaia:object-kind",
    "gaia:artifact-kind",
    "gaia:image-kind",
    "gaia:partition-role",
    "gaia:table-scheme",
    "gaia:arch",
    "gaia:os",
];

/// The names a `[generate]` tool's argument may hold: its source tree, the
/// board's description file, the directory it writes into, the slot's id,
/// how the build was made ([`BUILD_NAME`]) and the medium the board's image
/// is written to ([`MEDIUM_NAME`]).
pub const GENERATE_NAMES: [&str; 6] = [
    "@source@",
    "@description@",
    "@out@",
    "@slot@",
    BUILD_NAME,
    MEDIUM_NAME,
];

/// The name, in any generator run's arguments, of how the build was made:
/// [`BUILD_CLEAN`], or [`BUILD_DEV_REUSE`] for `gaia build --dev-reuse`
/// (the run record's `build`). A tool that writes it into what it makes
/// lets the board tell a dev build's output from a clean one's. A step is
/// keyed on it only when one of its arguments names it.
pub const BUILD_NAME: &str = "@build@";
/// The name, in any generator run's arguments, of the medium the board's
/// image is written to: its `[flash] medium` as the board file writes it
/// (`sd`, `emmc`, `spi-nand`, `spi-nor`). An argument that names it on a
/// board that states none is refused. A step is keyed on it only when one
/// of its arguments names it.
pub const MEDIUM_NAME: &str = "@medium@";

/// [`BUILD_NAME`] in a clean build.
pub const BUILD_CLEAN: &str = "clean";
/// [`BUILD_NAME`] in a `gaia build --dev-reuse` build.
pub const BUILD_DEV_REUSE: &str = "dev-reuse";

/// The value of [`BUILD_NAME`] a generator step is given (none in a clean
/// build), or why it is not one.
pub fn build_mode(given: Option<&str>) -> Result<&'static str, String> {
    match given.unwrap_or(BUILD_CLEAN) {
        BUILD_CLEAN => Ok(BUILD_CLEAN),
        BUILD_DEV_REUSE => Ok(BUILD_DEV_REUSE),
        other => Err(format!(
            "build {other:?}: the build is {BUILD_CLEAN} or {BUILD_DEV_REUSE}"
        )),
    }
}

/// The names an argument of a `[generate.image]` or `[generate.bundle]`
/// run may hold: the tool's source tree, the board's description file, the
/// payload directory, the slot's id, the image's size in bytes and the file
/// to write; and, where the recipe gives them, the slot's root image, its
/// verity table, and the product's name and version;
/// a directory the tool writes the payload into as it bundled it; what
/// identifies the signing key; the file of its public half; the slot's
/// bundle; how the build was made ([`BUILD_NAME`]); and the board's medium
/// ([`MEDIUM_NAME`]).
/// The name a component's keys file has in the tree a generator run is
/// given it in: `@keys@` is that file.
pub const GENERATE_KEYS_NAME: &str = "keys";

/// The signatures Gaia makes on this machine for what a generate run
/// wrote, by the format a component's runs name as `signature`. A signing
/// key never enters a sandbox.
pub const SIGNATURE_FORMATS: [&str; 1] = ["lemnos-slot-bundle"];

pub const GENERATE_IMAGE_NAMES: [&str; 23] = [
    "@source@",
    "@description@",
    "@payload@",
    "@slot@",
    "@size@",
    "@out@",
    "@rootfs@",
    "@verity-table@",
    "@product@",
    "@version@",
    "@payload-out@",
    "@key-id@",
    "@pubkey@",
    "@bundle@",
    "@boot-image@",
    "@keys@",
    "@time@",
    "@data-size@",
    "@firmware@",
    "@extra-files@",
    "@extra-file-args@",
    BUILD_NAME,
    MEDIUM_NAME,
];

/// The per-file names expanded inside `[generate.image]`'s `extra_file_args`
/// wherever `@extra-file-args@` appears: the file's sandbox path and its
/// relative destination path in the boot partition.
pub const EXTRA_FILE_ARGS_TOKENS: [&str; 2] = ["@extra-src@", "@extra-dest@"];

/// The `@name@` words of `text` that are none of [`GENERATE_NAMES`].
pub fn unknown_generate_names(text: &str) -> Vec<String> {
    unknown_names(text, &GENERATE_NAMES)
}

/// The names of the `@tool:NAME@` words of `text`, in order: a run of a
/// generator's tool naming another component's program, which the
/// component's `tools` maps. NAME is lowercase letters, digits and `-`.
pub fn tool_refs(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("@tool:") {
        let after = &rest[start + "@tool:".len()..];
        match after.find('@') {
            Some(end) => {
                names.push(after[..end].to_string());
                rest = &after[end + 1..];
            }
            None => break,
        }
    }
    names
}

/// The `@name@` words of `text` that are none of `names`. A word between
/// two `@` that is no name (lowercase letters, digits and `-`) is not one:
/// `user@host` and a path with an `@` in it are left alone.
pub fn unknown_names(text: &str, names: &[&str]) -> Vec<String> {
    let mut unknown = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('@') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('@') else { break };
        let word = &after[..end];
        let whole = format!("@{word}@");
        let is_name = !word.is_empty()
            && word
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if is_name && !names.contains(&whole.as_str()) {
            unknown.push(whole);
        }
        rest = if is_name {
            &after[end + 1..]
        } else {
            &after[end..]
        };
    }
    unknown
}
