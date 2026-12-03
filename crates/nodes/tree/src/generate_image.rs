//! `gaia.generate.image`: one image file written by a component's tool from
//! a tree the build gives it.
//!
//! Where [`crate::generate`] runs a tool on the board's description alone,
//! this runs the same tool on the description and a *payload*: a tree of
//! what the build made, each file under the name of what it is. The tool
//! owns the format of what it writes (a boot partition with its own
//! records and names); the build owns the size, which is the image
//! layout's, and nothing else of it.
//!
//! Up to three runs of the tool, each a list of arguments:
//!
//! - `fit` (optional), before anything is written: the tool says whether
//!   the payload fits, and fails when it does not.
//! - `args`: writes the image, the one file `@out@`.
//! - `verify` (optional): the tool reads back what it wrote; a non-zero
//!   exit fails the step.
//!
//! What the runs print on standard output, in that order, is kept as the
//! step's `report` (a line per role and its stored size, what was written,
//! a line per check of the read-back), so a board's sizes are set from a
//! build and not guessed, and what the tool found is on record.
//!
//! In an argument: `@source@` is the tool's source tree, `@description@`
//! the board's description file, `@payload@` the payload directory,
//! `@slot@` the image's slot id, `@size@` the image's size in bytes and
//! `@out@` the file to write. Any other `@name@` is refused.
//!
//! A recipe can give the run more, for a file that holds the whole slot (a
//! bundle an installer takes): `@rootfs@`, the slot's root image, and
//! `@verity-table@`, its table; `@product@` and `@version@`, the image's
//! own; and a signing key. The key is a file the environment names
//! (`key_env`), and it never enters the sandbox: no mount, variable or
//! argument of a run holds it. The tool writes the file unsigned, and Gaia
//! signs it here, on this machine, in the format the runs name
//! (`signature`, see [`crate::slot_signature`]), after checking that the
//! key is the one the build names (`key_id`, its key id). The bytes are
//! the ones the tool writes when it signs with that key itself. The key is
//! never stored, and the step is keyed on `key_id`, not on the key. With
//! no `size`, the file written may be any size.
//!
//! `@key-id@` is that identity. `@pubkey@` is the key's public half, a file another
//! variable names (`pubkey_env`), for the run's `verify_key_args`, which
//! are added to `verify` when the build signs: without it a tool can only
//! say the signature was not checked. And `@payload-out@` is a directory
//! the tool makes and writes the payload into as it bundled it: the step's
//! third output, `payload`, so the next step places the very bytes the
//! bundle's manifest names (an empty tree when no run asks for it).
//!
//! `@bundle@` is the slot's bundle, a file the recipe gives (a run that
//! installs the slot somewhere, say); `@boot-image@` the image's boot
//! partition image, another; `@data-size@` the size in bytes of the board's
//! partition the output is for, which the build reads from the board's
//! layout. `@firmware@` is the OS build's device trees and overlays, a
//! directory with a `<name>.dtbo` for each overlay its kernel built.
//! `@keys@` is a file of the tool's component (the keys the tool
//! writes into what it makes), and `@time@` the build's source date,
//! `1970-01-01T00:00:00Z`, the time every build of this builder has.
//!
//! `gaia.generate.tree` is the same with one difference: `@out@` is a
//! directory the tool makes and fills (a data partition's contents with
//! the slot installed in it, in the tool's own layout), the step's first
//! output, a tree. It has no size; the filesystem it goes into has.
//!
//! The tool runs as [`crate::generate`]'s does: sandboxed in the image it
//! was built in, with no network and nothing of this machine. The file
//! written must be exactly `size` bytes, when there is a size.

use crate::walk::inside;
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_sandbox::Sandbox;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store, Stream};
use gaia_types::{Artifact, ArtifactKind, StoreRef, Tree};
use serde::Deserialize;
use std::path::Path;
use std::sync::{Arc, Mutex};

const NAME: &str = "gaia.generate.image";
const TREE_NAME: &str = "gaia.generate.tree";
const TOOL: &str = "/tool";
const SOURCE: &str = "/source";
const DESCRIPTION: &str = "/description";
const PAYLOAD: &str = "/payload";
const OUT: &str = "/out";
/// Where the slot's root image, its verity table and the signing key's
/// public half are, when the recipe gives them: each one file.
const ROOTFS: &str = "/rootfs.img";
const TABLE: &str = "/verity-table";
const PUBKEY: &str = "/signing-pubkey";
/// Where the slot's bundle is, when the recipe gives it.
const BUNDLE: &str = "/bundle";
/// Where the boot partition image is, when the recipe gives it.
const BOOT_IMAGE: &str = "/boot-image";
/// Where the OS build's device trees and overlays are, when the recipe
/// gives them.
const FIRMWARE: &str = "/firmware";
/// Where extra boot files (from the board or product) are bound, when given.
const EXTRA_FILES: &str = "/extra-files";
/// Where each tool's build is, as `/tools/<name>`.
const TOOLS: &str = "/tools";
/// The directory the component's keys file is bound at, and its name there.
const KEYS: &str = "/keys";
use gaia_types::GENERATE_KEYS_NAME as KEYS_NAME;
/// The build's source date, as a run is given it: the epoch, as every
/// build of this builder is dated.
pub const TIME: &str = "1970-01-01T00:00:00Z";
/// The directory a run writes the payload into as it bundled it, in the
/// output directory.
const PAYLOAD_OUT: &str = "payload";
/// The file the tool writes, in the output directory.
const IMAGE: &str = "image";
pub use gaia_types::GENERATE_IMAGE_NAMES as TOKENS;

/// The `@name@` words of `arg` that are not one of [`TOKENS`].
pub fn unknown_tokens(arg: &str) -> Vec<String> {
    gaia_types::unknown_names(arg, &TOKENS)
}

/// The tool's runs, as a component states them.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Runs {
    #[serde(default)]
    pub fit: Vec<String>,
    pub args: Vec<String>,
    #[serde(default)]
    pub verify: Vec<String>,
    /// The format of the signature Gaia puts into what `args` wrote when
    /// the build has a signing key (see [`crate::slot_signature::FORMATS`]).
    #[serde(default)]
    pub signature: Option<String>,
    /// Added to `verify` when the build has a signing key: how the tool is
    /// given what to check the signature with (`@pubkey@`).
    #[serde(default)]
    pub verify_key_args: Vec<String>,
    /// Repeated once per file in `extra_files` wherever `@extra-file-args@`
    /// appears in `fit`, `args` or `verify`, substituting `@extra-src@` and
    /// `@extra-dest@`.
    #[serde(default)]
    pub extra_file_args: Vec<String>,
    /// Each `@tool:NAME@` a run names: NAME to the program's path in the
    /// build the step is given for NAME (`tools`, by `tool_names`).
    #[serde(default)]
    pub tools: std::collections::BTreeMap<String, String>,
}

/// The image `runs` (JSON of [`Runs`]) makes from `payload`: `size` bytes,
/// written by `program` of `tool`, with what its runs printed.
#[node(
    id = "gaia.generate.image",
    inputs(
        store,
        bwrap,
        root,
        tool,
        program,
        source,
        description,
        description_name,
        payload,
        runs,
        slot,
        size,
        rootfs,
        table,
        key_env,
        key_id,
        pubkey_env,
        product,
        version,
        bundle,
        boot_image,
        keys,
        data_size,
        firmware,
        tools,
        tool_names,
        build,
        medium,
        extra_files
    ),
    outputs(image, report, payload)
)]
#[allow(clippy::too_many_arguments)]
pub fn generate_image(
    store: &str,
    bwrap: &str,
    root: Tree,
    tool: Tree,
    program: &str,
    source: Tree,
    description: Tree,
    description_name: &str,
    payload: Tree,
    runs: &str,
    slot: &str,
    size: i64,
    rootfs: Option<&gaia_types::Image>,
    table: Option<&Artifact>,
    key_env: Option<&String>,
    key_id: Option<&String>,
    pubkey_env: Option<&String>,
    product: Option<&String>,
    version: Option<&String>,
    bundle: Option<&Artifact>,
    boot_image: Option<&Artifact>,
    keys: Option<&Tree>,
    data_size: Option<&i64>,
    firmware: Option<&Artifact>,
    tools: FanIn<'_, Tree>,
    tool_names: Option<&String>,
    build: Option<&String>,
    medium: Option<&String>,
    extra_files: Option<&Tree>,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Tree), StepError> {
    let (image, report, payload) = make(
        NAME,
        Writes::File,
        store,
        bwrap,
        root,
        tool,
        program,
        source,
        description,
        description_name,
        payload,
        runs,
        slot,
        size,
        rootfs,
        table,
        key_env,
        key_id,
        pubkey_env,
        product,
        version,
        bundle,
        More {
            boot_image,
            keys,
            data_size: data_size.copied(),
            firmware,
            extra_files,
            tools: tools.iter().map(|t| (*t).clone()).collect(),
            tool_names: tool_names.map(String::as_str).unwrap_or_default(),
            build: build.map(String::as_str),
            medium: medium.map(String::as_str),
        },
        cx,
    )?;
    Ok((
        Artifact {
            kind: ArtifactKind::parse("generated-image"),
            object: image,
        },
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: report,
        },
        Tree {
            object: payload,
            entries: Vec::new(),
        },
    ))
}

/// The directory `runs` makes: as [`generate_image`], with `@out@` a
/// directory the tool fills, and no size.
#[node(
    id = "gaia.generate.tree",
    inputs(
        store,
        bwrap,
        root,
        tool,
        program,
        source,
        description,
        description_name,
        payload,
        runs,
        slot,
        size,
        rootfs,
        table,
        key_env,
        key_id,
        pubkey_env,
        product,
        version,
        bundle,
        boot_image,
        keys,
        data_size,
        firmware,
        tools,
        tool_names,
        build,
        medium,
        extra_files
    ),
    outputs(tree, report, payload)
)]
#[allow(clippy::too_many_arguments)]
pub fn generate_tree(
    store: &str,
    bwrap: &str,
    root: Tree,
    tool: Tree,
    program: &str,
    source: Tree,
    description: Tree,
    description_name: &str,
    payload: Tree,
    runs: &str,
    slot: &str,
    size: i64,
    rootfs: Option<&gaia_types::Image>,
    table: Option<&Artifact>,
    key_env: Option<&String>,
    key_id: Option<&String>,
    pubkey_env: Option<&String>,
    product: Option<&String>,
    version: Option<&String>,
    bundle: Option<&Artifact>,
    boot_image: Option<&Artifact>,
    keys: Option<&Tree>,
    data_size: Option<&i64>,
    firmware: Option<&Artifact>,
    tools: FanIn<'_, Tree>,
    tool_names: Option<&String>,
    build: Option<&String>,
    medium: Option<&String>,
    extra_files: Option<&Tree>,
    cx: &Ctx,
) -> Result<(Tree, Artifact, Tree), StepError> {
    let (tree, report, payload) = make(
        TREE_NAME,
        Writes::Tree,
        store,
        bwrap,
        root,
        tool,
        program,
        source,
        description,
        description_name,
        payload,
        runs,
        slot,
        size,
        rootfs,
        table,
        key_env,
        key_id,
        pubkey_env,
        product,
        version,
        bundle,
        More {
            boot_image,
            keys,
            data_size: data_size.copied(),
            firmware,
            extra_files,
            tools: tools.iter().map(|t| (*t).clone()).collect(),
            tool_names: tool_names.map(String::as_str).unwrap_or_default(),
            build: build.map(String::as_str),
            medium: medium.map(String::as_str),
        },
        cx,
    )?;
    Ok((
        Tree {
            object: tree,
            entries: Vec::new(),
        },
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: report,
        },
        Tree {
            object: payload,
            entries: Vec::new(),
        },
    ))
}

/// What a recipe may give the runs beyond the rest.
struct More<'a> {
    boot_image: Option<&'a Artifact>,
    keys: Option<&'a Tree>,
    data_size: Option<i64>,
    firmware: Option<&'a Artifact>,
    extra_files: Option<&'a Tree>,
    /// The builds of the programs the runs name as `@tool:NAME@`, by the
    /// names in `tool_names` (separated by spaces, in the same order).
    tools: Vec<Tree>,
    tool_names: &'a str,
    /// How the build was made, for `@build@` (none: clean).
    build: Option<&'a str>,
    /// The board's medium, for `@medium@` (none: the board states none).
    medium: Option<&'a str>,
}

/// What a run writes at `@out@`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Writes {
    File,
    Tree,
}

#[allow(clippy::too_many_arguments)]
fn make(
    name: &'static str,
    writes: Writes,
    store: &str,
    bwrap: &str,
    root: Tree,
    tool: Tree,
    program: &str,
    source: Tree,
    description: Tree,
    description_name: &str,
    payload: Tree,
    runs: &str,
    slot: &str,
    size: i64,
    rootfs: Option<&gaia_types::Image>,
    table: Option<&Artifact>,
    key_env: Option<&String>,
    key_id: Option<&String>,
    pubkey_env: Option<&String>,
    product: Option<&String>,
    version: Option<&String>,
    bundle: Option<&Artifact>,
    more: More<'_>,
    cx: &Ctx,
) -> Result<(StoreRef, StoreRef, StoreRef), StepError> {
    let fail = |why: String| StepError::body(name, why);
    let store = Store::open(store).map_err(StepError::store(name))?;
    let in_store = |tree: &Tree, what: &str| {
        tree.object
            .object_ref()
            .ok_or_else(|| fail(format!("{what} is not in the store")))
    };
    let root_object = in_store(&root, "the image the tool runs in")?;
    let tool_object = in_store(&tool, "the tool")?;
    let source_object = in_store(&source, "the tool's source")?;
    let description_object = in_store(&description, "the board's description")?;
    let payload_object = in_store(&payload, "the payload")?;
    let program_rel = inside(program).map_err(fail)?;
    if !store.path(&tool_object).join(&program_rel).is_file() {
        return Err(fail(format!("the tool's build has no {program}")));
    }
    let described = inside(description_name).map_err(fail)?;
    if !store.path(&description_object).join(&described).is_file() {
        return Err(fail(format!(
            "the board's description {description_name} is not a file"
        )));
    }
    let runs: Runs = serde_json::from_str(runs).map_err(|e| {
        fail(format!(
            "the runs are not `fit`, `args` and `verify` lists: {e}"
        ))
    })?;
    if runs.args.is_empty() {
        return Err(fail("no `args`: nothing would write the image".into()));
    }
    // The signing key: a file the environment names, never a stored thing
    // and never in the sandbox. Gaia signs what the tool wrote, here; the
    // step is keyed on what the build says identifies the key, not on it.
    let key_env = key_env.map(String::as_str).unwrap_or_default();
    let key_id = key_id.map(String::as_str).unwrap_or_default();
    let key_file = if key_env.is_empty() {
        None
    } else {
        if key_id.is_empty() {
            return Err(fail(format!(
                "a signing key is taken from {key_env}, and nothing says which key it is: state its public key or id, which the step is keyed on in place of the key"
            )));
        }
        match runs.signature.as_deref() {
            Some(format) if crate::slot_signature::FORMATS.contains(&format) => {}
            Some(format) => {
                return Err(fail(format!(
                    "the runs' signature {format:?} is not one Gaia makes; the formats are {}",
                    crate::slot_signature::FORMATS.join(", ")
                )));
            }
            None => {
                return Err(fail(format!(
                    "a signing key is taken from {key_env}, and the tool's runs name no `signature` for Gaia to make: the key never enters the sandbox"
                )));
            }
        }
        let path = std::env::var_os(key_env)
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_file())
            .ok_or_else(|| {
                fail(format!(
                    "{key_env} is not set to a key file's path: the image is signed with the key it names"
                ))
            })?;
        Some(path)
    };
    // The public half, a file another variable names: for the tool to
    // check its own signature with. Public, so its bytes are in the key.
    let pubkey_env = pubkey_env.map(String::as_str).unwrap_or_default();
    let pubkey_file = if pubkey_env.is_empty() || key_file.is_none() {
        None
    } else {
        let path = std::env::var_os(pubkey_env)
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_file())
            .ok_or_else(|| {
                fail(format!(
                    "{pubkey_env} is not set to the signing key's public key file's path"
                ))
            })?;
        Some(path)
    };
    let mut verify_args = runs.verify.clone();
    if key_file.is_some() && !verify_args.is_empty() {
        verify_args.extend(runs.verify_key_args.iter().cloned());
    }
    let runs = Runs {
        verify: verify_args,
        ..runs
    };
    let rootfs_object = match rootfs {
        Some(image) => Some(
            image
                .object
                .object_ref()
                .ok_or_else(|| fail("the root image is not in the store".into()))?,
        ),
        None => None,
    };
    let table_object = match table {
        Some(table) => Some(
            table
                .object
                .object_ref()
                .ok_or_else(|| fail("the verity table is not in the store".into()))?,
        ),
        None => None,
    };
    let bundle_object = match bundle {
        Some(bundle) => Some(
            bundle
                .object
                .object_ref()
                .ok_or_else(|| fail("the bundle is not in the store".into()))?,
        ),
        None => None,
    };
    let boot_object = match more.boot_image {
        Some(image) => Some(
            image
                .object
                .object_ref()
                .ok_or_else(|| fail("the boot image is not in the store".into()))?,
        ),
        None => None,
    };
    let keys_object = match more.keys {
        Some(tree) => {
            let object = tree
                .object
                .object_ref()
                .ok_or_else(|| fail("the keys file is not in the store".into()))?;
            if !store.path(&object).join(KEYS_NAME).is_file() {
                return Err(fail(format!("the keys tree has no file `{KEYS_NAME}`")));
            }
            Some(object)
        }
        None => None,
    };
    let firmware_object = match more.firmware {
        Some(tree) => Some(
            tree.object
                .object_ref()
                .ok_or_else(|| fail("the device trees are not in the store".into()))?,
        ),
        None => None,
    };
    let extra_files_object = match more.extra_files {
        Some(tree) => Some(in_store(tree, "the extra boot files")?),
        None => None,
    };
    // The other components' programs: each given build has the program the
    // runs map its name to, and each name a run uses is given.
    let tool_names: Vec<&str> = more.tool_names.split_whitespace().collect();
    if tool_names.len() != more.tools.len() {
        return Err(fail(format!(
            "{} tool builds are given and {} names for them",
            more.tools.len(),
            tool_names.len()
        )));
    }
    let mut tools = Vec::new();
    for (tool_name, tree) in tool_names.iter().zip(&more.tools) {
        let object = in_store(tree, &format!("the build of tool {tool_name}"))?;
        let Some(program) = runs.tools.get(*tool_name) else {
            return Err(fail(format!(
                "a build of tool {tool_name} is given, and the runs map no `{tool_name}`"
            )));
        };
        let program = inside(program).map_err(fail)?;
        if !store.path(&object).join(&program).is_file() {
            return Err(fail(format!(
                "the build of tool {tool_name} has no {program}"
            )));
        }
        tools.push((tool_name.to_string(), object, program));
    }
    let every_run = || {
        runs.fit
            .iter()
            .chain(&runs.args)
            .chain(&runs.verify)
            .chain(&runs.verify_key_args)
    };
    for arg in every_run() {
        for named in gaia_types::tool_refs(arg) {
            if !tools.iter().any(|(given, _, _)| *given == named) {
                return Err(fail(format!(
                    "the argument {arg:?} names @tool:{named}@, and the recipe gives no build of it"
                )));
            }
        }
    }
    let build = gaia_types::build_mode(more.build).map_err(fail)?;
    let medium = more.medium.unwrap_or_default();
    let uses_medium = every_run().any(|arg| arg.contains(gaia_types::MEDIUM_NAME));
    if uses_medium && medium.is_empty() {
        return Err(fail(format!(
            "a run names {}, and the board states no medium",
            gaia_types::MEDIUM_NAME
        )));
    }
    let data_size = more.data_size.unwrap_or(0);
    if data_size < 0 {
        return Err(fail(format!("data size {data_size}: not a size")));
    }
    let product = product.map(String::as_str).unwrap_or_default();
    let version = version.map(String::as_str).unwrap_or_default();
    if writes == Writes::Tree && size != 0 {
        return Err(fail(format!(
            "size {size}: a directory has no size; the filesystem it goes into has"
        )));
    }
    if size < 0 {
        return Err(fail(format!("size {size}: not a size")));
    }
    for arg in runs.fit.iter().chain(&runs.args).chain(&runs.verify) {
        let unknown = unknown_tokens(arg);
        if !unknown.is_empty() {
            return Err(fail(format!(
                "the argument {arg:?} names {}; the names are {}",
                unknown.join(", "),
                TOKENS.join(", ")
            )));
        }
        if arg.contains("@slot@") && slot.is_empty() {
            return Err(fail(format!(
                "the argument {arg:?} names @slot@, and the image has no slot id"
            )));
        }
        for (name, given, what) in [
            ("@size@", size != 0, "the recipe gives no size"),
            (
                "@rootfs@",
                rootfs_object.is_some(),
                "the recipe gives no root image",
            ),
            (
                "@verity-table@",
                table_object.is_some(),
                "the recipe gives no verity table",
            ),
            (
                "@key-id@",
                key_file.is_some(),
                "the build has no signing key",
            ),
            (
                "@pubkey@",
                pubkey_file.is_some(),
                "the build names no public key file",
            ),
            (
                "@product@",
                !product.is_empty(),
                "the image states no product",
            ),
            (
                "@version@",
                !version.is_empty(),
                "the image states no version",
            ),
            (
                "@bundle@",
                bundle_object.is_some(),
                "the recipe gives no bundle",
            ),
            (
                "@boot-image@",
                boot_object.is_some(),
                "the recipe gives no boot image",
            ),
            (
                "@keys@",
                keys_object.is_some(),
                "the component gives no keys file",
            ),
            (
                "@data-size@",
                data_size != 0,
                "the build gives no partition size",
            ),
            (
                "@firmware@",
                firmware_object.is_some(),
                "the recipe gives no device trees",
            ),
            (
                "@extra-files@",
                extra_files_object.is_some(),
                "the image gives no extra boot files",
            ),
        ] {
            if arg.contains(name) && !given {
                return Err(fail(format!(
                    "the argument {arg:?} names {name}, and {what}"
                )));
            }
        }
        if arg.contains("@extra-file-args@") && arg != "@extra-file-args@" {
            return Err(fail(format!(
                "the argument {arg:?}: `@extra-file-args@` must be its own argument"
            )));
        }
    }
    let uses_extra_file_args = runs
        .fit
        .iter()
        .chain(&runs.args)
        .chain(&runs.verify)
        .any(|arg| arg == "@extra-file-args@");
    let uses_extra_files_dir = runs
        .fit
        .iter()
        .chain(&runs.args)
        .chain(&runs.verify)
        .any(|arg| arg.contains("@extra-files@"));
    if uses_extra_file_args && runs.extra_file_args.is_empty() {
        return Err(fail(
            "a run names `@extra-file-args@`, and `extra_file_args` is empty".into(),
        ));
    }
    if !runs.extra_file_args.is_empty() {
        let allowed: Vec<&str> = TOKENS
            .iter()
            .copied()
            .filter(|name| *name != "@extra-file-args@")
            .chain(gaia_types::EXTRA_FILE_ARGS_TOKENS)
            .collect();
        for arg in &runs.extra_file_args {
            let unknown = gaia_types::unknown_names(arg, &allowed);
            if !unknown.is_empty() {
                return Err(fail(format!(
                    "extra_file_args {arg:?} names {}; the names are {}",
                    unknown.join(", "),
                    allowed.join(", ")
                )));
            }
        }
    }
    let extra_file_list: Vec<String> = match &extra_files_object {
        Some(object) => {
            if !uses_extra_file_args && !uses_extra_files_dir {
                return Err(fail(
                    "the image gives extra boot files, and no run names `@extra-file-args@` or `@extra-files@`".into(),
                ));
            }
            crate::walk::list(&store.path(object))
                .map_err(|e| fail(format!("extra boot files: {e}")))?
                .into_iter()
                .filter_map(|(rel, found)| {
                    matches!(found.node, crate::walk::Node::File).then_some(rel)
                })
                .collect()
        }
        None => Vec::new(),
    };
    if !runs.args.iter().any(|arg| arg.contains("@out@")) {
        return Err(fail(
            "no argument of `args` names @out@, the file to write".into(),
        ));
    }
    let all = || runs.fit.iter().chain(&runs.args).chain(&runs.verify);
    let uses_source = all().any(|arg| arg.contains("@source@"));

    let sandbox = Sandbox::new(bwrap, store.path(&root_object))
        .input(store.path(&tool_object), TOOL)
        .input(store.path(&source_object), SOURCE)
        .input(store.path(&description_object), DESCRIPTION)
        .input(store.path(&payload_object), PAYLOAD)
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C");
    let mut sandbox = sandbox;
    if let Some(object) = &rootfs_object {
        sandbox = sandbox.input(store.path(object), ROOTFS);
    }
    if let Some(object) = &table_object {
        sandbox = sandbox.input(store.path(object), TABLE);
    }
    if let Some(object) = &bundle_object {
        sandbox = sandbox.input(store.path(object), BUNDLE);
    }
    if let Some(object) = &boot_object {
        sandbox = sandbox.input(store.path(object), BOOT_IMAGE);
    }
    if let Some(object) = &keys_object {
        sandbox = sandbox.input(store.path(object), KEYS);
    }
    if let Some(object) = &firmware_object {
        sandbox = sandbox.input(store.path(object), FIRMWARE);
    }
    if let Some(object) = &extra_files_object {
        sandbox = sandbox.input(store.path(object), EXTRA_FILES);
    }
    for (tool_name, object, _) in &tools {
        sandbox = sandbox.input(store.path(object), format!("{TOOLS}/{tool_name}"));
    }
    let mut key = sandbox
        // 2: a third output, the payload as the tool bundled it.
        .key(KeyBuilder::new(name, 3))
        .input("root", root_object.digest)
        .input("tool", tool_object.digest)
        .config("program", program)
        .input("description", description_object.digest)
        .config("description name", description_name)
        .input("payload", payload_object.digest)
        .config("fit", runs.fit.join("\n"))
        .config("args", runs.args.join("\n"))
        .config("verify", runs.verify.join("\n"))
        .config("slot", slot)
        .config("size", size.to_string());
    if uses_source {
        key = key.input("source", source_object.digest);
    }
    // Each further input only when it is given: a run without them has the
    // key it had.
    if let Some(object) = &rootfs_object {
        key = key.input("rootfs", object.digest);
    }
    if let Some(object) = &table_object {
        key = key.input("table", object.digest);
    }
    if let Some(object) = &bundle_object {
        key = key.input("bundle", object.digest);
    }
    if let Some(object) = &boot_object {
        key = key.input("boot image", object.digest);
    }
    if let Some(object) = &keys_object {
        key = key.input("keys", object.digest);
    }
    if data_size != 0 {
        key = key.config("data size", data_size.to_string());
    }
    // How the build was made only when a run is told it.
    if all().any(|arg| arg.contains(gaia_types::BUILD_NAME)) {
        key = key.config("build", build);
    }
    if uses_medium {
        key = key.config("medium", medium);
    }
    if let Some(object) = &firmware_object {
        key = key.input("firmware", object.digest);
    }
    if let Some(object) = &extra_files_object {
        key = key.input("extra files", object.digest);
        if uses_extra_file_args {
            key = key.config("extra file args", runs.extra_file_args.join("\n"));
        }
    }
    for (tool_name, object, program) in &tools {
        key = key
            .input(&format!("tool {tool_name}"), object.digest)
            .config(&format!("tool {tool_name} program"), program);
    }
    let tool_in: Vec<(String, String)> = tools
        .iter()
        .map(|(tool_name, _, program)| {
            (
                format!("@tool:{tool_name}@"),
                format!("{TOOLS}/{tool_name}/{program}"),
            )
        })
        .collect();
    if key_file.is_some() {
        key = key
            .config("key id", key_id)
            .config("signature", runs.signature.as_deref().unwrap_or_default());
    }
    if let Some(path) = &pubkey_file {
        let bytes = std::fs::read(path).map_err(|e| fail(format!("{pubkey_env}: {e}")))?;
        key = key.input("public key", gaia_step::Digest::of_bytes(&bytes));
    }
    let wants_payload = all().any(|arg| arg.contains("@payload-out@"));
    if !product.is_empty() || !version.is_empty() {
        key = key.config("product", product).config("version", version);
    }
    // The public half is bound for the verify run; the key is not bound at
    // all.
    let sandbox = match &pubkey_file {
        Some(path) => sandbox.input(path.clone(), PUBKEY),
        None => sandbox,
    };
    let program_in = format!("{TOOL}/{program_rel}");
    let described_in = format!("{DESCRIPTION}/{described}");
    let image_in = format!("{OUT}/{IMAGE}");
    let payload_in = format!("{OUT}/{PAYLOAD_OUT}");
    let keys_in = format!("{KEYS}/{KEYS_NAME}");
    let made = Step::new(&store, cx, name, key.finish()).look_up_or_make(
        &[
            ("image", Path::new("out/image")),
            ("report", Path::new("report.txt")),
            ("payload", Path::new("out/payload")),
        ],
        |work| {
            let io = |e: std::io::Error| StepError::body(name, e.to_string());
            let out = work.dir().join("out");
            std::fs::create_dir(&out).map_err(io)?;
            let substitute = |arg: &str| -> String {
                let arg = tool_in
                    .iter()
                    .fold(arg.to_string(), |arg, (word, path)| arg.replace(word, path));
                arg.replace("@source@", SOURCE)
                    .replace("@description@", &described_in)
                    .replace("@payload@", PAYLOAD)
                    .replace("@slot@", slot)
                    .replace("@size@", &size.to_string())
                    .replace("@out@", &image_in)
                    .replace("@rootfs@", ROOTFS)
                    .replace("@verity-table@", TABLE)
                    .replace("@key-id@", key_id)
                    .replace("@pubkey@", PUBKEY)
                    .replace("@payload-out@", &payload_in)
                    .replace("@product@", product)
                    .replace("@version@", version)
                    .replace("@bundle@", BUNDLE)
                    .replace("@boot-image@", BOOT_IMAGE)
                    .replace("@keys@", &keys_in)
                    .replace("@time@", TIME)
                    .replace("@data-size@", &data_size.to_string())
                    .replace("@firmware@", FIRMWARE)
                    .replace("@extra-files@", EXTRA_FILES)
                    .replace(gaia_types::BUILD_NAME, build)
                    .replace(gaia_types::MEDIUM_NAME, medium)
            };
            let fill = |args: &[String]| -> Vec<String> {
                let mut out = Vec::with_capacity(args.len());
                for arg in args {
                    if arg == "@extra-file-args@" {
                        for rel in &extra_file_list {
                            let src = format!("{EXTRA_FILES}/{rel}");
                            for template in &runs.extra_file_args {
                                out.push(
                                    substitute(template)
                                        .replace("@extra-src@", &src)
                                        .replace("@extra-dest@", rel),
                                );
                            }
                        }
                    } else {
                        out.push(substitute(arg));
                    }
                }
                out
            };
            let run = |args: &[String]| {
                sandbox
                    .clone()
                    .output(&out, OUT)
                    .tool(&program_in)
                    .map(|tool| tool.args(fill(args)))
            };
            // What the tool says on its standard output, run by run, is the
            // step's report: whether it fits, before a byte is written; what
            // it wrote; what it found reading that back.
            let said = Arc::new(Mutex::new(String::new()));
            let telling = |args: &[String]| {
                let sink = said.clone();
                run(args).map(|tool| {
                    tool.on_line(move |stream, line| {
                        if stream == Stream::Stdout
                            && let Ok(mut text) = sink.lock()
                        {
                            text.push_str(line);
                            text.push('\n');
                        }
                    })
                })
            };
            if !runs.fit.is_empty() {
                work.run(&telling(&runs.fit).map_err(io)?)?;
            }
            work.run(&telling(&runs.args).map_err(io)?)?;
            let image = out.join(IMAGE);
            match writes {
                Writes::File => {
                    let written = std::fs::metadata(&image).map_err(|_| {
                        StepError::body(name, format!("{program} wrote no file at @out@"))
                    })?;
                    if !written.is_file() || (size != 0 && written.len() != size.unsigned_abs()) {
                        return Err(StepError::body(
                            name,
                            format!(
                                "{program} wrote {} bytes at @out@; the image's size is {size}",
                                written.len()
                            ),
                        ));
                    }
                }
                Writes::Tree => {
                    if !image.is_dir() {
                        return Err(StepError::body(
                            name,
                            format!("{program} wrote no directory at @out@"),
                        ));
                    }
                }
            }
            // Signed here, on this machine, once the tool has ended: the key
            // is read, checked against the build's key id, and dropped.
            if let Some(path) = &key_file {
                let refuse = |why: String| StepError::body(name, why);
                if !matches!(writes, Writes::File) {
                    return Err(refuse("a signed output must be a file".into()));
                }
                let signing = crate::slot_signature::Key::read(path, key_env).map_err(refuse)?;
                let got = signing.id();
                if !got.eq_ignore_ascii_case(key_id) {
                    return Err(refuse(format!(
                        "the key file {key_env} names has key id {got}; the build is keyed on {key_id}"
                    )));
                }
                let signed = crate::slot_signature::sign_slot_bundle(&image, &signing)
                    .map_err(|why| {
                        refuse(format!("{program} wrote @out@, and Gaia cannot sign it: {why}"))
                    })?;
                drop(signing);
                if let Ok(mut text) = said.lock() {
                    text.push_str(&format!(
                        "signed by Gaia with key id {got}: {} bytes, SHA-256 {}\n",
                        signed.bytes, signed.sha256
                    ));
                }
            }
            if !runs.verify.is_empty() {
                work.run(&telling(&runs.verify).map_err(io)?)?;
            }
            let report = said.lock().map(|text| text.clone()).unwrap_or_default();
            std::fs::write(work.dir().join("report.txt"), &report).map_err(io)?;
            // The payload as the tool put it in what it wrote, when a run
            // asks for it: the tool makes the directory, which must be new
            // to it. Otherwise an empty one, so the step always has one.
            let payload_out = out.join(PAYLOAD_OUT);
            if wants_payload {
                if !payload_out.is_dir() {
                    return Err(StepError::body(
                        name,
                        format!("{program} wrote no directory at @payload-out@"),
                    ));
                }
            } else {
                std::fs::create_dir(&payload_out).map_err(io)?;
            }
            Ok(())
        },
    )?;
    Ok((
        made.outputs["image"].into(),
        made.outputs["report"].into(),
        made.outputs["payload"].into(),
    ))
}
