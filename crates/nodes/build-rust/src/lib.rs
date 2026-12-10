//! `gaia.build.rust`: a Rust package built from its source tree, in a
//! pinned glibc image, through bubblewrap.
//!
//! - **Sandboxed:** cargo and rustc run by [`gaia_sandbox`], with the image's
//!   root filesystem (`root`, a pulled image tree) as the root. Nothing of
//!   the host is there but what is bound: the toolchain at `/toolchain`,
//!   the source at `/src` and the vendored crates at `/vendor` (all
//!   read-only), and the step's directory at `/build`, the only writable
//!   path (cargo's home, its target directory and `out`). The network is off.
//! - **Pinned toolchain:** a stored sysroot (`gaia.build.rust.toolchain`,
//!   made from a Rust release's official files that the lock pins), bound
//!   read-only. Its digest is in the key, and `rustc -vV` and `cargo -V`, run
//!   in the same sandbox, with it. Nothing of the build machine's Rust
//!   (`rustup`, `~/.cargo`, `PATH`) is used.
//! - **Offline:** `--locked --offline`, with crates.io dependencies taken
//!   from the vendored tree (what `cargo vendor` writes, checked against
//!   `Cargo.lock`). Nothing is fetched.
//! - **Reproducible:** the paths the build sees are fixed inside the sandbox
//!   (`/src`, `/vendor`, `/cargo`), and `SOURCE_DATE_EPOCH` is 0, so the same
//!   inputs give the same bytes in any store.
//! - **Lean by default:** the release profile, symbols stripped. For
//!   `*-musl` and bare-metal targets the link is the toolchain's own
//!   `rust-lld`, with identical code folded (`--icf=all`); unused sections
//!   are dropped as rustc always asks.
//!
//! The outputs are the package's binaries (`bin/<name>`) and its shared
//! and static libraries (`lib/<name>`), as one tree for placing and as
//! artifacts.

mod group;
mod split;
mod toolchain;
mod vendor;
pub mod warm;

pub use toolchain::{lay_out, sysroot_of};
pub use vendor::vendor;

use daedalus::prelude::*;
use gaia_sandbox::Sandbox;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store, Stream, Work};
use gaia_types::{Artifact, ArtifactKind, Tree};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const NAME: &str = "gaia.build.rust";
/// What names a dev build's warm cargo target (`warm`): its key without
/// the source.
const DEV_TARGET: &str = "gaia.build.rust.dev-target";
/// The probe that reads a tool's version inside the sandbox.
const PROBE: &str = "gaia.build.rust.version";
/// Changes when how the build is run changes.
/// 3: a profile, and the target's own flags added to the source's.
/// 4: the toolchain a stored sysroot, its digest in the key.
const RECIPE_VERSION: u32 = 4;

/// Where the sandbox binds each input and the writable step directory.
const TOOLCHAIN: &str = "/toolchain";
const SOURCE: &str = "/src";
const VENDOR: &str = "/vendor";
const BUILD: &str = "/build";
const PATH_IN_SANDBOX: &str = "/toolchain/bin:/usr/bin:/bin";
/// Where a build's own tools are bound, and `PATH` with them.
const TOOLS: &str = "/tools";
const PATH_WITH_TOOLS: &str = "/toolchain/bin:/tools/bin:/tools:/usr/bin:/bin";

/// Effective linker, ICF, and strip settings for one Rust build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkOptions {
    /// `CARGO_TARGET_<TRIPLE>_LINKER`, when set (`None` leaves Cargo/rustc's default).
    pub linker: Option<String>,
    /// `-Clink-arg=--icf=<mode>` (`Some("all" | "safe")`, or `None` when disabled).
    pub icf: Option<&'static str>,
    /// `CARGO_PROFILE_<P>_STRIP`: `"none"`, `"debuginfo"`, or `"symbols"`.
    pub strip: &'static str,
}

impl LinkOptions {
    /// Resolves the optional plain `linker`, `icf`, and `strip` knobs for `triple`.
    ///
    /// - `linker`: unset/empty uses `rust-lld` for `*-musl` and `*-none` targets
    ///   (Cargo's default otherwise); `"none"` leaves `CARGO_TARGET_*_LINKER` unset;
    ///   any other program name/path sets it directly.
    /// - `icf`: unset/empty uses `"all"` when the effective linker is `rust-lld`
    ///   and `"none"` otherwise; explicit values are `"all"`, `"safe"`, or `"none"`.
    /// - `strip`: unset/empty uses `"symbols"` (lean default); explicit values are
    ///   `"none"`, `"debuginfo"`, or `"symbols"`.
    pub fn resolve(
        triple: &str,
        linker: Option<&str>,
        icf: Option<&str>,
        strip: Option<&str>,
    ) -> Result<Self, String> {
        let lld_default = triple.contains("-musl") || triple.contains("-none");
        let linker = match linker.map(str::trim).filter(|s| !s.is_empty()) {
            None => lld_default.then(|| "rust-lld".to_string()),
            Some("none") => None,
            Some(other) => {
                let bad = other.starts_with('-')
                    || other
                        .bytes()
                        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control());
                if bad {
                    return Err(format!(
                        "linker `{other}` is not a program name or path (use e.g. `rust-lld`, `none`, or a linker path)"
                    ));
                }
                Some(other.to_string())
            }
        };
        let icf = match icf.map(str::trim).filter(|s| !s.is_empty()) {
            None => (linker.as_deref() == Some("rust-lld")).then_some("all"),
            Some("all") => Some("all"),
            Some("safe") => Some("safe"),
            Some("none") => None,
            Some(other) => {
                return Err(format!("icf `{other}`: use all, safe or none"));
            }
        };
        let strip = match strip.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("symbols") => "symbols",
            Some("debuginfo") => "debuginfo",
            Some("none") => "none",
            Some(other) => {
                return Err(format!("strip `{other}`: use none, debuginfo or symbols"));
            }
        };
        Ok(Self { linker, icf, strip })
    }
}

/// Builds `package` from `source` for `triple` (tuned for `cpu`, when not
/// empty), with `features` (names separated by spaces or commas, as cargo
/// takes them; text, since a graph sets it as a constant), in the image
/// `root` (a stored root filesystem tree), with the toolchain `toolchain`
/// (a stored sysroot, bound read-only) and the crates in
/// `vendor`. `bwrap` is the bubblewrap program that runs every tool.
///
/// `cc` and `env` are for a crate that compiles C: the image `root` carries
/// the C compiler, `cc` names a directory of per-target compiler programs
/// (in the source, at `/src/...`, or in the image), and `env` sets what that
/// compiler needs (a cache directory under `/build`, say). Both are in the
/// key through the sandbox's environment.
///
/// `tools` is a tree of programs the build needs and the image lacks (a C
/// compiler for the target, say), bound read-only at `/tools`, with
/// `/tools/bin` and `/tools` on `PATH` after the toolchain. It is in the key.
///
/// `dev` is the dev build's warm root (`gaia build --dev-reuse`: the
/// directory under which each identity's kept cargo target is, see
/// [`warm`]); empty or absent in a clean build, which starts from an empty
/// target as always. A dev build's key says so, so its output is never a
/// clean build's.
///
/// `linker`, `icf`, and `strip` are optional plain knobs overriding the lean
/// defaults (`rust-lld` + `--icf=all` on musl/bare-metal targets, and
/// `strip = "symbols"`): see [`LinkOptions::resolve`].
///
/// `build_std` (space- or comma-separated crate names such as `"core,alloc"`,
/// text until Daedalus decodes list constants under outside block X7) passes
/// `-Z build-std=...` for targets that compile standard-library crates from
/// source. `ignore_rust_version` passes `--ignore-rust-version` when `true`.
/// Both default to empty/`false` so legacy builds and step keys are unchanged.
///
/// `features` goes back to a list (`Vec<String>`) when Daedalus decodes list
/// constants (outside block X7, `docs/design.md`).
#[node(
    id = "gaia.build.rust",
    inputs(
        store,
        bwrap,
        root,
        toolchain,
        source,
        vendor,
        package,
        features,
        profile,
        triple,
        cpu,
        cc,
        env,
        tools,
        dev,
        linker,
        icf,
        strip,
        build_std,
        ignore_rust_version
    ),
    outputs(tree, artifacts)
)]
#[allow(clippy::too_many_arguments)]
pub fn build_rust(
    store: &str,
    bwrap: &str,
    root: Tree,
    toolchain: Tree,
    source: Tree,
    vendor: Tree,
    package: &str,
    features: Option<&String>,
    profile: Option<&String>,
    triple: &str,
    cpu: Option<&String>,
    cc: Option<&String>,
    env: Option<&String>,
    tools: Option<&Tree>,
    dev: Option<&String>,
    linker: Option<&String>,
    icf: Option<&String>,
    strip: Option<&String>,
    build_std: Option<&String>,
    ignore_rust_version: Option<&bool>,
    cx: &Ctx,
) -> Result<(Tree, Vec<Artifact>), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |message: String| StepError::body(NAME, message);
    let dir_of = |tree: &Tree, what: &str| {
        let object = tree
            .object
            .object_ref()
            .ok_or_else(|| fail(format!("the {what} is not in the store")))?;
        Ok::<_, StepError>((object.digest, store.path(&object)))
    };
    // One package, or a sorted list of them (a group): checked first.
    let names = group::names(package).map_err(fail)?;
    let link = LinkOptions::resolve(
        triple,
        linker.map(String::as_str),
        icf.map(String::as_str),
        strip.map(String::as_str),
    )
    .map_err(fail)?;
    let build_std =
        group::build_std_crates(build_std.map(String::as_str).unwrap_or_default()).map_err(fail)?;
    let ignore_rust_version = ignore_rust_version.copied().unwrap_or(false);
    // The component's own variables, one `NAME=value` a line. Checked first:
    // a bad line is the description's error, not a build's.
    let mut component_env: Vec<(String, String)> = Vec::new();
    for line in env.map(String::as_str).unwrap_or_default().lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            return Err(fail(format!("env line `{line}` is not NAME=value")));
        };
        let reserved = ["PATH", "CARGO_HOME", "SOURCE_DATE_EPOCH", "RUSTFLAGS"];
        let valid = !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !reserved.contains(&name)
            && !name.starts_with("CARGO_ENCODED_");
        if !valid {
            return Err(fail(format!(
                "env name `{name}` is not one a component sets: letters, digits and _, and not {}",
                reserved.join(", ")
            )));
        }
        component_env.push((name.to_string(), value.to_string()));
    }
    let (root_digest, root_dir) = dir_of(&root, "image")?;
    let (toolchain_digest, toolchain_dir) = dir_of(&toolchain, "toolchain")?;
    let (source_digest, source_dir) = dir_of(&source, "source")?;
    let (vendor_digest, vendor_dir) = dir_of(&vendor, "vendored crates tree")?;
    if !source_dir.join("Cargo.lock").is_file() {
        return Err(fail(
            "the source has no Cargo.lock; the build is locked".into(),
        ));
    }
    // What every tool of this build sees: the image, the toolchain and the
    // inputs. The writable step directory is added for the build itself.
    // The source is bound at /src: the stored tree, or in a dev build the
    // warm directory's copy of it (the same mount point, so the same key).
    let base_with = |source: PathBuf| {
        Sandbox::new(bwrap, root_dir.clone())
            .input(toolchain_dir.clone(), TOOLCHAIN)
            .input(source, SOURCE)
            .input(vendor_dir.clone(), VENDOR)
    };
    let base = base_with(source_dir.clone());
    // A tool's version, read by a step of its own in the sandbox.
    let probe = |program: &str, arg: &str| -> Result<String, StepError> {
        let key = base
            .key(
                KeyBuilder::new(PROBE, 2)
                    .config("program", program)
                    .config("arg", arg)
                    .input("image", root_digest)
                    .input("toolchain", toolchain_digest),
            )
            .finish();
        let made = Step::new(&store, cx, PROBE, key).look_up_or_make(
            &[("version", Path::new("version"))],
            |work| {
                let tool = base
                    .tool(&format!("{TOOLCHAIN}/bin/{program}"))
                    .map_err(|e| fail(format!("{program}: {e}")))?
                    .arg(arg);
                let output = work.run(&tool)?;
                std::fs::write(work.dir().join("version"), output.stdout_tail.join("\n"))
                    .map_err(|e| fail(format!("{program} version: {e}")))
            },
        )?;
        std::fs::read_to_string(store.path(&made.outputs["version"]))
            .map_err(|e| fail(format!("{program} version: {e}")))
    };
    let rustc = probe("rustc", "-vV")?;
    let cargo = probe("cargo", "-V")?;
    let cpu = cpu.map(String::as_str).unwrap_or_default();
    // Cargo's name for the profile, and its directory under `target/`.
    let profile = match profile.map(String::as_str).unwrap_or_default() {
        "" | "release" => "release",
        other => other,
    };
    if !profile
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(fail(format!("`{profile}` is not a cargo profile name")));
    }
    let mut features: Vec<&str> = features
        .map(String::as_str)
        .unwrap_or_default()
        .split([' ', ','])
        .filter(|f| !f.is_empty())
        .collect();
    features.sort();
    features.dedup();
    let mut flags = vec![format!("--remap-path-prefix={BUILD}/cargo-home=/cargo")];
    if !cpu.is_empty() {
        flags.push(format!("-Ctarget-cpu={cpu}"));
    }
    if let Some(mode) = link.icf {
        flags.push(format!("-Clink-arg=--icf={mode}"));
    }
    // The target's own variables: cargo joins a list from the environment
    // to the one in the source's `.cargo/config.toml`, where `RUSTFLAGS`
    // would replace it. So the source's flags for its target stay.
    let target_var = |what: &str| {
        format!(
            "CARGO_TARGET_{}_{what}",
            triple.to_ascii_uppercase().replace(['-', '.'], "_")
        )
    };
    let tools = match tools {
        Some(tree) => Some(dir_of(tree, "tools tree")?),
        None => None,
    };
    let dress = |base: Sandbox| -> Result<Sandbox, StepError> {
        let mut sandbox = match &tools {
            Some((_, dir)) => base.input(dir.clone(), TOOLS).env("PATH", PATH_WITH_TOOLS),
            None => base.env("PATH", PATH_IN_SANDBOX),
        };
        sandbox = sandbox
            .env("CARGO_HOME", format!("{BUILD}/cargo-home"))
            .env(target_var("RUSTFLAGS"), flags.join(" "))
            .env(
                format!(
                    "CARGO_PROFILE_{}_STRIP",
                    profile.to_ascii_uppercase().replace('-', "_")
                ),
                link.strip,
            )
            .env("CARGO_INCREMENTAL", "0")
            .env("CARGO_TERM_COLOR", "never")
            .env("SOURCE_DATE_EPOCH", "0")
            .cwd(SOURCE);
        if let Some(program) = &link.linker {
            sandbox = sandbox.env(target_var("LINKER"), program.as_str());
        }
        // A crate that compiles C (through the `cc` crate) finds its compiler by
        // target: `cc` is a directory in the sandbox holding one program per
        // target, named for the triple (and `<triple>-ar`, when there is one).
        if let Some(dir) = cc.map(String::as_str).filter(|dir| !dir.is_empty()) {
            if !dir.starts_with('/') {
                return Err(fail(format!(
                    "cc `{dir}` is not a path inside the sandbox: the source is at {SOURCE}"
                )));
            }
            let name = triple.replace(['-', '.'], "_");
            let dir = dir.trim_end_matches('/');
            sandbox = sandbox.env(format!("CC_{name}"), format!("{dir}/{triple}"));
            let ar = Path::new(dir)
                .strip_prefix(SOURCE)
                .ok()
                .map(|inside| source_dir.join(inside).join(format!("{triple}-ar")));
            if ar.is_some_and(|ar| ar.is_file()) {
                sandbox = sandbox.env(format!("AR_{name}"), format!("{dir}/{triple}-ar"));
            }
        }
        for (name, value) in &component_env {
            sandbox = sandbox.env(name, value);
        }
        Ok(sandbox)
    };
    let sandbox = dress(base.clone())?;
    let dev = dev.map(String::as_str).filter(|dev| !dev.is_empty());
    // `source-profile <root>`: a dev build that keeps the source's profile
    // (`--dev-reuse --verify`, whose comparison with a clean build checks
    // the reuse alone). A bare root: the dev profile too.
    let (dev, dev_profile) = match dev {
        Some(value) => match value.strip_prefix(warm::SOURCE_PROFILE) {
            Some(root) => (Some(root), false),
            None => (Some(value), true),
        },
        None => (None, false),
    };
    let profile_text = if dev_profile {
        warm::DEV_PROFILE_TEXT
    } else {
        "the source's"
    };
    // A build with no tools has the key it always had. The dev build's
    // warm directory is named by the same key without the source.
    let keyed = |kind: &str, version: u32, source: bool| {
        let mut key = KeyBuilder::new(kind, version)
            .config("rustc", &rustc)
            .config("cargo", &cargo)
            .config("package", package)
            .config("profile", profile)
            .config("features", features.join(","))
            .config("triple", triple)
            .config("cpu", cpu)
            .input("image", root_digest)
            .input("toolchain", toolchain_digest)
            .input("vendor", vendor_digest);
        if source {
            key = key.input("source", source_digest);
        }
        if let Some((digest, _)) = &tools {
            key = key.input("tools", *digest);
        }
        if !build_std.is_empty() {
            key = key.config("build_std", build_std.join(","));
        }
        if ignore_rust_version {
            key = key.config("ignore_rust_version", "1");
        }
        sandbox.key(key)
    };
    let key = match dev {
        None => keyed(NAME, RECIPE_VERSION, true).finish(),
        Some(_) => keyed(NAME, RECIPE_VERSION, true)
            .config("build", format!("dev-reuse {}", warm::VERSION))
            .config("dev-profile", profile_text)
            .finish(),
    };
    let warm = match dev {
        None => None,
        Some(root) => {
            let mut identity = keyed(DEV_TARGET, warm::VERSION, false).finish().0.hex();
            if !dev_profile {
                identity.push_str("-source-profile");
            }
            Some((PathBuf::from(root), identity))
        }
    };
    let manifest = format!("{SOURCE}/Cargo.toml");
    let target_dir = format!("{BUILD}/target");
    let cargo = format!("{TOOLCHAIN}/bin/cargo");
    let cargo_build = |work: &mut Work<'_>,
                       sandbox: &Sandbox,
                       build: &Path,
                       target: &Path|
     -> Result<(), StepError> {
        let build = build.to_path_buf();
        let home = build.join("cargo-home");
        let out = build.join("out");
        for dir in [&home, &out] {
            std::fs::create_dir_all(dir).map_err(|e| fail(format!("{}: {e}", dir.display())))?;
        }
        std::fs::write(home.join("config.toml"), vendor_config(&vendor_dir))
            .map_err(|e| fail(format!("cargo config: {e}")))?;
        let profile_dir = target.join(triple).join(profile);
        let build_with = |packages: &[&str]| {
            group::build_args(
                profile,
                triple,
                packages,
                &features,
                &manifest,
                &target_dir,
                &build_std,
                ignore_rust_version,
            )
        };
        if let [only] = names[..] {
            sandboxed(work, sandbox, &build, &cargo, &build_with(&[only]))?;
            collect(&profile_dir, &out)?;
            return Ok(());
        }
        // Several packages: one cargo run when no crate changes its
        // features, else one run per package in the same target directory.
        let metadata = sandboxed(
            work,
            sandbox,
            &build,
            &cargo,
            &cargo_metadata_args(&manifest),
        )?;
        match merge_refusal(
            work, sandbox, &build, &cargo, &names, triple, &manifest, &features,
        )? {
            None => {
                sandboxed(work, sandbox, &build, &cargo, &build_with(&names))?;
            }
            Some(why) => {
                eprintln!(
                    "gaia.build.rust: {} built one package at a time, not in one cargo run: {why}",
                    names.join(", ")
                );
                for package in &names {
                    sandboxed(work, sandbox, &build, &cargo, &build_with(&[*package]))?;
                }
            }
        }
        for package in &names {
            let files = group::built_files(&metadata, package).map_err(fail)?;
            collect_package(&profile_dir, &out.join(package), &files)?;
        }
        std::fs::create_dir_all(&out).map_err(|e| fail(format!("{}: {e}", out.display())))
    };
    let made =
        Step::new(&store, cx, NAME, key).look_up_or_make(&[("out", Path::new("out"))], |work| {
            // A dev build: the warm directory's copy of the source at /src,
            // and its kept target bound where the target is, so cargo sees
            // the paths a clean build has. It stays on the disk it is kept
            // on, whatever the step's own directory is.
            let build = work.dir().to_path_buf();
            match &warm {
                None => cargo_build(work, &sandbox, &build, &build.join("target")),
                Some((root, identity)) => {
                    let held = warm::Warm::open(root, identity).map_err(|e| fail(e.to_string()))?;
                    let (copy, written) = held
                        .source(&source_dir)
                        .map_err(|e| fail(format!("the dev copy of the source: {e}")))?;
                    eprintln!(
                        "gaia.build.rust: dev reuse: {} ({written} source files changed since its last build)",
                        root.join(identity).display()
                    );
                    let target = held.target();
                    for dir in [&target, &build.join("target")] {
                        std::fs::create_dir_all(dir)
                            .map_err(|e| fail(format!("{}: {e}", dir.display())))?;
                    }
                    let mut dev = dress(base_with(copy))?.bind(&target, target_dir.clone());
                    if dev_profile {
                        for (name, value) in warm::dev_profile(profile) {
                            dev = dev.env(name, value);
                        }
                    }
                    eprintln!(
                        "gaia.build.rust: dev profile: `{profile}` with {profile_text} settings (a clean build ships it as the source sets it)"
                    );
                    cargo_build(work, &dev, &build, &target)
                }
            }
        })?;
    let out = made.outputs["out"];
    let out_dir = store.path(&out);
    let mut artifacts = Vec::new();
    if let [only] = names[..] {
        artifacts = artifacts_in(&store, &out_dir)?;
        if artifacts.is_empty() {
            return Err(fail(format!(
                "{only} built no binary or library for {triple}"
            )));
        }
    } else {
        for package in &names {
            let found = artifacts_in(&store, &out_dir.join(package))?;
            if found.is_empty() {
                return Err(fail(format!(
                    "{package} built no binary or library for {triple}"
                )));
            }
            artifacts.extend(found);
        }
    }
    Ok((
        Tree {
            object: out.into(),
            entries: Vec::new(),
        },
        artifacts,
    ))
}

/// Runs `program` (cargo) in the sandbox with `args`, the build directory
/// writable, and returns what it printed on its standard output, a line at
/// a time. Its standard error is the run log's.
fn sandboxed(
    work: &mut Work<'_>,
    sandbox: &Sandbox,
    build: &Path,
    program: &str,
    args: &[String],
) -> Result<String, StepError> {
    let captured = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&captured);
    let tool = sandbox
        .clone()
        .output(build, BUILD)
        .tool(program)
        .map_err(|e| StepError::body(NAME, format!("the sandbox: {e}")))?
        .args(args)
        .on_line(move |stream, line| {
            if let Stream::Stdout = stream {
                let mut text = sink.lock().unwrap_or_else(|e| e.into_inner());
                text.push_str(line);
                text.push('\n');
            }
        });
    work.run(&tool)?;
    let text = captured.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(text)
}

/// `cargo metadata` for the packages' own targets: no dependencies, so it
/// needs no crate and gives the same answer in any build.
fn cargo_metadata_args(manifest: &str) -> Vec<String> {
    [
        "metadata",
        "--format-version",
        "1",
        "--no-deps",
        "--locked",
        "--offline",
        "--manifest-path",
        manifest,
    ]
    .map(String::from)
    .to_vec()
}

/// Why `packages` cannot share one cargo run (see [`group::refusal`]), or
/// `None` when they can: each package's own build is listed, and the build of
/// them together is listed, in the sandbox.
#[allow(clippy::too_many_arguments)]
fn merge_refusal(
    work: &mut Work<'_>,
    sandbox: &Sandbox,
    build: &Path,
    cargo: &str,
    packages: &[&str],
    triple: &str,
    manifest: &str,
    features: &[&str],
) -> Result<Option<String>, StepError> {
    let tree = |work: &mut Work<'_>, of: &[&str]| -> Result<group::Features, StepError> {
        let args = group::tree_args(triple, of, manifest);
        Ok(group::features_of(&sandboxed(
            work, sandbox, build, cargo, &args,
        )?))
    };
    // A set feature is refused before any listing is made.
    if !features.is_empty() {
        return Ok(group::refusal(features, &[], &group::Features::new()));
    }
    let merged = tree(work, packages)?;
    let mut solo = Vec::new();
    for package in packages {
        solo.push((*package, tree(work, &[*package])?));
    }
    Ok(group::refusal(features, &solo, &merged))
}

/// One package's files out of a profile directory that holds several
/// packages' builds: the ones `files` names, under `out/bin` or `out/lib`.
fn collect_package(profile: &Path, out: &Path, files: &[group::Built]) -> Result<(), StepError> {
    let fail = |e: std::io::Error| StepError::body(NAME, format!("{}: {e}", out.display()));
    for file in files {
        let from = profile.join(&file.file);
        if !from.is_file() {
            return Err(StepError::body(
                NAME,
                format!("the build left no {} in {}", file.file, profile.display()),
            ));
        }
        let dir = out.join(file.sub);
        std::fs::create_dir_all(&dir).map_err(fail)?;
        gaia_store::copy_file(&from, dir.join(&file.file)).map_err(fail)?;
    }
    std::fs::create_dir_all(out).map_err(fail)
}

/// The artifacts of an output tree: each file of `bin/` and `lib/`, in the
/// store, in name order (binaries first).
fn artifacts_in(store: &Store, out_dir: &Path) -> Result<Vec<Artifact>, StepError> {
    let mut artifacts = Vec::new();
    for (sub, kind) in [
        ("bin", ArtifactKind::Binary),
        ("lib", ArtifactKind::Library),
    ] {
        let mut files: Vec<PathBuf> = std::fs::read_dir(out_dir.join(sub))
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        files.sort();
        for file in files {
            let object = store.put_file(&file).map_err(StepError::store(NAME))?;
            artifacts.push(Artifact {
                kind: kind.clone(),
                object: object.into(),
            });
        }
    }
    Ok(artifacts)
}

/// Cargo's config: the vendored tree's own source replacement (crates.io
/// and git dependencies) when `gaia.build.rust.vendor` made it; for a tree
/// made by hand, crates.io from it when it has crates. The tree is read
/// here and named by its path inside the sandbox.
fn vendor_config(vendor: &Path) -> String {
    if let Some(config) = vendor::config_in(vendor, VENDOR) {
        return config;
    }
    let has_crates = std::fs::read_dir(vendor).is_ok_and(|mut d| d.next().is_some());
    if !has_crates {
        return String::new();
    }
    format!(
        "[source.crates-io]\nreplace-with = \"vendored\"\n\n[source.vendored]\ndirectory = \"{VENDOR}\"\n"
    )
}

/// The top-level outputs in cargo's profile directory: executables go to
/// `bin/`, shared and static libraries to `lib/`. Cargo's own files (`.d`,
/// `.rlib`, its directories) are left.
fn collect(profile: &Path, out: &Path) -> Result<(), StepError> {
    let fail = |e: std::io::Error| StepError::body(NAME, format!("{}: {e}", profile.display()));
    let mut entries: Vec<_> = std::fs::read_dir(profile)
        .map_err(fail)?
        .collect::<Result<_, _>>()
        .map_err(fail)?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let meta = entry.metadata().map_err(fail)?;
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let sub = if name.ends_with(".so") || name.ends_with(".a") {
            "lib"
        } else if meta.permissions().mode() & 0o111 != 0 && !name.contains('.') {
            "bin"
        } else {
            continue;
        };
        let dir = out.join(sub);
        std::fs::create_dir_all(&dir).map_err(fail)?;
        gaia_store::copy_file(entry.path(), dir.join(&name)).map_err(fail)?;
    }
    std::fs::create_dir_all(out).map_err(fail)
}

/// The node, for a registry.
pub const NODES: [&NodeRecord; 5] = [
    &BUILD_RUST_NODE,
    &vendor::VENDOR_NODE,
    &split::BUILD_RUST_PART_NODE,
    &toolchain::BUILD_RUST_TOOLCHAIN_NODE,
    &toolchain::BUILD_RUST_SYSROOT_NODE,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// `cargo metadata --no-deps` for two packages: a binary each, and a
    /// shared and a static library in the second.
    const METADATA: &str = r#"{"packages":[
      {"name":"lemnosd","targets":[{"name":"lemnosd","kind":["bin"]}]},
      {"name":"lemnos-orion","targets":[{"name":"lemnos-orion","kind":["bin"]},{"name":"orion-ffi","kind":["cdylib"]},{"name":"orion-static","kind":["staticlib"]}]}
    ],"workspace_members":[]}"#;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        names.sort();
        names
    }

    /// A profile directory as one cargo run of both packages leaves it: the
    /// files of each, and cargo's own files beside them.
    fn profile(dir: &Path) -> PathBuf {
        let profile = dir.join("target/aarch64-unknown-linux-musl/service");
        std::fs::create_dir_all(profile.join("deps")).expect("mkdir");
        for file in [
            "lemnosd",
            "lemnos-orion",
            "liborion_ffi.so",
            "liborion_static.a",
        ] {
            std::fs::write(profile.join(file), file).expect("write");
        }
        std::fs::write(profile.join("deps/lemnosd-0a1b2c.d"), "x").expect("write");
        std::fs::write(profile.join("lemnosd.d"), "x").expect("write");
        profile
    }

    #[test]
    fn a_package_takes_its_own_binaries_and_libraries_out_of_a_shared_profile() {
        let dir = tempfile::tempdir().expect("tempdir");
        let profile = profile(dir.path());
        let out = dir.path().join("out");
        let orion = group::built_files(METADATA, "lemnos-orion").expect("files");
        collect_package(&profile, &out.join("lemnos-orion"), &orion).expect("collected");
        assert_eq!(names(&out.join("lemnos-orion/bin")), ["lemnos-orion"]);
        assert_eq!(
            names(&out.join("lemnos-orion/lib")),
            ["liborion_ffi.so", "liborion_static.a"]
        );
        let lemnosd = group::built_files(METADATA, "lemnosd").expect("files");
        collect_package(&profile, &out.join("lemnosd"), &lemnosd).expect("collected");
        assert_eq!(names(&out.join("lemnosd/bin")), ["lemnosd"]);
        assert!(!out.join("lemnosd/lib").exists(), "no library of its own");
    }

    #[test]
    fn a_missing_file_of_a_package_is_an_error_naming_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let profile = profile(dir.path());
        std::fs::remove_file(profile.join("lemnosd")).expect("remove");
        let out = dir.path().join("out");
        let files = group::built_files(METADATA, "lemnosd").expect("files");
        let error =
            collect_package(&profile, &out.join("lemnosd"), &files).expect_err("a missing binary");
        assert!(error.to_string().contains("no lemnosd"), "{error}");
    }

    #[test]
    fn a_package_the_metadata_lacks_is_an_error() {
        assert!(group::built_files(METADATA, "lemnos-ctl").is_err());
    }

    #[test]
    fn link_options_defaults_overrides_and_refusals() {
        // Defaults match legacy behavior: rust-lld + icf=all + strip=symbols on musl/none.
        assert_eq!(
            LinkOptions::resolve("aarch64-unknown-linux-musl", None, None, None).expect("musl"),
            LinkOptions {
                linker: Some("rust-lld".into()),
                icf: Some("all"),
                strip: "symbols",
            }
        );
        assert_eq!(
            LinkOptions::resolve("riscv32imac-unknown-none-elf", None, None, None).expect("none"),
            LinkOptions {
                linker: Some("rust-lld".into()),
                icf: Some("all"),
                strip: "symbols",
            }
        );
        assert_eq!(
            LinkOptions::resolve("x86_64-unknown-linux-gnu", None, None, None).expect("gnu"),
            LinkOptions {
                linker: None,
                icf: None,
                strip: "symbols",
            }
        );
        // Embedded no_std overrides: disable ICF and strip while keeping rust-lld.
        assert_eq!(
            LinkOptions::resolve(
                "riscv32imac-unknown-none-elf",
                None,
                Some("none"),
                Some("none")
            )
            .expect("no_std"),
            LinkOptions {
                linker: Some("rust-lld".into()),
                icf: None,
                strip: "none",
            }
        );
        // Custom non-lld linker automatically omits lld's --icf=all unless requested.
        assert_eq!(
            LinkOptions::resolve(
                "custom-mcu-none-elf",
                Some("custom-elf-gcc"),
                None,
                Some("debuginfo")
            )
            .expect("custom linker"),
            LinkOptions {
                linker: Some("custom-elf-gcc".into()),
                icf: None,
                strip: "debuginfo",
            }
        );
        // linker = "none" leaves Cargo/rustc to choose its own linker.
        assert_eq!(
            LinkOptions::resolve("riscv32imc-unknown-none-elf", Some("none"), None, None)
                .expect("none linker"),
            LinkOptions {
                linker: None,
                icf: None,
                strip: "symbols",
            }
        );
        assert_eq!(
            LinkOptions::resolve("aarch64-unknown-linux-musl", None, Some("safe"), None)
                .expect("safe icf")
                .icf,
            Some("safe")
        );
        // Invalid values refused by name.
        assert!(
            LinkOptions::resolve("riscv32imac-unknown-none-elf", Some("-bad"), None, None).is_err()
        );
        assert!(
            LinkOptions::resolve("riscv32imac-unknown-none-elf", Some("a b"), None, None).is_err()
        );
        assert!(
            LinkOptions::resolve("riscv32imac-unknown-none-elf", None, Some("fast"), None).is_err()
        );
        assert!(
            LinkOptions::resolve("riscv32imac-unknown-none-elf", None, None, Some("all")).is_err()
        );
    }
}
