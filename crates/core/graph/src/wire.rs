//! Laying the descriptions out as nodes and edges.

use crate::os::{self, InputFrom};
use crate::{Builders, Error, FUSION, HostInput, KERNEL_MODULE_BUILDER, STEP, Setup};
use daedalus::layers::graph::{
    EdgeDoc, EdgePolicyDoc, GraphBody, Lit, NodeDoc, NodeKindDoc, PortRefDoc,
};
use daedalus::prelude::Registry;
use daedalus_registry::TypeRef;
use gaia_describe::{
    Component, FileRef, ImagePlatform, ImageSpec, InstallFrom, Loaded, OsSpec, Source,
};
use gaia_lock::{Entry, Lock};
use gaia_recipe::Recipes;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Where a node came from: its step name and its description file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub label: String,
    pub file: PathBuf,
}

struct Graph<'r> {
    registry: &'r Registry,
    nodes: Vec<NodeDoc>,
    edges: Vec<EdgeDoc>,
    origins: Vec<Origin>,
    /// Inputs an edge or a constant fills, by node.
    filled: Vec<Vec<String>>,
    /// The named inputs a laid-out install entry takes.
    used_inputs: BTreeSet<String>,
    /// Each image's generators: what a recipe takes from them.
    generators: BTreeMap<String, Vec<Generator>>,
    /// Each image's host tools step.
    host_tools: BTreeMap<String, u32>,
    /// What the plan says about its tools, a line each (the erofs tool).
    notes: Vec<String>,
    /// `gaia lock` recording a prefetch ([`crate::Setup::record`]).
    record: bool,
    /// Local repositories to fetch a remote's commit from first
    /// ([`crate::Setup::git_local`]).
    git_local: &'r BTreeMap<String, Vec<PathBuf>>,
}

/// A component's `[generate]` step in one image.
#[derive(Clone)]
struct Generator {
    component: String,
    file: PathBuf,
    /// The step, whose `tree` is what the tool wrote.
    node: u32,
    /// The tool's source, and the port its tree is on.
    source: (u32, &'static str),
    provides: BTreeMap<String, String>,
    /// The tool's build, the image it runs in and the board's description,
    /// each with its port: what a step that runs the tool again takes.
    tool: (u32, &'static str),
    root: (u32, &'static str),
    description: (u32, &'static str),
    /// The tool's program, and the name of the description it reads.
    program: String,
    description_name: String,
    /// The runs of `[generate.image]`, as the step takes them (JSON).
    image_runs: Option<String>,
    /// And of `[generate.bundle]`.
    bundle_runs: Option<String>,
    /// And of `[generate.data]`.
    data_runs: Option<String>,
    /// The keys file a table names, as a tree, by the table
    /// (`generate.data`) and with its port.
    keys: BTreeMap<&'static str, (u32, &'static str)>,
    /// The builds of the programs a table's runs name as `@tool:NAME@`, by
    /// the table, each NAME with its build's output.
    tools: BTreeMap<&'static str, Vec<(String, Port)>>,
}

/// A node's output: the node and the port's name.
type Port = (u32, &'static str);

impl Graph<'_> {
    fn add(&mut self, id: &str, label: String, file: &Path, key: &str) -> Result<u32, Error> {
        if self.registry.entry(id).is_none() {
            return Err(Error::at(file, key, format!("no node {id} is registered")));
        }
        let mut node = NodeDoc::new(id);
        node.label = Some(label.clone());
        node.metadata.insert(FUSION.into(), Lit::Bool(false));
        node.metadata.insert(STEP.into(), Lit::Str(label.clone()));
        self.nodes.push(node);
        self.origins.push(Origin {
            label,
            file: file.to_path_buf(),
        });
        self.filled.push(Vec::new());
        Ok((self.nodes.len() - 1) as u32)
    }

    fn inputs(&self, node: u32) -> &'static [daedalus_registry::PortDecl] {
        let id = &self.nodes[node as usize].id;
        self.registry.entry(id).map_or(&[], |e| e.decl.inputs)
    }

    fn has_input(&self, node: u32, port: &str) -> bool {
        self.inputs(node).iter().any(|p| p.name == port)
    }

    fn has_output(&self, node: u32, port: &str) -> bool {
        let id = &self.nodes[node as usize].id;
        self.registry
            .entry(id)
            .is_some_and(|entry| entry.decl.outputs.iter().any(|p| p.name == port))
    }

    fn first_output(&self, node: u32) -> Option<&'static str> {
        let id = &self.nodes[node as usize].id;
        self.registry
            .entry(id)?
            .decl
            .outputs
            .first()
            .map(|p| p.name)
    }

    /// Whether `value` can be the constant on `port`: Daedalus sets only
    /// scalars from a constant, and the scalar must be the port's type.
    fn check(&self, node: u32, port: &str, value: &Lit) -> Result<(), String> {
        let id = &self.nodes[node as usize].id;
        let Some(entry) = self.registry.entry(id) else {
            return Ok(());
        };
        let Some(decl) = entry.decl.inputs.iter().find(|p| p.name == port) else {
            let ports: Vec<&str> = entry.decl.inputs.iter().map(|p| p.name).collect();
            return Err(format!(
                "{id} has no input `{port}`; its inputs are {}",
                ports.join(", ")
            ));
        };
        const INTS: [&str; 10] = [
            "i8", "i16", "i32", "i64", "isize", "u8", "u16", "u32", "u64", "usize",
        ];
        let port_type = entry.port_type(decl);
        let key_str = match &port_type {
            TypeRef::Key(key) => Some(key.as_str()),
            _ => None,
        };
        let int = key_str.is_some_and(|k| INTS.contains(&k));
        let fits = matches!(
            (key_str, value),
            (Some("string"), Lit::Str(_))
                | (Some("bool"), Lit::Bool(_))
                | (Some("f64" | "f32"), Lit::Float(_) | Lit::Int(_))
        ) || (int && matches!(value, Lit::Int(_)));
        if fits {
            return Ok(());
        }
        let scalar = int || matches!(key_str, Some("string" | "bool" | "f64" | "f32"));
        let what = match key_str {
            Some("string") => "a string".to_string(),
            Some("bool") => "a bool".to_string(),
            Some("f64" | "f32") => "a number".to_string(),
            Some(k) if scalar => format!("an int ({k})"),
            Some(k) => k.to_string(),
            None => format!("{port_type:?}"),
        };
        if !scalar {
            return Err(format!(
                "`{port}` takes {what}, which a description cannot set: Daedalus sets only scalars from a constant"
            ));
        }
        Err(format!("`{port}` takes {what}, not {}", shown(value)))
    }

    fn mark_filled(&mut self, node: u32, port: &str) {
        let filled = &mut self.filled[node as usize];
        if !filled.iter().any(|p| p == port) {
            filled.push(port.to_string());
        }
    }

    fn is_filled(&self, node: u32, port: &str) -> bool {
        self.filled[node as usize].iter().any(|p| p == port)
    }

    fn set(&mut self, node: u32, port: &str, value: Lit) {
        self.nodes[node as usize]
            .consts
            .insert(port.to_string(), value);
        self.mark_filled(node, port);
    }

    fn edge(&mut self, from: (u32, &str), to: (u32, &str)) {
        self.edges.push(EdgeDoc {
            from: PortRefDoc {
                node: from.0,
                port: from.1.to_string(),
            },
            to: PortRefDoc {
                node: to.0,
                port: to.1.to_string(),
            },
            policy: EdgePolicyDoc::default(),
        });
        self.mark_filled(to.0, to.1);
    }

    /// `store` and the tools on every input nothing fills; anything else
    /// left unfilled is an error naming the node's description.
    fn fill(&mut self, setup: &Setup) -> Result<(), Error> {
        let store_str = setup.store.display().to_string();
        for node in 1..self.nodes.len() as u32 {
            for port in self.inputs(node) {
                if self.is_filled(node, port.name) {
                    continue;
                }
                if port.name == "store" {
                    self.set(node, "store", Lit::Str(store_str.clone()));
                } else if let Some(tool) = setup.tools.get(port.name) {
                    self.set(node, port.name, Lit::Str(tool.clone()));
                } else if !port.optional && port.default.is_none() {
                    let origin = &self.origins[node as usize];
                    return Err(Error::at(
                        &origin.file,
                        "",
                        format!(
                            "step {} ({}) needs its input `{}`, and nothing gives it: a setting, a source or a tool of that name",
                            origin.label, self.nodes[node as usize].id, port.name
                        ),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// The wired graph body, the origin of each node, and the host inputs `gaia build` feeds.
pub(crate) type Wired = (
    GraphBody,
    Vec<crate::Origin>,
    BTreeMap<String, HostInput>,
    Vec<String>,
);

pub(crate) fn wire(
    loaded: &Loaded,
    lock: &Lock,
    recipes: &Recipes,
    registry: &Registry,
    setup: &Setup,
    builders: &Builders,
) -> Result<Wired, Error> {
    let product_file = loaded.product.file.clone();
    let mut host = NodeDoc::new("host");
    host.kind = NodeKindDoc::HostBridge;
    let mut g = Graph {
        registry,
        nodes: vec![host],
        edges: Vec::new(),
        origins: vec![Origin {
            label: "host".into(),
            file: PathBuf::new(),
        }],
        filled: vec![Vec::new()],
        used_inputs: BTreeSet::new(),
        generators: BTreeMap::new(),
        host_tools: BTreeMap::new(),
        notes: Vec::new(),
        record: setup.record.is_some(),
        git_local: &setup.git_local,
    };
    if let Some(name) = &setup.record {
        let mut inputs = BTreeMap::new();
        match name.strip_suffix(".os.downloads") {
            Some(image) => {
                record_downloads(&mut g, loaded, lock, setup, builders, image, &mut inputs)?
            }
            None => record_prefetch(&mut g, loaded, lock, builders, name)?,
        }
        g.fill(setup)?;
        return Ok((
            GraphBody {
                nodes: g.nodes,
                edges: g.edges,
                groups: Vec::new(),
            },
            g.origins,
            inputs,
            g.notes,
        ));
    }
    // Each built component once, by the product's name for it.
    let mut built: BTreeMap<String, u32> = BTreeMap::new();
    let mut host_ports: BTreeMap<String, String> = BTreeMap::new();
    let mut inputs: BTreeMap<String, HostInput> = BTreeMap::new();
    // OS input trees, once each: a locked source by its lock name, a
    // directory by its path.
    let mut os_inputs: BTreeMap<String, u32> = BTreeMap::new();
    // The boards each component is built for: a component on several gets a
    // step per board, named for it.
    let mut boards_of: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for image in &loaded.product.images {
        let board = &loaded.boards[image.board.path()];
        for name in image.components.iter().chain(&image.data) {
            boards_of
                .entry(name.as_str())
                .or_default()
                .insert(board.name.as_str());
        }
    }
    // The Rust builds that one cargo run can make together, by board.
    let candidates = rust_candidates(loaded, lock, &boards_of);
    let (grouped, mut rust_groups) = rust_groups(&candidates);
    // Outputs emitted by earlier images, so fleet recipes can fan them in.
    let mut prior_images: Vec<PriorImage> = Vec::new();
    for (i, image) in loaded.product.images.iter().enumerate() {
        let board = &loaded.boards[image.board.path()];
        // A recipe that takes `installed` places a no-OS image's install
        // entries itself.
        let takes_installed = recipes
            .get(&image.recipe, &product_file)
            .is_ok_and(|r| r.inputs.contains_key("installed"));
        if let (Some(base), Ok(recipe)) = (
            loaded.product.extends.as_deref(),
            recipes.get(&image.recipe, &product_file),
        ) && let Some(why) = recipe.refuses_extends(base)
        {
            return Err(Error::at(&product_file, format!("images[{i}].recipe"), why));
        }
        let mut builds = Vec::new();
        let mut data = Vec::new();
        let mut members = Vec::new();
        let mut initramfs_builds = Vec::new();
        let mut initramfs_members = Vec::new();
        for (list, names, into) in [
            ("components", &image.components, &mut builds),
            ("data", &image.data, &mut data),
            ("initramfs", &image.initramfs, &mut initramfs_builds),
        ] {
            for name in names {
                let component = loaded.components.get(name).ok_or_else(|| {
                    Error::at(
                        &product_file,
                        format!("images[{i}].{list}"),
                        format!("no component {name}"),
                    )
                })?;
                if list == "components" {
                    members.push(component);
                }
                if list == "initramfs" {
                    if !(component.users.is_empty()
                        && component.groups.is_empty()
                        && component.services.is_empty())
                    {
                        return Err(Error::at(
                            &component.file,
                            "",
                            format!(
                                "{name} is in the initramfs of the image {}, and states users, groups or services: an initramfs has files only",
                                image.name
                            ),
                        ));
                    }
                    initramfs_members.push(component);
                }
                // What only an OS's root filesystem (or an initramfs) takes
                // would be in no output: refused, by its key.
                if let Some((key, why)) =
                    unplaced(component, list, image.os.is_some(), takes_installed)
                {
                    return Err(Error::at(
                        &product_file,
                        format!("images[{i}].{list}"),
                        format!(
                            "the image {} {}, so {name}'s {key} would be dropped: {why}",
                            image.name,
                            match list {
                                "data" => "takes its data components' build output alone",
                                "initramfs" =>
                                    "checks no kernel contract of an initramfs component",
                                _ => "has no `os`",
                            },
                        ),
                    ));
                }
                if component.build.is_none() {
                    continue;
                }
                // A kernel module is built with the image's kernel, in its OS.
                if is_kernel_module(component) {
                    if list != "components" {
                        return Err(Error::at(
                            &component.file,
                            "build.builder",
                            format!(
                                "{name} is a kernel module, placed with the image's kernel: list it in the components of the image {}, not its {list}",
                                image.name
                            ),
                        ));
                    }
                    continue;
                }
                // Once per board: a build takes its target from the board.
                let once = format!("{name}\n{}", board.name);
                let node = match built.get(&once) {
                    Some(&node) => node,
                    None => {
                        let several = boards_of.get(name.as_str()).is_some_and(|b| b.len() > 1);
                        let build = component.build.as_ref().expect("a build");
                        let build = &with_settings(component, build, loaded, recipes, &board.name)?;
                        let node = match grouped.get(&once) {
                            Some(&index) => grouped_build(
                                &mut g,
                                &candidates,
                                &mut rust_groups[index],
                                component,
                                build,
                                board,
                                several,
                                lock,
                                builders,
                            )?,
                            None => component_build(
                                &mut g, component, build, "build", lock, builders, board, several,
                            )?,
                        };
                        built.insert(once, node);
                        node
                    }
                };
                into.push((name.clone(), node));
            }
        }
        let os = match &image.os {
            None => None,
            Some(spec) => Some(image_os(
                &mut g,
                &OsIn {
                    index: i,
                    image,
                    spec,
                    board,
                    members: &members,
                    builds: &builds,
                    initramfs: &initramfs_members,
                    initramfs_builds: &initramfs_builds,
                    loaded,
                    lock,
                    setup,
                    wants_system: recipes
                        .get(&image.recipe, &product_file)
                        .is_ok_and(|recipe| recipe.inputs.contains_key("system")),
                    builders,
                },
                &mut os_inputs,
                &mut host_ports,
                &mut inputs,
            )?),
        };
        let image_in = ImageIn {
            index: i,
            image,
            builds: &builds,
            data: &data,
            members: &members,
            loaded,
            lock,
            board,
            product_file: &product_file,
            product_name: &loaded.product.name,
            prior_images: &prior_images,
            os,
        };
        let emitted = image_recipe(
            &mut g,
            &image_in,
            recipes,
            setup,
            &mut host_ports,
            &mut inputs,
        )?;
        prior_images.push((image.name.clone(), emitted));
    }
    for name in setup.inputs.keys() {
        if !g.used_inputs.contains(name) {
            let taken: Vec<&str> = g.used_inputs.iter().map(String::as_str).collect();
            let taken = if taken.is_empty() {
                "none".to_string()
            } else {
                taken.join(", ")
            };
            return Err(Error::at(
                &product_file,
                "",
                format!(
                    "--input {name}={} names no input the product's components take; the inputs it takes are {taken}",
                    setup.inputs[name].display()
                ),
            ));
        }
    }
    g.fill(setup)?;
    g.nodes[0].port_types = host_ports;
    Ok((
        GraphBody {
            nodes: g.nodes,
            edges: g.edges,
            groups: Vec::new(),
        },
        g.origins,
        inputs,
        g.notes,
    ))
}

/// `gaia lock` recording an image's Buildroot downloads: the graph is the
/// front of the image's OS alone, up to its download list
/// (`<image>.os-sources`), which needs no setting and no component.
fn record_downloads(
    g: &mut Graph<'_>,
    loaded: &Loaded,
    lock: &Lock,
    setup: &Setup,
    builders: &Builders,
    image: &str,
    inputs: &mut BTreeMap<String, HostInput>,
) -> Result<(), Error> {
    let file = &loaded.product.file;
    let (index, spec) = loaded
        .product
        .images
        .iter()
        .enumerate()
        .find(|(_, spec)| spec.name == image)
        .ok_or_else(|| Error::at(file, "images", format!("no image {image}")))?;
    let os = spec.os.as_ref().ok_or_else(|| {
        Error::at(
            file,
            format!("images[{index}]"),
            format!("the image {image} has no OS, so no downloads"),
        )
    })?;
    let at = OsIn {
        index,
        image: spec,
        spec: os,
        board: &loaded.boards[spec.board.path()],
        members: &[],
        builds: &[],
        initramfs: &[],
        initramfs_builds: &[],
        loaded,
        lock,
        setup,
        wants_system: false,
        builders,
    };
    let mut host_ports = BTreeMap::new();
    os_front(g, &at, &mut BTreeMap::new(), &mut host_ports, inputs)?;
    g.nodes[0].port_types = host_ports;
    Ok(())
}

/// The graph `gaia lock` runs to record `name`'s prefetch: the prefetch's
/// own make step and what it takes, for the board of the first image that
/// has the component. No image, OS or generate step is wired, so a setting
/// the product leaves to the command line (`--setting`) is not needed.
fn record_prefetch(
    g: &mut Graph<'_>,
    loaded: &Loaded,
    lock: &Lock,
    builders: &Builders,
    name: &str,
) -> Result<(), Error> {
    let product_file = &loaded.product.file;
    let component = loaded.components.get(name).ok_or_else(|| {
        Error::at(
            product_file,
            "components",
            format!("no component {name} to record the prefetch of"),
        )
    })?;
    let prefetch = component.prefetch.as_ref().ok_or_else(|| {
        Error::at(
            &component.file,
            "prefetch",
            format!("{name} has no [prefetch]"),
        )
    })?;
    let image = loaded
        .product
        .images
        .iter()
        .find(|image| {
            image
                .components
                .iter()
                .chain(&image.data)
                .chain(&image.initramfs)
                .any(|c| c == name)
        })
        .ok_or_else(|| {
            Error::at(
                product_file,
                "images",
                format!("{name} is in no image, so no board to record its prefetch for"),
            )
        })?;
    let board = &loaded.boards[image.board.path()];
    component_build(
        g, component, prefetch, "prefetch", lock, builders, board, false,
    )?;
    Ok(())
}

/// A Rust component build the product makes, for grouping: the component,
/// its build and board, the key it is built once by, and what cargo compiles
/// for it. Only builds whose shape is known are candidates.
struct RustCandidate<'a> {
    component: &'a Component,
    build: &'a gaia_describe::Build,
    board: &'a gaia_describe::Board,
    once: String,
    several: bool,
    shape: crate::rust_group::RustBuild,
}

/// A group of Rust builds that share one cargo run: the first member's index
/// in the candidates, the packages it builds, and its node once made.
struct RustGroup {
    first: usize,
    packages: String,
    node: Option<u32>,
}

/// The Rust component builds of the product, once each per board, in the
/// order the images name them.
fn rust_candidates<'a>(
    loaded: &'a Loaded,
    lock: &Lock,
    boards_of: &BTreeMap<&str, BTreeSet<&str>>,
) -> Vec<RustCandidate<'a>> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for image in &loaded.product.images {
        let board = &loaded.boards[image.board.path()];
        for name in image
            .components
            .iter()
            .chain(&image.data)
            .chain(&image.initramfs)
        {
            let Some(component) = loaded.components.get(name) else {
                continue;
            };
            let Some(build) = component.build.as_ref() else {
                continue;
            };
            if build.builder != "rust" || !seen.insert(format!("{name}\n{}", board.name)) {
                continue;
            }
            let Some(shape) = rust_shape(component, build, lock, board) else {
                continue;
            };
            out.push(RustCandidate {
                component,
                build,
                board,
                once: format!("{name}\n{}", board.name),
                several: boards_of
                    .get(name.as_str())
                    .is_some_and(|boards| boards.len() > 1),
                shape,
            });
        }
    }
    out
}

/// The groups of more than one Rust build, per board, and each grouped
/// build's group (by its once key). Builds in no group are built alone.
fn rust_groups(candidates: &[RustCandidate<'_>]) -> (BTreeMap<String, usize>, Vec<RustGroup>) {
    let mut boards: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, candidate) in candidates.iter().enumerate() {
        boards
            .entry(candidate.board.name.as_str())
            .or_default()
            .push(i);
    }
    let mut of = BTreeMap::new();
    let mut groups = Vec::new();
    for indexes in boards.values() {
        let shapes: Vec<crate::rust_group::RustBuild> = indexes
            .iter()
            .map(|&i| candidates[i].shape.clone())
            .collect();
        for group in crate::rust_group::group(&shapes) {
            if group.members.len() < 2 {
                continue;
            }
            let index = groups.len();
            groups.push(RustGroup {
                first: indexes[group.members[0]],
                packages: group.packages_key(),
                node: None,
            });
            for member in group.members {
                of.insert(candidates[indexes[member]].once.clone(), index);
            }
        }
    }
    (of, groups)
}

/// What cargo compiles for a Rust component build, as the grouping compares
/// it: each source by its pinned identity (the lock's entry, and the subdir
/// of a git source), the target, profile, features, CPU, C settings and tools.
/// `None` when a source is not pinned or a setting is missing: the build is
/// then made alone, and its own error (if any) is the one it has always had.
fn rust_shape(
    component: &Component,
    build: &gaia_describe::Build,
    lock: &Lock,
    board: &gaia_describe::Board,
) -> Option<crate::rust_group::RustBuild> {
    let text = |key: &str| -> String {
        match build.settings.get(key) {
            Some(value) => value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string),
            None => String::new(),
        }
    };
    let package = build.settings.get("package")?.as_str()?.to_string();
    let identity = |name: &str| -> Option<String> {
        let source = component.sources.get(name)?;
        // A source is its pinned identity: the lock's entry, and the subdir
        // of a git source. A source the lock does not pin (a path) has none
        // here, so a build that names one is made alone.
        let subdir = match source {
            gaia_describe::Source::Git { subdir, .. } => subdir
                .as_ref()
                .map_or(String::new(), |s| s.as_str().to_string()),
            _ => String::new(),
        };
        let entry = lock.get(&format!("{}.{name}", component.name))?;
        Some(format!("{entry:?} {subdir}"))
    };
    let source = identity(&build.source)?;
    // The sources a builder reads by name, when the component gives them.
    let named = |name: &str| -> Option<String> {
        if !component.sources.contains_key(name) {
            return Some(String::new());
        }
        identity(name)
    };
    let root = named("root")?;
    let vendor = named("vendor")?;
    let tools = named("tools")?;
    // The toolchain is a release and its stds, not one lock entry.
    let toolchain = match component.sources.get("toolchain") {
        Some(gaia_describe::Source::Rust {
            version,
            targets,
            files,
        }) => {
            format!("{version} {} {}", targets.join(","), files.join(","))
        }
        _ => return None,
    };
    let triple = if build.settings.contains_key("triple") {
        text("triple")
    } else {
        target_triple(board)?.to_string()
    };
    let cpu = if build.settings.contains_key("cpu") {
        text("cpu")
    } else {
        board
            .target
            .cpu
            .as_deref()
            .map(|cpu| cpu.rsplit('.').next().unwrap_or(cpu).to_string())
            .unwrap_or_default()
    };
    let profile = match text("profile").as_str() {
        "" | "release" => "release".to_string(),
        other => other.to_string(),
    };
    let mut features: Vec<String> = text("features")
        .split([' ', ','])
        .filter(|f| !f.is_empty())
        .map(String::from)
        .collect();
    features.sort();
    features.dedup();
    let mut build_std: Vec<String> = text("build_std")
        .split([' ', ','])
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    build_std.sort();
    build_std.dedup();
    let ignore_rust_version = build
        .settings
        .get("ignore_rust_version")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    Some(crate::rust_group::RustBuild {
        component: component.name.clone(),
        package,
        source: format!("{source}|{vendor}"),
        root,
        triple,
        profile,
        features,
        cpu,
        cc: text("cc"),
        // What the step's `env` input is: a build whose variables are
        // refused is made alone, and refused there.
        env: rust_env(component, build, lock, "build").ok()?,
        tools,
        toolchain,
        linker: text("linker"),
        icf: text("icf"),
        strip: text("strip"),
        build_std,
        ignore_rust_version,
    })
}

/// The package a component's build names.
fn package_setting(build: &gaia_describe::Build) -> String {
    build
        .settings
        .get("package")
        .and_then(toml::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// The build of a component that shares a cargo run with others: the group's
/// one build node, made the first time a member asks, and this component's
/// part of it (its own package's output).
#[allow(clippy::too_many_arguments)]
fn grouped_build(
    g: &mut Graph<'_>,
    candidates: &[RustCandidate<'_>],
    group: &mut RustGroup,
    component: &Component,
    build: &gaia_describe::Build,
    board: &gaia_describe::Board,
    several: bool,
    lock: &Lock,
    builders: &Builders,
) -> Result<u32, Error> {
    let node = match group.node {
        Some(node) => node,
        None => {
            let first = &candidates[group.first];
            let mut shared = first.build.clone();
            shared
                .settings
                .insert("package".into(), group.packages.clone().into());
            let node = component_build(
                g,
                first.component,
                &shared,
                "build",
                lock,
                builders,
                first.board,
                first.several,
            )?;
            group.node = Some(node);
            node
        }
    };
    let name = if several {
        format!("{}.part@{}", component.name, board.name)
    } else {
        format!("{}.part", component.name)
    };
    let part = g.add("gaia.build.rust.part", name, &component.file, "build")?;
    let out = g.first_output(node).unwrap_or("tree");
    g.edge((node, out), (part, "group"));
    g.set(part, "package", Lit::Str(package_setting(build)));
    Ok(part)
}

/// The sources a build of the component uses, and the build's node. `build`
/// is the component's own (`word` is `build`) or its tool's (`tool`): the
/// word is in the steps' names and in the keys errors point at.
#[allow(clippy::too_many_arguments)]
fn component_build(
    g: &mut Graph<'_>,
    component: &Component,
    build: &gaia_describe::Build,
    word: &str,
    lock: &Lock,
    builders: &Builders,
    board: &gaia_describe::Board,
    several_boards: bool,
) -> Result<u32, Error> {
    let file = &component.file;
    // A step of a component built for several boards says which it is for.
    let step = |what: &str| {
        let what = match (word, what) {
            ("build", what) => what.to_string(),
            (word, "build") => word.to_string(),
            (word, what) => format!("{word}.{what}"),
        };
        if several_boards {
            format!("{}.{what}@{}", component.name, board.name)
        } else {
            format!("{}.{what}", component.name)
        }
    };
    let id = builders.0.get(&build.builder).ok_or_else(|| {
        let known: Vec<&str> = builders.0.keys().map(String::as_str).collect();
        Error::at(
            file,
            format!("{word}.builder"),
            format!(
                "no builder {}; the builders are {}",
                build.builder,
                known.join(", ")
            ),
        )
    })?;
    let node = g.add(id, step("build"), file, &format!("{word}.builder"))?;
    for (key, value) in &build.settings {
        // The warm cargo target is the dev build's (`gaia build
        // --dev-reuse`) and nobody else's: a description never names it, so
        // a clean or signed build never starts from one.
        if key == DEV_INPUT {
            return Err(Error::at(
                file,
                format!("{word}.settings.{key}"),
                format!(
                    "`{DEV_INPUT}` is set by `gaia build --dev-reuse` only; a kept cargo target never feeds a clean, release or signed build"
                ),
            ));
        }
        if !g.has_input(node, key) {
            let ports: Vec<&str> = g.inputs(node).iter().map(|p| p.name).collect();
            return Err(Error::at(
                file,
                format!("{word}.settings.{key}"),
                format!(
                    "{id} has no input `{key}`; its inputs are {}",
                    ports.join(", ")
                ),
            ));
        }
        let lit = literal(value)
            .and_then(|lit| g.check(node, key, &lit).map(|()| lit))
            .map_err(|e| Error::at(file, format!("{word}.settings.{key}"), e))?;
        g.set(node, key, lit);
    }
    // Variables: each git source's locked commit, then the build's own, for
    // a make or Rust build. In the key, since the node's inputs are.
    if id == "gaia.build.make" {
        let vars: BTreeMap<String, String> = build_variables(component, build, lock, word)?
            .into_iter()
            .collect();
        if !vars.is_empty() {
            g.set(
                node,
                "env",
                Lit::Str(serde_json::to_string(&vars).unwrap_or_default()),
            );
        }
    } else if id == RUST_BUILD {
        let lines = rust_env(component, build, lock, word)?;
        if !lines.is_empty() {
            g.set(node, "env", Lit::Str(lines));
        }
    }
    // Declared outputs, and env for a builder that takes no variables.
    for (field, given, value) in [
        (
            "env",
            !build.env.is_empty() && id != "gaia.build.make" && id != RUST_BUILD,
            serde_json::to_string(&build.env),
        ),
        (
            "outputs",
            !build.outputs.is_empty(),
            serde_json::to_string(&build.outputs),
        ),
    ] {
        if !given {
            continue;
        }
        if !g.has_input(node, field) {
            return Err(Error::at(
                file,
                format!("{word}.{field}"),
                format!("{id} takes no `{field}`; a make build does"),
            ));
        }
        g.set(node, field, Lit::Str(value.unwrap_or_default()));
    }
    // A prefetch: its output digest from the lock, which records it for
    // what the prefetch is made from.
    if word == "prefetch" {
        let name = format!("{}.prefetch", component.name);
        let refused = |why: String| Err(Error::at(file, "prefetch", why));
        let fixed = match lock.get(&name) {
            Some(Entry::Fixed { inputs, digest }) if *inputs == component.prefetch_inputs => {
                digest.clone()
            }
            _ if g.record => crate::PREFETCH_RECORD.to_string(),
            Some(Entry::Fixed { .. }) => {
                return refused(format!(
                    "{name}: the lock records the prefetch made from another description; run `gaia lock`, which runs it and records what it makes"
                ));
            }
            Some(_) => return refused(format!("the lock has {name} as another kind")),
            None => {
                return refused(format!(
                    "{name} is not in the lock; run `gaia lock`, which runs the prefetch and records what it makes"
                ));
            }
        };
        g.set(node, "fixed", Lit::Str(fixed));
    }
    // The source it builds, then any input named like another source.
    let mut wanted = vec![(build.source.clone(), "source".to_string())];
    for (name, source) in &component.sources {
        if *name != build.source
            && g.has_input(node, name)
            && !build.settings.contains_key(name)
            && !matches!(source, Source::Rust { .. })
        {
            wanted.push((name.clone(), name.clone()));
        }
    }
    // A make build reads every other source of the component, bound by
    // name: each to the fan-in `deps`, the names in the same order.
    let mut dep_names = Vec::new();
    if id == "gaia.build.make" {
        for name in component.sources.keys() {
            if *name != build.source && name != "root" {
                wanted.push((name.clone(), format!("deps{}", dep_names.len())));
                dep_names.push(name.clone());
            }
        }
        // A git source with `objects`: also its commit's objects, a bare
        // repository at /deps/<name>.git.
        for (name, source) in &component.sources {
            if let Source::Git { objects: true, .. } = source {
                let repo = objects_node(g, component, name, source, lock)?;
                g.edge((repo, "repo"), (node, &format!("deps{}", dep_names.len())));
                dep_names.push(format!("{name}.git"));
            }
        }
        // The component's prefetch, at /deps/prefetch: its own make step,
        // the one on the network; this build stays offline.
        if word == "build"
            && let Some(prefetch) = &component.prefetch
        {
            let made = component_build(
                g,
                component,
                prefetch,
                "prefetch",
                lock,
                builders,
                board,
                several_boards,
            )?;
            let out = g.first_output(made).unwrap_or("tree");
            g.edge((made, out), (node, &format!("deps{}", dep_names.len())));
            dep_names.push("prefetch".into());
        }
        g.set(node, "dep_names", Lit::Str(dep_names.join(" ")));
    } else if let Some((name, _)) = component
        .sources
        .iter()
        .find(|(_, source)| matches!(source, Source::Git { objects: true, .. }))
    {
        return Err(Error::at(
            file,
            format!("sources.{name}.objects"),
            format!(
                "only a make build reads a source's objects; {} is built by `{}`",
                component.name, build.builder
            ),
        ));
    }
    let mut built_from = None;
    for (source_name, port) in wanted {
        let source = component.sources.get(&source_name).ok_or_else(|| {
            Error::at(
                file,
                format!("{word}.source"),
                format!("no source {source_name}"),
            )
        })?;
        let mut from = component_source(g, component, &source_name, source, lock, board)?;
        // A download is an archive: a build takes it unpacked, without the
        // one directory an archive has at its top.
        if matches!(source, gaia_describe::Source::Download { .. }) {
            let unpack = g.add(
                "gaia.source.archive",
                step(&format!("{source_name}.unpacked")),
                file,
                &format!("sources.{source_name}"),
            )?;
            let out = g.first_output(from).unwrap_or("file");
            g.edge((from, out), (unpack, "archive"));
            g.set(unpack, "strip", Lit::Int(1));
            from = unpack;
        }
        let out = g.first_output(from).unwrap_or("tree");
        g.edge((from, out), (node, &port));
        // An image root's config, for a builder that starts from its Env.
        if port == "root" && g.has_input(node, "config") && g.has_output(from, "config") {
            g.edge((from, "config"), (node, "config"));
        }
        if port == "source" {
            built_from = Some((from, out));
        }
    }
    // The target, from the board, for a builder that takes one and a
    // component that does not set its own.
    if g.has_input(node, "triple") && !g.is_filled(node, "triple") {
        let triple = target_triple(board).ok_or_else(|| {
            Error::at(
                &board.file,
                "target.arch",
                format!(
                    "no target triple is known for {}; set `target.triple` in {} or `triple` in {}'s build settings",
                    board.target.arch.as_str(),
                    board.file.display(),
                    component.name
                ),
            )
        })?;
        g.set(node, "triple", Lit::Str(triple.into()));
    }
    if g.has_input(node, "cpu")
        && !g.is_filled(node, "cpu")
        && let Some(cpu) = &board.target.cpu
    {
        // Of a big.LITTLE pair (`cortex-a76.cortex-a55`), the little core:
        // code tuned for it runs on both.
        let cpu = cpu.rsplit('.').next().unwrap_or(cpu);
        g.set(node, "cpu", Lit::Str(cpu.to_string()));
    }
    // The toolchain, from the component's `toolchain` source: never the
    // build machine's.
    let mut toolchain = None;
    if id == RUST_BUILD {
        let triple = match build.settings.get("triple").and_then(toml::Value::as_str) {
            Some(triple) => triple.to_string(),
            None => target_triple(board).unwrap_or_default().to_string(),
        };
        let made = rust_toolchain(g, component, &triple, lock, board, &step)?;
        g.edge((made, "tree"), (node, "toolchain"));
        toolchain = Some(made);
    }
    // The dependencies, fetched by the builder's own vendor step from what
    // the source's lock file names, when the component gives no `vendor`.
    if g.has_input(node, "vendor")
        && !g.is_filled(node, "vendor")
        && let Some((from, out)) = built_from
    {
        let vendor = format!("{id}.vendor");
        if g.registry.entry(&vendor).is_some() {
            let fetch = g.add(&vendor, step("vendor"), file, &format!("{word}.builder"))?;
            g.edge((from, out), (fetch, "source"));
            if let Some(made) = toolchain {
                g.edge((made, "tree"), (fetch, "toolchain"));
            }
            // The clones on this machine, by URL: a dependency's repository may
            // be one of them, as a component's own git source may.
            if g.has_input(fetch, "git_local") && g.git_local.values().any(|l| !l.is_empty()) {
                let clones: BTreeMap<&String, Vec<String>> = g
                    .git_local
                    .iter()
                    .filter(|(_, paths)| !paths.is_empty())
                    .map(|(url, paths)| {
                        (url, paths.iter().map(|p| p.display().to_string()).collect())
                    })
                    .collect();
                g.set(
                    fetch,
                    "git_local",
                    Lit::Str(serde_json::to_string(&clones).unwrap_or_default()),
                );
            }
            let fetched = g.first_output(fetch).unwrap_or("vendor");
            g.edge((fetch, fetched), (node, "vendor"));
        }
    }
    Ok(node)
}

/// The node a Rust build is: it takes its toolchain from the component.
const RUST_BUILD: &str = "gaia.build.rust";
/// The input a dev build gives the Rust step: its warm cargo target root.
const DEV_INPUT: &str = "dev";

/// The sysroot a Rust build for `triple` takes: the component's `toolchain`
/// source's release files (rustc, cargo, the host's std and the target's),
/// each pinned by the lock, unpacked and laid into one tree. A component with
/// no such source, or one whose `targets` lack `triple`, is refused by name:
/// the build machine's Rust is never used.
fn rust_toolchain(
    g: &mut Graph<'_>,
    component: &Component,
    triple: &str,
    lock: &Lock,
    board: &gaia_describe::Board,
    step: &dyn Fn(&str) -> String,
) -> Result<u32, Error> {
    let file = &component.file;
    let host = gaia_describe::rust_host_triple();
    let Some(Source::Rust {
        version,
        targets,
        files,
    }) = component.sources.get("toolchain")
    else {
        // A build for the build machine (a generator's tool) needs no
        // target's std: the machine's own is always pinned, and naming its
        // triple would tie the description to one kind of build machine.
        let wanted = if triple == host {
            "`targets = []` (it is built for the build machine, whose std is always pinned)"
                .to_string()
        } else {
            format!("`targets = [\"{triple}\"]`")
        };
        return Err(Error::at(
            file,
            "sources.toolchain",
            format!(
                "{}'s Rust build takes its toolchain from a source: `[sources.toolchain]` with `rust = \"<release>\"` and {wanted}; the build machine's Rust is not used",
                component.name
            ),
        ));
    };
    // A toolchain that names its own release files: every one unpacked and
    // laid into one sysroot. Which stds are among them is theirs to say; a
    // target with none is built with the build's `build_std`.
    if !files.is_empty() {
        let made = g.add(
            "gaia.build.rust.sysroot",
            step("toolchain"),
            file,
            "sources.toolchain",
        )?;
        for (n, piece) in gaia_describe::rust_source_pieces(version, targets, files)
            .into_iter()
            .enumerate()
        {
            let lock_name = format!("{}.toolchain.{}", component.name, piece.suffix);
            let download = Source::Download { url: piece.url };
            let from = source_node(g, file, "toolchain", &lock_name, &download, lock, board)?;
            let unpack = g.add(
                "gaia.source.archive",
                step(&format!("toolchain.{}.unpacked", piece.suffix)),
                file,
                "sources.toolchain",
            )?;
            let out = g.first_output(from).unwrap_or("file");
            g.edge((from, out), (unpack, "archive"));
            g.set(unpack, "strip", Lit::Int(1));
            let unpacked = g.first_output(unpack).unwrap_or("tree");
            g.edge((unpack, unpacked), (made, &format!("releases{n}")));
        }
        return Ok(made);
    }
    if triple != host && !targets.iter().any(|t| t == triple) {
        return Err(Error::at(
            file,
            "sources.toolchain.targets",
            format!(
                "{}'s build is for {triple}, and its toolchain (Rust {version}) pins no std for it: add \"{triple}\" to `targets`, then run `gaia lock`",
                component.name
            ),
        ));
    }
    let pieces = gaia_describe::rust_pieces(version, targets);
    let piece = |suffix: &str| {
        pieces
            .iter()
            .find(|p| p.suffix == suffix)
            .cloned()
            .expect("rust_pieces gives rustc, cargo and each std")
    };
    let mut ports = vec![
        ("rustc", piece("rustc")),
        ("cargo", piece("cargo")),
        ("std_host", piece(&format!("std.{host}"))),
    ];
    if triple != host {
        ports.push(("std_target", piece(&format!("std.{triple}"))));
    }
    let made = g.add(
        "gaia.build.rust.toolchain",
        step("toolchain"),
        file,
        "sources.toolchain",
    )?;
    for (port, piece) in ports {
        let lock_name = format!("{}.toolchain.{}", component.name, piece.suffix);
        let download = Source::Download { url: piece.url };
        let from = source_node(g, file, "toolchain", &lock_name, &download, lock, board)?;
        let unpack = g.add(
            "gaia.source.archive",
            step(&format!("toolchain.{}.unpacked", piece.suffix)),
            file,
            "sources.toolchain",
        )?;
        let out = g.first_output(from).unwrap_or("file");
        g.edge((from, out), (unpack, "archive"));
        g.set(unpack, "strip", Lit::Int(1));
        let unpacked = g.first_output(unpack).unwrap_or("tree");
        g.edge((unpack, unpacked), (made, port));
    }
    Ok(made)
}

/// The Rust target triple for a board's target: the board's explicit
/// `[target].triple` when set, else static musl for a Linux target (so a
/// binary needs nothing of the image's C library). None for a target with no
/// such triple; the component then names its own.
fn target_triple(board: &gaia_describe::Board) -> Option<&str> {
    if let Some(triple) = board.target_triple.as_deref() {
        return Some(triple);
    }
    use gaia_types::{Arch, Os};
    if board.target.os != Os::Linux {
        return None;
    }
    Some(match board.target.arch {
        Arch::AArch64 => "aarch64-unknown-linux-musl",
        Arch::X86_64 => "x86_64-unknown-linux-musl",
        Arch::Arm => "armv7-unknown-linux-musleabihf",
        Arch::RiscV64 => "riscv64gc-unknown-linux-musl",
        _ => return None,
    })
}

/// A component's source as a node.
fn component_source(
    g: &mut Graph<'_>,
    component: &Component,
    name: &str,
    source: &Source,
    lock: &Lock,
    board: &gaia_describe::Board,
) -> Result<u32, Error> {
    let lock_name = format!("{}.{name}", component.name);
    source_node(g, &component.file, name, &lock_name, source, lock, board)
}

/// The variable that holds a git source's locked commit in a make or Rust
/// build: `GAIA_SOURCE_REV_` and the source's name, upper-cased, with each
/// character other than a letter or digit as `_`.
const SOURCE_REV: &str = "GAIA_SOURCE_REV_";

/// The token in a build's `env` value that is a git source's locked commit.
const SOURCE_REV_TOKEN: &str = "@source-rev:";

fn source_rev_name(source: &str) -> String {
    let tail: String = source
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("{SOURCE_REV}{tail}")
}

/// Each git source of the component and its locked commit, as variables. A
/// source the lock lacks has none: its source node refuses it.
fn source_revs(component: &Component, lock: &Lock) -> Vec<(String, String)> {
    component
        .sources
        .iter()
        .filter(|(_, source)| matches!(source, Source::Git { .. }))
        .filter_map(
            |(name, _)| match lock.get(&format!("{}.{name}", component.name)) {
                Some(Entry::Git { commit, .. }) => Some((source_rev_name(name), commit.clone())),
                _ => None,
            },
        )
        .collect()
}

/// `value` with each `@source-rev:<name>@` as that git source's locked
/// commit; the error says why a token is not one.
fn expand_source_revs(component: &Component, lock: &Lock, value: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = value;
    while let Some(at) = rest.find(SOURCE_REV_TOKEN) {
        out.push_str(&rest[..at]);
        let after = &rest[at + SOURCE_REV_TOKEN.len()..];
        let Some(end) = after.find('@') else {
            return Err(format!(
                "`{SOURCE_REV_TOKEN}` has no closing `@`: write {SOURCE_REV_TOKEN}<source>@"
            ));
        };
        let name = &after[..end];
        match component.sources.get(name) {
            Some(Source::Git { .. }) => {}
            Some(_) => {
                return Err(format!(
                    "{SOURCE_REV_TOKEN}{name}@: {name} is not a git source, so it has no commit"
                ));
            }
            None => {
                let known: Vec<&str> = component.sources.keys().map(String::as_str).collect();
                return Err(format!(
                    "{SOURCE_REV_TOKEN}{name}@: no source {name}; the sources are {}",
                    known.join(", ")
                ));
            }
        }
        let lock_name = format!("{}.{name}", component.name);
        let Some(Entry::Git { commit, .. }) = lock.get(&lock_name) else {
            return Err(format!(
                "{SOURCE_REV_TOKEN}{name}@: {lock_name} is not in the lock as a git source; run `gaia lock`"
            ));
        };
        out.push_str(commit);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    // A setting token left is one no image gave a value: a build that is
    // not a component of an image (a tool, a prefetch).
    if let Some(at) = out.find(SETTING_TOKEN) {
        let name = out[at + SETTING_TOKEN.len()..]
            .split('@')
            .next()
            .unwrap_or_default();
        return Err(format!(
            "{SETTING_TOKEN}{name}@ is a setting of the image a component is built for, and this build is for none"
        ));
    }
    Ok(out)
}

/// The token in a build's `env` value that is a setting of the images the
/// component is built for: the image's own value (from the product or
/// `--setting`), else its recipe's default.
const SETTING_TOKEN: &str = "@setting:";

/// The texts of a build's variables that may hold tokens: each `env` value
/// and `settings.env`, with the key an error names.
fn env_texts(build: &gaia_describe::Build) -> Vec<(String, String)> {
    let mut texts: Vec<(String, String)> = build
        .env
        .iter()
        .map(|(name, value)| (format!("build.env.{name}"), value.clone()))
        .collect();
    if let Some(value) = build.settings.get("env") {
        let text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string);
        texts.push(("build.settings.env".into(), text));
    }
    texts
}

/// The setting names `text` takes with `@setting:<name>@`.
fn setting_names(text: &str) -> Result<Vec<&str>, String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(SETTING_TOKEN) {
        let after = &rest[at + SETTING_TOKEN.len()..];
        let Some(end) = after.find('@') else {
            return Err(format!(
                "`{SETTING_TOKEN}` has no closing `@`: write {SETTING_TOKEN}<setting>@"
            ));
        };
        names.push(&after[..end]);
        rest = &after[end + 1..];
    }
    Ok(names)
}

/// The value of the setting `name` in `image`: the image's own, else its
/// recipe's default, as text. `None` when the recipe has no such parameter:
/// the image does not take part.
fn image_setting(
    image: &ImageSpec,
    recipes: &Recipes,
    product_file: &Path,
    name: &str,
) -> Result<Option<String>, String> {
    let recipe = recipes
        .get(&image.recipe, product_file)
        .map_err(|e| e.to_string())?;
    let Some(parameter) = recipe.parameters.get(name) else {
        return Ok(None);
    };
    if parameter.kind == gaia_recipe::ParamType::File {
        return Err(format!(
            "{SETTING_TOKEN}{name}@: recipe {}'s `{name}` is a file, which a step takes, not text",
            recipe.name
        ));
    }
    let Some(value) = image.settings.get(name).or(parameter.default.as_ref()) else {
        return Err(format!(
            "{SETTING_TOKEN}{name}@: the image {} sets no `{name}` and its recipe {} has no default for it",
            image.name, recipe.name
        ));
    };
    Ok(Some(
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string),
    ))
}

/// `text` with each `@setting:<name>@` as the setting of `image`, whose
/// recipe must declare it and the image (or the recipe's default) give it.
fn expand_image_settings(
    text: &str,
    image: &ImageSpec,
    recipes: &Recipes,
    product_file: &Path,
) -> Result<String, String> {
    let mut out = text.to_string();
    for name in setting_names(text)? {
        let Some(value) = image_setting(image, recipes, product_file, name)? else {
            let recipe = recipes
                .get(&image.recipe, product_file)
                .map_err(|e| e.to_string())?;
            let known: Vec<&str> = recipe.parameters.keys().map(String::as_str).collect();
            return Err(format!(
                "{SETTING_TOKEN}{name}@: the image {}'s recipe {} has no parameter `{name}`; its parameters are {}",
                image.name,
                recipe.name,
                known.join(", ")
            ));
        };
        out = out.replace(&format!("{SETTING_TOKEN}{name}@"), &value);
    }
    Ok(out)
}

/// `build` with each `@setting:<name>@` in its variables as that setting's
/// value in the images that build the component on `board`. The component
/// is built once per board, so those images give one value; the value is in
/// the build's `env` input, so in its step's key.
fn with_settings(
    component: &Component,
    build: &gaia_describe::Build,
    loaded: &Loaded,
    recipes: &Recipes,
    board: &str,
) -> Result<gaia_describe::Build, Error> {
    let mut wanted: BTreeMap<String, String> = BTreeMap::new();
    for (key, text) in env_texts(build) {
        for name in setting_names(&text).map_err(|e| Error::at(&component.file, &key, e))? {
            wanted.entry(name.to_string()).or_insert(key.clone());
        }
    }
    if wanted.is_empty() {
        return Ok(build.clone());
    }
    let product_file = &loaded.product.file;
    let mut values: BTreeMap<&str, (String, &str)> = BTreeMap::new();
    let mut images: Vec<String> = Vec::new();
    for image in &loaded.product.images {
        let lists = [&image.components, &image.data, &image.initramfs];
        if loaded.boards[image.board.path()].name != board
            || !lists.iter().any(|list| list.contains(&component.name))
        {
            continue;
        }
        images.push(format!("{} ({})", image.name, image.recipe));
        for (name, key) in &wanted {
            let Some(value) = image_setting(image, recipes, product_file, name)
                .map_err(|e| Error::at(&component.file, key, e))?
            else {
                continue;
            };
            match values.get(name.as_str()) {
                Some((first, by)) if *first != value => {
                    return Err(Error::at(
                        &component.file,
                        key,
                        format!(
                            "{SETTING_TOKEN}{name}@ is `{first}` in the image {by} and `{value}` in the image {}, which build {} for the board {board} once: give them one value",
                            image.name, component.name
                        ),
                    ));
                }
                Some(_) => {}
                None => {
                    values.insert(name, (value, &image.name));
                }
            }
        }
    }
    if let Some((name, key)) = wanted
        .iter()
        .find(|(name, _)| !values.contains_key(name.as_str()))
    {
        return Err(Error::at(
            &component.file,
            key,
            format!(
                "{SETTING_TOKEN}{name}@: no image that builds {} for the board {board} has a recipe with the parameter `{name}`; they are {}",
                component.name,
                images.join(", ")
            ),
        ));
    }
    let expand = |text: &str| {
        let mut text = text.to_string();
        for (name, (value, _)) in &values {
            text = text.replace(&format!("{SETTING_TOKEN}{name}@"), value);
        }
        text
    };
    let mut out = build.clone();
    for value in out.env.values_mut() {
        *value = expand(value);
    }
    if let Some(toml::Value::String(text)) = out.settings.get_mut("env") {
        *text = expand(text);
    }
    Ok(out)
}

/// A make or Rust build's variables: each git source's commit
/// (`GAIA_SOURCE_REV_<NAME>`), then the build's own `env` with its tokens
/// expanded. An error is at its key, from `table` (`build`, `prefetch`).
fn build_variables(
    component: &Component,
    build: &gaia_describe::Build,
    lock: &Lock,
    table: &str,
) -> Result<Vec<(String, String)>, Error> {
    let mut vars = source_revs(component, lock);
    for (name, value) in &build.env {
        let at = || format!("{table}.env.{name}");
        if name.starts_with(SOURCE_REV) {
            return Err(Error::at(
                &component.file,
                at(),
                format!("`{SOURCE_REV}*` is a git source's locked commit, which Gaia sets"),
            ));
        }
        let value = expand_source_revs(component, lock, value)
            .map_err(|e| Error::at(&component.file, at(), e))?;
        vars.push((name.clone(), value));
    }
    Ok(vars)
}

/// A Rust build's `env` input: its `settings.env` lines (tokens expanded),
/// then [`build_variables`] as `NAME=value` lines.
fn rust_env(
    component: &Component,
    build: &gaia_describe::Build,
    lock: &Lock,
    table: &str,
) -> Result<String, Error> {
    let mut lines = String::new();
    if let Some(value) = build.settings.get("env") {
        let text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string);
        for line in text.lines() {
            if line.trim().starts_with(SOURCE_REV) {
                return Err(Error::at(
                    &component.file,
                    format!("{table}.settings.env"),
                    format!("`{SOURCE_REV}*` is a git source's locked commit, which Gaia sets"),
                ));
            }
        }
        let text = expand_source_revs(component, lock, &text)
            .map_err(|e| Error::at(&component.file, format!("{table}.settings.env"), e))?;
        lines.push_str(&text);
        if !lines.is_empty() && !lines.ends_with('\n') {
            lines.push('\n');
        }
    }
    for (name, value) in build_variables(component, build, lock, table)? {
        if value.contains('\n') {
            return Err(Error::at(
                &component.file,
                format!("{table}.env.{name}"),
                "a Rust build's variable is one line",
            ));
        }
        lines.push_str(&format!("{name}={value}\n"));
    }
    Ok(lines)
}

/// A node that gives a git source's commit with everything reachable from
/// it, as a bare repository: `sources.<name>` with `objects = true`.
fn objects_node(
    g: &mut Graph<'_>,
    component: &Component,
    name: &str,
    source: &Source,
    lock: &Lock,
) -> Result<u32, Error> {
    let file = &component.file;
    let key = format!("sources.{name}");
    let lock_name = format!("{}.{name}", component.name);
    let Source::Git { url: described, .. } = source else {
        return Err(Error::at(file, key, "only a git source has objects"));
    };
    let Some(Entry::Git { url, commit, .. }) = lock.get(&lock_name) else {
        return Err(Error::at(
            file,
            key,
            format!("{lock_name} is not in the lock as a git source; lock it first"),
        ));
    };
    let node = g.add(
        "gaia.source.git-objects",
        format!("{lock_name}.objects"),
        file,
        &key,
    )?;
    let s = |v: &str| Lit::Str(v.to_string());
    // Fetched from where the checkout is: see `source_node`.
    if gaia_describe::local_git(described).is_some() {
        g.set(node, "url", s(described));
    } else {
        g.set(node, "url", s(url));
        if let Some(local) = g.git_local.get(url).filter(|l| !l.is_empty()) {
            let local: Vec<String> = local.iter().map(|p| p.display().to_string()).collect();
            g.set(node, "local", s(&local.join("\n")));
        }
    }
    g.set(node, "commit", s(commit));
    Ok(node)
}

/// A node that gives one source, written in `file` under `sources.<name>`,
/// pinned by the lock under `lock_name`, and labelled by it.
fn source_node(
    g: &mut Graph<'_>,
    file: &Path,
    name: &str,
    lock_name: &str,
    source: &Source,
    lock: &Lock,
    board: &gaia_describe::Board,
) -> Result<u32, Error> {
    let key = format!("sources.{name}");
    let lock_name = lock_name.to_string();
    let label = lock_name.clone();
    let pinned = || {
        lock.get(&lock_name).ok_or_else(|| {
            Error::at(
                file,
                key.clone(),
                format!("{lock_name} is not in the lock; lock it first"),
            )
        })
    };
    let s = |v: &str| Lit::Str(v.to_string());
    let node = match source {
        Source::Git {
            subdir,
            url: described,
            ..
        } => {
            let Entry::Git { url, commit, .. } = pinned()? else {
                return Err(Error::at(
                    file,
                    key,
                    format!("the lock has {lock_name} as another kind"),
                ));
            };
            let node = g.add("gaia.source.git", label, file, &key)?;
            // A repository on this machine is fetched from where the
            // description names it (the lock records its place relative
            // to the lock); a remote from its URL, after any local clones
            // this machine names for it.
            if gaia_describe::local_git(described).is_some() {
                g.set(node, "url", s(described));
            } else {
                g.set(node, "url", s(url));
                if let Some(local) = g.git_local.get(url).filter(|l| !l.is_empty()) {
                    let local: Vec<String> =
                        local.iter().map(|p| p.display().to_string()).collect();
                    g.set(node, "local", s(&local.join("\n")));
                }
            }
            g.set(node, "commit", s(commit));
            if let Some(subdir) = subdir {
                g.set(node, "subdir", s(subdir.as_str()));
            }
            node
        }
        Source::Download { .. } => {
            let Entry::Download { url, digest } = pinned()? else {
                return Err(Error::at(
                    file,
                    key,
                    format!("the lock has {lock_name} as another kind"),
                ));
            };
            let node = g.add("gaia.source.download", label, file, &key)?;
            g.set(node, "url", s(url));
            g.set(node, "digest", s(digest));
            g.set(node, "kind", s("archive"));
            node
        }
        Source::Image { platform, .. } => {
            let Entry::Image { reference, digest } = pinned()? else {
                return Err(Error::at(
                    file,
                    key,
                    format!("the lock has {lock_name} as another kind"),
                ));
            };
            // The lock's reference may carry the digest the description
            // wrote (`repo:tag@sha256:...`); the node takes the reference
            // and the digest apart.
            let (bare, named) = match reference.split_once('@') {
                Some((bare, named)) => (bare, Some(named)),
                None => (reference.as_str(), None),
            };
            if named.is_some_and(|named| named != digest) {
                return Err(Error::at(
                    file,
                    key,
                    format!(
                        "{lock_name}: the lock's digest {digest} is not the one {reference} names"
                    ),
                ));
            }
            let node = g.add("gaia.source.oci", label, file, &key)?;
            let arch = match platform {
                ImagePlatform::Target => board.target.arch.as_str(),
                ImagePlatform::Host => std::env::consts::ARCH,
            };
            let arch = match arch {
                "aarch64" => "arm64",
                "x86_64" => "amd64",
                "riscv64" => "riscv64",
                other => other,
            };
            g.set(node, "reference", s(bare));
            g.set(node, "digest", s(digest));
            g.set(node, "platform", s(&format!("linux/{arch}")));
            g.set(node, "credentials", s(""));
            node
        }
        Source::Dockerfile {
            dockerfile,
            context,
            args,
            digest,
        } => {
            let Entry::Dockerfile { digest: locked, .. } = pinned()? else {
                return Err(Error::at(
                    file,
                    key,
                    format!("the lock has {lock_name} as another kind"),
                ));
            };
            // The description's inputs are hashed as it is read; the lock
            // must be for those inputs, not ones since changed.
            if locked != digest {
                return Err(Error::at(
                    file,
                    format!("{key}.image"),
                    format!(
                        "{lock_name}: the lock records build inputs {locked}, and they are now {digest}; run `gaia lock`"
                    ),
                ));
            }
            let node = g.add("gaia.source.dockerfile", label, file, &key)?;
            g.set(
                node,
                "dockerfile",
                s(&dockerfile.path().display().to_string()),
            );
            g.set(node, "context", s(&context.path().display().to_string()));
            g.set(
                node,
                "args",
                s(&serde_json::to_string(args).unwrap_or_default()),
            );
            g.set(node, "digest", s(digest));
            node
        }
        Source::Path { path } => {
            let node = g.add("gaia.source.path", label, file, &key)?;
            g.set(node, "path", s(&path.path().display().to_string()));
            node
        }
        Source::Rust { .. } => {
            return Err(Error::at(
                file,
                key,
                "a rust source is a Rust build's toolchain, named `toolchain`; nothing else takes one",
            ));
        }
    };
    Ok(node)
}

type ImageOutputs = BTreeMap<String, (u32, String)>;
type PriorImage = (String, ImageOutputs);

/// One image and what its recipe's inputs come from.
struct ImageIn<'a> {
    index: usize,
    image: &'a ImageSpec,
    /// Its built components and their build nodes.
    builds: &'a [(String, u32)],
    /// Its built data components and their build nodes.
    data: &'a [(String, u32)],
    /// Every component it names.
    members: &'a [&'a Component],
    loaded: &'a Loaded,
    lock: &'a Lock,
    board: &'a gaia_describe::Board,
    product_file: &'a Path,
    product_name: &'a str,
    /// Outputs emitted by prior images in declaration order.
    prior_images: &'a [PriorImage],
    /// Its OS's steps and its merged root filesystem, when it has an OS.
    os: Option<OsNodes>,
}

/// Where a `file` parameter's file is: a source's tree and the path in it,
/// or a file beside the product.
enum FileFrom<'a> {
    Source {
        file: &'a Path,
        spec: &'a Source,
        own: String,
        lock_name: String,
        path: String,
    },
    Beside {
        full: PathBuf,
        base: String,
    },
}

/// The file a `file` parameter of `image` names. A source is a component's
/// of the image (`<component>.<source>`), else one of the product's; a
/// directory on this machine, and a file beside the product, are read now,
/// so a file they do not have is refused before anything is built. The
/// error is at a key under the setting (`.source`, `.path`, `.file`).
fn resolve_file<'a>(
    loaded: &'a Loaded,
    image: &ImageSpec,
    value: gaia_recipe::FileValue,
) -> Result<FileFrom<'a>, (&'static str, String)> {
    let product_file = &loaded.product.file;
    match value {
        gaia_recipe::FileValue::InSource { source, path } => {
            let members = || {
                image
                    .components
                    .iter()
                    .chain(&image.data)
                    .filter_map(|name| loaded.components.get(name))
            };
            let component = source.split_once('.').and_then(|(component, own)| {
                members().find(|c| c.name == component).map(|c| (c, own))
            });
            let (file, spec, own, lock_name) = match component {
                Some((c, own)) => {
                    let Some(spec) = c.sources.get(own) else {
                        let known: Vec<&str> = c.sources.keys().map(String::as_str).collect();
                        return Err((
                            ".source",
                            format!(
                                "{} has no source `{own}`; its sources are {}",
                                c.name,
                                known.join(", ")
                            ),
                        ));
                    };
                    (c.file.as_path(), spec, own.to_string(), source.clone())
                }
                None => {
                    let Some(spec) = loaded.product.sources.get(&source) else {
                        let mut known: Vec<String> =
                            loaded.product.sources.keys().cloned().collect();
                        for c in members() {
                            known.extend(c.sources.keys().map(|s| format!("{}.{s}", c.name)));
                        }
                        return Err((
                            ".source",
                            format!(
                                "no source `{source}`: name one of the product's, or `<component>.<source>` of a component of the image {}; they are {}",
                                image.name,
                                known.join(", ")
                            ),
                        ));
                    };
                    (
                        product_file.as_path(),
                        spec,
                        source.clone(),
                        format!("{}.{source}", loaded.product.name),
                    )
                }
            };
            if let Source::Path { path: dir, .. } = spec
                && !dir.path().join(&path).is_file()
            {
                return Err((
                    ".path",
                    format!(
                        "the source {source} ({}) has no file {path}",
                        dir.path().display()
                    ),
                ));
            }
            Ok(FileFrom::Source {
                file,
                spec,
                own,
                lock_name,
                path,
            })
        }
        gaia_recipe::FileValue::Beside { file } => {
            let full = product_file.parent().unwrap_or(Path::new(".")).join(&file);
            if !full.is_file() {
                return Err((".file", format!("no file {}", full.display())));
            }
            let base = file.rsplit('/').next().unwrap_or(&file).to_string();
            Ok(FileFrom::Beside { full, base })
        }
    }
}

/// `gaia validate`'s check of every `file` setting of the product's images:
/// the source it names is there, and a file it can read now is.
pub(crate) fn check_files(loaded: &Loaded, recipes: &Recipes) -> Result<(), Error> {
    let product_file = &loaded.product.file;
    for (i, image) in loaded.product.images.iter().enumerate() {
        let Ok(recipe) = recipes.get(&image.recipe, product_file) else {
            continue;
        };
        for (name, parameter) in &recipe.parameters {
            if parameter.kind != gaia_recipe::ParamType::File {
                continue;
            }
            let Some(value) = image.settings.get(name) else {
                continue;
            };
            let key = format!("images[{i}].settings.{name}");
            let value =
                gaia_recipe::file_value(value).map_err(|e| Error::at(product_file, &key, e))?;
            resolve_file(loaded, image, value)
                .map_err(|(sub, e)| Error::at(product_file, format!("{key}{sub}"), e))?;
        }
    }
    Ok(())
}

/// The recipe's `file` parameters: each file the image names, from a source
/// or beside the product, taken alone and fed as an artifact to the ports
/// it sets (keyed on its content). One the image leaves unset leaves its
/// ports unconnected, which they must allow.
fn image_files(
    g: &mut Graph<'_>,
    at: &ImageIn<'_>,
    recipe: &gaia_recipe::Recipe,
    stages: &BTreeMap<String, u32>,
) -> Result<(), Error> {
    let (i, image, product_file) = (at.index, at.image, at.product_file);
    for (name, parameter) in &recipe.parameters {
        if parameter.kind != gaia_recipe::ParamType::File {
            continue;
        }
        let key = format!("images[{i}].settings.{name}");
        let ports: Vec<(u32, &str, &str)> = parameter
            .sets
            .iter()
            .filter_map(|target| target.split_once('.'))
            .filter_map(|(stage, port)| stages.get(stage).map(|&node| (node, stage, port)))
            .collect();
        let Some(value) = image.settings.get(name) else {
            for (node, stage, port) in ports {
                let optional = g
                    .inputs(node)
                    .iter()
                    .any(|decl| decl.name == port && decl.optional);
                if !optional {
                    return Err(Error::at(
                        product_file,
                        &key,
                        format!(
                            "recipe {}'s `{stage}.{port}` needs a file: set {name} = {{ source = ..., path = ... }}",
                            recipe.name
                        ),
                    ));
                }
            }
            continue;
        };
        let file_value =
            gaia_recipe::file_value(value).map_err(|e| Error::at(product_file, &key, e))?;
        let found = resolve_file(at.loaded, image, file_value)
            .map_err(|(sub, e)| Error::at(product_file, format!("{key}{sub}"), e))?;
        let (from, path) = match found {
            FileFrom::Source {
                file,
                spec,
                own,
                lock_name,
                path,
            } => (
                source_node(g, file, &own, &lock_name, spec, at.lock, at.board)?,
                path,
            ),
            FileFrom::Beside { full, base } => {
                let node = g.add(
                    "gaia.source.input",
                    format!("{}::{name}.input", image.name),
                    product_file,
                    &key,
                )?;
                g.set(node, "path", Lit::Str(full.display().to_string()));
                g.set(node, "name", Lit::Str(base.clone()));
                (node, base)
            }
        };
        let take = g.add(
            "gaia.tree.pick-file",
            format!("{}::{name}", image.name),
            product_file,
            &key,
        )?;
        g.set(take, "path", Lit::Str(path));
        let out = g.first_output(from).unwrap_or("tree");
        g.edge((from, out), (take, "tree"));
        for (node, _, port) in ports {
            g.edge((take, "artifact"), (node, port));
        }
    }
    Ok(())
}

/// The image's recipe, inline, its outputs to the host.
fn image_recipe(
    g: &mut Graph<'_>,
    at: &ImageIn<'_>,
    recipes: &Recipes,
    setup: &Setup,
    host_ports: &mut BTreeMap<String, String>,
    inputs: &mut BTreeMap<String, HostInput>,
) -> Result<ImageOutputs, Error> {
    let (i, image, builds, product_file) = (at.index, at.image, at.builds, at.product_file);
    let recipe = recipes
        .get(&image.recipe, product_file)
        .map_err(|e| Error::at(product_file, format!("images[{i}].recipe"), e.message))?;
    let group = recipe.group(&image.settings, product_file).map_err(|e| {
        Error::at(
            &e.file,
            e.key.clone(),
            format!("recipe {}: {}", recipe.name, e.message),
        )
    })?;
    let mut stages = BTreeMap::new();
    for (stage, id) in &group.stages {
        let node = g.add(
            id,
            format!("{}::{stage}", image.name),
            &recipe.file,
            &format!("stages.{stage}"),
        )?;
        stages.insert(stage.clone(), node);
    }
    image_files(g, at, recipe, &stages)?;
    // The runtime libraries are removed from an OS's root; with no OS there
    // is no such root, and a list would name nothing.
    if at.os.is_none() {
        for (list, named) in [
            ("keep_runtime_libs", &image.keep_runtime_libs),
            ("prune_libs", &image.prune_libs),
        ] {
            if !named.is_empty() {
                return Err(Error::at(
                    product_file,
                    format!("images[{i}].{list}"),
                    format!(
                        "this image has no `os`, so it has no root a toolchain's libraries are removed from: remove {list}"
                    ),
                ));
            }
        }
        if image.base_libs.is_some() {
            return Err(Error::at(
                product_file,
                format!("images[{i}].base_libs"),
                "this image has no `os`, so it has no root to promise libraries from: remove base_libs",
            ));
        }
    }
    // The paths that keep their setuid and setgid bits, to every EROFS the
    // recipe makes; listed for a recipe with none, they would keep nothing.
    if !image.keep_setid.is_empty() {
        let erofs: Vec<&String> = group
            .stages
            .iter()
            .filter(|(_, id)| id.as_str() == "gaia.fs.erofs")
            .map(|(stage, _)| stage)
            .collect();
        if erofs.is_empty() {
            return Err(Error::at(
                product_file,
                format!("images[{i}].keep_setid"),
                format!(
                    "recipe {} makes no EROFS root, so no setuid or setgid bit is cleared and none needs keeping: remove keep_setid",
                    recipe.name
                ),
            ));
        }
        for stage in erofs {
            g.set(
                stages[stage],
                "keep_setid",
                Lit::Str(image.keep_setid.join(" ")),
            );
        }
    }
    if !image.extra_boot_files.is_empty() && !group.inputs.contains_key("extra-boot-files") {
        return Err(Error::at(
            product_file,
            format!("images[{i}].extra_boot_files"),
            format!(
                "recipe {} has no `extra-boot-files` input to place extra boot files into",
                recipe.name
            ),
        ));
    }
    for c in &group.consts {
        let node = stages[&c.at.stage];
        g.check(node, &c.at.port, &c.value)
            .map_err(|e| Error::at(&recipe.file, format!("{}.{}", c.at.stage, c.at.port), e))?;
        g.set(node, &c.at.port, c.value.clone());
    }
    for (from, to) in &group.connects {
        g.edge(
            (stages[&from.stage], &from.port),
            (stages[&to.stage], &to.port),
        );
    }
    let optional_fleet_inputs: BTreeSet<&str> = group
        .inputs
        .iter()
        .filter_map(|(k, ports)| {
            let name = k.strip_prefix("fleet.")?;
            let all_opt = !ports.is_empty()
                && ports.iter().all(|p| {
                    g.inputs(stages[&p.stage])
                        .iter()
                        .any(|decl| decl.name == p.port && decl.optional)
                });
            all_opt.then_some(name)
        })
        .collect();
    let fleet_ports: Vec<&str> = group
        .inputs
        .keys()
        .filter_map(|k| {
            k.strip_prefix("fleet.")
                .filter(|name| !optional_fleet_inputs.contains(name))
        })
        .collect();
    let fleet_matched: Vec<&PriorImage> = if !fleet_ports.is_empty()
        || group.inputs.contains_key("fleet-names")
    {
        let matched: Vec<_> = at
            .prior_images
            .iter()
            .filter(|(_, outs)| fleet_ports.iter().all(|p| outs.contains_key(*p)))
            .collect();
        if matched.is_empty() {
            return Err(Error::at(
                product_file,
                format!("images[{i}]"),
                format!(
                    "recipe {} aggregates outputs ({}) from prior images in the product, and none of the {} prior image(s) emit all of them",
                    recipe.name,
                    fleet_ports.join(", "),
                    at.prior_images.len()
                ),
            ));
        }
        matched
    } else {
        Vec::new()
    };
    for (input, ports) in &group.inputs {
        if let Some(output_name) = input.strip_prefix("fleet.") {
            if optional_fleet_inputs.contains(output_name) {
                let providers: Vec<_> = at
                    .prior_images
                    .iter()
                    .filter_map(|(name, outs)| {
                        outs.get(output_name).map(|edge| (name.as_str(), edge))
                    })
                    .collect();
                match providers.as_slice() {
                    [] => {}
                    [(_, (producer, producer_port))] => {
                        for p in ports {
                            g.edge((*producer, producer_port), (stages[&p.stage], &p.port));
                        }
                    }
                    many => {
                        let names: Vec<&str> = many.iter().map(|(n, _)| *n).collect();
                        return Err(Error::at(
                            product_file,
                            format!("images[{i}]"),
                            format!(
                                "recipe {} takes one optional `{output_name}` from a prior image, and {} prior images emit it ({})",
                                recipe.name,
                                many.len(),
                                names.join(", ")
                            ),
                        ));
                    }
                }
            } else {
                for p in ports {
                    for (n, (_, outs)) in fleet_matched.iter().enumerate() {
                        let (producer, producer_port) = &outs[output_name];
                        g.edge(
                            (*producer, producer_port),
                            (stages[&p.stage], &format!("{}{n}", p.port)),
                        );
                    }
                }
            }
        } else if input == "fleet-names" {
            let names: Vec<&str> = fleet_matched.iter().map(|(n, _)| n.as_str()).collect();
            stated(g, &stages, ports, &recipe.file, input, &names.join(","))?;
        } else if input == "fleet-product" {
            stated(g, &stages, ports, &recipe.file, input, at.product_name)?;
        } else if input == "build"
            && let Some(os) = at.os
        {
            for p in ports {
                g.edge((os.merged, "tree"), (stages[&p.stage], &p.port));
            }
        } else if input == "system"
            && let Some(os) = at.os
        {
            for p in ports {
                g.edge((os.system, "tree"), (stages[&p.stage], &p.port));
            }
        } else if matches!(input.as_str(), "kernel-build" | "bootloader")
            && at.os.is_none()
            && ports.iter().all(|p| {
                g.inputs(stages[&p.stage])
                    .iter()
                    .any(|decl| decl.name == p.port && decl.optional)
            })
        {
            // No OS, so no kernel to hold what the recipe makes to, nor a
            // bootloader to check the disk against; and every port that
            // would take them is optional.
        } else if matches!(
            input.as_str(),
            "kernel" | "device-trees" | "bootloader" | "os" | "kernel-build"
        ) {
            let Some((os, port)) = at.os.and_then(|os| os.output(input)) else {
                return Err(Error::at(
                    product_file,
                    format!("images[{i}]"),
                    format!(
                        "recipe {} takes the OS's boot files as `{input}`; this image has no `os`",
                        recipe.name
                    ),
                ));
            };
            for p in ports {
                g.edge((os, port), (stages[&p.stage], &p.port));
            }
        } else if input == "build" || input == "system" {
            // With no OS there is nothing under /boot to leave out: the same tree.
            let [(_, node)] = builds else {
                return Err(Error::at(
                    product_file,
                    format!("images[{i}].components"),
                    format!(
                        "recipe {} takes one built component as `build`; this image has {}",
                        recipe.name,
                        builds.len()
                    ),
                ));
            };
            let out = g.first_output(*node).unwrap_or("tree");
            for p in ports {
                g.edge((*node, out), (stages[&p.stage], &p.port));
            }
        } else if input == "generated"
            || input == "generator-source"
            || input == "generator-image"
            || input == "generator-bundle"
            || input == "generator-data"
            || input.starts_with("provides.")
        {
            let made = g.generators.get(&image.name).cloned().unwrap_or_default();
            let [generator] = made.as_slice() else {
                return Err(Error::at(
                    product_file,
                    format!("images[{i}].components"),
                    format!(
                        "recipe {} takes `{input}` from the image's one component with a [generate]; this image has {}",
                        recipe.name,
                        made.len()
                    ),
                ));
            };
            if input == "generator-image"
                || input == "generator-bundle"
                || input == "generator-data"
            {
                // A stage that runs the generator's tool again, on what the
                // recipe gives it: everything of the tool but the payload,
                // the slot and the rest, which are the recipe's.
                let (table, what, stated) = match input.as_str() {
                    "generator-image" => ("generate.image", "an image", &generator.image_runs),
                    "generator-bundle" => ("generate.bundle", "a bundle", &generator.bundle_runs),
                    _ => (
                        "generate.data",
                        "a data partition's contents",
                        &generator.data_runs,
                    ),
                };
                let Some(runs) = stated else {
                    return Err(Error::at(
                        &generator.file,
                        table,
                        format!(
                            "recipe {} has {}'s tool write {what}; the component states no [{table}]",
                            recipe.name, generator.component
                        ),
                    ));
                };
                let medium = board_medium(at.board);
                if medium.is_empty() && runs.contains(gaia_types::MEDIUM_NAME) {
                    return Err(Error::at(
                        &generator.file,
                        table,
                        format!(
                            "a run names {}, and the board {} states no `[flash] medium`",
                            gaia_types::MEDIUM_NAME,
                            at.board.name
                        ),
                    ));
                }
                for p in ports {
                    let stage = stages[&p.stage];
                    for (port, from) in [
                        ("tool", generator.tool),
                        ("root", generator.root),
                        ("source", generator.source),
                        ("description", generator.description),
                    ] {
                        g.edge(from, (stage, port));
                    }
                    for (port, text) in [
                        ("program", &generator.program),
                        ("description_name", &generator.description_name),
                        ("runs", runs),
                    ] {
                        let value = Lit::Str(text.clone());
                        g.check(stage, port, &value)
                            .map_err(|e| Error::at(&recipe.file, format!("inputs.{input}"), e))?;
                        g.set(stage, port, value);
                    }
                    if let Some(from) = generator.keys.get(table) {
                        g.edge(*from, (stage, "keys"));
                    }
                    if !medium.is_empty() {
                        g.set(stage, "medium", Lit::Str(medium.to_string()));
                    }
                    if let Some(tools) = generator.tools.get(table) {
                        let names: Vec<&str> = tools.iter().map(|(n, _)| n.as_str()).collect();
                        g.set(stage, "tool_names", Lit::Str(names.join(" ")));
                        for (n, (_, from)) in tools.iter().enumerate() {
                            g.edge(*from, (stage, &format!("tools{n}")));
                        }
                    }
                    if table == "generate.data" {
                        let names_size = runs.contains("@data-size@");
                        data_size(
                            g,
                            at,
                            recipe,
                            &group,
                            &stages,
                            (&p.stage, names_size),
                            &generator.file,
                        )?;
                    }
                }
            } else if let Some(role) = input.strip_prefix("provides.") {
                let Some(path) = generator.provides.get(role) else {
                    let known: Vec<&str> = generator.provides.keys().map(String::as_str).collect();
                    return Err(Error::at(
                        &generator.file,
                        "generate.provides",
                        format!(
                            "recipe {} takes the generated file of the role `{role}`; {} provides {}",
                            recipe.name,
                            generator.component,
                            if known.is_empty() {
                                "none".to_string()
                            } else {
                                known.join(", ")
                            }
                        ),
                    ));
                };
                stated(g, &stages, ports, &recipe.file, input, path)?;
            } else {
                let (node, port) = if input == "generated" {
                    (generator.node, "tree")
                } else {
                    generator.source
                };
                for p in ports {
                    g.edge((node, port), (stages[&p.stage], &p.port));
                }
            }
        } else if input == "initramfs" {
            let Some(tree) = at.os.and_then(|os| os.initramfs) else {
                return Err(Error::at(
                    product_file,
                    format!("images[{i}].initramfs"),
                    format!(
                        "recipe {} takes the image's initramfs tree; this image names no components under `initramfs`{}",
                        recipe.name,
                        if at.os.is_none() {
                            " and has no `os`"
                        } else {
                            ""
                        }
                    ),
                ));
            };
            for p in ports {
                g.edge((tree, "tree"), (stages[&p.stage], &p.port));
            }
        } else if input == "host-tools"
            && at.os.is_none()
            && ports.iter().all(|p| {
                g.inputs(stages[&p.stage])
                    .iter()
                    .any(|decl| decl.name == p.port && decl.optional)
            })
        {
            // No OS build, so no host tools; every port that would take
            // them is optional, and its step then needs its tool given.
        } else if input == "host-tools" {
            let Some(tools) = g.host_tools.get(&image.name).copied() else {
                return Err(Error::at(
                    product_file,
                    format!("images[{i}]"),
                    format!(
                        "recipe {} takes the OS build's host tools; this image has no `os`",
                        recipe.name
                    ),
                ));
            };
            for p in ports {
                g.edge((tools, "seed"), (stages[&p.stage], &p.port));
            }
        } else if input == "cmdline-base" {
            let words = at
                .board
                .kernel
                .as_ref()
                .and_then(|kernel| kernel.cmdline.clone())
                .unwrap_or_default();
            stated(g, &stages, ports, &recipe.file, input, &words)?;
        } else if input == "device-tree-name" {
            let Some(tree) = at
                .board
                .kernel
                .as_ref()
                .and_then(|kernel| kernel.device_tree.as_deref())
            else {
                return Err(Error::at(
                    &at.board.file,
                    "kernel.device_tree",
                    format!(
                        "recipe {} takes the name of the board's device tree; the board {} states none",
                        recipe.name, at.board.name
                    ),
                ));
            };
            let name = format!("{}.dtb", tree.rsplit('/').next().unwrap_or(tree));
            stated(g, &stages, ports, &recipe.file, input, &name)?;
        } else if input == "blobs" {
            let list = image_blobs(g, at, &recipe.name)?;
            for p in ports {
                g.edge((list, "list"), (stages[&p.stage], &p.port));
            }
        } else if input == "extra-boot-files" {
            if let Some(tree) = extra_boot_files_tree(g, at, host_ports, inputs)? {
                for p in ports {
                    g.edge((tree, "tree"), (stages[&p.stage], &p.port));
                }
            } else if !ports.iter().all(|p| {
                g.inputs(stages[&p.stage])
                    .iter()
                    .any(|decl| decl.name == p.port && decl.optional)
            }) {
                return Err(Error::at(
                    product_file,
                    format!("images[{i}].extra_boot_files"),
                    format!(
                        "recipe {} requires `extra-boot-files`, and neither the board nor the image states any",
                        recipe.name
                    ),
                ));
            }
        } else if input == "data"
            && at.data.is_empty()
            && ports.iter().all(|p| {
                g.inputs(stages[&p.stage])
                    .iter()
                    .any(|decl| decl.name == p.port && decl.optional)
            })
        {
            // No data component, and every port that takes it is optional.
        } else if input == "data" {
            let [(_, node)] = at.data else {
                return Err(Error::at(
                    product_file,
                    format!("images[{i}].data"),
                    format!(
                        "recipe {} takes one built component as `data`; this image has {}",
                        recipe.name,
                        at.data.len()
                    ),
                ));
            };
            let out = g.first_output(*node).unwrap_or("tree");
            for p in ports {
                g.edge((*node, out), (stages[&p.stage], &p.port));
            }
        } else if input == "installed" {
            let merge = installed_tree(g, at, &recipe.name, setup, host_ports, inputs)?;
            for p in ports {
                g.edge((merge, "tree"), (stages[&p.stage], &p.port));
            }
        } else if input == "source" {
            let from = image_source(g, at, &recipe.name)?;
            let out = g.first_output(from).unwrap_or("tree");
            for p in ports {
                g.edge((from, out), (stages[&p.stage], &p.port));
            }
        } else if input == "disk" {
            let layout = image_disk(at, &recipe.name)?;
            let port = format!("{}.disk-layout", image.name);
            let value = HostInput::Disk(layout);
            host_ports.insert(port.clone(), value.type_key().to_string());
            inputs.insert(port.clone(), value);
            for p in ports {
                g.edge((0, &port), (stages[&p.stage], &p.port));
            }
        } else if input == "control" {
            let control = image_control(at, &recipe.name, recipes)?;
            let port = format!("{}.control", image.name);
            let value = HostInput::Control(control);
            host_ports.insert(port.clone(), value.type_key().to_string());
            inputs.insert(port.clone(), value);
            for p in ports {
                g.edge((0, &port), (stages[&p.stage], &p.port));
            }
        }
        // Any other input is filled like a stage's own: store or a tool.
    }
    erofs_tools(g, at, setup, &group, &stages, inputs)?;
    // What an image names for its recipe to take, and the recipe inputs that
    // take it. A key the recipe takes none of would be accepted and in no
    // output: refused, by name.
    let os_named: Vec<String> = image.os.iter().map(|os| os.source.clone()).collect();
    let named: [(&str, &[String], &[&str]); 4] = [
        (
            "components",
            &image.components,
            &["build", "system", "source", "installed"],
        ),
        ("data", &image.data, &["data"]),
        ("initramfs", &image.initramfs, &["initramfs"]),
        (
            "os",
            &os_named,
            &[
                "build",
                "system",
                "kernel",
                "device-trees",
                "bootloader",
                "os",
                "host-tools",
                "kernel-build",
            ],
        ),
    ];
    for (key, names, taken_by) in named {
        if !names.is_empty()
            && !taken_by
                .iter()
                .any(|input| group.inputs.contains_key(*input))
        {
            return Err(Error::at(
                product_file,
                format!("images[{i}].{key}"),
                format!(
                    "the image {} names `{key}` ({}), and its recipe {} takes none of it (a recipe takes it as its input {}): it would be in no output",
                    image.name,
                    names.join(", "),
                    recipe.name,
                    taken_by.join(", ")
                ),
            ));
        }
    }
    let mut emitted = BTreeMap::new();
    let budget = image_budget(g, at, recipe, &group, &stages)?;
    for (output, at) in &group.outputs {
        let mut node = stages[&at.stage];
        let mut port_from = at.port.as_str();
        let id = g.nodes[node as usize].id.clone();
        let decl = g.registry.entry(&id).and_then(|e| {
            e.decl
                .outputs
                .iter()
                .find(|p| p.name == at.port)
                .map(|p| e.port_type(p))
        });
        let ty = match decl {
            Some(TypeRef::Key(key)) => key.as_str().to_string(),
            _ => {
                return Err(Error::at(
                    &recipe.file,
                    format!("outputs.{output}"),
                    format!("{id} has no output `{}` with a named type", at.port),
                ));
            }
        };
        let port = format!("{}.{output}", image.name);
        if host_ports.contains_key(&port) {
            return Err(Error::at(
                &recipe.file,
                format!("outputs.{output}"),
                format!("the host port {port} is taken by another input or output"),
            ));
        }
        if let Some((name, check)) = &budget
            && name == output
        {
            g.edge((node, port_from), (*check, "image"));
            (node, port_from) = (*check, "image");
        }
        host_ports.insert(port.clone(), ty);
        g.edge((node, port_from), (0, &port));
        emitted.insert(output.clone(), (node, port_from.to_string()));
    }
    Ok(emitted)
}

/// The step that holds the image to its `budget`, and the recipe output it
/// checks: the recipe's one output of type `gaia:image`, or, of several, the
/// one no stage takes (an SD image's disk, not the slot inside it). The
/// step gives the image on unchanged, so the output is the same file; over
/// budget, it fails, naming the image's size, the budget and the largest
/// contributors (its partitions, and the components by the files they own
/// in the root).
fn image_budget(
    g: &mut Graph<'_>,
    at: &ImageIn<'_>,
    recipe: &gaia_recipe::Recipe,
    group: &daedalus::layers::graph::GroupDoc,
    stages: &BTreeMap<String, u32>,
) -> Result<Option<(String, u32)>, Error> {
    let (i, image, product_file) = (at.index, at.image, at.product_file);
    let Some(budget) = &image.budget else {
        return Ok(None);
    };
    let key = format!("images[{i}].budget");
    let Some(os) = at.os else {
        return Err(Error::at(
            product_file,
            key,
            format!(
                "the image {} has no `os`: a budget is checked with the root's files by owner, and this image has no root",
                image.name
            ),
        ));
    };
    let taken: Vec<(&str, &str)> = group
        .connects
        .iter()
        .map(|(from, _)| (from.stage.as_str(), from.port.as_str()))
        .collect();
    let images: Vec<(&String, bool)> = group
        .outputs
        .iter()
        .filter(|(_, out)| {
            let id = &g.nodes[stages[&out.stage] as usize].id;
            g.registry.entry(id).is_some_and(|e| {
                e.decl.outputs.iter().any(|p| {
                    p.name == out.port
                        && matches!(e.port_type(p), TypeRef::Key(k) if k.as_str() == "gaia:image")
                })
            })
        })
        .map(|(name, out)| {
            let free = !taken.contains(&(out.stage.as_str(), out.port.as_str()));
            (name, free)
        })
        .collect();
    // One image: that one, even when a stage also takes it (a boot image
    // served in a tree). Several: the one no stage takes, the last made.
    let last: Vec<&String> = match images.as_slice() {
        [(name, _)] => vec![*name],
        _ => images
            .iter()
            .filter(|(_, free)| *free)
            .map(|(name, _)| *name)
            .collect(),
    };
    let [output] = last.as_slice() else {
        let gives = if images.is_empty() {
            "no image (an output of type `gaia:image`)".to_string()
        } else if last.is_empty() {
            format!(
                "{} images, each taken by another of its stages, so none is the image's last",
                images.len()
            )
        } else {
            format!(
                "{} images taken by no stage ({}), and a budget checks one",
                last.len(),
                last.iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        return Err(Error::at(
            product_file,
            key,
            format!(
                "recipe {} gives {gives}: the image {} cannot be held to its budget",
                recipe.name, image.name
            ),
        ));
    };
    let node = g.add(
        "gaia.size.budget",
        format!("{}.budget", image.name),
        product_file,
        &key,
    )?;
    g.edge((os.owned, "tree"), (node, "tree"));
    g.edge((os.owned, "owners"), (node, "owners"));
    let mut payload = serde_json::Map::new();
    if let Some(total) = &budget.total {
        payload.insert("total".into(), serde_json::json!(total.0.0));
    }
    if !budget.partitions.is_empty() {
        let parts: serde_json::Map<String, serde_json::Value> = budget
            .partitions
            .iter()
            .map(|(name, limit)| (name.clone(), serde_json::json!(limit.0.0)))
            .collect();
        payload.insert("partitions".into(), serde_json::Value::Object(parts));
    }
    if !budget.components.is_empty() {
        let comps: serde_json::Map<String, serde_json::Value> = budget
            .components
            .iter()
            .map(|(name, limit)| {
                let owner = match at.loaded.components.get(name) {
                    Some(component) if name != "os" => component.name.clone(),
                    _ => name.clone(),
                };
                (owner, serde_json::json!(limit.0.0))
            })
            .collect();
        payload.insert("components".into(), serde_json::Value::Object(comps));
    }
    g.set(
        node,
        "budget",
        Lit::Str(serde_json::Value::Object(payload).to_string()),
    );
    Ok(Some(((*output).clone(), node)))
}

/// The tool that makes each EROFS stage of the image, and the plan's words
/// about it. The build machine's `mkfs.erofs` makes it when it meets the
/// floor for what the stage asks (see `gaia_fs_erofs::tool`). Otherwise, for
/// an image with an OS, Buildroot's host erofs-utils makes it: the stage gets
/// no machine tool, and the OS config gets the line that builds that tool
/// (`gaia.erofs-host`), so the host stage builds it and no other. An image
/// with no OS has no such tool to fall back to: the plan refuses it.
fn erofs_tools(
    g: &mut Graph<'_>,
    at: &ImageIn<'_>,
    setup: &Setup,
    group: &daedalus::layers::graph::GroupDoc,
    stages: &BTreeMap<String, u32>,
    inputs: &mut BTreeMap<String, HostInput>,
) -> Result<(), Error> {
    let (i, image, product_file) = (at.index, at.image, at.product_file);
    let forced = gaia_fs_erofs::tool::forced_by_setting(
        std::env::var(gaia_fs_erofs::tool::ENV).ok().as_deref(),
    )
    .map_err(|e| Error::at(product_file, "", e))?;
    for (stage, id) in &group.stages {
        if id != "gaia.fs.erofs" {
            continue;
        }
        let node = stages[stage];
        let compression = match g.nodes[node as usize].consts.get("compression") {
            Some(Lit::Str(text)) => text.clone(),
            _ => "none".to_string(),
        };
        let flag = |name: &str| {
            matches!(
                g.nodes[node as usize].consts.get(name),
                Some(Lit::Bool(true))
            )
        };
        let extended: Vec<&str> = [
            ("fragments", flag("fragments")),
            ("ztailpacking", flag("ztailpacking")),
            ("dedupe", flag("dedupe")),
        ]
        .into_iter()
        .filter(|(_, on)| *on)
        .map(|(name, _)| name)
        .collect();
        let asked = gaia_fs_erofs::tool::Asked {
            compression: &compression,
            extended: &extended,
        };
        let machine = setup.tools.get("mkfs_erofs").map(String::as_str);
        let label = format!("{}::{stage}", image.name);
        // An image with no OS has no tool to fall back to: its tool is the
        // machine's, and the step checks the floor when it makes the image
        // (the plan runs no tool).
        if at.os.is_none() {
            let program = machine.unwrap_or("none");
            g.notes.push(format!(
                "erofs   {label}: {program} makes the image, its floor checked when it is built (an image with no OS has no other tool)"
            ));
            continue;
        }
        match gaia_fs_erofs::tool::choose(machine, forced, &asked) {
            gaia_fs_erofs::tool::Choice::Machine(facts) => {
                g.set(node, "mkfs_erofs", Lit::Str(facts.program.clone()));
                g.notes.push(format!(
                    "erofs   {label}: {} makes the image ({}); no host erofs-utils in the OS config",
                    facts.program, facts.version
                ));
            }
            gaia_fs_erofs::tool::Choice::Buildroot(reason) => {
                if !gaia_fs_erofs::tool::BUILDROOT_COMPRESSIONS.contains(&compression.as_str()) {
                    return Err(Error::at(
                        product_file,
                        format!("images[{i}].settings.compression"),
                        format!(
                            "the image {} sets erofs compression `{compression}`, and its EROFS is made with Buildroot's host erofs-utils ({reason}), which writes {}",
                            image.name,
                            gaia_fs_erofs::tool::BUILDROOT_COMPRESSIONS[1..].join(", ")
                        ),
                    ));
                }
                // An empty program: the stage makes the image with the OS
                // build's own tool.
                g.set(node, "mkfs_erofs", Lit::Str(String::new()));
                let port = format!("{}.os", image.name);
                for (key, input) in inputs.iter_mut() {
                    if let HostInput::Os(config) = input
                        && key == &port
                        && !config
                            .fragments
                            .iter()
                            .any(|f| f.name == gaia_fs_erofs::tool::FRAGMENT)
                    {
                        config.fragments.push(gaia_types::ConfigFragment {
                            name: gaia_fs_erofs::tool::FRAGMENT.into(),
                            text: format!("{}\n", gaia_fs_erofs::tool::BUILDROOT_LINE),
                        });
                    }
                }
                g.notes.push(format!(
                    "erofs   {label}: Buildroot's host erofs-utils makes the image, fallback: {reason}"
                ));
            }
        }
    }
    Ok(())
}

/// Sets the text `value` of the recipe input `input` on each of `ports`.
fn stated(
    g: &mut Graph<'_>,
    stages: &BTreeMap<String, u32>,
    ports: &[daedalus::layers::graph::StagePortDoc],
    recipe_file: &Path,
    input: &str,
    value: &str,
) -> Result<(), Error> {
    for p in ports {
        let node = stages[&p.stage];
        let value = Lit::Str(value.to_string());
        g.check(node, &p.port, &value)
            .map_err(|e| Error::at(recipe_file, format!("inputs.{input}"), e))?;
        g.set(node, &p.port, value);
    }
    Ok(())
}

/// The one source of the image's one component, as a source node.
fn image_source(g: &mut Graph<'_>, at: &ImageIn<'_>, recipe: &str) -> Result<u32, Error> {
    let key = format!("images[{}].components", at.index);
    let [component] = at.members else {
        return Err(Error::at(
            at.product_file,
            key,
            format!(
                "recipe {recipe} takes one component's source as `source`; this image has {} components",
                at.members.len()
            ),
        ));
    };
    let mut sources = component.sources.iter();
    let (Some((name, source)), None) = (sources.next(), sources.next()) else {
        return Err(Error::at(
            &component.file,
            "sources",
            format!(
                "recipe {recipe} takes the component's one source as `source`; it has {}",
                component.sources.len()
            ),
        ));
    };
    component_source(g, component, name, source, at.lock, at.board)
}

/// The board's areas outside the partition table that name their content,
/// each a `gaia.disk.blob` picking that file from the OS's bootloader
/// output, collected by one `gaia.disk.blobs`. Gives the collector.
fn image_blobs(g: &mut Graph<'_>, at: &ImageIn<'_>, recipe: &str) -> Result<u32, Error> {
    let board = at.board;
    let name = &at.image.name;
    let list = g.add(
        "gaia.disk.blobs",
        format!("{name}.blobs"),
        &board.file,
        "partitions",
    )?;
    let mut k = 0;
    for (i, need) in board.partitions.iter().enumerate() {
        // An area written from a file beside the board (its environment, say): the
        // file as a one-file tree, not the bootloader's output.
        if let (false, Some(beside)) = (need.in_table, &need.file) {
            let file_name = beside
                .path()
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let offset = need.offset.ok_or_else(|| {
                Error::at(
                    &board.file,
                    format!("partitions[{i}].offset"),
                    "missing: an area outside the table is written at its offset",
                )
            })?;
            let input = g.add(
                "gaia.source.input",
                format!("{name}.file.{}", need.name),
                &board.file,
                &format!("partitions[{i}].file"),
            )?;
            g.set(input, "path", Lit::Str(beside.path().display().to_string()));
            g.set(input, "name", Lit::Str(file_name.clone()));
            // A disk blob takes an artifact: the file's one-file tree as one.
            let artifact = g.add(
                "gaia.tree.artifact",
                format!("{name}.file-artifact.{}", need.name),
                &board.file,
                &format!("partitions[{i}].file"),
            )?;
            g.set(artifact, "kind", Lit::Str("board-file".into()));
            g.edge((input, "tree"), (artifact, "tree"));
            let blob = g.add(
                "gaia.disk.blob",
                format!("{name}.blob.{}", need.name),
                &board.file,
                &format!("partitions[{i}]"),
            )?;
            g.set(blob, "path", Lit::Str(file_name));
            g.set(blob, "name", Lit::Str(need.name.clone()));
            g.set(blob, "offset", Lit::Int(offset.0.0 as i64));
            g.edge((artifact, "artifact"), (blob, "from"));
            g.edge((blob, "blob"), (list, &format!("blobs{k}")));
            k += 1;
            continue;
        }
        let (false, Some(content)) = (need.in_table, &need.content) else {
            continue;
        };
        let Some((os, _)) = at.os.and_then(|os| os.output("bootloader")) else {
            return Err(Error::at(
                at.product_file,
                format!("images[{}]", at.index),
                format!(
                    "recipe {recipe} writes the board's `{}` area from the OS's bootloader output; this image has no `os`",
                    need.name
                ),
            ));
        };
        let offset = need.offset.ok_or_else(|| {
            Error::at(
                &board.file,
                format!("partitions[{i}].offset"),
                "missing: an area outside the table is written at its offset",
            )
        })?;
        let blob = g.add(
            "gaia.disk.blob",
            format!("{name}.blob.{}", need.name),
            &board.file,
            &format!("partitions[{i}]"),
        )?;
        g.set(blob, "path", Lit::Str(content.clone()));
        g.set(blob, "name", Lit::Str(need.name.clone()));
        g.set(blob, "offset", Lit::Int(offset.0.0 as i64));
        match &need.wrap {
            // The file is made into the image the ROM, SPL or U-Boot reads, between
            // the bootloader output and the area's blob (the same file name).
            Some(kind) => {
                let wrap = g.add(
                    "gaia.firmware.k230",
                    format!("{name}.wrap.{}", need.name),
                    &board.file,
                    &format!("partitions[{i}].wrap"),
                )?;
                g.set(wrap, "path", Lit::Str(content.clone()));
                g.set(wrap, "kind", Lit::Str(kind.clone()));
                g.edge((os, "bootloader"), (wrap, "from"));
                g.edge((wrap, "wrapped"), (blob, "from"));
            }
            None => g.edge((os, "bootloader"), (blob, "from")),
        }
        g.edge((blob, "blob"), (list, &format!("blobs{k}")));
        k += 1;
    }
    Ok(list)
}

/// The control data from the `[package]` table of the image's one component
/// that has one.
fn image_control(
    at: &ImageIn<'_>,
    recipe: &str,
    recipes: &Recipes,
) -> Result<gaia_types::Control, Error> {
    let packaged: Vec<&&Component> = at.members.iter().filter(|c| c.package.is_some()).collect();
    let [component] = packaged.as_slice() else {
        return Err(Error::at(
            at.product_file,
            format!("images[{}].components", at.index),
            format!(
                "recipe {recipe} takes `control` from one component's [package]; this image has {} with one",
                packaged.len()
            ),
        ));
    };
    let package = component.package.as_ref().expect("filtered");
    let control = gaia_types::Control {
        package: package
            .name
            .clone()
            .unwrap_or_else(|| component.name.clone()),
        // A version may be a setting of the image that makes the package
        // (`@setting:version@`), so it moves with the build.
        version: expand_image_settings(&package.version, at.image, recipes, at.product_file)
            .map_err(|e| Error::at(&component.file, "package.version", e))?,
        architecture: package.architecture.clone(),
        maintainer: package.maintainer.clone(),
        description: package
            .description
            .clone()
            .or_else(|| component.description.clone())
            .unwrap_or_default(),
        // A dependency may name what the package is built against, and its
        // range, from the image's settings (`base (>= @setting:base_min@)`).
        depends: package
            .depends
            .iter()
            .enumerate()
            .map(|(n, dep)| {
                expand_image_settings(dep, at.image, recipes, at.product_file)
                    .map_err(|e| Error::at(&component.file, format!("package.depends[{n}]"), e))
            })
            .collect::<Result<_, _>>()?,
        members: package_members(component, package, at, recipes)?,
    };
    control
        .check()
        .map_err(|e| Error::at(&component.file, "package", e))?;
    Ok(control)
}

/// The files a component's package carries ahead of its tree, each read
/// from beside its description: text with its `@setting:<name>@` expanded,
/// so it, and the step's key, move with the image's settings; a file in a
/// table byte for byte, an icon checked against its rule.
fn package_members(
    component: &Component,
    package: &gaia_describe::Package,
    at: &ImageIn<'_>,
    recipes: &Recipes,
) -> Result<Vec<gaia_types::Member>, Error> {
    let dir = component.file.parent().unwrap_or(Path::new("."));
    package
        .members
        .iter()
        .enumerate()
        .map(|(n, spec)| {
            let key = format!("package.members[{n}]");
            let member = spec.path();
            let path = dir.join(member);
            let read = |e: std::io::Error| {
                Error::at(
                    &component.file,
                    &key,
                    format!("reading {}: {e}", path.display()),
                )
            };
            let name = Path::new(member)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(member)
                .to_string();
            // Text has its settings expanded; a file in a table is carried
            // byte for byte (an icon is checked, by its rule's words).
            let (bytes, icon) = match spec {
                gaia_describe::MemberSpec::Text(_) => {
                    let text = std::fs::read_to_string(&path).map_err(read)?;
                    let text = expand_image_settings(&text, at.image, recipes, at.product_file)
                        .map_err(|e| Error::at(&component.file, &key, e))?;
                    (text.into_bytes(), None)
                }
                gaia_describe::MemberSpec::File(_) => {
                    let bytes = std::fs::read(&path).map_err(read)?;
                    let icon = spec.icon();
                    if let Some(limits) = &icon {
                        gaia_types::icon_check(&name, &bytes, limits)
                            .map_err(|e| Error::at(&component.file, &key, e))?;
                    }
                    (bytes, icon)
                }
            };
            Ok(gaia_types::Member { name, bytes, icon })
        })
        .collect()
}

/// The disk layout from the image's board: its `[disk]` table and the
/// partitions it needs in the table. A partition outside the table (a raw
/// bootloader area) needs content, so it is not part of the layout.
fn image_disk(at: &ImageIn<'_>, recipe: &str) -> Result<gaia_types::DiskLayout, Error> {
    let board = at.board;
    let disk = board.disk.as_ref().ok_or_else(|| {
        Error::at(
            &board.file,
            "disk",
            format!("recipe {recipe} lays out a disk; the board has no [disk] table"),
        )
    })?;
    let table = gaia_types::DiskTable {
        scheme: match disk.scheme.expect("checked when the board is read") {
            gaia_describe::Scheme::Gpt => gaia_types::TableScheme::Gpt,
            gaia_describe::Scheme::Mbr => gaia_types::TableScheme::Mbr,
        },
        first: disk.first.map(|s| s.0),
        alignment: disk.alignment.map(|s| s.0),
        size: disk.size.map(|s| s.0),
    };
    let mut partitions = Vec::new();
    for (i, need) in board.partitions.iter().enumerate() {
        if !need.in_table {
            continue;
        }
        let table_type = need.table_type.clone().ok_or_else(|| {
            Error::at(
                &board.file,
                format!("partitions[{i}].type"),
                "a partition in the table needs its type: a GPT type GUID or an MBR type byte",
            )
        })?;
        partitions.push(gaia_types::DiskPartition {
            name: need.name.clone(),
            role: need.role.clone(),
            table_type,
            bootable: false,
            offset: need.offset.map(|s| s.0),
            size: need.size.and_then(gaia_describe::PartitionSize::bytes),
            content: None,
        });
    }
    Ok(gaia_types::DiskLayout { table, partitions })
}

/// An image's OS as nodes: the root filesystem's build, the kernel's and
/// the bootloader's when the board has them, and the merged root filesystem.
#[derive(Clone, Copy)]
struct OsNodes {
    rootfs: u32,
    kernel: Option<u32>,
    bootloader: Option<u32>,
    merged: u32,
    /// The merge itself, before the runtime libraries are removed: its tree
    /// and the owner of each file in it (`owners`).
    owned: u32,
    /// The root filesystem without the kernel's image and device trees
    /// under /boot: what a slot holds, whose kernel is read from elsewhere.
    /// The same node as `merged` when nothing is under /boot.
    system: u32,
    /// The image's initramfs tree, when it names components for one.
    initramfs: Option<u32>,
}

impl OsNodes {
    /// The step and its output port a recipe input of this name takes. A
    /// board with no kernel or bootloader build has those files, if any,
    /// from the one build.
    fn output(&self, input: &str) -> Option<(u32, &'static str)> {
        Some(match input {
            "kernel" => (self.kernel.unwrap_or(self.rootfs), "kernel"),
            "device-trees" => (self.kernel.unwrap_or(self.rootfs), "device_trees"),
            "bootloader" => (self.bootloader.unwrap_or(self.rootfs), "bootloader"),
            "os" => (self.rootfs, "images"),
            "kernel-build" => (self.kernel.unwrap_or(self.rootfs), "kernel_build"),
            _ => return None,
        })
    }
}

/// One image's OS and what it is built with.
struct OsIn<'a> {
    index: usize,
    image: &'a ImageSpec,
    spec: &'a OsSpec,
    board: &'a gaia_describe::Board,
    members: &'a [&'a Component],
    builds: &'a [(String, u32)],
    /// The components of its initramfs tree, and their builds.
    initramfs: &'a [&'a Component],
    initramfs_builds: &'a [(String, u32)],
    loaded: &'a Loaded,
    lock: &'a Lock,
    setup: &'a Setup,
    /// Whether the image's recipe takes `system`.
    wants_system: bool,
    builders: &'a Builders,
}

/// What placing a component's install entries reads of its image: its name,
/// its board, the lock and the named inputs.
struct PlaceIn<'a> {
    image: &'a ImageSpec,
    board: &'a gaia_describe::Board,
    lock: &'a Lock,
    setup: &'a Setup,
}

/// The front of an image's OS: its plan, the node of the Buildroot tree,
/// the host plan and the download list (`<image>.os-sources`), which both
/// take the same trees: the config's and only those the plan reads.
struct Front {
    plan: os::OsPlan,
    from: u32,
    plan_node: u32,
    sources: u32,
    buildroot: gaia_types::BuildrootHost,
    /// The node of the root filesystem the makes run in, unless they run on
    /// the machine's own.
    root: Option<u32>,
}

/// The node of the one root filesystem every Buildroot make of the product
/// runs in; none where the host says the machine's own.
fn buildroot_root(
    g: &mut Graph<'_>,
    at: &OsIn<'_>,
    os_inputs: &mut BTreeMap<String, u32>,
    buildroot: &gaia_types::BuildrootHost,
) -> Result<Option<u32>, Error> {
    if buildroot.machine {
        return Ok(None);
    }
    if let Some(&node) = os_inputs.get("buildroot:root") {
        return Ok(Some(node));
    }
    let key = format!("images[{}].os", at.index);
    let file = &at.loaded.product.file;
    let node = g.add(
        "gaia.os.buildroot.root",
        "buildroot.root".into(),
        file,
        &key,
    )?;
    os_inputs.insert("buildroot:root".into(), node);
    Ok(Some(node))
}

fn os_front(
    g: &mut Graph<'_>,
    at: &OsIn<'_>,
    os_inputs: &mut BTreeMap<String, u32>,
    host_ports: &mut BTreeMap<String, String>,
    inputs: &mut BTreeMap<String, HostInput>,
) -> Result<Front, Error> {
    let product = &at.loaded.product;
    let file = &product.file;
    let i = at.index;
    let key = format!("images[{i}].os");
    let mut plan = os::plan(at.board, i, at.spec, file, at.lock)?;
    plan.config.removed_accounts = at
        .image
        .removed_accounts
        .iter()
        .map(|account| account.name.clone())
        .collect();
    let source = product.sources.get(&at.spec.source).ok_or_else(|| {
        Error::at(
            file,
            format!("{key}.source"),
            format!("no source named `{}`", at.spec.source),
        )
    })?;
    let lock_name = format!("{}.{}", product.name, at.spec.source);
    let from = match os_inputs.get(&format!("source:{lock_name}")) {
        Some(&node) => node,
        None => {
            let node = source_node(
                g,
                file,
                &at.spec.source,
                &lock_name,
                source,
                at.lock,
                at.board,
            )?;
            os_inputs.insert(format!("source:{lock_name}"), node);
            node
        }
    };
    let buildroot = at.setup.buildroot.clone().ok_or_else(|| {
        Error::at(
            file,
            key.clone(),
            "the image has an OS, and the host gives no Buildroot setup (make, jobs, download directory)",
        )
    })?;
    let root = buildroot_root(g, at, os_inputs, &buildroot)?;
    // The host plan: what the host tools are built with, from the Buildroot
    // tree, the config and only the input trees the plan reads or needs
    // (`OsConfig::plan_inputs`). It does not wait for the others, so it starts
    // when the Buildroot tree is stored, not when the kernel's source is.
    let mut planned = Vec::new();
    for (id, what) in [
        ("gaia.os.buildroot.host-plan", "host-plan"),
        ("gaia.os.buildroot.sources", "os-sources"),
    ] {
        let plan_node = g.add(id, format!("{}.{what}", at.image.name), file, &key)?;
        let out = g.first_output(from).unwrap_or("tree");
        g.edge((from, out), (plan_node, "source"));
        for (k, input_name) in plan.config.plan_inputs().iter().enumerate() {
            let Some((_, input)) = plan.inputs.iter().find(|(n, _)| n == input_name) else {
                return Err(Error::at(
                    file,
                    key.clone(),
                    format!(
                        "the host plan needs the input {input_name}, which the config does not name"
                    ),
                ));
            };
            let node = os_input_node(g, at, file, &key, input_name, input, os_inputs)?;
            let out = g.first_output(node).unwrap_or("tree");
            g.edge((node, out), (plan_node, &format!("inputs{k}")));
        }
        host_input(
            g,
            host_ports,
            inputs,
            &format!("{}.os.host-tools", at.image.name),
            // The same value as the host tools' step gives this port.
            HostInput::Os(gaia_types::OsConfig {
                output: format!("{}.os.host-tools", at.image.name),
                ..plan.config.clone()
            }),
            (plan_node, "os"),
        )?;
        host_input(
            g,
            host_ports,
            inputs,
            "buildroot-host",
            HostInput::Buildroot(buildroot.clone()),
            (plan_node, "host"),
        )?;
        if let Some(root) = root {
            g.edge((root, "rootfs"), (plan_node, "root"));
        }
        planned.push(plan_node);
    }
    Ok(Front {
        plan,
        from,
        plan_node: planned[0],
        sources: planned[1],
        buildroot,
        root,
    })
}

/// The image's Buildroot downloads, from the lock: a fetch of each file by
/// its digest (once for the product, however many images lock it), and the
/// step that checks them against the config's list (`<image>.os-sources`)
/// and puts them in the download directory. The lock must have them.
fn locked_downloads(
    g: &mut Graph<'_>,
    at: &OsIn<'_>,
    sources: u32,
    os_inputs: &mut BTreeMap<String, u32>,
    host_ports: &mut BTreeMap<String, String>,
    inputs: &mut BTreeMap<String, HostInput>,
) -> Result<u32, Error> {
    let file = &at.loaded.product.file;
    let key = format!("images[{}].os", at.index);
    let name = format!("{}.os.downloads", at.image.name);
    let files = match at.lock.get(&name) {
        Some(Entry::Downloads { files, .. }) => files,
        Some(other) => {
            return Err(Error::at(
                file,
                key,
                format!("the lock has {name} as a {}, not downloads", other.kind()),
            ));
        }
        None => {
            return Err(Error::at(
                file,
                key,
                format!(
                    "{name} is not in the lock; run `gaia lock {}`, which asks Buildroot what the image downloads and records each file",
                    file.display()
                ),
            ));
        }
    };
    let fill = g.add(
        "gaia.os.buildroot.locked-downloads",
        format!("{}.os-downloads", at.image.name),
        file,
        &key,
    )?;
    g.edge((sources, "sources"), (fill, "sources"));
    g.set(fill, "entry", Lit::Str(name.clone()));
    let mut lines = String::new();
    for (k, locked) in files.iter().enumerate() {
        lines.push_str(&format!("{} {}\n", locked.path, locked.digest));
        let id = format!("download:{} {}", locked.path, locked.digest);
        let node = match os_inputs.get(&id) {
            Some(&node) => node,
            None => {
                let (first, rest) = locked.urls.split_first().ok_or_else(|| {
                    Error::at(file, &key, format!("{name}: {} has no URL", locked.path))
                })?;
                let label = if os_inputs
                    .keys()
                    .any(|k| k.starts_with(&format!("download:{} ", locked.path)))
                {
                    format!("buildroot-dl.{}@{}", locked.path, &locked.digest[7..19])
                } else {
                    format!("buildroot-dl.{}", locked.path)
                };
                let node = g.add("gaia.source.download", label, file, &key)?;
                g.set(node, "url", Lit::Str(first.clone()));
                g.set(node, "digest", Lit::Str(locked.digest.clone()));
                g.set(node, "kind", Lit::Str("archive".into()));
                if !rest.is_empty() {
                    g.set(node, "mirrors", Lit::Str(rest.join("\n")));
                }
                os_inputs.insert(id, node);
                node
            }
        };
        g.edge((node, "file"), (fill, &format!("fetched{k}")));
    }
    g.set(fill, "files", Lit::Str(lines));
    let buildroot = at.setup.buildroot.clone().ok_or_else(|| {
        Error::at(
            file,
            &key,
            "the host gives no Buildroot setup (download directory)",
        )
    })?;
    host_input(
        g,
        host_ports,
        inputs,
        "buildroot-host",
        HostInput::Buildroot(buildroot),
        (fill, "host"),
    )?;
    Ok(fill)
}

/// The image's OS step, its input trees and host inputs, and the image's
/// root filesystem: the OS's tree, then each component's layer, merged.
/// Gives the OS node and the merge node.
fn image_os(
    g: &mut Graph<'_>,
    at: &OsIn<'_>,
    os_inputs: &mut BTreeMap<String, u32>,
    host_ports: &mut BTreeMap<String, String>,
    inputs: &mut BTreeMap<String, HostInput>,
) -> Result<OsNodes, Error> {
    let Front {
        plan,
        from,
        plan_node,
        sources,
        buildroot,
        root,
    } = os_front(g, at, os_inputs, host_ports, inputs)?;
    let downloads = locked_downloads(g, at, sources, os_inputs, host_ports, inputs)?;
    g.notes.extend(os::way_in(&at.image.name, &plan.config));
    let file = &at.loaded.product.file;
    let i = at.index;
    let key = format!("images[{i}].os");
    let mut parts = os::split(&plan, at.board);
    // A component's kernel contract is checked in the kernel's build, with
    // the board's storage drivers and the kind of image the board takes.
    for component in at.members {
        let Some(wanted) = component
            .requires
            .as_ref()
            .and_then(|requires| requires.kernel_contract.as_ref())
        else {
            continue;
        };
        let at_key = "requires.kernel_contract";
        let source = component.sources.get(&wanted.source).ok_or_else(|| {
            Error::at(
                &component.file,
                format!("{at_key}.source"),
                format!("no source named `{}`", wanted.source),
            )
        })?;
        let Some(kernel) = parts.kernel.as_mut() else {
            return Err(Error::at(
                &component.file,
                at_key,
                format!(
                    "{} states a kernel contract, and the board {} of the image {} has no kernel to check",
                    component.name, at.board.name, at.image.name
                ),
            ));
        };
        let drivers = at
            .board
            .kernel
            .as_ref()
            .and_then(|kernel| kernel.storage_drivers.clone())
            .unwrap_or_default();
        if let Some(bad) = drivers.iter().find(|name| {
            !name.starts_with("CONFIG_")
                || !name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        }) {
            return Err(Error::at(
                &at.board.file,
                "kernel.storage_drivers",
                format!("`{bad}` is not an option as the kernel's .config writes it (CONFIG_NAME)"),
            ));
        }
        // Raw NAND takes an mtd image; everything else a disk.
        let kind = match at.board.flash.as_ref().and_then(|flash| flash.medium) {
            Some(gaia_describe::Medium::SpiNand) => "mtd",
            _ => "disk",
        };
        kernel.require(
            gaia_types::KernelContract {
                input: format!("contract.{}", component.name),
                path: wanted.path.clone(),
                asked_by: component.name.clone(),
                board: at.board.name.clone(),
                kind: kind.into(),
                firmware: at
                    .board
                    .boot
                    .as_ref()
                    .and_then(|boot| boot.firmware.clone())
                    .unwrap_or_default(),
                storage_drivers: drivers,
            },
            InputFrom::Picked {
                file: component.file.clone(),
                name: wanted.source.clone(),
                source: source.clone(),
                lock_name: format!("{}.{}", component.name, wanted.source),
                path: wanted.path.clone(),
            },
        );
    }
    // One build per part: `<image>.os` is the root filesystem's,
    // `<image>.kernel` and `<image>.bootloader` the board's.
    // `only`: the inputs the build is given, by name (the host tools take
    // those they are built from, `OsConfig::host_inputs`); `None` for all.
    let mut step = |g: &mut Graph<'_>,
                    id: &str,
                    what: &str,
                    port: String,
                    mut plan: os::OsPlan,
                    only: Option<Vec<String>>,
                    host_ports: &mut BTreeMap<String, String>,
                    inputs: &mut BTreeMap<String, HostInput>|
     -> Result<u32, Error> {
        // The output's name, which its last build is recorded under: a
        // build that starts from nothing says why against it.
        plan.config.output.clone_from(&port);
        let os = g.add(id, format!("{}.{what}", at.image.name), file, &key)?;
        let out = g.first_output(from).unwrap_or("tree");
        g.edge((from, out), (os, "source"));
        let given = plan
            .inputs
            .iter()
            .filter(|(name, _)| only.as_ref().is_none_or(|only| only.contains(name)));
        for (k, (name, input)) in given.enumerate() {
            let node = os_input_node(g, at, file, &key, name, input, os_inputs)?;
            let out = g.first_output(node).unwrap_or("tree");
            g.edge((node, out), (os, &format!("inputs{k}")));
        }
        host_input(
            g,
            host_ports,
            inputs,
            &port,
            HostInput::Os(plan.config),
            (os, "os"),
        )?;
        host_input(
            g,
            host_ports,
            inputs,
            "buildroot-host",
            HostInput::Buildroot(buildroot.clone()),
            (os, "host"),
        )?;
        if let Some(root) = root {
            g.edge((root, "rootfs"), (os, "root"));
        }
        Ok(os)
    };
    let name = &at.image.name;
    // Whether the kernel's image and device trees go in the root filesystem
    // under /boot: the image's fragment says so, in Buildroot's own words.
    let boot_in_rootfs = parts.kernel.as_ref().is_some_and(|kernel| {
        kernel.config.fragments.iter().any(|f| {
            f.text
                .lines()
                .any(|line| line.trim() == "BR2_LINUX_KERNEL_INSTALL_TARGET=y")
        })
    });
    // The host tools, built once from the whole config; each build below
    // starts with them in place.
    // The host tools take only the trees they are built from, so they start
    // when the plan does, not when the kernel's source is stored.
    let host_inputs = plan.config.host_inputs();
    let tools = step(
        g,
        "gaia.os.buildroot.host",
        "host-tools",
        format!("{name}.os.host-tools"),
        plan,
        Some(host_inputs),
        host_ports,
        inputs,
    )?;
    g.edge((plan_node, "plan"), (tools, "plan"));
    g.edge((downloads, "downloads"), (tools, "downloads"));
    g.host_tools.insert(name.to_string(), tools);
    let os = step(
        g,
        "gaia.os.buildroot",
        "os",
        format!("{name}.os"),
        parts.rootfs,
        None,
        host_ports,
        inputs,
    )?;
    g.edge((tools, "seed"), (os, "seed"));
    g.edge((downloads, "downloads"), (os, "downloads"));
    let kernel = match parts.kernel {
        Some(plan) => {
            let node = step(
                g,
                "gaia.os.buildroot",
                "kernel",
                format!("{name}.os.kernel"),
                plan,
                None,
                host_ports,
                inputs,
            )?;
            g.edge((tools, "seed"), (node, "seed"));
            g.edge((downloads, "downloads"), (node, "downloads"));
            Some(node)
        }
        None => None,
    };
    let bootloader = match parts.bootloader {
        Some(plan) => {
            let node = step(
                g,
                "gaia.os.buildroot",
                "bootloader",
                format!("{name}.os.bootloader"),
                plan,
                None,
                host_ports,
                inputs,
            )?;
            g.edge((tools, "seed"), (node, "seed"));
            g.edge((downloads, "downloads"), (node, "downloads"));
            Some(node)
        }
        None => None,
    };

    // The root filesystem: the OS's tree, then the components' layers.
    let layer = g.add(
        "gaia.tree.layer",
        format!("{}.os.layer", at.image.name),
        file,
        &key,
    )?;
    g.set(layer, "owner", Lit::Str("os".into()));
    g.edge((os, "rootfs"), (layer, "tree"));
    let mut layers = vec![layer];
    // The kernel's image and device trees under /boot, kept apart: `build`
    // has them, `system` does not.
    let mut boot_layers: Vec<u32> = Vec::new();
    // What the kernel's build made that the root filesystem carries: its
    // modules, and its image and device trees when the image wants them.
    let module_members: Vec<&Component> = at
        .members
        .iter()
        .copied()
        .filter(|component| is_kernel_module(component))
        .collect();
    if let Some(component) = module_members.first()
        && kernel.is_none()
    {
        return Err(Error::at(
            &component.file,
            "build.builder",
            format!(
                "{} is a kernel module, and the board {} of the image {} has no kernel build of its own to make it against",
                component.name, at.board.name, at.image.name
            ),
        ));
    }
    if let Some(kernel) = kernel {
        let under = |g: &mut Graph<'_>, what: &str, from: (u32, &str), prefix: &str| {
            let node = g.add(
                "gaia.tree.under",
                format!("{name}.kernel.{what}"),
                file,
                &key,
            )?;
            g.set(node, "owner", Lit::Str("os".into()));
            g.set(node, "prefix", Lit::Str(prefix.into()));
            g.edge(from, (node, "from"));
            Ok::<u32, Error>(node)
        };
        // The kernel's modules, then each out-of-tree module's set: each
        // takes the one before and gives it back with its own placed.
        let mut modules = (kernel, "modules");
        for component in &module_members {
            let node = kernel_module_build(g, at, component)?;
            g.edge((kernel, "kernel_build"), (node, "kernel_build"));
            g.edge((kernel, "toolchain"), (node, "toolchain"));
            g.edge(modules, (node, "kernel_modules"));
            host_input(
                g,
                host_ports,
                inputs,
                "buildroot-host",
                HostInput::Buildroot(buildroot.clone()),
                (node, "host"),
            )?;
            if let Some(root) = root {
                g.edge((root, "rootfs"), (node, "root"));
            }
            modules = (node, "modules");
        }
        layers.push(under(g, "modules", modules, "/lib/modules")?);
        if boot_in_rootfs {
            boot_layers.push(under(g, "image", (kernel, "kernel"), "/boot")?);
            boot_layers.push(under(g, "device-trees", (kernel, "device_trees"), "/boot")?);
        }
    }
    // Each component fragment: the file it is a part of, and its layer.
    let mut fragments: Vec<(String, u32)> = Vec::new();
    for component in at.members {
        let build = at
            .builds
            .iter()
            .find(|(name, _)| *name == component.name)
            .map(|(_, node)| *node);
        layers.extend(component_layers(
            g,
            at,
            component,
            build,
            host_ports,
            inputs,
            &mut fragments,
        )?);
    }
    // The users, groups and enabled units the components state: the base's
    // account files with theirs added, and the links `systemctl enable`
    // makes, read from the tree the layers before merge into. Both are in
    // the root filesystem and the slot's tree alike.
    let users: Vec<gaia_types::Account> = at
        .members
        .iter()
        .flat_map(|component| {
            component.users.iter().map(|user| gaia_types::Account {
                owner: component.name.clone(),
                name: user.name.clone(),
                uid: user.uid,
                group: user.group.clone(),
                groups: user.groups.clone(),
                home: user.home.clone(),
                shell: user.shell.clone(),
            })
        })
        .collect();
    let groups: Vec<gaia_types::AccountGroup> = at
        .members
        .iter()
        .flat_map(|component| {
            component
                .groups
                .iter()
                .map(|group| gaia_types::AccountGroup {
                    owner: component.name.clone(),
                    name: group.name.clone(),
                    gid: group.gid,
                })
        })
        .collect();
    let units: Vec<(String, String)> = at
        .members
        .iter()
        .flat_map(|component| {
            component
                .services
                .iter()
                .filter(|service| service.enable)
                .map(|service| (component.name.clone(), service.unit.clone()))
        })
        .collect();
    // The services step also warns when a component ships a sysusers.d or
    // preset file its declarations do not match, so it runs for those too.
    let ships_config = at.members.iter().any(|component| {
        component.install.iter().any(|install| {
            ["sysusers.d", "system-preset"].iter().any(|dir| {
                install.to.contains(&format!("/{dir}/")) || install.to.ends_with(&format!("/{dir}"))
            })
        })
    });
    if !(units.is_empty() && users.is_empty() && groups.is_empty() && !ships_config) {
        let node = g.add(
            "gaia.tree.services",
            format!("{}.services", at.image.name),
            file,
            &key,
        )?;
        g.set(
            node,
            "units",
            Lit::Str(serde_json::to_string(&units).unwrap_or_default()),
        );
        g.set(
            node,
            "users",
            Lit::Str(serde_json::to_string(&users).unwrap_or_default()),
        );
        g.set(
            node,
            "groups",
            Lit::Str(serde_json::to_string(&groups).unwrap_or_default()),
        );
        for (k, layer) in layers.iter().enumerate() {
            g.edge((*layer, "layer"), (node, &format!("layers{k}")));
        }
        layers.push(node);
    }
    if !(users.is_empty() && groups.is_empty()) {
        let node = g.add(
            "gaia.tree.accounts",
            format!("{}.accounts", at.image.name),
            file,
            &key,
        )?;
        g.set(
            node,
            "users",
            Lit::Str(serde_json::to_string(&users).unwrap_or_default()),
        );
        g.set(
            node,
            "groups",
            Lit::Str(serde_json::to_string(&groups).unwrap_or_default()),
        );
        g.edge((os, "rootfs"), (node, "base"));
        layers.push(node);
    }
    // The files assembled from parts: the OS's, read from its tree, and
    // the components' fragments, in the product's order.
    for (n, assembled) in at.image.assembled.iter().enumerate() {
        let node = g.add(
            "gaia.tree.assemble",
            format!("{}.assembled{n}", at.image.name),
            file,
            &format!("images[{i}].assembled[{n}]"),
        )?;
        // The order by owner: a component's own name, as its layers have it.
        let order: Vec<String> = assembled
            .order
            .iter()
            .map(|name| match at.loaded.components.get(name) {
                Some(component) if name != "os" => component.name.clone(),
                _ => name.clone(),
            })
            .collect();
        g.set(node, "path", Lit::Str(assembled.path.clone()));
        g.set(
            node,
            "order",
            Lit::Str(serde_json::to_string(&order).unwrap_or_default()),
        );
        g.set(node, "rule_key", Lit::Int(i64::from(assembled.rule_key)));
        g.edge((os, "rootfs"), (node, "base"));
        let parts = fragments.iter().filter(|(to, _)| *to == assembled.path);
        for (k, (_, part)) in parts.enumerate() {
            g.edge((*part, "layer"), (node, &format!("parts{k}")));
        }
        layers.push(node);
    }
    let merge = g.add(
        "gaia.tree.merge",
        format!("{}.rootfs", at.image.name),
        file,
        &key,
    )?;
    for (k, layer) in layers.iter().chain(&boot_layers).enumerate() {
        g.edge((*layer, "layer"), (merge, &format!("layers{k}")));
    }
    // A second tree without /boot's kernel files, only when the recipe asks
    // for `system` and there is something to leave out.
    let system = if at.wants_system && !boot_layers.is_empty() {
        let node = g.add(
            "gaia.tree.merge",
            format!("{}.system", at.image.name),
            file,
            &key,
        )?;
        for (k, layer) in layers.iter().enumerate() {
            g.edge((*layer, "layer"), (node, &format!("layers{k}")));
        }
        node
    } else {
        merge
    };
    // The root without the toolchain runtime libraries nothing in it links,
    // and the libraries the product names under the same rule: what the
    // recipe is given as `build` and `system`.
    let owned = merge;
    let (extra, keep, require) = runtime_lists(at.image, file, i)?;
    let pruned = |g: &mut Graph<'_>, from: u32, name: &str| -> Result<u32, Error> {
        let node = g.add(
            "gaia.strip.runtime-libs",
            format!("{}.{name}.runtime-libs", at.image.name),
            file,
            &key,
        )?;
        g.edge((from, "tree"), (node, "tree"));
        if let Some(extra) = &extra {
            g.set(node, "extra", Lit::Str(extra.clone()));
        }
        if let Some(keep) = &keep {
            g.set(node, "keep", Lit::Str(keep.clone()));
        }
        if let Some(require) = &require {
            g.set(node, "require", Lit::Str(require.clone()));
        }
        Ok(node)
    };
    let (merge, system) = if system == merge {
        let node = pruned(g, merge, "rootfs")?;
        (node, node)
    } else {
        (pruned(g, merge, "rootfs")?, pruned(g, system, "system")?)
    };
    // The initramfs: its components' installs, merged, apart from the root.
    let initramfs = if at.initramfs.is_empty() {
        None
    } else {
        let mut layers = Vec::new();
        for component in at.initramfs {
            let build = at
                .initramfs_builds
                .iter()
                .find(|(name, _)| *name == component.name)
                .map(|(_, node)| *node);
            // A fragment is refused in an initramfs when the product is read.
            layers.extend(component_layers(
                g,
                at,
                component,
                build,
                host_ports,
                inputs,
                &mut Vec::new(),
            )?);
        }
        let node = g.add(
            "gaia.tree.merge",
            format!("{}.initramfs", at.image.name),
            file,
            &key,
        )?;
        for (k, layer) in layers.iter().enumerate() {
            g.edge((*layer, "layer"), (node, &format!("layers{k}")));
        }
        Some(node)
    };
    Ok(OsNodes {
        rootfs: os,
        kernel,
        bootloader,
        merged: merge,
        owned,
        system,
        initramfs,
    })
}

/// The prune step's `extra`, `keep` and `require`, as JSON.
type RuntimeLists = (Option<String>, Option<String>, Option<String>);

/// An image's `prune_libs`, `keep_runtime_libs` with the runtime libraries
/// its `base_libs` promise, and the promised libraries, as the prune step
/// takes them (JSON, `None` for an empty list), checked against the step's
/// own rules so a wrong name fails here, by its key, before anything is
/// built.
fn runtime_lists(image: &ImageSpec, file: &Path, i: usize) -> Result<RuntimeLists, Error> {
    for (at, named) in image.keep_runtime_libs.iter().enumerate() {
        if !gaia_strip::runtime::RUNTIME.contains(&named.lib.as_str()) {
            return Err(Error::at(
                file,
                format!("images[{i}].keep_runtime_libs[{at}]"),
                format!(
                    "`{}` is not a toolchain runtime library the build removes (those are {}), so there is nothing to keep",
                    named.lib,
                    gaia_strip::runtime::RUNTIME.join(", ")
                ),
            ));
        }
    }
    for (at, named) in image.prune_libs.iter().enumerate() {
        if let Some(why) = gaia_strip::runtime::refused(&named.lib) {
            return Err(Error::at(
                file,
                format!("images[{i}].prune_libs[{at}]"),
                why,
            ));
        }
    }
    let json = |list: &[gaia_describe::NamedLib]| {
        (!list.is_empty()).then(|| {
            let items: Vec<serde_json::Value> = list
                .iter()
                .map(|n| serde_json::json!({ "lib": n.lib, "reason": n.reason }))
                .collect();
            serde_json::Value::Array(items).to_string()
        })
    };
    let mut keep = image.keep_runtime_libs.clone();
    if let Some(promise) = &image.base_libs {
        for lib in &promise.libs {
            if gaia_strip::runtime::RUNTIME.contains(&lib.as_str())
                && !keep.iter().any(|n| n.lib == *lib)
            {
                keep.push(gaia_describe::NamedLib {
                    lib: lib.clone(),
                    reason: format!(
                        "promised at base_libs level {}: {}",
                        promise.level, promise.reason
                    ),
                });
            }
        }
    }
    let require = image.base_libs.as_ref().map(|promise| {
        let mut libs = promise.libs.clone();
        libs.sort();
        serde_json::Value::from(libs).to_string()
    });
    Ok((json(&image.prune_libs), json(&keep), require))
}

/// Whether the component's build is an out-of-tree kernel module.
/// The first thing `component` states that its place in an image (`list`:
/// `components`, `data` or `initramfs`) would drop without a word, by its
/// key, and why. In `components` with an OS everything is taken: installs,
/// fragments, accounts and services go into the OS's root filesystem, a
/// kernel contract and a kernel module go to its kernel, a generator runs
/// for it. With no OS, only the build output reaches the recipe. `data`
/// takes the build output alone. `initramfs` takes installs and a
/// generator (accounts, services and fragments are refused when the
/// product is read, a kernel module where the builds are made), and no
/// kernel contract.
/// `installed` is whether the image's recipe takes `installed`, which places
/// a no-OS image's install entries.
fn unplaced(
    component: &Component,
    list: &str,
    os: bool,
    installed: bool,
) -> Option<(String, &'static str)> {
    const INSTALL: &str = "install entries are placed into an OS's root filesystem or an initramfs, and this image takes neither from it";
    const FRAGMENTS: &str = "fragments are assembled into a file of an OS's root filesystem";
    const ACCOUNTS: &str = "users, groups and services are written into an OS's root filesystem";
    const CONTRACT: &str = "a kernel contract is checked in an OS's kernel build, for the components under `components`";
    const GENERATE: &str = "a [generate] tool runs for an OS's root filesystem or an initramfs";
    const MODULE: &str = "a kernel module is built with an OS's kernel";
    let contract = component
        .requires
        .as_ref()
        .is_some_and(|r| r.kernel_contract.is_some());
    if list == "initramfs" {
        return contract.then(|| ("requires.kernel_contract".to_string(), CONTRACT));
    }
    if list == "components" && os {
        return None;
    }
    let first = |what: &str, n: usize| (n > 0).then(|| format!("{what}[0]"));
    if let Some(key) = first("install", component.install.len())
        && !(installed && list == "components")
    {
        return Some((key, INSTALL));
    }
    if let Some(key) = first("fragments", component.fragments.len()) {
        return Some((key, FRAGMENTS));
    }
    for (what, n) in [
        ("users", component.users.len()),
        ("groups", component.groups.len()),
        ("services", component.services.len()),
    ] {
        if let Some(key) = first(what, n) {
            return Some((key, ACCOUNTS));
        }
    }
    if contract {
        return Some(("requires.kernel_contract".into(), CONTRACT));
    }
    if component.generate.is_some() {
        return Some(("generate".into(), GENERATE));
    }
    if is_kernel_module(component) && list == "components" {
        return Some(("build".into(), MODULE));
    }
    None
}

fn is_kernel_module(component: &Component) -> bool {
    component
        .build
        .as_ref()
        .is_some_and(|build| build.builder == KERNEL_MODULE_BUILDER)
}

/// The build of a kernel-module component, for the image's kernel: its
/// source, the module names it gives, and the board's kernel toolchain. The
/// kernel build, toolchain, modules and host are the caller's to wire.
fn kernel_module_build(
    g: &mut Graph<'_>,
    at: &OsIn<'_>,
    component: &Component,
) -> Result<u32, Error> {
    let build = component.build.as_ref().expect("a kernel-module build");
    let file = &component.file;
    if let Some(key) = build.settings.keys().find(|key| key.as_str() != "names") {
        return Err(Error::at(
            file,
            format!("build.settings.{key}"),
            format!(
                "a kernel-module build takes one setting, `names` (the modules it builds); the kernel, toolchain and host tools come from the image's kernel build, not `{key}`"
            ),
        ));
    }
    // The node takes the names as one string, space-separated.
    let names = match build.settings.get("names") {
        Some(toml::Value::Array(items)) if !items.is_empty() => items
            .iter()
            .map(|item| item.as_str().filter(|name| !name.is_empty() && !name.contains(char::is_whitespace)))
            .collect::<Option<Vec<&str>>>(),
        _ => None,
    }
    .ok_or_else(|| {
        Error::at(
            file,
            "build.settings.names",
            "a kernel-module build names the modules it builds: `names = [\"<module>\"]`, each giving <module>.ko",
        )
    })?;
    let mut build = build.clone();
    build
        .settings
        .insert("names".into(), names.join(" ").into());
    let build = &build;
    if let Some(n) = component
        .install
        .iter()
        .position(|install| matches!(install.from, InstallFrom::Built(_)))
    {
        return Err(Error::at(
            file,
            format!("install[{n}].from"),
            "a kernel module's build is placed under /lib/modules/<release>/updates/; install takes nothing from it",
        ));
    }
    let node = component_build(
        g,
        component,
        build,
        "build",
        at.lock,
        at.builders,
        at.board,
        false,
    )?;
    let toolchain = at
        .board
        .kernel
        .as_ref()
        .and_then(|kernel| kernel.toolchain.clone())
        .unwrap_or_else(|| "gcc".into());
    g.set(node, "kernel_toolchain", Lit::Str(toolchain));
    Ok(node)
}

/// A host input on `port`, fed to `to`. One port the images share (the
/// Buildroot setup) is fed once.
fn host_input(
    g: &mut Graph<'_>,
    host_ports: &mut BTreeMap<String, String>,
    inputs: &mut BTreeMap<String, HostInput>,
    port: &str,
    value: HostInput,
    to: (u32, &str),
) -> Result<(), Error> {
    host_ports.insert(port.to_string(), value.type_key().to_string());
    inputs.insert(port.to_string(), value);
    g.edge((0, port), to);
    Ok(())
}

/// Where a group of install entries is placed from.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PlaceFrom {
    /// The component's build output.
    Built,
    /// The component's own directory.
    Beside,
    /// One of the component's sources.
    Source(String),
    /// A named input the command line gives, one file under its name.
    Input(String),
    /// One of the board's descriptions, one file under its name.
    Description(String),
    /// What the component's `[generate]` tool wrote.
    Generated,
}

/// The step that runs a component's `[generate]` tool for the image: the
/// tool, built for the build machine from the component's source, and the
/// board's description it reads.
/// The board's `[flash] medium` as its file writes it, or empty: the value
/// of a generator run's `@medium@`.
fn board_medium(board: &gaia_describe::Board) -> &'static str {
    board
        .flash
        .as_ref()
        .and_then(|flash| flash.medium)
        .map(gaia_describe::Medium::name)
        .unwrap_or_default()
}

fn generate_node(g: &mut Graph<'_>, at: &OsIn<'_>, component: &Component) -> Result<u32, Error> {
    let file = &component.file;
    let image = &at.image.name;
    let generate = component.generate.as_ref().expect("a [generate]");
    let described = at.board.descriptions.get(&generate.description).ok_or_else(|| {
        let known: Vec<&str> = at.board.descriptions.keys().map(String::as_str).collect();
        Error::at(
            file,
            "generate.description",
            format!(
                "{} generates from the board's description `{}`, and the board {} ({}) states none of that name under [descriptions]{}",
                component.name,
                generate.description,
                at.board.name,
                at.board.file.display(),
                if known.is_empty() {
                    String::new()
                } else {
                    format!("; it has {}", known.join(", "))
                }
            ),
        )
    })?;
    // The tool runs on the build machine, whatever the board: built for
    // this machine's architecture against the C library of the image it is
    // built in (the image it is then run in), tuned for no CPU.
    let mut settings = toml::Table::new();
    settings.insert("package".into(), generate.tool.package.clone().into());
    settings.insert(
        "triple".into(),
        format!("{}-unknown-linux-gnu", std::env::consts::ARCH).into(),
    );
    settings.insert("cpu".into(), String::new().into());
    let build = gaia_describe::Build {
        builder: "rust".into(),
        source: generate.tool.source.clone(),
        settings,
        env: BTreeMap::new(),
        outputs: Vec::new(),
        network: false,
    };
    let tool = component_build(
        g,
        component,
        &build,
        "tool",
        at.lock,
        at.builders,
        at.board,
        false,
    )?;
    let source = component
        .sources
        .get(&generate.tool.source)
        .ok_or_else(|| {
            Error::at(
                file,
                "generate.tool.source",
                format!("no source named `{}`", generate.tool.source),
            )
        })?;
    let source = component_source(
        g,
        component,
        &generate.tool.source,
        source,
        at.lock,
        at.board,
    )?;
    let description = g.add(
        "gaia.source.input",
        format!(
            "{image}.{}.description.{}",
            component.name, generate.description
        ),
        &at.board.file,
        &format!("descriptions.{}", generate.description),
    )?;
    g.set(
        description,
        "path",
        Lit::Str(described.path().display().to_string()),
    );
    g.set(description, "name", Lit::Str(generate.description.clone()));
    // The image's slot id, for a recipe that has one.
    let slot = at
        .image
        .settings
        .get("slot")
        .and_then(toml::Value::as_str)
        .unwrap_or_default();
    if slot.is_empty() && generate.args.iter().any(|arg| arg.contains("@slot@")) {
        return Err(Error::at(
            file,
            "generate.args",
            format!(
                "an argument names @slot@, and the image {image} sets no `slot` in its settings"
            ),
        ));
    }
    let medium = board_medium(at.board);
    if medium.is_empty()
        && generate
            .args
            .iter()
            .any(|arg| arg.contains(gaia_types::MEDIUM_NAME))
    {
        return Err(Error::at(
            file,
            "generate.args",
            format!(
                "an argument names {}, and the board {} states no `[flash] medium`",
                gaia_types::MEDIUM_NAME,
                at.board.name
            ),
        ));
    }
    let node = g.add(
        "gaia.generate",
        format!("{image}.{}.generate", component.name),
        file,
        "generate",
    )?;
    let json = |list: &[String]| Lit::Str(serde_json::to_string(list).unwrap_or_default());
    g.set(
        node,
        "program",
        Lit::Str(format!("bin/{}", generate.tool.package)),
    );
    g.set(
        node,
        "description_name",
        Lit::Str(generate.description.clone()),
    );
    g.set(node, "args", json(&generate.args));
    g.set(node, "outputs", json(&generate.outputs));
    g.set(node, "slot", Lit::Str(slot.to_string()));
    if !medium.is_empty() {
        g.set(node, "medium", Lit::Str(medium.to_string()));
    }
    // The image the tool was built in is the root it runs in: the
    // component's `root` source, the one its builds take.
    let root = component.sources.get("root").ok_or_else(|| {
        Error::at(
            file,
            "generate.tool",
            format!(
                "{}'s tool runs in the image it is built in, and the component has no `root` source (an image for the build machine)",
                component.name
            ),
        )
    })?;
    let root = component_source(g, component, "root", root, at.lock, at.board)?;
    let root_out = g.first_output(root).unwrap_or("rootfs");
    g.edge((root, root_out), (node, "root"));
    let tool_out = g.first_output(tool).unwrap_or("tree");
    g.edge((tool, tool_out), (node, "tool"));
    let out = g.first_output(source).unwrap_or("tree");
    g.edge((source, out), (node, "source"));
    let description_out = g.first_output(description).unwrap_or("tree");
    g.edge((description, description_out), (node, "description"));
    // The keys file each table names, stored as a tree a run binds.
    let mut keys = BTreeMap::new();
    for (table, runs) in [
        ("generate.image", &generate.image),
        ("generate.bundle", &generate.bundle),
        ("generate.data", &generate.data),
    ] {
        let Some(path) = runs.as_ref().and_then(|runs| runs.keys.as_ref()) else {
            continue;
        };
        let node = g.add(
            "gaia.source.input",
            format!("{image}.{}.{table}.keys", component.name),
            file,
            &format!("{table}.keys"),
        )?;
        g.set(node, "path", Lit::Str(path.path().display().to_string()));
        g.set(
            node,
            "name",
            Lit::Str(gaia_types::GENERATE_KEYS_NAME.to_string()),
        );
        keys.insert(table, (node, g.first_output(node).unwrap_or("tree")));
    }
    // The programs of other components a table's runs name: each the
    // build of the product's component of that name, once per generator.
    let mut tools = BTreeMap::new();
    let mut tool_builds: BTreeMap<String, u32> = BTreeMap::new();
    for (table, runs) in [
        ("generate.image", &generate.image),
        ("generate.bundle", &generate.bundle),
        ("generate.data", &generate.data),
    ] {
        let Some(runs) = runs else { continue };
        let mut named = Vec::new();
        for (name, value) in &runs.tools {
            let key = format!("{table}.tools.{name}");
            let (wanted, _) = value.split_once(':').unwrap_or((value, ""));
            let other = at.loaded.components.get(wanted).ok_or_else(|| {
                Error::at(
                    file,
                    &key,
                    format!("the product has no component `{wanted}`"),
                )
            })?;
            let Some(other_build) = other.build.as_ref().filter(|_| !is_kernel_module(other))
            else {
                return Err(Error::at(
                    file,
                    &key,
                    format!("the component `{wanted}` has no [build] to take a program from"),
                ));
            };
            let node = match tool_builds.get(wanted) {
                Some(&node) => node,
                None => {
                    let node = component_build(
                        g,
                        other,
                        other_build,
                        "build",
                        at.lock,
                        at.builders,
                        at.board,
                        false,
                    )?;
                    tool_builds.insert(wanted.to_string(), node);
                    node
                }
            };
            named.push((name.clone(), (node, g.first_output(node).unwrap_or("tree"))));
        }
        if !named.is_empty() {
            tools.insert(table, named);
        }
    }
    g.generators
        .entry(image.clone())
        .or_default()
        .push(Generator {
            component: component.name.clone(),
            file: file.clone(),
            node,
            source: (source, out),
            provides: generate.provides.clone(),
            tool: (tool, tool_out),
            root: (root, root_out),
            description: (description, description_out),
            program: format!("bin/{}", generate.tool.package),
            description_name: generate.description.clone(),
            image_runs: generate.image.as_ref().map(runs_json),
            bundle_runs: generate.bundle.as_ref().map(runs_json),
            data_runs: generate.data.as_ref().map(runs_json),
            keys,
            tools,
        });
    Ok(node)
}

/// The data tree's partition size: a `[generate.data]` stage's tree that
/// the recipe makes an ext4 of, put in a partition by name, is for the
/// board's partition of that name. Its size, which the board must give, is
/// the run's `@data-size@` and the ext4's size, so the two cannot differ.
/// Or the board says `size = "fit"`: the ext4 is the smallest that holds
/// the tree, plus the board's `margin`, and the run's `@data-size@` is the
/// board's `max`, the most the partition may be. `stage` is the data stage
/// and whether its runs name `@data-size@`.
fn data_size(
    g: &mut Graph<'_>,
    at: &ImageIn<'_>,
    recipe: &gaia_recipe::Recipe,
    group: &daedalus::layers::graph::GroupDoc,
    stages: &BTreeMap<String, u32>,
    (stage, names_size): (&str, bool),
    generator_file: &Path,
) -> Result<(), Error> {
    let fed = |from_stage: &str, from_port: &str, to_id: &str, to_ports: &[&str]| {
        group
            .connects
            .iter()
            .find(|(from, to)| {
                from.stage == from_stage
                    && from.port == from_port
                    && group.stages.get(&to.stage).map(String::as_str) == Some(to_id)
                    && to_ports.contains(&to.port.as_str())
            })
            .map(|(_, to)| to.stage.clone())
    };
    let ext4 = fed(stage, "tree", "gaia.fs.ext4", &["tree"]);
    let partition = ext4
        .as_deref()
        .and_then(|ext4| fed(ext4, "image", "gaia.disk.partition", &["content", "file"]));
    let (Some(ext4), Some(partition)) = (ext4, partition) else {
        // A tree that goes into no partition: nothing to size, and a run
        // that names @data-size@ is refused by the step.
        return Ok(());
    };
    let name = match g.nodes[stages[&partition] as usize].consts.get("name") {
        Some(Lit::Str(name)) => name.clone(),
        _ => return Ok(()),
    };
    let board = at.board;
    let Some(need) = board.partitions.iter().find(|p| p.name == name) else {
        return Err(Error::at(
            &recipe.file,
            format!("stages.{partition}"),
            format!(
                "the data tree goes into partition '{name}', and the board's layout has no partition of that name"
            ),
        ));
    };
    let ext4_node = stages[&ext4];
    if need.size == Some(gaia_describe::PartitionSize::Fit) {
        if let Some(Lit::Int(given)) = g.nodes[ext4_node as usize].consts.get("size")
            && *given != 0
        {
            return Err(Error::at(
                &recipe.file,
                format!("stages.{ext4}"),
                format!(
                    "the data filesystem is given size {given}, and its partition '{name}' is sized from its contents in the board's layout (`size = \"fit\"`)"
                ),
            ));
        }
        if let Some(Lit::Int(given)) = g.nodes[ext4_node as usize].consts.get("margin")
            && *given != 0
        {
            return Err(Error::at(
                &recipe.file,
                format!("stages.{ext4}"),
                format!(
                    "the data filesystem is given margin {given}, and its partition '{name}' is sized from its contents in the board's layout: the board's `margin` is the one used"
                ),
            ));
        }
        let to_int = |size: Option<gaia_describe::SizeText>, field: &str| {
            i64::try_from(size.map_or(0, |s| s.0.0)).map_err(|_| {
                Error::at(
                    &board.file,
                    "partitions",
                    format!("partition '{name}': {field} is too large"),
                )
            })
        };
        let margin = to_int(need.margin, "margin")?;
        let max = to_int(need.max, "max")?;
        if names_size && max == 0 {
            return Err(Error::at(
                &board.file,
                "partitions",
                format!(
                    "partition '{name}' is sized from its contents, and {} names @data-size@ in its [generate.data]: give the partition a `max`, the most it may be, which is what @data-size@ is then",
                    generator_file.display()
                ),
            ));
        }
        g.set(ext4_node, "fit", Lit::Bool(true));
        g.set(ext4_node, "margin", Lit::Int(margin));
        if max != 0 {
            g.set(ext4_node, "max", Lit::Int(max));
            g.set(stages[stage], "data_size", Lit::Int(max));
        }
        return Ok(());
    }
    let Some(size) = need
        .size
        .and_then(gaia_describe::PartitionSize::bytes)
        .map(|s| s.0)
    else {
        return Err(Error::at(
            &board.file,
            "partitions",
            format!(
                "partition '{name}' has no size, and {} writes its contents ([generate.data]) for a partition of a known size: give it one",
                generator_file.display()
            ),
        ));
    };
    let size = i64::try_from(size).map_err(|_| {
        Error::at(
            &board.file,
            "partitions",
            format!("partition '{name}': size {size} is too large"),
        )
    })?;
    if let Some(Lit::Int(given)) = g.nodes[ext4_node as usize].consts.get("size")
        && *given != 0
        && *given != size
    {
        return Err(Error::at(
            &recipe.file,
            format!("stages.{ext4}"),
            format!(
                "the data filesystem is given size {given}, and its partition '{name}' is {size} bytes in the board's layout: the board's size is the one used"
            ),
        ));
    }
    g.set(ext4_node, "size", Lit::Int(size));
    g.set(stages[stage], "data_size", Lit::Int(size));
    Ok(())
}

/// A `[generate.image]` or `[generate.bundle]` as the step takes it.
fn runs_json(runs: &gaia_describe::GenerateImage) -> String {
    serde_json::json!({
        "fit": runs.fit,
        "args": runs.args,
        "verify": runs.verify,
        "signature": runs.signature,
        "verify_key_args": runs.verify_key_args,
        "extra_file_args": runs.extra_file_args,
        "tools": runs
            .tools
            .iter()
            .map(|(name, value)| {
                let program = value.split_once(':').map(|(_, p)| p).unwrap_or_default();
                (name.clone(), serde_json::Value::from(program))
            })
            .collect::<serde_json::Map<_, _>>(),
    })
    .to_string()
}

/// Builds the merged tree of extra boot files from the board's
/// `[boot].extra_files` and the image's `extra_boot_files` (product overrides
/// board by destination `to`, sorted deterministically by `to`), or `None`
/// when neither declares any.
fn extra_boot_files_tree(
    g: &mut Graph<'_>,
    at: &ImageIn<'_>,
    host_ports: &mut BTreeMap<String, String>,
    inputs: &mut BTreeMap<String, HostInput>,
) -> Result<Option<u32>, Error> {
    enum Owner<'a> {
        Board(&'a Path, &'a BTreeMap<String, Source>, &'a str),
        Product(&'a Path, &'a BTreeMap<String, Source>, &'a str),
    }
    let mut by_to: BTreeMap<String, (&gaia_describe::ExtraBootFile, Owner<'_>, String)> =
        BTreeMap::new();
    if let Some(boot) = &at.board.boot {
        for (idx, entry) in boot.extra_files.iter().enumerate() {
            by_to.insert(
                entry.to.clone(),
                (
                    entry,
                    Owner::Board(&at.board.file, &at.board.sources, &at.board.name),
                    format!("boot.extra_files[{idx}]"),
                ),
            );
        }
    }
    for (idx, entry) in at.image.extra_boot_files.iter().enumerate() {
        by_to.insert(
            entry.to.clone(),
            (
                entry,
                Owner::Product(at.product_file, &at.loaded.product.sources, at.product_name),
                format!("images[{}].extra_boot_files[{idx}]", at.index),
            ),
        );
    }
    if by_to.is_empty() {
        return Ok(None);
    }
    let image_name = &at.image.name;
    let mut layers = Vec::with_capacity(by_to.len());
    for (n, (to, (entry, owner, key))) in by_to.into_iter().enumerate() {
        let (file, sources, owner_prefix) = match owner {
            Owner::Board(file, sources, name) => (file, sources, name),
            Owner::Product(file, sources, name) => (file, sources, name),
        };
        let (src_node, from_path) = match &entry.from {
            gaia_describe::FileRef::Local { file: local } => {
                let file_name = local
                    .path()
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let node = g.add(
                    "gaia.source.input",
                    format!("{image_name}.extra-boot-file.{n}.input"),
                    file,
                    &format!("{key}.from.file"),
                )?;
                g.set(node, "path", Lit::Str(local.path().display().to_string()));
                g.set(node, "name", Lit::Str(file_name.clone()));
                (node, file_name)
            }
            gaia_describe::FileRef::InSource { source, path } => {
                let spec = sources.get(source).ok_or_else(|| {
                    Error::at(file, format!("{key}.from"), format!("no source `{source}`"))
                })?;
                let lock_name = format!("{owner_prefix}.{source}");
                let node = source_node(g, file, source, &lock_name, spec, at.lock, at.board)?;
                (node, path.clone())
            }
            other => {
                return Err(Error::at(
                    file,
                    format!("{key}.from"),
                    format!("unsupported extra boot file source {other:?}"),
                ));
            }
        };
        let place = g.add(
            "gaia.tree.place",
            format!("{image_name}.extra-boot-file.{n}"),
            file,
            &key,
        )?;
        g.set(place, "owner", Lit::Str(format!("extra-boot-file-{n}")));
        let out = g.first_output(src_node).unwrap_or("tree");
        g.edge((src_node, out), (place, "from"));
        let port = format!("{image_name}.extra-boot-file.{n}.placements");
        host_input(
            g,
            host_ports,
            inputs,
            &port,
            HostInput::Placements(gaia_types::Placements {
                entries: vec![gaia_types::Placement {
                    from: from_path,
                    to: format!("/{to}"),
                    mode: Some(0o644),
                    uid: 0,
                    gid: 0,
                }],
            }),
            (place, "placements"),
        )?;
        layers.push(place);
    }
    let merge = g.add(
        "gaia.tree.merge",
        format!("{image_name}.extra-boot-files"),
        at.product_file,
        &format!("images[{}].extra_boot_files", at.index),
    )?;
    for (n, layer) in layers.into_iter().enumerate() {
        g.edge((layer, "layer"), (merge, &format!("layers{n}")));
    }
    Ok(Some(merge))
}

/// An image with no OS: every component's install entries placed into one
/// tree (a component with none gives its whole build output), merged. What
/// a package of several components carries.
fn installed_tree(
    g: &mut Graph<'_>,
    at: &ImageIn<'_>,
    recipe: &str,
    setup: &Setup,
    host_ports: &mut BTreeMap<String, String>,
    inputs: &mut BTreeMap<String, HostInput>,
) -> Result<u32, Error> {
    let key = format!("images[{}]", at.index);
    if at.os.is_some() {
        return Err(Error::at(
            at.product_file,
            key,
            format!(
                "recipe {recipe} takes `installed`, the components placed with no OS; this image has an `os`, whose root is `build`"
            ),
        ));
    }
    let place_in = PlaceIn {
        image: at.image,
        board: at.board,
        lock: at.lock,
        setup,
    };
    let mut layers = Vec::new();
    for component in at.members {
        for (what, stated) in [
            ("generate", component.generate.is_some()),
            ("fragments", !component.fragments.is_empty()),
        ] {
            if stated {
                return Err(Error::at(
                    &component.file,
                    what,
                    format!(
                        "recipe {recipe} places the components with no OS, and {} states `{what}`, which only an OS's root takes",
                        component.name
                    ),
                ));
            }
        }
        let build = at
            .builds
            .iter()
            .find(|(name, _)| *name == component.name)
            .map(|(_, node)| *node);
        layers.extend(install_layers(
            g, &place_in, component, build, None, host_ports, inputs,
        )?);
    }
    if layers.is_empty() {
        return Err(Error::at(
            at.product_file,
            format!("{key}.components"),
            format!("recipe {recipe} takes `installed`, and no component installs anything"),
        ));
    }
    let merge = g.add(
        "gaia.tree.merge",
        format!("{}.installed", at.image.name),
        at.product_file,
        &format!("{key}.components"),
    )?;
    for (n, layer) in layers.into_iter().enumerate() {
        g.edge((layer, "layer"), (merge, &format!("layers{n}")));
    }
    Ok(merge)
}

/// A component's layers in the image: its install entries placed from
/// where each comes from, or, with none, its whole build output.
fn component_layers(
    g: &mut Graph<'_>,
    at: &OsIn<'_>,
    component: &Component,
    build: Option<u32>,
    host_ports: &mut BTreeMap<String, String>,
    inputs: &mut BTreeMap<String, HostInput>,
    fragments: &mut Vec<(String, u32)>,
) -> Result<Vec<u32>, Error> {
    let file = &component.file;
    let image = &at.image.name;
    // The generator runs for the image whether or not a file of its output
    // is installed: a recipe takes from it too.
    let generated = match &component.generate {
        Some(_) => Some(generate_node(g, at, component)?),
        None => None,
    };
    let place_in = PlaceIn {
        image: at.image,
        board: at.board,
        lock: at.lock,
        setup: at.setup,
    };
    let at = &place_in;
    // Each fragment alone, at its path, for the file it is a part of.
    for (n, fragment) in component.fragments.iter().enumerate() {
        let key = format!("fragments[{n}]");
        let Some((group, path)) = place_from(g, at, component, &fragment.from, &key)? else {
            return Err(Error::at(file, key, "a fragment is not a link"));
        };
        let tag = format!(".fragment{n}");
        let from = from_node(g, at, component, build, generated, &group, &tag)?;
        let place = g.add(
            "gaia.tree.place",
            format!("{image}.{}{tag}", component.name),
            file,
            &key,
        )?;
        g.set(place, "owner", Lit::Str(component.name.clone()));
        let out = g.first_output(from).unwrap_or("tree");
        g.edge((from, out), (place, "from"));
        let port = format!("{image}.{}{tag}.placements", component.name);
        host_input(
            g,
            host_ports,
            inputs,
            &port,
            HostInput::Placements(gaia_types::Placements {
                entries: vec![gaia_types::Placement {
                    from: path,
                    to: fragment.to.clone(),
                    mode: Some(0o644),
                    uid: 0,
                    gid: 0,
                }],
            }),
            (place, "placements"),
        )?;
        fragments.push((fragment.to.clone(), place));
    }
    install_layers(g, at, component, build, generated, host_ports, inputs)
}

/// A component's install entries as layers, each group placed from where
/// it comes from, and its links; with no entries, its whole build output.
fn install_layers(
    g: &mut Graph<'_>,
    at: &PlaceIn<'_>,
    component: &Component,
    build: Option<u32>,
    generated: Option<u32>,
    host_ports: &mut BTreeMap<String, String>,
    inputs: &mut BTreeMap<String, HostInput>,
) -> Result<Vec<u32>, Error> {
    let file = &component.file;
    let image = &at.image.name;
    if component.install.is_empty() {
        let Some(build) = build else {
            return Ok(Vec::new());
        };
        let layer = g.add(
            "gaia.tree.layer",
            format!("{image}.{}.layer", component.name),
            file,
            "build",
        )?;
        g.set(layer, "owner", Lit::Str(component.name.clone()));
        let out = g.first_output(build).unwrap_or("tree");
        g.edge((build, out), (layer, "tree"));
        return Ok(vec![layer]);
    }
    let mut groups: BTreeMap<PlaceFrom, Vec<gaia_types::Placement>> = BTreeMap::new();
    // Paths that are symbolic links: nothing is placed, a link is made.
    let mut links: Vec<(String, String)> = Vec::new();
    for (n, install) in component.install.iter().enumerate() {
        let key = format!("install[{n}]");
        let Some((group, from)) = place_from(g, at, component, &install.from, &key)? else {
            if let InstallFrom::Link(target) = &install.from {
                links.push((install.to.clone(), target.clone()));
            }
            continue;
        };
        let id = |name: &Option<String>, what: &str| -> Result<u32, Error> {
            match name.as_deref() {
                None | Some("root") => Ok(0),
                Some(text) => text.parse().map_err(|_| {
                    Error::at(
                        file,
                        format!("{key}.{what}"),
                        format!(
                            "`{text}` is not root or a number; other names get ids when accounts are wired"
                        ),
                    )
                }),
            }
        };
        groups
            .entry(group)
            .or_default()
            .push(gaia_types::Placement {
                from,
                to: install.to.clone(),
                mode: install.mode.map(|m| m.0),
                uid: id(&install.owner, "owner")?,
                gid: id(&install.group, "group")?,
            });
    }
    let mut layers = Vec::new();
    for (k, (group, placements)) in groups.into_iter().enumerate() {
        let from = from_node(g, at, component, build, generated, &group, "")?;
        let place = g.add(
            "gaia.tree.place",
            format!("{image}.{}.place{k}", component.name),
            file,
            "install",
        )?;
        g.set(place, "owner", Lit::Str(component.name.clone()));
        let out = g.first_output(from).unwrap_or("tree");
        g.edge((from, out), (place, "from"));
        let port = format!("{image}.{}.placements{k}", component.name);
        host_input(
            g,
            host_ports,
            inputs,
            &port,
            HostInput::Placements(gaia_types::Placements {
                entries: placements,
            }),
            (place, "placements"),
        )?;
        layers.push(place);
    }
    if !links.is_empty() {
        let node = g.add(
            "gaia.tree.links",
            format!("{image}.{}.links", component.name),
            file,
            "install",
        )?;
        g.set(node, "owner", Lit::Str(component.name.clone()));
        g.set(
            node,
            "links",
            Lit::Str(serde_json::to_string(&links).unwrap_or_default()),
        );
        layers.push(node);
    }
    Ok(layers)
}

/// Where an install's or a fragment's `from` (at `key`) is placed from,
/// and its path there; `None` for a link.
fn place_from(
    g: &mut Graph<'_>,
    at: &PlaceIn<'_>,
    component: &Component,
    from: &InstallFrom,
    key: &str,
) -> Result<Option<(PlaceFrom, String)>, Error> {
    let file = &component.file;
    let dir = file.parent().unwrap_or(Path::new("/")).to_path_buf();
    let found = match from {
        InstallFrom::Link(_) => return Ok(None),
        InstallFrom::Built(path) => (PlaceFrom::Built, path.clone()),
        InstallFrom::File(FileRef::InSource { source, path }) => {
            (PlaceFrom::Source(source.clone()), path.clone())
        }
        InstallFrom::File(FileRef::Input { name }) => {
            if !at.setup.inputs.contains_key(name) {
                return Err(Error::at(
                    file,
                    format!("{key}.from.input"),
                    format!(
                        "the named input `{name}` is not given; give it with --input {name}=<path>"
                    ),
                ));
            }
            g.used_inputs.insert(name.clone());
            (PlaceFrom::Input(name.clone()), name.clone())
        }
        InstallFrom::File(FileRef::Generated { path }) => (PlaceFrom::Generated, path.clone()),
        InstallFrom::File(FileRef::Description { name }) => {
            if !at.board.descriptions.contains_key(name) {
                let known: Vec<&str> = at.board.descriptions.keys().map(String::as_str).collect();
                return Err(Error::at(
                    file,
                    format!("{key}.from.description"),
                    format!(
                        "{} installs the board's description `{name}`, and the board {} ({}) states none of that name under [descriptions]{}",
                        component.name,
                        at.board.name,
                        at.board.file.display(),
                        if known.is_empty() {
                            String::new()
                        } else {
                            format!("; it has {}", known.join(", "))
                        }
                    ),
                ));
            }
            (PlaceFrom::Description(name.clone()), name.clone())
        }
        InstallFrom::File(FileRef::Local { file: local }) => {
            let inside = local.path().strip_prefix(&dir).map_err(|_| {
                Error::at(
                    file,
                    format!("{key}.from"),
                    format!(
                        "{} is outside the component's directory",
                        local.path().display()
                    ),
                )
            })?;
            (PlaceFrom::Beside, inside.display().to_string())
        }
    };
    Ok(Some(found))
}

/// The node a group of entries is placed from. `tag` tells its nodes
/// apart from another group's of the same kind.
fn from_node(
    g: &mut Graph<'_>,
    at: &PlaceIn<'_>,
    component: &Component,
    build: Option<u32>,
    generated: Option<u32>,
    group: &PlaceFrom,
    tag: &str,
) -> Result<u32, Error> {
    let file = &component.file;
    let image = &at.image.name;
    let dir = file.parent().unwrap_or(Path::new("/")).to_path_buf();
    let node =
        match group {
            PlaceFrom::Built => build.ok_or_else(|| {
                Error::at(
                    file,
                    "install",
                    "an entry is placed from the build's output, and the component has no build",
                )
            })?,
            PlaceFrom::Beside => {
                let node = g.add(
                    "gaia.source.path",
                    format!("{image}.{}{tag}.files", component.name),
                    file,
                    "install",
                )?;
                g.set(node, "path", Lit::Str(dir.display().to_string()));
                node
            }
            PlaceFrom::Source(name) => {
                let source = component.sources.get(name).ok_or_else(|| {
                    Error::at(file, "install", format!("no source named `{name}`"))
                })?;
                component_source(g, component, name, source, at.lock, at.board)?
            }
            PlaceFrom::Input(name) => {
                let path = at.setup.inputs.get(name).ok_or_else(|| {
                    Error::at(file, "install", format!("no input named `{name}`"))
                })?;
                let node = g.add(
                    "gaia.source.input",
                    format!("{image}.{}{tag}.input.{name}", component.name),
                    file,
                    "install",
                )?;
                g.set(node, "path", Lit::Str(path.display().to_string()));
                g.set(node, "name", Lit::Str(name.clone()));
                node
            }
            PlaceFrom::Generated => generated.ok_or_else(|| {
                Error::at(
                    file,
                    "install",
                    "names a generated file, but there is no [generate]",
                )
            })?,
            PlaceFrom::Description(name) => {
                let described = at.board.descriptions.get(name).ok_or_else(|| {
                    Error::at(file, "install", format!("no description named `{name}`"))
                })?;
                let node = g.add(
                    "gaia.source.input",
                    format!("{image}.{}{tag}.description.{name}", component.name),
                    &at.board.file,
                    &format!("descriptions.{name}"),
                )?;
                g.set(
                    node,
                    "path",
                    Lit::Str(described.path().display().to_string()),
                );
                g.set(node, "name", Lit::Str(name.clone()));
                node
            }
        };
    Ok(node)
}

/// A constant, said with its type.
fn shown(value: &Lit) -> String {
    match value {
        Lit::Str(v) => format!("the string {v:?}"),
        Lit::Int(v) => format!("the int {v}"),
        Lit::Float(v) => format!("the number {v}"),
        Lit::Bool(v) => format!("the bool {v}"),
        Lit::List(_) => "a list".into(),
        _ => "another kind of value".into(),
    }
}

/// A setting as a constant.
fn literal(value: &toml::Value) -> Result<Lit, String> {
    Ok(match value {
        toml::Value::Boolean(v) => Lit::Bool(*v),
        toml::Value::Integer(v) => Lit::Int(*v),
        toml::Value::Float(v) => Lit::Float(*v),
        toml::Value::String(v) => Lit::Str(v.clone()),
        toml::Value::Array(items) => {
            Lit::List(items.iter().map(literal).collect::<Result<_, _>>()?)
        }
        _ => return Err("a setting is a bool, int, float, string or list".into()),
    })
}

/// The node that gives the OS build its input `name`, made once per
/// image's OS (by where it is from) and kept in `os_inputs`.
fn os_input_node(
    g: &mut Graph<'_>,
    at: &OsIn<'_>,
    file: &Path,
    key: &str,
    name: &str,
    input: &InputFrom,
    os_inputs: &mut BTreeMap<String, u32>,
) -> Result<u32, Error> {
    let (once, node) = match input {
        InputFrom::Patched { base, patches } => {
            let once = format!("patched:{name}");
            match os_inputs.get(&once) {
                Some(&node) => (once, node),
                None => {
                    let (base_name, base_from) = &**base;
                    let base_node =
                        os_input_node(g, at, file, key, base_name, base_from, os_inputs)?;
                    let node = g.add(
                        "gaia.source.patch",
                        format!("{}.os.{name}", at.image.name),
                        file,
                        key,
                    )?;
                    let out = g.first_output(base_node).unwrap_or("tree");
                    g.edge((base_node, out), (node, "source"));
                    let mut paths = Vec::new();
                    for (n, (tree_name, tree, path)) in patches.iter().enumerate() {
                        let from = os_input_node(g, at, file, key, tree_name, tree, os_inputs)?;
                        let out = g.first_output(from).unwrap_or("tree");
                        g.edge((from, out), (node, &format!("patches{n}")));
                        paths.push(path.clone());
                    }
                    g.set(
                        node,
                        "paths",
                        Lit::Str(serde_json::to_string(&paths).unwrap_or_default()),
                    );
                    (once, node)
                }
            }
        }
        InputFrom::Overlaid {
            base,
            overlay,
            path,
            keep,
            note,
        } => {
            let once = format!("overlaid:{name}");
            match os_inputs.get(&once) {
                Some(&node) => (once, node),
                None => {
                    let (base_name, base_from) = &**base;
                    let base_node =
                        os_input_node(g, at, file, key, base_name, base_from, os_inputs)?;
                    let (overlay_name, overlay_from) = &**overlay;
                    let overlay_node =
                        os_input_node(g, at, file, key, overlay_name, overlay_from, os_inputs)?;
                    let node = g.add(
                        "gaia.source.overlay",
                        format!("{}.os.{name}", at.image.name),
                        file,
                        key,
                    )?;
                    let out = g.first_output(base_node).unwrap_or("tree");
                    g.edge((base_node, out), (node, "source"));
                    let out = g.first_output(overlay_node).unwrap_or("tree");
                    g.edge((overlay_node, out), (node, "overlay"));
                    g.set(node, "path", Lit::Str(path.clone()));
                    g.set(node, "keep", Lit::Str(keep.clone()));
                    g.notes.push(note.clone());
                    (once, node)
                }
            }
        }
        InputFrom::Source {
            file: described,
            name: source_name,
            source,
        } => {
            let once = format!("source:{name}");
            match os_inputs.get(&once) {
                Some(&node) => (once, node),
                None => {
                    let node =
                        source_node(g, described, source_name, name, source, at.lock, at.board)?;
                    (once, node)
                }
            }
        }
        InputFrom::Picked {
            file: described,
            name: source_name,
            source,
            lock_name,
            path,
        } => {
            let once = format!("picked:{lock_name}:{path}");
            match os_inputs.get(&once) {
                Some(&node) => (once, node),
                None => {
                    let from = source_node(
                        g,
                        described,
                        source_name,
                        lock_name,
                        source,
                        at.lock,
                        at.board,
                    )?;
                    let node = g.add(
                        "gaia.tree.pick",
                        format!("{}.os.{name}", at.image.name),
                        described,
                        "requires.kernel_contract",
                    )?;
                    g.set(node, "path", Lit::Str(path.clone()));
                    let out = g.first_output(from).unwrap_or("tree");
                    g.edge((from, out), (node, "tree"));
                    (once, node)
                }
            }
        }
        InputFrom::File(path) => {
            let once = format!("file:{}", path.display());
            match os_inputs.get(&once) {
                Some(&node) => (once, node),
                None => {
                    let node = g.add(
                        "gaia.source.input",
                        format!("{}.os.{name}", at.image.name),
                        file,
                        key,
                    )?;
                    g.set(node, "path", Lit::Str(path.display().to_string()));
                    g.set(
                        node,
                        "name",
                        Lit::Str(
                            path.file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                        ),
                    );
                    (once, node)
                }
            }
        }
        InputFrom::Text {
            name: file_name,
            text,
        } => {
            let once = format!("text:{file_name}");
            match os_inputs.get(&once) {
                Some(&node) => (once, node),
                None => {
                    let node = g.add(
                        "gaia.source.text",
                        format!("{}.os.{name}", at.image.name),
                        file,
                        key,
                    )?;
                    g.set(node, "text", Lit::Str((*text).to_string()));
                    g.set(node, "name", Lit::Str((*file_name).to_string()));
                    (once, node)
                }
            }
        }
        InputFrom::Dir(dir) => {
            let once = format!("dir:{}", dir.display());
            match os_inputs.get(&once) {
                Some(&node) => (once, node),
                None => {
                    let node = g.add(
                        "gaia.source.path",
                        format!("{}.os.{name}", at.image.name),
                        file,
                        key,
                    )?;
                    g.set(node, "path", Lit::Str(dir.display().to_string()));
                    (once, node)
                }
            }
        }
    };
    os_inputs.insert(once, node);
    Ok(node)
}
