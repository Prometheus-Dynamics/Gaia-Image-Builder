//! The component file: one piece of software and what it installs.

use crate::common::{
    FileRef, Mode, RelPath, Source, check_rust_sources, check_source, is_input_name,
    resolve_sources,
};
use crate::{Error, read};
use gaia_lock::Want;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// A component.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    /// The component file. Not written in it.
    #[serde(skip)]
    pub file: PathBuf,
    #[serde(skip_serializing)]
    version: i64,
    pub name: String,
    pub description: Option<String>,
    #[serde(default)]
    pub sources: BTreeMap<String, Source>,
    pub build: Option<Build>,
    /// The one step of a component that reaches the network, for what a
    /// build fetches (a gradle repository, a pnpm store): a make build,
    /// `network = true`, its output locked by digest (`<name>.prefetch`,
    /// kind `fixed`, recorded by `gaia lock` running it) and mounted
    /// read-only into the component's own make build, which stays offline,
    /// at `/deps/prefetch`. See `docs/prefetch.md`.
    pub prefetch: Option<Build>,
    /// The digest of what the prefetch is made from: its table and every
    /// source's description (see [`Component::prefetch_inputs`]). Empty
    /// without a prefetch. Not written in the file.
    #[serde(skip)]
    pub prefetch_inputs: String,
    /// Files put into the image.
    #[serde(default)]
    pub install: Vec<Install>,
    /// The component's parts of files several owners share: each is
    /// concatenated with the others' into one file, in the order the
    /// product gives (`[[images.assembled]]`).
    #[serde(default)]
    pub fragments: Vec<Fragment>,
    /// Services enabled in the image.
    #[serde(default)]
    pub services: Vec<Service>,
    #[serde(default)]
    pub users: Vec<User>,
    #[serde(default)]
    pub groups: Vec<Group>,
    /// What the component says about itself as a package for another
    /// system's installer (`.ipk`, `.deb`).
    pub package: Option<Package>,
    /// What the component needs of the image it is in.
    pub requires: Option<Requires>,
    /// Files a tool of the component's writes from the board's description.
    pub generate: Option<Generate>,
}

/// Files derived from one of the board's descriptions by a tool built from
/// one of the component's sources, for the build machine, and run once per
/// image. Installs take them with `from = { generated = "<path>" }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Generate {
    pub tool: GenerateTool,
    /// Which of the board's `[descriptions]` the tool reads.
    pub description: String,
    /// The tool's arguments. `@source@` is the tool's source tree,
    /// `@description@` the board's description file, `@out@` the directory
    /// it writes into, `@slot@` the image's slot id, `@build@` how the
    /// build was made: `clean`, or `dev-reuse` under `gaia build
    /// --dev-reuse`, `@medium@` the board's `[flash] medium`.
    pub args: Vec<String>,
    /// What the tool writes at the top of `@out@`: each must be there when
    /// it ends, and nothing else.
    pub outputs: Vec<String>,
    /// What some of those files are, by role, for an image's recipe: a
    /// role's name and the file's path under `@out@`. The roles are the
    /// tool's owner's words (`board-overlay`, `cmdline`, `cmdline-slot`,
    /// `manifest-boot`); a recipe takes one as its input `provides.<role>`.
    #[serde(default)]
    pub provides: BTreeMap<String, String>,
    /// An image file the same tool writes from a tree the image's recipe
    /// gives it (its boot files by role): `[generate.image]`.
    pub image: Option<GenerateImage>,
    /// A file that holds the whole slot, which the same tool writes from
    /// the same tree and, where the recipe gives them, the slot's root
    /// image, its verity table and the image's product and version:
    /// `[generate.bundle]`. With a signing key, Gaia signs what it wrote
    /// (its `signature`), on this machine: no run is given the key.
    pub bundle: Option<GenerateImage>,
    /// A directory the same tool writes from the slot's bundle (`@bundle@`):
    /// a data partition's contents with the slot installed, in the tool's
    /// own layout, for the image's recipe to make a filesystem of:
    /// `[generate.data]`. `@out@` is the directory.
    pub data: Option<GenerateImage>,
}

/// One image a `[generate]` tool writes from a payload: up to three runs,
/// each the tool's arguments. `@source@`, `@description@`, `@slot@`,
/// `@build@` and `@medium@` are as in `[generate]`; `@payload@` is the payload directory, `@size@` the
/// image's size in bytes and `@out@` the one file to write. Where the
/// recipe gives them: `@bundle@` the slot's bundle, `@boot-image@` the
/// image's boot partition image, `@data-size@` the size in bytes of the
/// board's partition the output is for, `@firmware@` the OS build's
/// device trees and overlays (each `<name>.dtbo`), a directory. `@keys@` is
/// the file `keys` names;
/// `@time@` the build's source date, `1970-01-01T00:00:00Z`, as every
/// build of this builder has it. `@tool:NAME@` is the program `tools`
/// maps NAME to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenerateImage {
    /// Run first: fails when the payload does not fit; what it prints is
    /// the step's report.
    #[serde(default)]
    pub fit: Vec<String>,
    /// Writes the image at `@out@`, exactly `@size@` bytes.
    pub args: Vec<String>,
    /// Run last on what was written: a non-zero exit fails the build.
    #[serde(default)]
    pub verify: Vec<String>,
    /// Refused when it holds anything: a signing key never enters the
    /// sandbox, so no run is given one. Kept to say so by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_args: Vec<String>,
    /// The signature Gaia makes on this machine for what `args` wrote,
    /// when the build has a signing key: one of
    /// [`gaia_types::SIGNATURE_FORMATS`]. Without a key, what is written
    /// is unsigned.
    #[serde(default)]
    pub signature: Option<String>,
    /// Added to `verify` when the build has a signing key: `@pubkey@` is
    /// the file of the key's public half.
    #[serde(default)]
    pub verify_key_args: Vec<String>,
    /// Repeated once per file in the image's `extra_files` tree wherever
    /// `@extra-file-args@` appears in `fit`, `args` or `verify`, substituting
    /// `@extra-src@` (sandbox path) and `@extra-dest@` (relative destination
    /// path). Example: `["--extra-file", "@extra-src@:@extra-dest@"]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_file_args: Vec<String>,
    /// A file of this component, relative to its file, that the runs name
    /// as `@keys@`: the keys the tool writes into what it makes.
    pub keys: Option<RelPath>,
    /// Programs of other components the runs call, as `@tool:NAME@`: NAME
    /// to `component:path`, the product's name for a component with a
    /// build and the program's path in its build output. The program runs
    /// in this tool's image, so it is one that needs nothing of an image
    /// (built static) or is built in the same one.
    #[serde(default)]
    pub tools: BTreeMap<String, String>,
}

/// The tool: a package of one of the component's sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenerateTool {
    pub source: String,
    /// The package to build; its binary of the same name is the tool.
    pub package: String,
}

/// What a component needs of the image it is in, checked by the build.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requires {
    /// A file in one of the component's sources that lists the kernel
    /// options its boot path needs built in. The kernel of every image
    /// with the component is checked against it.
    pub kernel_contract: Option<InSource>,
}

/// A file in one of a description's sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InSource {
    pub source: String,
    pub path: String,
}

/// A component as a package: the control data opkg and dpkg read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    /// The package name; the component's name when not set.
    pub name: Option<String>,
    pub version: String,
    /// The installer's name for the architecture (`aarch64`, `arm64`, `all`).
    pub architecture: String,
    pub maintainer: String,
    /// The synopsis, then further lines; the component's description when
    /// not set.
    pub description: Option<String>,
    /// Other packages it needs, each one name or `name (constraint)`.
    #[serde(default)]
    pub depends: Vec<String>,
    /// Files beside this description the package carries ahead of its tree,
    /// in order, by their paths relative to it; each is a member named by
    /// its file name. A path alone is text, its `@setting:<name>@`
    /// expanded; a table is a file carried byte for byte, checked as an icon
    /// with `icon = true`. Only a format that leads with members takes them.
    #[serde(default)]
    pub members: Vec<MemberSpec>,
}

/// One of `[package] members`: a text file's path, or a table for a file
/// carried byte for byte.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MemberSpec {
    Text(String),
    File(MemberFile),
}

/// `{ file = "icon.svg", icon = true }`: a file carried as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberFile {
    /// Its path relative to the component file.
    pub file: String,
    /// Checked as an icon: a static, self-contained `.svg` or a small
    /// `.png`, within `max_bytes` and `max_side`.
    #[serde(default)]
    pub icon: bool,
    /// An icon's most bytes (65536 when not set).
    pub max_bytes: Option<u64>,
    /// A PNG icon's most pixels on a side (256 when not set).
    pub max_side: Option<u32>,
}

impl MemberSpec {
    /// The file's path relative to the component file.
    pub fn path(&self) -> &str {
        match self {
            MemberSpec::Text(path) => path,
            MemberSpec::File(file) => &file.file,
        }
    }

    /// The icon rule the file must meet, when it is an icon.
    pub fn icon(&self) -> Option<gaia_types::Icon> {
        let MemberSpec::File(file) = self else {
            return None;
        };
        file.icon.then(|| {
            let default = gaia_types::Icon::default();
            gaia_types::Icon {
                max_bytes: file.max_bytes.unwrap_or(default.max_bytes),
                max_side: file.max_side.unwrap_or(default.max_side),
            }
        })
    }
}

/// How the component is built.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    /// The builder node that makes it (`cargo`, `cmake`, `go`).
    pub builder: String,
    /// The source it builds.
    pub source: String,
    /// The builder's own settings. The builder checks them when the graph
    /// is planned; this crate does not know them.
    #[serde(default)]
    pub settings: toml::Table,
    /// Variables for the build, after the builder's own; a builder's own
    /// paths (`SRC`, `DEPS`, `OUT`, `PATH`) are not among them. A builder
    /// that takes none refuses them when the graph is planned.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Paths in the build's output each of which must be there when it
    /// ends: a missing one fails the build, by its name.
    #[serde(default)]
    pub outputs: Vec<String>,
    /// Reaches the network: only a `[prefetch]`, and a prefetch always.
    #[serde(default)]
    pub network: bool,
}

/// Variables a build's `env` may not set: the builder's own paths.
pub const BUILD_PATHS: [&str; 4] = ["SRC", "DEPS", "OUT", "PATH"];

/// One file put into the image, or one directory with everything in it.
/// For a directory, `owner` and `group` are those of every path in it, and
/// `mode` is the directory's own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Install {
    /// A path in the build's output, or `{ file = ... }` beside this file,
    /// or `{ source, path }` in a source, or `{ input = ... }`: a file the
    /// command line names (`gaia plan --input NAME=PATH`), such as a
    /// developer's key, which is not committed.
    pub from: InstallFrom,
    /// Where it goes in the image: an absolute path.
    pub to: String,
    pub mode: Option<Mode>,
    pub owner: Option<String>,
    pub group: Option<String>,
}

/// The component's part of a file several owners share (`/etc/mdev.conf`,
/// or any configuration with no `.d` directory): the file's text is the
/// parts of the owners the product's `[[images.assembled]]` names, in its
/// order. The assembled file's mode and owner are the OS's file's, or root's
/// and 0644 when the OS has none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fragment {
    /// Where the part comes from, as an install's `from`; not a link.
    pub from: InstallFrom,
    /// The shared file: an absolute path in the image.
    pub to: String,
}

/// Where an installed file comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum InstallFrom {
    /// A path in the build's output (`bin/server`).
    Built(String),
    File(FileRef),
    /// Nothing is copied: the path is a symbolic link to this target
    /// (`{ link = "/run/board" }`), which need not be in the image.
    Link(String),
}

// Read by hand, not untagged: a table that fails as a file reference then
// keeps its own message and key, not "did not match any variant".
impl<'de> Deserialize<'de> for InstallFrom {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match toml::Value::deserialize(deserializer)? {
            toml::Value::String(path) => Ok(Self::Built(path)),
            toml::Value::Table(table) if table.contains_key("link") => {
                match (table.len(), table.get("link").and_then(toml::Value::as_str)) {
                    (1, Some(target)) => Ok(Self::Link(target.to_string())),
                    (1, None) => Err(de::Error::custom("`link` is the link's target, a string")),
                    _ => Err(de::Error::custom(
                        "a link is not combined with another kind of source",
                    )),
                }
            }
            table @ toml::Value::Table(_) => FileRef::deserialize(table)
                .map(Self::File)
                .map_err(de::Error::custom),
            _ => Err(de::Error::custom(
                "`from` is a path in the build's output, or a table: `{ file = ... }`, `{ source, path }` or `{ input = ... }`",
            )),
        }
    }
}

/// A service unit, enabled or only installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    /// The unit's name (`server.service`).
    pub unit: String,
    #[serde(default = "yes")]
    pub enable: bool,
}

fn yes() -> bool {
    true
}

/// A user the component needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub name: String,
    pub uid: Option<u32>,
    /// Its primary group; a group of its own name when not set.
    pub group: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    pub home: Option<String>,
    pub shell: Option<String>,
}

/// A group the component needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub name: String,
    pub gid: Option<u32>,
}

/// A table's `tools`: each a plain name mapped to `component:path`, named
/// by a run, and each `@tool:NAME@` of a run mapped.
fn check_tools(path: &Path, table: &str, image: &GenerateImage) -> Result<(), Error> {
    let at = |name: &str| format!("generate.{table}.tools.{name}");
    for (name, value) in &image.tools {
        if !is_input_name(name) {
            return Err(Error::new(
                path,
                at(name),
                format!("`{name}` is not a tool's name: lowercase letters, digits and `-`"),
            ));
        }
        let program = value.split_once(':').and_then(|(component, program)| {
            let plain = !component.is_empty()
                && !program.is_empty()
                && !program.starts_with('/')
                && program
                    .split('/')
                    .all(|part| !part.is_empty() && part != "." && part != "..");
            plain.then_some(program)
        });
        if program.is_none() {
            return Err(Error::new(
                path,
                at(name),
                format!(
                    "`{value}` is not `component:path`: a component of the product and a path in its build output"
                ),
            ));
        }
    }
    let runs = [
        &image.fit,
        &image.args,
        &image.verify,
        &image.key_args,
        &image.verify_key_args,
    ];
    let named: std::collections::BTreeSet<String> = runs
        .iter()
        .flat_map(|args| args.iter())
        .flat_map(|arg| gaia_types::tool_refs(arg))
        .collect();
    if let Some(name) = named.iter().find(|name| !image.tools.contains_key(*name)) {
        return Err(Error::new(
            path,
            format!("generate.{table}"),
            format!("a run names @tool:{name}@, and `tools` maps no `{name}`"),
        ));
    }
    if let Some(name) = image.tools.keys().find(|name| !named.contains(*name)) {
        return Err(Error::new(
            path,
            at(name),
            format!("no run names @tool:{name}@"),
        ));
    }
    Ok(())
}

impl Component {
    /// Reads the component file at `path`.
    pub fn read(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let mut component: Self = read::read(path)?;
        component.file = path.to_path_buf();
        let dir = path.parent().unwrap_or(Path::new(""));
        resolve_sources(&mut component.sources, dir);
        crate::dockerfile::check(path, &mut component.sources)?;
        check_rust_sources(path, &component.sources, true)?;
        if let Some(build) = &component.build {
            check_source(
                path,
                "build.source",
                &build.source,
                component.sources.keys(),
            )?;
            check_build(path, "build", build, &component.sources)?;
            if build.network {
                return Err(Error::new(
                    path,
                    "build.network",
                    "a build is offline; only a [prefetch] reaches the network, and its output is locked by digest",
                ));
            }
        }
        if let Some(prefetch) = &component.prefetch {
            check_prefetch(path, &component, prefetch)?;
            let inputs = component.prefetch_digest(prefetch);
            component.prefetch_inputs = inputs;
        }
        if let Some(generate) = &mut component.generate {
            for (table, image) in [
                ("image", &mut generate.image),
                ("bundle", &mut generate.bundle),
                ("data", &mut generate.data),
            ] {
                let Some(image) = image else { continue };
                check_tools(path, table, image)?;
                let names_keys = [
                    &image.fit,
                    &image.args,
                    &image.verify,
                    &image.key_args,
                    &image.verify_key_args,
                ]
                .iter()
                .any(|args| args.iter().any(|arg| arg.contains("@keys@")));
                match &mut image.keys {
                    Some(keys) => {
                        keys.resolve(dir);
                        crate::common::check_exists(
                            path,
                            &format!("generate.{table}.keys"),
                            keys.path(),
                        )?;
                        if !names_keys {
                            return Err(Error::new(
                                path,
                                format!("generate.{table}.keys"),
                                "a keys file is given, and no run names @keys@",
                            ));
                        }
                    }
                    None if names_keys => {
                        return Err(Error::new(
                            path,
                            format!("generate.{table}"),
                            "a run names @keys@, and no `keys` file is given",
                        ));
                    }
                    None => {}
                }
            }
        }
        if let Some(generate) = &component.generate {
            check_source(
                path,
                "generate.tool.source",
                &generate.tool.source,
                component.sources.keys(),
            )?;
            if !is_input_name(&generate.description) {
                return Err(Error::new(
                    path,
                    "generate.description",
                    format!(
                        "`{}` is not a description's name: lowercase letters, digits and `-`",
                        generate.description
                    ),
                ));
            }
            for (index, arg) in generate.args.iter().enumerate() {
                let unknown = gaia_types::unknown_generate_names(arg);
                if !unknown.is_empty() {
                    return Err(Error::new(
                        path,
                        format!("generate.args[{index}]"),
                        format!(
                            "names {}; the names are {}",
                            unknown.join(", "),
                            gaia_types::GENERATE_NAMES.join(", ")
                        ),
                    ));
                }
            }
            for (table, image) in [
                ("image", &generate.image),
                ("bundle", &generate.bundle),
                ("data", &generate.data),
            ] {
                let Some(image) = image else { continue };
                if !image.key_args.is_empty() {
                    return Err(Error::new(
                        path,
                        format!("generate.{table}.key_args"),
                        "a signing key never enters the build's sandbox, so no run is given one: Gaia signs what the tool wrote, on this machine. Drop `key_args` and name the format, `signature = \"lemnos-slot-bundle\"`",
                    ));
                }
                if let Some(format) = &image.signature
                    && !gaia_types::SIGNATURE_FORMATS.contains(&format.as_str())
                {
                    return Err(Error::new(
                        path,
                        format!("generate.{table}.signature"),
                        format!(
                            "{format:?} is not a signature Gaia makes; the formats are {}",
                            gaia_types::SIGNATURE_FORMATS.join(", ")
                        ),
                    ));
                }
                let runs = [
                    ("fit", &image.fit),
                    ("args", &image.args),
                    ("verify", &image.verify),
                    ("verify_key_args", &image.verify_key_args),
                ];
                let mut uses_extra_file_args = false;
                for (run, args) in runs {
                    for (index, arg) in args.iter().enumerate() {
                        if arg.contains("@extra-file-args@") {
                            if arg != "@extra-file-args@" {
                                return Err(Error::new(
                                    path,
                                    format!("generate.{table}.{run}[{index}]"),
                                    "`@extra-file-args@` must be its own argument",
                                ));
                            }
                            uses_extra_file_args = true;
                        }
                        let unknown =
                            gaia_types::unknown_names(arg, &gaia_types::GENERATE_IMAGE_NAMES);
                        if !unknown.is_empty() {
                            return Err(Error::new(
                                path,
                                format!("generate.{table}.{run}[{index}]"),
                                format!(
                                    "names {}; the names are {}",
                                    unknown.join(", "),
                                    gaia_types::GENERATE_IMAGE_NAMES.join(", ")
                                ),
                            ));
                        }
                    }
                }
                if uses_extra_file_args && image.extra_file_args.is_empty() {
                    return Err(Error::new(
                        path,
                        format!("generate.{table}.extra_file_args"),
                        "a run names `@extra-file-args@`, and `extra_file_args` is empty",
                    ));
                }
                if !image.extra_file_args.is_empty() {
                    let allowed: Vec<&str> = gaia_types::GENERATE_IMAGE_NAMES
                        .iter()
                        .copied()
                        .filter(|name| *name != "@extra-file-args@")
                        .chain(gaia_types::EXTRA_FILE_ARGS_TOKENS)
                        .collect();
                    let mut has_src = false;
                    let mut has_dest = false;
                    for (index, arg) in image.extra_file_args.iter().enumerate() {
                        if arg.contains("@extra-src@") {
                            has_src = true;
                        }
                        if arg.contains("@extra-dest@") {
                            has_dest = true;
                        }
                        let unknown = gaia_types::unknown_names(arg, &allowed);
                        if !unknown.is_empty() {
                            return Err(Error::new(
                                path,
                                format!("generate.{table}.extra_file_args[{index}]"),
                                format!(
                                    "names {}; the names are {}",
                                    unknown.join(", "),
                                    allowed.join(", ")
                                ),
                            ));
                        }
                    }
                    if !has_src || !has_dest {
                        return Err(Error::new(
                            path,
                            format!("generate.{table}.extra_file_args"),
                            "`extra_file_args` must reference both `@extra-src@` and `@extra-dest@`",
                        ));
                    }
                }
                if !image.args.iter().any(|arg| arg.contains("@out@")) {
                    let what = if table == "data" {
                        "the directory the tool writes"
                    } else {
                        "the file the tool writes"
                    };
                    return Err(Error::new(
                        path,
                        format!("generate.{table}.args"),
                        format!("no argument names @out@, {what}"),
                    ));
                }
            }
            if generate.outputs.is_empty() {
                return Err(Error::new(
                    path,
                    "generate.outputs",
                    "no output is declared; the tool's files are named here",
                ));
            }
            for (index, output) in generate.outputs.iter().enumerate() {
                if output.is_empty() || output.contains('/') || output.starts_with('.') {
                    return Err(Error::new(
                        path,
                        format!("generate.outputs[{index}]"),
                        format!("`{output}` is not a name at the top of the output directory"),
                    ));
                }
            }
        }
        if let Some(generate) = &component.generate {
            for (role, provided) in &generate.provides {
                if !is_input_name(role) {
                    return Err(Error::new(
                        path,
                        format!("generate.provides.{role}"),
                        "a role is lowercase letters, digits and `-`",
                    ));
                }
                let top = provided.split('/').next().unwrap_or_default();
                let inside = !provided.is_empty()
                    && provided
                        .split('/')
                        .all(|part| !part.is_empty() && part != "." && part != "..");
                if !inside || !generate.outputs.iter().any(|output| output == top) {
                    return Err(Error::new(
                        path,
                        format!("generate.provides.{role}"),
                        format!(
                            "`{provided}` is in no declared output; [generate] declares {}",
                            generate.outputs.join(", ")
                        ),
                    ));
                }
            }
        }
        let declared: Option<Vec<String>> = component.generate.as_ref().map(|g| g.outputs.clone());
        let has_build = component.build.is_some();
        for (index, install) in component.install.iter_mut().enumerate() {
            let key = format!("install[{index}]");
            if let InstallFrom::Link(target) = &install.from {
                if target.is_empty() {
                    return Err(Error::new(
                        path,
                        format!("{key}.from.link"),
                        "a link needs a target",
                    ));
                }
                if install.mode.is_some() {
                    return Err(Error::new(
                        path,
                        format!("{key}.mode"),
                        "a link has no mode of its own",
                    ));
                }
            }
            let file_in = FromChecks {
                path,
                dir,
                has_build,
                declared: &declared,
                sources: &component.sources,
            };
            file_in.check(&key, &mut install.from)?;
            if !install.to.starts_with('/') {
                return Err(Error::new(
                    path,
                    format!("{key}.to"),
                    "a path in the image is absolute",
                ));
            }
        }
        let mut shared = std::collections::BTreeSet::new();
        for (index, fragment) in component.fragments.iter_mut().enumerate() {
            let key = format!("fragments[{index}]");
            if matches!(fragment.from, InstallFrom::Link(_)) {
                return Err(Error::new(
                    path,
                    format!("{key}.from"),
                    "a fragment is a file's text, not a link",
                ));
            }
            let file_in = FromChecks {
                path,
                dir,
                has_build,
                declared: &declared,
                sources: &component.sources,
            };
            file_in.check(&key, &mut fragment.from)?;
            let to = &fragment.to;
            if !to.starts_with('/')
                || to.ends_with('/')
                || to
                    .split('/')
                    .skip(1)
                    .any(|part| part.is_empty() || part == "." || part == "..")
            {
                return Err(Error::new(
                    path,
                    format!("{key}.to"),
                    format!("`{to}` is not an absolute path of a file in the image"),
                ));
            }
            if !shared.insert(to.clone()) {
                return Err(Error::new(
                    path,
                    format!("{key}.to"),
                    format!(
                        "{to} has another fragment of this component; a component gives one part of a file"
                    ),
                ));
            }
        }
        if let Some(package) = &component.package
            && package.description.is_none()
            && component.description.is_none()
        {
            return Err(Error::new(
                path,
                "package.description",
                "a package needs a description; set it here or the component's",
            ));
        }
        if let Some(package) = &component.package {
            let mut names = BTreeSet::new();
            for (i, spec) in package.members.iter().enumerate() {
                let key = format!("package.members[{i}]");
                let member = spec.path();
                let rel = Path::new(member);
                let plain = !member.is_empty()
                    && rel.is_relative()
                    && rel
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)));
                let name = rel.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                if !plain || !gaia_types::member_name_ok(name) {
                    return Err(Error::new(
                        path,
                        key,
                        format!(
                            "{member:?} must be a relative path below this file, with no `..`, whose file name is at most 100 bytes"
                        ),
                    ));
                }
                if !names.insert(name.to_string()) {
                    return Err(Error::new(
                        path,
                        key,
                        format!("a second member named {name}: a member is named by its file name"),
                    ));
                }
                if let MemberSpec::File(file) = spec {
                    if !file.icon && (file.max_bytes.is_some() || file.max_side.is_some()) {
                        return Err(Error::new(
                            path,
                            key,
                            "`max_bytes` and `max_side` are an icon's limits: set `icon = true`, or leave them out",
                        ));
                    }
                    if file.max_bytes == Some(0) || file.max_side == Some(0) {
                        return Err(Error::new(path, key, "an icon's limits count from 1"));
                    }
                    if file.icon && !gaia_types::icon_name_ok(name) {
                        return Err(Error::new(
                            path,
                            key,
                            format!(
                                "the icon {name} is refused: an icon is an .svg or .png file ([a-z0-9._-], at most 40 characters)"
                            ),
                        ));
                    }
                }
            }
        }
        Ok(component)
    }

    /// What the lock must hold for the component's sources, named
    /// `<component>.<source>`.
    pub fn wants(&self) -> Vec<(String, Want)> {
        let mut wants: Vec<(String, Want)> = self
            .sources
            .iter()
            .flat_map(|(name, source)| source.wants(&format!("{}.{name}", self.name)))
            .collect();
        if self.prefetch.is_some() {
            wants.push((
                format!("{}.prefetch", self.name),
                Want::Fixed {
                    inputs: self.prefetch_inputs.clone(),
                },
            ));
        }
        wants
    }

    /// `sha256:<hex>` over what `prefetch` is made from, as written: its
    /// table, and each source's description (a path relative to this file;
    /// a Dockerfile image with its inputs' digest). A source's own content
    /// is locked on its own; what the prefetch made is its lock entry's
    /// `digest`.
    fn prefetch_digest(&self, prefetch: &Build) -> String {
        use sha2::{Digest as _, Sha256};
        let dir = self.file.parent().unwrap_or(Path::new(""));
        let rel = |path: &RelPath| crate::common::relative(path.path(), dir);
        let mut text = String::from("gaia prefetch inputs 1\n");
        text.push_str(&format!(
            "builder\0{}\nsource\0{}\nsettings\0{}\n",
            prefetch.builder, prefetch.source, prefetch.settings
        ));
        for (name, value) in &prefetch.env {
            text.push_str(&format!("env\0{name}\0{value}\n"));
        }
        for output in &prefetch.outputs {
            text.push_str(&format!("output\0{output}\n"));
        }
        for (name, source) in &self.sources {
            let described = match source {
                Source::Git {
                    url,
                    reference,
                    subdir,
                    objects,
                } => {
                    // A repository on this machine by its place relative to
                    // this file, as a path source: the digest holds no path
                    // of the checkout it was taken in.
                    let url = if crate::local_git(url).is_some() {
                        format!("local\0{}", rel(&RelPath(url.into())))
                    } else {
                        url.clone()
                    };
                    // `objects` only when set: a lock taken before it existed
                    // still matches a source without it.
                    format!(
                        "git\0{url}\0{reference}\0{}{}",
                        subdir.as_ref().map_or("", |s| s.as_str()),
                        if *objects { "\0objects" } else { "" }
                    )
                }
                Source::Download { url } => format!("download\0{url}"),
                Source::Image {
                    reference,
                    platform,
                } => format!("image\0{reference}\0{platform:?}"),
                Source::Dockerfile {
                    dockerfile, digest, ..
                } => format!("dockerfile\0{}\0{digest}", rel(dockerfile)),
                Source::Path { path } => format!("path\0{}", rel(path)),
                // An official release is described as it always was; named
                // files are added only when there are any.
                Source::Rust {
                    version,
                    targets,
                    files,
                } if files.is_empty() => {
                    format!("rust\0{version}\0{}", targets.join(","))
                }
                Source::Rust { version, files, .. } => {
                    format!("rust\0{version}\0files\0{}", files.join("\0"))
                }
            };
            text.push_str(&format!("source\0{name}\0{described}\n"));
        }
        let digest = Sha256::digest(text.as_bytes());
        format!("sha256:{}", crate::dockerfile::hex(&digest))
    }
}

/// A build's `env` names and `outputs` paths, at `table` (`build`,
/// `prefetch`), and each `@source-rev:<source>@` in its variables naming
/// one of the component's git sources.
fn check_build(
    path: &Path,
    table: &str,
    build: &Build,
    sources: &BTreeMap<String, Source>,
) -> Result<(), Error> {
    let mut texts: Vec<(String, String)> = build
        .env
        .iter()
        .map(|(name, value)| (format!("{table}.env.{name}"), value.clone()))
        .collect();
    if let Some(value) = build.settings.get("env") {
        let text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string);
        texts.push((format!("{table}.settings.env"), text));
    }
    for (key, text) in &texts {
        check_source_revs(text, sources).map_err(|why| Error::new(path, key, why))?;
    }
    for name in build.env.keys() {
        if BUILD_PATHS.contains(&name.as_str()) {
            return Err(Error::new(
                path,
                format!("{table}.env.{name}"),
                format!(
                    "`{name}` is the builder's own; a build's env does not set {}",
                    BUILD_PATHS.join(", ")
                ),
            ));
        }
        let good = name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !good {
            return Err(Error::new(
                path,
                format!("{table}.env.{name}"),
                format!("`{name}` is not a variable's name: letters, digits and _"),
            ));
        }
    }
    for (index, output) in build.outputs.iter().enumerate() {
        let plain = !output.is_empty()
            && Path::new(output)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)));
        if !plain {
            return Err(Error::new(
                path,
                format!("{table}.outputs[{index}]"),
                format!(
                    "`{output}` is not a path in the build's output: write it relative, with no `.` or `..`"
                ),
            ));
        }
    }
    Ok(())
}

/// The token in a build's variables that is a git source's locked commit.
const SOURCE_REV_TOKEN: &str = "@source-rev:";

/// Each `@source-rev:<source>@` in `text` names a git source of `sources`.
fn check_source_revs(text: &str, sources: &BTreeMap<String, Source>) -> Result<(), String> {
    let mut rest = text;
    while let Some(at) = rest.find(SOURCE_REV_TOKEN) {
        let after = &rest[at + SOURCE_REV_TOKEN.len()..];
        let Some(end) = after.find('@') else {
            return Err(format!(
                "`{SOURCE_REV_TOKEN}` has no closing `@`: write {SOURCE_REV_TOKEN}<source>@"
            ));
        };
        let name = &after[..end];
        match sources.get(name) {
            Some(Source::Git { .. }) => {}
            Some(_) => {
                return Err(format!(
                    "{SOURCE_REV_TOKEN}{name}@: {name} is not a git source, so it has no commit"
                ));
            }
            None => {
                let known: Vec<&str> = sources.keys().map(String::as_str).collect();
                return Err(format!(
                    "{SOURCE_REV_TOKEN}{name}@: no source {name}; the sources are {}",
                    known.join(", ")
                ));
            }
        }
        rest = &after[end + 1..];
    }
    Ok(())
}

/// A prefetch: a make build that reaches the network, for a component with
/// a make build of its own, which takes its output at `/deps/prefetch`.
fn check_prefetch(path: &Path, component: &Component, prefetch: &Build) -> Result<(), Error> {
    check_source(
        path,
        "prefetch.source",
        &prefetch.source,
        component.sources.keys(),
    )?;
    check_build(path, "prefetch", prefetch, &component.sources)?;
    if prefetch.builder != "make" {
        return Err(Error::new(
            path,
            "prefetch.builder",
            format!(
                "a prefetch is a make build (`builder = \"make\"`), not `{}`",
                prefetch.builder
            ),
        ));
    }
    if !prefetch.network {
        return Err(Error::new(
            path,
            "prefetch.network",
            "a prefetch is the step that reaches the network, its output locked by digest: write `network = true`",
        ));
    }
    match &component.build {
        Some(build) if build.builder == "make" => {}
        _ => {
            return Err(Error::new(
                path,
                "prefetch",
                "a prefetch's output is mounted into the component's make build, at /deps/prefetch; this component has no make build",
            ));
        }
    }
    if component.sources.contains_key("prefetch") {
        return Err(Error::new(
            path,
            "sources.prefetch",
            "`prefetch` is where the prefetch's output is mounted (/deps/prefetch); give this source another name",
        ));
    }
    Ok(())
}

/// What a `from` is checked against: the component file, its directory,
/// whether it has a build, its generator's outputs and its sources.
struct FromChecks<'a> {
    path: &'a Path,
    dir: &'a Path,
    has_build: bool,
    declared: &'a Option<Vec<String>>,
    sources: &'a BTreeMap<String, Source>,
}

impl FromChecks<'_> {
    /// Checks `from` (at `key`) and resolves a file beside the component.
    fn check(&self, key: &str, from: &mut InstallFrom) -> Result<(), Error> {
        match from {
            InstallFrom::Built(_) if !self.has_build => {
                return Err(Error::new(
                    self.path,
                    format!("{key}.from"),
                    "names a build output, but there is no [build]",
                ));
            }
            InstallFrom::Built(_) => {}
            InstallFrom::Link(_) => {}
            InstallFrom::File(file) => {
                if let FileRef::Input { name } = file
                    && !is_input_name(name)
                {
                    return Err(Error::new(
                        self.path,
                        format!("{key}.from.input"),
                        format!(
                            "`{name}` is not an input name: lowercase letters, digits and `-`, like `bench-key`"
                        ),
                    ));
                }
                if let FileRef::Generated { path: generated } = file {
                    let top = generated.split('/').next().unwrap_or_default();
                    match self.declared {
                        None => {
                            return Err(Error::new(
                                self.path,
                                format!("{key}.from.generated"),
                                "names a generated file, but there is no [generate]",
                            ));
                        }
                        Some(outputs) if !outputs.iter().any(|output| output == top) => {
                            return Err(Error::new(
                                self.path,
                                format!("{key}.from.generated"),
                                format!(
                                    "`{generated}` is in no declared output; [generate] declares {}",
                                    outputs.join(", ")
                                ),
                            ));
                        }
                        Some(_) => {}
                    }
                }
                if let FileRef::Description { name } = file
                    && !is_input_name(name)
                {
                    return Err(Error::new(
                        self.path,
                        format!("{key}.from.description"),
                        format!(
                            "`{name}` is not a description's name: lowercase letters, digits and `-`"
                        ),
                    ));
                }
                file.resolve(self.dir);
                if let FileRef::Local { file } = file {
                    crate::common::check_exists(
                        self.path,
                        &format!("{key}.from.file"),
                        file.path(),
                    )?;
                }
                if let Some(name) = file.source() {
                    check_source(
                        self.path,
                        &format!("{key}.from.source"),
                        name,
                        self.sources.keys(),
                    )?;
                }
            }
        }
        Ok(())
    }
}
