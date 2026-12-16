//! `gaia.os.buildroot.host`: a config's host tools, built once.
//!
//! One image's kernel, bootloader and root filesystem are three Buildroot
//! builds, and each would build the same host tools (the fake root, the
//! device tree compiler, a host Python). This step builds them once, from
//! the image's whole config, and each build starts with them in place.
//!
//! What it builds: every package of the config's build order that is a host
//! package and whose dependencies, all the way down, are host packages. A
//! host package that needs a target package (an internal toolchain's final
//! compiler needs the C library) is left to each build, and so is the
//! external toolchain, which also installs into the target.
//!
//! Its output, the *seed*: Buildroot's `host/` directory, and for each
//! package built the files Buildroot marks its steps done with
//! (`build/<package>/.stamp_*` and its file lists). A build with the seed
//! planted in its output directory finds those packages installed.
//!
//! With per-package directories on (Gaia's default, see [`crate::ppd`]) the
//! goals install into `per-package/<package>/host`, not `host/`. The step
//! merges those trees into `host/` itself, since Buildroot's own merge runs
//! only for a whole build. The seed's packages are planted back into
//! `per-package/` by the build that uses the seed, so a package the seed holds
//! is complete wherever a build finds it. The seed's `packages` file lists
//! them.
//!
//! A step's output directory is a new path every time, and host tools name
//! it (a `.pc` file's prefix, a script's interpreter). The seed is made
//! independent of the path the way Buildroot's own SDK is: library search
//! paths become relative (`support/scripts/fix-rpath host`), and in every
//! text file the path is replaced by a marker, listed in `relocs`; planting
//! puts the new path back. Binaries that name the path in their data keep
//! the old one, as in Buildroot's SDK; they are listed in `binaries`.
//!
//! The key is not the whole config: a BusyBox option must not rebuild the
//! host tools. A first step, the *plan*, keyed on the whole config, asks
//! Buildroot what it would do: the packages to build, and the expanded value
//! of every variable of those packages and of the host compiler's flags
//! (`make printvars`), with the paths of this run replaced by names. The
//! build is keyed on the Buildroot source, the packages it builds, a digest
//! of their values, and the input trees those values name. A package that
//! names a board's input tree, or a source the config overrides, is built by
//! each build instead of the seed, so it is not in that key. The reverse
//! dependency lists are not in it either: they name the targets a config
//! selects, and no host tool is built differently for them. So what changes
//! how a shared host tool is built changes the key, and nothing else does.

use crate::{
    BuildrootHost, OsConfig, Prepared, admit, configure, in_store, make_tool, ppd, prepare_given,
    prepare_plan, times,
};
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store, Stream, Tool, Work};
use gaia_types::{SourceOverride, Tree};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const PLAN: &str = "gaia.os.buildroot.host-plan";
const NAME: &str = "gaia.os.buildroot.host";
/// 4: built at the fixed path the build sees (`place`). 5: the same bytes
/// from any store and any run: the source by a marker, the packages' file
/// lists sorted, archives in deterministic mode, no bytecode written on import
/// (`tools`). 6: the host Python's packages compiled once, hash-based.
const KEY_VERSION: u32 = 6;
/// The work directory a host-tools build expects when no earlier run recorded
/// its size.
const WORK_BYTES: u64 = 8 << 30;
/// What stands for the output directory in the seed's text files.
const MARKER: &str = "@GAIA_BUILDROOT_OUT@";
/// What stands for the Buildroot source in the seed's text files: a
/// package's applied patches are listed by their path in the source, and the
/// source is a store object, at another path in another store.
const SOURCE_MARKER: &str = "@GAIA_BUILDROOT_SOURCE@";
/// Variables every host package is built with, beside its own.
const SHARED_VARS: &str = "HOST_CFLAGS HOST_CPPFLAGS HOST_CXXFLAGS HOST_LDFLAGS HOST_MAKE_ENV \
    HOST_CONFIGURE_OPTS HOSTCC HOSTCXX";
/// The modification time planted stamps get: one time for all, so none is
/// older than the one make checks it against.
const STAMP_SECONDS: u64 = 1_000_000_000;

/// The host tools of the Buildroot tree `source` under `os` and its input
/// trees, as a seed for `gaia.os.buildroot`.
// Each input is a port of the node.
#[allow(clippy::too_many_arguments)]
#[node(
    id = "gaia.os.buildroot.host",
    inputs(store, source, os, inputs, plan, host, downloads, root),
    outputs(seed)
)]
pub fn os_buildroot_host(
    store: &str,
    source: Tree,
    os: &OsConfig,
    inputs: FanIn<'_, Tree>,
    plan: Tree,
    host: &BuildrootHost,
    downloads: Option<&gaia_types::Artifact>,
    root: Option<&Tree>,
    cx: &Ctx,
) -> Result<Tree, StepError> {
    let inputs: Vec<Tree> = inputs.iter().map(|tree| (*tree).clone()).collect();
    let host = crate::in_root(NAME, store, &crate::locked(host, downloads), root)?;
    build_host(store, source, os, &inputs, &plan, &host, cx)
}

/// The seed's key: the Buildroot tree, what it builds for the host and with
/// what, and the system that compiles it.
pub(crate) fn seed_key(
    prepared: &Prepared,
    host: &BuildrootHost,
    goals: &str,
    text: &str,
) -> KeyBuilder {
    let mut key = KeyBuilder::new(NAME, KEY_VERSION)
        .input("source", prepared.src_digest)
        .config("make", &host.make)
        .config(
            "seen",
            crate::place::seen(host, Path::new(""))
                .display()
                .to_string(),
        )
        .config("goals", goals)
        .input("values", Digest::of_bytes(text.as_bytes()));
    key = prepared.patch_config(key);
    key = crate::root::keyed(key, host);
    // An input tree the values name is one a host package is built from.
    for (name, _, digest) in &prepared.dirs {
        if text.contains(&format!("@{name}@")) {
            key = key.input(&format!("input.{name}"), *digest);
        }
    }
    key
}

/// The plan's file, as the plan node made it.
const PLAN_FILE: &str = "plan.txt";

/// The plan of the host tools: what Buildroot would build for the host, and
/// with what. Its inputs are the Buildroot source and the config, and only
/// the input trees the plan reads or needs (`OsConfig::plan_inputs`), so it
/// does not wait for the kernel's, the bootloader's or the files' trees.
#[node(
    id = "gaia.os.buildroot.host-plan",
    inputs(store, source, os, inputs, host, root),
    outputs(plan)
)]
pub fn os_buildroot_host_plan(
    store: &str,
    source: Tree,
    os: &OsConfig,
    inputs: FanIn<'_, Tree>,
    host: &BuildrootHost,
    root: Option<&Tree>,
    cx: &Ctx,
) -> Result<Tree, StepError> {
    let inputs: Vec<Tree> = inputs.iter().map(|tree| (*tree).clone()).collect();
    let host = crate::in_root(PLAN, store, host, root)?;
    build_plan(store, source, os, &inputs, &host, cx)
}

/// The plan node's body: the plan, as a tree holding `plan.txt`.
pub fn build_plan(
    store: &str,
    source: Tree,
    config: &OsConfig,
    inputs: &[Tree],
    host: &BuildrootHost,
    cx: &Ctx,
) -> Result<Tree, StepError> {
    let store = Store::open(store).map_err(StepError::store(PLAN))?;
    let mut prepared = prepare_plan(&store, &source, config, inputs, host)
        .map_err(|why| StepError::body(PLAN, why))?;
    let mode = crate::patches::mode_of(host).map_err(|why| StepError::body(PLAN, why))?;
    crate::patches::apply_to(&store, cx, &mut prepared, mode)?;
    let plan_key = prepared.key(PLAN, KEY_VERSION, config, host).finish();
    let planned = Step::new(&store, cx, PLAN, plan_key)
        .look_up_or_make(&[("plan", Path::new(PLAN_FILE))], |work| {
            plan(work, &prepared, host)
        })?;
    let scratch = store.scratch().map_err(StepError::store(PLAN))?;
    let dir = scratch.path().join("plan");
    fs::create_dir(&dir).map_err(|e| StepError::body(PLAN, e.to_string()))?;
    gaia_store::copy_file(store.path(&planned.outputs["plan"]), dir.join(PLAN_FILE))
        .map_err(|e| StepError::body(PLAN, format!("the plan: {e}")))?;
    let object = store.put_tree(&dir).map_err(StepError::store(PLAN))?;
    Ok(Tree {
        object: object.into(),
        entries: Vec::new(),
    })
}

/// The node's body, with the input trees as a slice.
pub fn build_host(
    store: &str,
    source: Tree,
    config: &OsConfig,
    inputs: &[Tree],
    plan: &Tree,
    host: &BuildrootHost,
    cx: &Ctx,
) -> Result<Tree, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    // The trees the host tools are built from (`OsConfig::host_inputs`), so
    // they do not wait for the kernel's, the bootloader's or the files'
    // trees. The others are at their placeholder paths, as in the plan.
    let mut prepared = prepare_given(&store, &source, config, &config.host_inputs(), inputs, host)
        .map_err(|why| StepError::body(NAME, why))?;
    let mode = crate::patches::mode_of(host).map_err(|why| StepError::body(NAME, why))?;
    crate::patches::apply_to(&store, cx, &mut prepared, mode)?;

    // What Buildroot would build for the host, and with what: the plan
    // node's text.
    let (plan_dir, _) =
        in_store(&store, plan, "the host plan").map_err(|why| StepError::body(NAME, why))?;
    let plan_text = fs::read_to_string(plan_dir.join(PLAN_FILE))
        .map_err(|e| StepError::body(NAME, format!("the host plan: {e}")))?;
    // Only what the shared seed is built from is keyed: see `shared_plan`.
    let shared = shared_plan(&plan_text, &config.inputs, &config.overrides);
    let (goals, text) = (shared.goals.join(" "), shared.text);
    // A tree the shared values name is one the host tools are built from:
    // one they were not given would be built from its placeholder path.
    for name in &config.inputs {
        if text.contains(&format!("@{name}@")) && !prepared.dirs.iter().any(|(n, _, _)| n == name) {
            return Err(StepError::body(
                NAME,
                format!(
                    "the host tools are built from the input {name:?}, and are not given it \
                     (OsConfig::host_inputs)"
                ),
            ));
        }
    }
    // A check of the configuration alone: it is resolved and held, and no
    // tool is made. The seed is an empty tree nothing may build from.
    if host.config_only {
        let empty = store.scratch().map_err(StepError::store(NAME))?;
        let dir = empty.path().join("empty");
        fs::create_dir(&dir).map_err(|e| StepError::body(NAME, e.to_string()))?;
        let object = store.put_tree(&dir).map_err(StepError::store(NAME))?;
        return Ok(Tree {
            object: object.into(),
            entries: Vec::new(),
        });
    }

    let key = seed_key(&prepared, host, &goals, &text).finish();
    let current = built(&prepared, host, &goals, &text, &key);
    let record = crate::rebuild::record_path(store.root(), NAME, &config.output, &current);
    let why = crate::Why {
        output: &config.output,
        lines: crate::rebuild::explain(crate::rebuild::read(&record).as_ref(), &current),
        kept: Some(crate::resume::Kept::new(store.root(), &record, &key)),
        ram_root: gaia_store::ram_root(store.root(), Path::new(gaia_store::SHM)),
        used: std::cell::RefCell::new(None),
    };
    let goals: Vec<&str> = goals.split_whitespace().collect();
    let made = Step::new(&store, cx, NAME, key)
        .ram_work(WORK_BYTES)
        .look_up_or_make(&[("seed", Path::new("seed"))], |work| {
            build(work, &prepared, &goals, host, &why)
        })?;
    // This build is now the one a later build of the output is compared with.
    if let Err(error) = crate::rebuild::write(&record, &current) {
        eprintln!(
            "{NAME}: note: the record of this build ({}): {error}",
            record.display()
        );
    }
    Ok(Tree {
        object: made.outputs["seed"].into(),
        entries: Vec::new(),
    })
}

/// What the host tools are built from, for the record of their last build
/// (see `crate::rebuild`): the host packages and their values, the make,
/// the source, the patches and the input trees the values name.
fn built(
    prepared: &crate::Prepared,
    host: &BuildrootHost,
    goals: &str,
    values: &str,
    key: &gaia_step::StepKey,
) -> crate::rebuild::Built {
    let mut sources = std::collections::BTreeMap::from([
        ("Buildroot source".to_string(), prepared.src_digest.hex()),
        (
            "Gaia's Buildroot patches".to_string(),
            prepared.patch_key.clone().unwrap_or_else(|| "on".into()),
        ),
    ]);
    for (name, _, digest) in &prepared.dirs {
        if values.contains(&format!("@{name}@")) {
            sources.insert(format!("input.{name}"), digest.hex());
        }
    }
    crate::rebuild::Built {
        key: key.0.hex(),
        fragments: Vec::new(),
        config: std::collections::BTreeMap::from([
            ("goals".to_string(), goals.to_string()),
            ("host packages' values".to_string(), values.to_string()),
        ]),
        toolchain: std::collections::BTreeMap::from([
            ("make".to_string(), host.make.clone()),
            ("build root".to_string(), crate::root::name(host)),
        ]),
        sources,
    }
}

/// One make run whose standard output is kept.
pub(crate) fn captured(work: &mut Work<'_>, tool: Tool) -> Result<String, StepError> {
    let shown = Arc::new(Mutex::new(String::new()));
    let sink = shown.clone();
    work.run(&tool.on_line(move |stream, line| {
        if stream == Stream::Stdout
            && let Ok(mut text) = sink.lock()
        {
            text.push_str(line);
            text.push('\n');
        }
    }))?;
    Ok(shown.lock().map(|text| text.clone()).unwrap_or_default())
}

/// The host packages of Buildroot's `show-info` (a JSON object, one entry
/// per package with its `dependencies`) that depend, all the way down, on
/// host packages only. Sorted.
pub fn host_goals(show_info: &str) -> Result<Vec<String>, String> {
    let info: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(show_info).map_err(|e| format!("Buildroot's show-info: {e}"))?;
    fn all_host<'a>(
        name: &'a str,
        info: &'a BTreeMap<String, serde_json::Value>,
        known: &mut BTreeMap<&'a str, bool>,
    ) -> bool {
        if let Some(&answer) = known.get(name) {
            return answer;
        }
        let Some(entry) = info.get(name).filter(|_| name.starts_with("host-")) else {
            known.insert(name, false);
            return false;
        };
        // A cycle cannot be all host packages by this rule; none exists.
        known.insert(name, false);
        let answer = entry["dependencies"]
            .as_array()
            .map(|deps| {
                deps.iter()
                    .all(|dep| dep.as_str().is_some_and(|dep| all_host(dep, info, known)))
            })
            .unwrap_or(true);
        known.insert(name, answer);
        answer
    }
    let mut known = BTreeMap::new();
    Ok(info
        .keys()
        .filter(|name| all_host(name, &info, &mut known))
        .cloned()
        .collect())
}

/// The plan as the shared seed sees it.
pub struct SharedPlan {
    /// The goals the shared seed builds, in plan order.
    pub goals: Vec<String>,
    /// The goal line, then the variables of the shared goals and the global
    /// ones. Reverse dependency variables are left out.
    pub text: String,
}

/// Splits a plan into the goals of the shared seed and the values they are
/// keyed on. A goal is left to each build when it names an input tree (the
/// board's own files), when it is the host variant of a source the config
/// overrides (`host-uboot-tools` for `UBOOT`), or when it depends on such a
/// goal, all the way down.
pub fn shared_plan(plan: &str, inputs: &[String], overrides: &[SourceOverride]) -> SharedPlan {
    let (goal_line, body) = plan.split_once('\n').unwrap_or((plan, ""));
    let goals: Vec<&str> = goal_line.split_whitespace().collect();
    let vars = variables(body);
    let values_of = |goal: &str| -> String {
        vars.iter()
            .filter(|(name, _)| owner(name, &goals) == Some(goal))
            .map(|(_, lines)| lines.as_str())
            .collect()
    };
    let mut board: BTreeSet<&str> = BTreeSet::new();
    for goal in &goals {
        let own = values_of(goal);
        let named = inputs
            .iter()
            .any(|input| own.contains(&format!("@{input}@")));
        if named || overrides.iter().any(|o| overrides_goal(&o.package, goal)) {
            board.insert(*goal);
        }
    }
    let mut grew = true;
    while grew {
        grew = false;
        for goal in &goals {
            if !board.contains(goal) && depends_on_board(&vars, goal, &board) {
                board.insert(*goal);
                grew = true;
            }
        }
    }
    let shared: Vec<&str> = goals
        .iter()
        .copied()
        .filter(|goal| !board.contains(goal))
        .collect();
    let mut text = format!("{}\n", shared.join(" "));
    for (name, lines) in &vars {
        if name.ends_with("_RDEPENDENCIES")
            || owner(name, &goals).is_some_and(|g| board.contains(g))
        {
            continue;
        }
        text.push_str(lines);
    }
    SharedPlan {
        goals: shared.iter().map(|goal| goal.to_string()).collect(),
        text,
    }
}

/// Whether a goal's `DEPENDENCIES` name one of the board's goals.
fn depends_on_board(vars: &[(&str, String)], goal: &str, board: &BTreeSet<&str>) -> bool {
    let want = format!("{}DEPENDENCIES", variable_prefix(goal));
    vars.iter()
        .find(|(name, _)| *name == want)
        .and_then(|(_, lines)| lines.lines().next())
        .and_then(|line| line.split_once('='))
        .is_some_and(|(_, deps)| deps.split_whitespace().any(|dep| board.contains(dep)))
}

/// The variables of a plan body: each `NAME=` line with the lines after it,
/// up to the next one, since a value may span lines.
fn variables(body: &str) -> Vec<(&str, String)> {
    let mut found: Vec<(&str, String)> = Vec::new();
    for line in body.lines() {
        if let Some(name) = variable_name(line) {
            found.push((name, format!("{line}\n")));
        } else if let Some((_, lines)) = found.last_mut() {
            lines.push_str(line);
            lines.push('\n');
        }
    }
    found
}

/// The name a line sets: upper-case letters, digits and underscores, then `=`.
fn variable_name(line: &str) -> Option<&str> {
    let (name, _) = line.split_once('=')?;
    let valid = name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    valid.then_some(name)
}

/// The start of a host package's variable names: `host-acl` has `HOST_ACL_`.
fn variable_prefix(goal: &str) -> String {
    let name = goal.strip_prefix("host-").unwrap_or(goal);
    format!("HOST_{}_", name.to_uppercase().replace('-', "_"))
}

/// The goal a variable belongs to: the longest goal whose prefix the name
/// has, so `HOST_GETTEXT_TINY_VERSION` is not a variable of `host-gettext`.
fn owner<'a>(name: &str, goals: &[&'a str]) -> Option<&'a str> {
    goals
        .iter()
        .copied()
        .filter(|goal| name.starts_with(variable_prefix(goal).as_str()))
        .max_by_key(|goal| goal.len())
}

/// Whether the config overrides a source the host package is built from:
/// `UBOOT` covers `host-uboot` and `host-uboot-tools`.
fn overrides_goal(package: &str, goal: &str) -> bool {
    let package = package.to_lowercase().replace('_', "-");
    let name = goal.strip_prefix("host-").unwrap_or(goal);
    name == package || name.starts_with(&format!("{package}-"))
}

/// The plan: the goals on the first line, then the values they are built
/// with, with this run's paths replaced by names.
fn plan(work: &mut Work<'_>, prepared: &Prepared, host: &BuildrootHost) -> Result<(), StepError> {
    let fail = |why: String| StepError::body(PLAN, why);
    let slot = admit(PLAN, host, &|| work.cancelled(), false, "host plan")?;
    let dir = work.dir().to_path_buf();
    let out = dir.join("out");
    fs::create_dir(&out).map_err(|e| fail(format!("output directory: {e}")))?;
    configure(PLAN, work, prepared, &out, host, &slot)?;
    let (src, vars) = (&prepared.src, &prepared.vars);
    let info = captured(
        work,
        make_tool(host, src, &out, vars, &["show-info"], &slot),
    )?;
    let goals = host_goals(&info).map_err(fail)?;
    let mut text = goals.join(" ");
    text.push('\n');
    if !goals.is_empty() {
        let mut patterns: Vec<String> = goals
            .iter()
            .map(|goal| format!("{}_%", goal.to_uppercase().replace(['-', '.'], "_")))
            .collect();
        patterns.push(SHARED_VARS.into());
        // One job, so the job count of this machine is in no value.
        let tool = make_tool(host, src, &out, vars, &["printvars"], &slot)
            .arg(format!("VARS={}", patterns.join(" ")))
            .arg("PARALLEL_JOBS=1");
        let values = captured(work, tool)?;
        text.push_str(&named(&values, &run_names(prepared, host, &out)));
    }
    fs::write(dir.join("plan.txt"), text).map_err(|e| fail(format!("the plan: {e}")))
}

/// The paths of a run of the output directory `out` and their names: the
/// output directory where the build sees it, the source, the downloads, the
/// compiler cache and the mirror, and each input tree. The compiler cache's
/// directory and the mirror are not in the key: a host tool's values name
/// them, and the names do not change.
pub(crate) fn run_names(
    prepared: &Prepared,
    host: &BuildrootHost,
    out: &Path,
) -> Vec<(String, String)> {
    let mut names: Vec<(String, String)> = vec![
        (
            crate::place::seen(host, out).display().to_string(),
            "@out@".into(),
        ),
        (prepared.src.display().to_string(), "@buildroot@".into()),
        (host.download_dir.clone(), "@downloads@".into()),
    ];
    for (path, name) in [(&host.ccache_dir, "@ccache@"), (&host.mirror, "@mirror@")] {
        if !path.is_empty() {
            names.push((path.clone(), name.into()));
        }
    }
    for (name, dir) in &prepared.paths {
        names.push((dir.display().to_string(), format!("@{name}@")));
    }
    names
}

/// `values` with each path of `names` replaced by its name. Longest path
/// first: one path may begin another. An empty path is none, and is skipped:
/// replacing it would write the name between every character.
pub(crate) fn named(values: &str, names: &[(String, String)]) -> String {
    let mut sorted: Vec<&(String, String)> =
        names.iter().filter(|(path, _)| !path.is_empty()).collect();
    sorted.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
    let mut text = values.to_string();
    for (path, name) in sorted {
        text = text.replace(path, name);
    }
    text
}

/// Builds the goals and makes the seed of what they installed, then records
/// the packages' times whether the build failed or not.
fn build(
    work: &mut Work<'_>,
    prepared: &Prepared,
    goals: &[&str],
    host: &BuildrootHost,
    why: &crate::Why<'_>,
) -> Result<(), StepError> {
    // The make's directory, which `build_steps` chooses (see `crate::resume`).
    let mut out = work.dir().join("out");
    // How full the shared pool was while this build ran.
    let sampler = crate::jobs::sample(host, usize::try_from(host.jobs).unwrap_or(usize::MAX));
    let result = crate::in_slot(NAME, work, host, "host tools", |work, slot| {
        build_steps(work, prepared, goals, host, slot, why)
    });
    if let Some(sampler) = sampler {
        work.detail(crate::jobs::SAMPLE_DETAIL, sampler.finish());
    }
    if let Some(used) = why.used.take() {
        out = used;
    }
    times::record(work, &out, host.jobs);
    if result.is_ok()
        && let Some(kept) = &why.kept
    {
        kept.done().map_err(|e| {
            StepError::body(
                NAME,
                format!("the kept make directory, removed after the build: {e}"),
            )
        })?;
    }
    result
}

fn build_steps(
    work: &mut Work<'_>,
    prepared: &Prepared,
    goals: &[&str],
    host: &BuildrootHost,
    slot: &crate::jobs::Slot<'_>,
    why: &crate::Why<'_>,
) -> Result<(), StepError> {
    let io_fail = |what: &'static str| {
        move |error: io::Error| StepError::body(NAME, format!("{what}: {error}"))
    };
    let dir = work.dir().to_path_buf();
    let seed = dir.join("seed");
    fs::create_dir(&seed).map_err(io_fail("the seed"))?;
    if goals.is_empty() {
        return Ok(());
    }
    let kept_fail = io_fail("the kept make directory");
    let (out, start) = match &why.kept {
        Some(kept) => {
            kept.begin().map_err(kept_fail)?;
            kept.start(&dir, &why.ram_root).map_err(kept_fail)?
        }
        None => (
            dir.join("out"),
            crate::resume::Start::Fresh { lost_in_ram: false },
        ),
    };
    why.used.replace(Some(out.clone()));
    crate::rebuild::announce(
        work,
        NAME,
        why.output,
        &crate::resume::lines(&start, &why.lines),
    );
    let resolved = match start {
        crate::resume::Start::Resumed { resolved, .. } => resolved,
        crate::resume::Start::Fresh { .. } => {
            fs::create_dir_all(&out).map_err(io_fail("output directory"))?;
            let resolved = configure(NAME, work, prepared, &out, host, slot)?;
            crate::resume::configured(&out, &resolved).map_err(kept_fail)?;
            resolved
        }
    };
    let (src, vars) = (&prepared.src, &prepared.vars);
    let jobs = crate::pool::Shared::default();
    let jobs_sink = jobs.clone();
    let mismatches = crate::dlpool::Mismatches::default();
    let seen = mismatches.clone();
    // A make killed here leaves its marker: the next build of these inputs
    // redoes the packages it was in (see `crate::resume`).
    crate::interrupted::start(&out).map_err(io_fail("the make's marker"))?;
    let made = work.run(
        &make_tool(host, src, &out, vars, goals, slot).on_line(move |_, line| {
            crate::pool::feed(&jobs_sink, line);
            seen.line(line);
        }),
    );
    crate::interrupted::finish(&out).map_err(io_fail("the make's marker"))?;
    if made.is_ok() {
        crate::resume::unmark(&out).map_err(io_fail("the make's marker"))?;
    }
    crate::pool::record(work, &jobs);
    crate::dlpool::after(NAME, work, src, host, &mismatches, made)?;
    // With per-package directories, the goals installed into their own
    // trees: merge them into `host/` as Buildroot's finalize would.
    if ppd::enabled(&resolved) {
        ppd::merge_host(&out, &crate::place::seen(host, &out), goals)
            .map_err(io_fail("the host directory"))?;
    }
    // Library search paths relative to the binary, as Buildroot does at the
    // end of a whole build and for its SDK.
    if out.join("host/bin/patchelf").is_file() {
        // Where the build saw them: the rpaths name that path.
        let seen = crate::place::seen(host, &out);
        let words = vec![
            src.join("support/scripts/fix-rpath").display().to_string(),
            "host".to_string(),
        ];
        let fix = crate::place::tool(host, &out, src, words)
            .env("PATH", crate::PATH)
            .env("LC_ALL", "C")
            .env("HOST_DIR", seen.join("host").display().to_string())
            .env("STAGING_DIR", seen.join("staging").display().to_string())
            .env("TARGET_DIR", seen.join("target").display().to_string())
            .env(
                "PER_PACKAGE_DIR",
                seen.join("per-package").display().to_string(),
            )
            .env("PARALLEL_JOBS", host.jobs.to_string());
        work.run(&fix)?;
    }
    compile_site_packages(work, host, src, &out)?;
    fs::rename(out.join("host"), seed.join("host")).map_err(io_fail("the host directory"))?;
    fs::write(seed.join(ppd::PACKAGES_FILE), goals.join("\n"))
        .map_err(io_fail("the seed's packages"))?;
    // Each built package's marks: the dot files at the top of its build
    // directory, and nothing of what it compiled.
    let build = seed.join("build");
    fs::create_dir(&build).map_err(io_fail("the seed"))?;
    let mut kept = BTreeSet::new();
    for entry in fs::read_dir(out.join("build")).map_err(io_fail("the build directory"))? {
        let entry = entry.map_err(io_fail("the build directory"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if name == "packages-file-list-host.txt" {
            gaia_store::copy_file(&path, build.join(&name))
                .map_err(io_fail("the host file list"))?;
            continue;
        }
        if !name.starts_with("host-") || !path.is_dir() {
            continue;
        }
        fs::create_dir(build.join(&name)).map_err(io_fail("the seed"))?;
        for file in fs::read_dir(&path).map_err(io_fail("a package's marks"))? {
            let file = file.map_err(io_fail("a package's marks"))?;
            let mark = file.file_name().to_string_lossy().into_owned();
            if mark.starts_with('.') && file.path().is_file() {
                gaia_store::copy_file(file.path(), build.join(&name).join(&mark))
                    .map_err(io_fail("a package's marks"))?;
                kept.insert(format!("{name}/{mark}"));
            }
        }
    }
    // Buildroot appends to these lists as packages finish, in whatever order
    // they did; it reads them as sets.
    sort_lists(&build).map_err(io_fail("the packages' file lists"))?;
    // Archives an archiver wrote with real dates, which the wrappers did not
    // reach (`tools`): as `D` writes them, and named.
    let rewritten =
        crate::tools::deterministic_archives(&seed).map_err(io_fail("the seed's archives"))?;
    work.detail(
        "archives-rewritten",
        serde_json::json!({ "seed": rewritten.len(), "first": rewritten.iter().take(5).collect::<Vec<_>>() }),
    );
    let (relocs, links, binaries) = unplant(
        &seed,
        &[
            (crate::place::seen(host, &out).display().to_string(), MARKER),
            (prepared.src.display().to_string(), SOURCE_MARKER),
        ],
    )
    .map_err(io_fail("the seed's paths"))?;
    fs::write(seed.join("relocs"), relocs.join("\n")).map_err(io_fail("the seed"))?;
    fs::write(seed.join("links"), links.join("\n")).map_err(io_fail("the seed"))?;
    fs::write(seed.join("binaries"), binaries.join("\n")).map_err(io_fail("the seed"))?;
    Ok(())
}

/// The host Python's installed packages compiled once, as Buildroot compiles
/// its standard library: hash-based bytecode (`checked-hash`, valid while
/// the source's bytes are the same), so it is the same in every store.
/// Makes run with `PYTHONDONTWRITEBYTECODE` and write no bytecode of their
/// own (an import would write the source's time into it); without this, a
/// build from the seed would compile meson and the rest in memory on every
/// run (about a second of CPU per meson run). Run by the host's own Python,
/// in the sandbox, so each file names where builds see it.
fn compile_site_packages(
    work: &mut Work<'_>,
    host: &BuildrootHost,
    src: &Path,
    out: &Path,
) -> Result<(), StepError> {
    let io_fail =
        |error: io::Error| StepError::body(NAME, format!("the host's Python packages: {error}"));
    if !out.join("host/bin/python3").exists() {
        return Ok(());
    }
    let seen = crate::place::seen(host, out);
    let mut dirs = Vec::new();
    for entry in fs::read_dir(out.join("host/lib")).map_err(io_fail)? {
        let name = entry
            .map_err(io_fail)?
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.starts_with("python3.")
            && out
                .join("host/lib")
                .join(&name)
                .join("site-packages")
                .is_dir()
        {
            dirs.push(
                seen.join("host/lib")
                    .join(&name)
                    .join("site-packages")
                    .display()
                    .to_string(),
            );
        }
    }
    if dirs.is_empty() {
        return Ok(());
    }
    dirs.sort();
    let mut words = vec![
        seen.join("host/bin/python3").display().to_string(),
        "-m".to_string(),
        "compileall".to_string(),
        "-q".to_string(),
        "-f".to_string(),
        "-j0".to_string(),
        "--invalidation-mode".to_string(),
        "checked-hash".to_string(),
    ];
    words.extend(dirs);
    let compile = crate::place::tool(host, out, src, words)
        .env("PATH", crate::PATH)
        .env("LC_ALL", "C")
        // For an older host Python whose marshal writes a set constant in
        // hash order; Python 3.14 (Buildroot 2026.02's) sorts them and gives
        // the same bytes under any seed, so the tests cannot show this.
        .env("PYTHONHASHSEED", "0");
    work.run(&compile)?;
    Ok(())
}

/// Every file under `root`, relative, sorted: regular files and symlinks.
pub(crate) fn files(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() || kind.is_symlink() {
                found.push(
                    entry
                        .path()
                        .strip_prefix(root)
                        .unwrap_or(&entry.path())
                        .to_path_buf(),
                );
            }
        }
    }
    found.sort();
    Ok(found)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Takes the path `out` out of the seed: text files get the marker (and are
/// listed), symlinks whose target names it are removed (and listed as
/// `path<TAB>target` with the marker), and binaries that name it are listed
/// and left as they are.
fn unplant(
    seed: &Path,
    paths: &[(String, &str)],
) -> io::Result<(Vec<String>, Vec<String>, Vec<String>)> {
    let paths: Vec<(&str, &str)> = paths
        .iter()
        .filter(|(path, _)| !path.is_empty())
        .map(|(path, marker)| (path.as_str(), *marker))
        .collect();
    let marked = |text: &str| {
        paths.iter().fold(text.to_string(), |text, (path, marker)| {
            text.replace(path, marker)
        })
    };
    let (mut relocs, mut links, mut binaries) = (Vec::new(), Vec::new(), Vec::new());
    for relative in files(seed)? {
        let path = seed.join(&relative);
        let shown = relative.display().to_string();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path)?.display().to_string();
            if paths.iter().any(|(path, _)| target.contains(path)) {
                fs::remove_file(&path)?;
                links.push(format!("{shown}\t{}", marked(&target)));
            }
            continue;
        }
        let bytes = fs::read(&path)?;
        if !paths
            .iter()
            .any(|(path, _)| contains(&bytes, path.as_bytes()))
        {
            continue;
        }
        match String::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => {
                write_keeping_mode(&path, &meta, marked(&text).as_bytes())?;
                relocs.push(shown);
            }
            _ => binaries.push(shown),
        }
    }
    Ok((relocs, links, binaries))
}

/// Each package's file lists in the seed's `build/` (`.files-list*.txt`)
/// and the merged `packages-file-list-host.txt`, their lines sorted.
fn sort_lists(build: &Path) -> io::Result<()> {
    for relative in files(build)? {
        let name = relative
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let list = (name.starts_with(".files-list") && name.ends_with(".txt"))
            || name == "packages-file-list-host.txt";
        let path = build.join(&relative);
        if !list || fs::symlink_metadata(&path)?.file_type().is_symlink() {
            continue;
        }
        let meta = fs::metadata(&path)?;
        let text = fs::read_to_string(&path)?;
        let mut lines: Vec<&str> = text.lines().collect();
        lines.sort_unstable();
        let mut sorted = lines.join("\n");
        if !lines.is_empty() {
            sorted.push('\n');
        }
        if sorted != text {
            write_keeping_mode(&path, &meta, sorted.as_bytes())?;
        }
    }
    Ok(())
}

/// Takes the path `out` out of a tree that is stored and never planted
/// again (the toolchain a kernel module is built with): text files and
/// symlink targets get the marker in its place. The tree's digest then does
/// not change with where the build ran, in RAM or on disk, as far as text
/// goes. A binary that names the path keeps it, as in the seed; returns how
/// many do.
pub(crate) fn mark_out(tree: &Path, out: &str) -> io::Result<usize> {
    let mut binaries = 0;
    for relative in files(tree)? {
        let path = tree.join(&relative);
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path)?.display().to_string();
            if target.contains(out) {
                fs::remove_file(&path)?;
                std::os::unix::fs::symlink(target.replace(out, MARKER), &path)?;
            }
            continue;
        }
        let bytes = fs::read(&path)?;
        if !contains(&bytes, out.as_bytes()) {
            continue;
        }
        match String::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => {
                write_keeping_mode(&path, &meta, text.replace(out, MARKER).as_bytes())?;
            }
            _ => binaries += 1,
        }
    }
    Ok(binaries)
}

/// Replaces a file's content, whatever its mode, and puts the mode back.
pub(crate) fn write_keeping_mode(path: &Path, meta: &fs::Metadata, bytes: &[u8]) -> io::Result<()> {
    let mode = meta.permissions().mode();
    fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o200))?;
    fs::write(path, bytes)?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

/// Plants the seed in the output directory `out`, before Buildroot runs
/// there: its `host/` and package marks, with `seen`, the path the build
/// sees `out` at, where the marker is, and `source`, the build's Buildroot
/// source, where the source's marker is. An empty seed plants nothing.
pub(crate) fn plant(seed: &Path, out: &Path, seen: &Path, source: &Path) -> io::Result<()> {
    if !seed.join("host").is_dir() {
        return Ok(());
    }
    let here = seen.display().to_string();
    let source = source.display().to_string();
    let put_back = |text: &str| text.replace(MARKER, &here).replace(SOURCE_MARKER, &source);
    for part in ["host", "build"] {
        crate::out::copy_tree(&seed.join(part), &out.join(part))?;
    }
    let list = |name: &str| -> io::Result<Vec<String>> {
        Ok(fs::read_to_string(seed.join(name))?
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect())
    };
    for relative in list("relocs")? {
        let path = out.join(&relative);
        let meta = fs::symlink_metadata(&path)?;
        let text = fs::read_to_string(&path)?;
        write_keeping_mode(&path, &meta, put_back(&text).as_bytes())?;
    }
    for line in list("links")? {
        if let Some((relative, target)) = line.split_once('\t') {
            std::os::unix::fs::symlink(put_back(target), out.join(relative))?;
        }
    }
    // One time for every mark: make compares a package's marks with each
    // other, and a copy gives them the order they were copied in.
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(STAMP_SECONDS);
    for relative in files(&out.join("build"))? {
        let path = out.join("build").join(relative);
        if path.is_file() && !fs::symlink_metadata(&path)?.file_type().is_symlink() {
            let mode = fs::metadata(&path)?.permissions().mode();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode | 0o200))?;
            fs::File::options()
                .write(true)
                .open(&path)?
                .set_modified(time)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}

/// Plants the seed's packages into `out`'s per-package directories, after
/// the build's config is resolved: only when that config has them on (see
/// [`ppd`]). Each seeded package gets links to the planted `host/`, so it
/// is complete, and an empty `target/`. A seed with no host packages plants
/// nothing. Returns the number of files planted (see [`ppd::plant`]).
pub(crate) fn plant_per_package(seed: &Path, out: &Path, resolved: &str) -> io::Result<usize> {
    if !ppd::enabled(resolved) || !seed.join("host").is_dir() {
        return Ok(0);
    }
    let packages = ppd::read_packages(seed)?;
    ppd::plant(&out.join("host"), out, &packages)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plan lines cut from a real plan: four host packages, the global
    /// variables, and two more host packages (`host-libxcrypt` and
    /// `host-mkpasswd`) that only the first plan builds.
    const WITH_EXTRA: &str = include_str!("../tests/host-plan/plan-extra-tools.txt");
    /// The same four packages from a plan that lacks the two extras.
    const BASE: &str = include_str!("../tests/host-plan/plan-base.txt");

    fn no_inputs() -> Vec<String> {
        Vec::new()
    }

    /// The text without its goal line, and without the variables of the
    /// two packages only one plan builds.
    fn values_of_common(text: &str) -> Vec<&str> {
        text.lines()
            .skip(1)
            .filter(|line| {
                !line.starts_with("HOST_MKPASSWD_") && !line.starts_with("HOST_LIBXCRYPT_")
            })
            .collect()
    }

    #[test]
    fn reverse_dependencies_are_not_keyed() {
        let shared = shared_plan(BASE, &no_inputs(), &[]);
        assert_eq!(
            shared.goals,
            ["host-acl", "host-dtc", "host-pkgconf", "host-skeleton"]
        );
        assert!(
            shared
                .text
                .lines()
                .all(|line| !line.contains("_RDEPENDENCIES=")),
            "a reverse dependency list is in the key"
        );
    }

    /// The two plans differ only in their reverse dependency lists and in
    /// the two extra packages. The values the shared seed is keyed on are
    /// the same otherwise, so the two plans share one seed.
    #[test]
    fn same_packages_key_the_same_whatever_the_targets() {
        let with_extra = shared_plan(WITH_EXTRA, &no_inputs(), &[]);
        let base = shared_plan(BASE, &no_inputs(), &[]);
        assert_eq!(
            values_of_common(&with_extra.text),
            values_of_common(&base.text)
        );
        assert_eq!(
            with_extra.text.lines().next(),
            Some(with_extra.goals.join(" ").as_str())
        );
    }

    /// A goal whose values name an input tree is left to each build, and
    /// so no input tree it names is in the shared key.
    #[test]
    fn a_goal_naming_an_input_tree_is_left_to_each_build() {
        let plan = format!("{BASE}HOST_DTC_SOURCE_SITE=@board-tree@/dtc\n");
        let inputs = vec!["board-tree".to_string()];
        let shared = shared_plan(&plan, &inputs, &[]);
        assert_eq!(shared.goals, ["host-acl", "host-pkgconf", "host-skeleton"]);
        assert!(!shared.text.contains("@board-tree@"));
        assert!(!shared.text.contains("HOST_DTC_"));
    }

    #[test]
    fn an_overridden_source_and_what_depends_on_it_are_left_to_each_build() {
        let overrides = vec![SourceOverride {
            package: "PKGCONF".into(),
            input: "board-tree".into(),
        }];
        let shared = shared_plan(BASE, &no_inputs(), &overrides);
        // host-dtc depends on host-pkgconf, so it is left to each build too.
        assert_eq!(shared.goals, ["host-acl", "host-skeleton"]);
        assert!(!shared.text.contains("HOST_DTC_"));
        assert!(!shared.text.contains("HOST_PKGCONF_"));
    }

    #[test]
    fn a_host_variant_of_an_overridden_source_is_board_specific() {
        assert!(overrides_goal("UBOOT", "host-uboot"));
        assert!(overrides_goal("UBOOT", "host-uboot-tools"));
        assert!(!overrides_goal("UBOOT", "host-ubootstrap"));
        assert!(!overrides_goal("UBOOT", "host-acl"));
    }

    #[test]
    fn the_longest_goal_owns_a_variable() {
        let goals = ["host-gettext", "host-gettext-tiny"];
        assert_eq!(
            owner("HOST_GETTEXT_TINY_VERSION", &goals),
            Some("host-gettext-tiny")
        );
        assert_eq!(owner("HOST_GETTEXT_VERSION", &goals), Some("host-gettext"));
        assert_eq!(owner("HOSTCC", &goals), None);
    }

    #[test]
    fn a_value_spanning_lines_stays_with_its_variable() {
        let found = variables("HOST_A_X=one\n\ttwo\nHOST_B_Y=three\n");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].1, "HOST_A_X=one\n\ttwo\n");
        assert_eq!(found[1].0, "HOST_B_Y");
    }

    /// The plan's values with this run's paths named: the compiler cache's
    /// directory and the mirror (as host-ccache's default directory and
    /// the download sites print them) leave no path in the text.
    #[test]
    fn a_plan_names_the_compiler_cache_and_the_mirror() {
        let values = "HOST_CCACHE_DEFAULT_CCACHE_DIR = /store/buildroot-ccache\n\
            LINUX_ALL_DOWNLOADS = https://mirror.example/br/linux.tar.xz https://kernel.org/x\n";
        let names = |ccache: &str, mirror: &str| -> Vec<(String, String)> {
            vec![
                (ccache.into(), "@ccache@".into()),
                (mirror.into(), "@mirror@".into()),
            ]
        };
        let one = named(
            values,
            &names("/store/buildroot-ccache", "https://mirror.example/br"),
        );
        assert_eq!(
            one,
            "HOST_CCACHE_DEFAULT_CCACHE_DIR = @ccache@\n\
            LINUX_ALL_DOWNLOADS = @mirror@/linux.tar.xz https://kernel.org/x\n"
        );
        // Another store and another mirror give the same plan text.
        let other = values
            .replace("/store/buildroot-ccache", "/elsewhere/buildroot-ccache")
            .replace("https://mirror.example/br", "https://second.example");
        assert_eq!(
            named(
                &other,
                &names("/elsewhere/buildroot-ccache", "https://second.example")
            ),
            one
        );
    }

    /// No mirror and no compiler cache directory: nothing is replaced. An
    /// empty path would otherwise match between every two characters.
    #[test]
    fn an_empty_path_names_nothing() {
        let names = vec![
            (String::new(), "@mirror@".into()),
            ("/out".into(), "@out@".into()),
        ];
        assert_eq!(named("a/out/b", &names), "a@out@/b");
    }

    /// The toolchain tree is the same bytes wherever the build ran: text
    /// and link targets name the marker, and a binary is counted, not cut.
    #[test]
    fn a_stored_tree_names_the_marker_not_where_it_was_built() {
        let made = |out: &str| -> (String, String, usize) {
            let dir = tempfile::tempdir().expect("tempdir");
            let tree = dir.path().join("toolchain");
            fs::create_dir_all(tree.join("bin")).expect("dirs");
            fs::write(tree.join("bin/tool.pc"), format!("prefix={out}/host\n")).expect("text");
            fs::write(tree.join("bin/other"), "no path here\n").expect("text");
            let mut binary = format!("{out}/host").into_bytes();
            binary.push(0);
            fs::write(tree.join("bin/elf"), binary).expect("binary");
            std::os::unix::fs::symlink(format!("{out}/host/lib"), tree.join("lib")).expect("link");
            let binaries = mark_out(&tree, out).expect("mark");
            (
                fs::read_to_string(tree.join("bin/tool.pc")).expect("read"),
                fs::read_link(tree.join("lib"))
                    .expect("link")
                    .display()
                    .to_string(),
                binaries,
            )
        };
        let disk = made("/store/scratch/1-2-3/out");
        let ram = made("/dev/shm/gaia-abc/4-5-6/out");
        assert_eq!(disk, ram);
        assert_eq!(disk.0, format!("prefix={MARKER}/host\n"));
        assert_eq!(disk.1, format!("{MARKER}/host/lib"));
        assert_eq!(disk.2, 1);
    }
}
