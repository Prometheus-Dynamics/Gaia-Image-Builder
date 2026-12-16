//! `gaia.build.make`: a build run by the component's own Makefile, in the
//! component's pinned image, sandboxed and offline.
//!
//! For software built with a C compiler (or anything `make` drives) that
//! no other builder takes. The component gives the Makefile, in its build
//! source, and names the other sources the build reads; Gaia gives the
//! rest and nothing more:
//!
//! - **The image** (`root`, a pulled image tree) is the root, read-only:
//!   its `make`, compiler and libraries are the ones used, and nothing of
//!   this machine. No network.
//! - **The sources:** the build source (with the Makefile) at `/src`, each
//!   other source at `/deps/<name>`, read-only. A name may end in `.git`:
//!   a git source's objects, beside its tree.
//! - **The Makefile is run** as `make -f /src/Makefile [targets]` in a
//!   writable, empty `/work/build`. Its environment starts from the image's
//!   own (`config`, the image's OCI config: its `Env`, pinned by the
//!   image's digest and in the step's key), then Gaia's, which wins:
//!   `SRC=/src`, `DEPS=/deps`, `OUT=/work/out`, `SOURCE_DATE_EPOCH=0`,
//!   `LC_ALL=C`, and `HOME` and `TMPDIR` of its own. `PATH` is the image's,
//!   or `/usr/bin:/bin` for a root with no config or no `PATH` in it. What it puts under `$(OUT)` is the
//!   step's output, a tree, each file of it also an artifact; the build
//!   directory is dropped. An empty `$(OUT)` fails the step.
//!
//! - **`env`** (a JSON object of names to values) is set after Gaia's own,
//!   and may not set `SRC`, `DEPS`, `OUT` or `PATH`. **`outputs`** (a JSON
//!   list of paths under `$(OUT)`) must each be there when the Makefile
//!   ends; a missing one fails the step, by name.
//! - **A prefetch** (`fixed` given): the one make build that reaches the
//!   network, with this machine's `/etc/resolv.conf` (the image's CA
//!   certificates). `fixed` is the digest the lock records for its
//!   `$(OUT)` tree, and a tree that hashes otherwise fails the step with
//!   both digests and, when the recorded tree is still in the store, the
//!   paths that differ; `record` takes the tree as it is, for `gaia lock`
//!   to record. The digest is not in the key: a kept prefetch is not
//!   fetched again.
//!
//! The key holds the image's and every source's digest with its name, the
//! targets and what the sandbox adds (the network switch and the
//! environment among it), and the declared outputs.

use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_sandbox::Sandbox;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind, Tree};
use std::path::{Path, PathBuf};

const NAME: &str = "gaia.build.make";
/// Changes when how the build is run changes.
const RECIPE_VERSION: u32 = 1;
const SOURCE: &str = "/src";
const DEPS: &str = "/deps";
const WORK: &str = "/work";
/// What `env` may not set: the build's own paths.
const RESERVED: [&str; 4] = ["SRC", "DEPS", "OUT", "PATH"];
/// `fixed` for a prefetch whose tree is taken as it is, to be recorded.
pub const RECORD: &str = "record";
/// How many differing paths a fixed-output mismatch lists.
const SHOWN: usize = 20;

/// Runs `/src/Makefile` of `source` with `targets` (words separated by
/// spaces; empty for the Makefile's first) in the image `root`, the trees
/// of `deps` bound at `/deps/<name>` by the names in `dep_names`
/// (separated by spaces, in the same order). `bwrap` runs it.
#[node(
    id = "gaia.build.make",
    inputs(
        store, bwrap, root, config, source, deps, dep_names, targets, env, outputs, fixed
    ),
    outputs(tree, artifacts)
)]
#[allow(clippy::too_many_arguments)]
pub fn build_make(
    store: &str,
    bwrap: &str,
    root: Tree,
    config: Option<&Artifact>,
    source: Tree,
    deps: FanIn<'_, Tree>,
    dep_names: Option<&String>,
    targets: Option<&String>,
    env: Option<&String>,
    outputs: Option<&String>,
    fixed: Option<&String>,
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
    let (root_digest, root_dir) = dir_of(&root, "image")?;
    let (source_digest, source_dir) = dir_of(&source, "build source")?;
    if !source_dir.join("Makefile").is_file() {
        return Err(fail("the build source has no Makefile at its top".into()));
    }
    let names: Vec<&str> = dep_names
        .map(String::as_str)
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    let trees: Vec<Tree> = deps.iter().map(|t| (*t).clone()).collect();
    if names.len() != trees.len() {
        return Err(fail(format!(
            "{} sources are given and {} names for them",
            trees.len(),
            names.len()
        )));
    }
    for name in &names {
        // A source's objects are bound beside its tree, as `<name>.git`.
        let base = name.strip_suffix(".git").unwrap_or(name);
        let plain = !base.is_empty()
            && base
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !plain {
            return Err(fail(format!(
                "`{name}` is not a source name: letters, digits, - and _"
            )));
        }
    }
    let targets: Vec<&str> = targets
        .map(String::as_str)
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    if let Some(bad) = targets.iter().find(|t| t.starts_with('-')) {
        return Err(fail(format!(
            "target `{bad}` is a flag; the Makefile sets its own flags"
        )));
    }
    let parse = |what: &str, text: Option<&String>| -> Result<serde_json::Value, StepError> {
        match text.map(|t| t.trim()).filter(|t| !t.is_empty()) {
            None => Ok(serde_json::Value::Null),
            Some(text) => {
                serde_json::from_str(text).map_err(|e| fail(format!("`{what}` is not JSON: {e}")))
            }
        }
    };
    let own_env: Vec<(String, String)> = match parse("env", env)? {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::Object(map) => map
            .into_iter()
            .map(|(name, value)| match value {
                serde_json::Value::String(value) => Ok((name, value)),
                other => Err(fail(format!("env {name}: {other} is not text"))),
            })
            .collect::<Result<_, _>>()?,
        other => return Err(fail(format!("env: {other} is not an object"))),
    };
    if let Some((name, _)) = own_env
        .iter()
        .find(|(name, _)| RESERVED.contains(&name.as_str()))
    {
        return Err(fail(format!(
            "env {name}: the build's own; env does not set {}",
            RESERVED.join(", ")
        )));
    }
    let declared: Vec<String> = match parse("outputs", outputs)? {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::Array(list) => list
            .into_iter()
            .map(|value| match value {
                serde_json::Value::String(path) => Ok(path),
                other => Err(fail(format!("outputs: {other} is not a path"))),
            })
            .collect::<Result<_, _>>()?,
        other => return Err(fail(format!("outputs: {other} is not a list"))),
    };
    for path in &declared {
        let plain = !path.is_empty()
            && Path::new(path)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)));
        if !plain {
            return Err(fail(format!("output `{path}` is not a path under $(OUT)")));
        }
    }
    let fixed = match fixed.map(|f| f.trim()).filter(|f| !f.is_empty()) {
        None => None,
        Some(RECORD) => Some(None),
        Some(text) => Some(Some(gaia_store::Digest::parse(text).ok_or_else(|| {
            fail(format!(
                "fixed `{text}` is not a sha256 digest, nor `{RECORD}`"
            ))
        })?)),
    };
    let mut sandbox = Sandbox::new(bwrap, root_dir.clone())
        .input(source_dir.clone(), SOURCE)
        .network(fixed.is_some())
        .host_dns(fixed.is_some());
    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .input("root", root_digest)
        .input("source", source_digest)
        .config("targets", targets.join(" "));
    for (name, tree) in names.iter().zip(&trees) {
        let (digest, dir) = dir_of(tree, &format!("source {name}"))?;
        sandbox = sandbox.input(dir, format!("{DEPS}/{name}"));
        key = key.input(&format!("deps.{name}"), digest);
    }
    // The image's Env, then Gaia's own, then the component's: each name
    // once, the later winning.
    let mut vars: Vec<(String, String)> = Vec::new();
    fn put(vars: &mut Vec<(String, String)>, name: &str, value: String) {
        match vars.iter_mut().find(|(n, _)| n == name) {
            Some(var) => var.1 = value,
            None => vars.push((name.to_string(), value)),
        }
    }
    if let Some(config) = config {
        let object = config
            .object
            .object_ref()
            .ok_or_else(|| fail("the image's config is not in the store".into()))?;
        key = key.input("config", object.digest);
        for (name, value) in image_env(&store.path(&object)).map_err(fail)? {
            put(&mut vars, &name, value);
        }
    }
    if !vars.iter().any(|(name, _)| name == "PATH") {
        put(&mut vars, "PATH", "/usr/bin:/bin".into());
    }
    for (name, value) in [
        ("LC_ALL", "C".to_string()),
        ("SOURCE_DATE_EPOCH", "0".into()),
        ("SRC", SOURCE.into()),
        ("DEPS", DEPS.into()),
        ("OUT", format!("{WORK}/out")),
        ("HOME", format!("{WORK}/home")),
        ("TMPDIR", "/tmp".into()),
    ] {
        put(&mut vars, name, value);
    }
    for (name, value) in &own_env {
        put(&mut vars, name, value.clone());
    }
    let mut sandbox = sandbox.cwd(format!("{WORK}/build"));
    for (name, value) in &vars {
        sandbox = sandbox.env(name, value);
    }
    let key = sandbox
        .key(key)
        .config("outputs", declared.join("\0"))
        .finish();
    // Recording runs the prefetch anew (`gaia lock --update` fetches
    // again); a locked one is kept under its key like any step.
    let made = Step::new(&store, cx, NAME, key)
        .fresh(matches!(fixed, Some(None)))
        .look_up_or_make(&[("out", Path::new("work/out"))], |work| {
            let io = |e: std::io::Error| StepError::body(NAME, e.to_string());
            let dir = work.dir().join("work");
            for sub in ["build", "out", "home"] {
                std::fs::create_dir_all(dir.join(sub)).map_err(io)?;
            }
            let mut make = sandbox
                .clone()
                .output(&dir, WORK)
                .tool("/usr/bin/make")
                .map_err(io)?
                .args(["-f", "/src/Makefile"]);
            for target in &targets {
                make = make.arg(target);
            }
            if !root_dir.join("usr/bin/make").exists() {
                return Err(StepError::body(
                    NAME,
                    "the image has no /usr/bin/make: a make build runs the image's own",
                ));
            }
            work.run(&make)?;
            for sub in ["build", "home"] {
                std::fs::remove_dir_all(dir.join(sub)).map_err(io)?;
            }
            if std::fs::read_dir(dir.join("out"))
                .map_err(io)?
                .next()
                .is_none()
            {
                return Err(StepError::body(
                    NAME,
                    "the Makefile put nothing under $(OUT)",
                ));
            }
            for path in &declared {
                if std::fs::symlink_metadata(dir.join("out").join(path)).is_err() {
                    return Err(StepError::body(
                        NAME,
                        format!("the Makefile did not make $(OUT)/{path}, a declared output"),
                    ));
                }
            }
            Ok(())
        })?;
    let out = made.outputs["out"];
    if let Some(Some(want)) = fixed
        && out.digest != want
    {
        let mut message = format!(
            "the prefetch made {}, and the lock records {want}: what it fetched has changed. If the new result is the one wanted, record it with `gaia lock --update <component>.prefetch`",
            out.digest
        );
        let old = store.path(&gaia_store::ObjectRef {
            kind: out.kind,
            digest: want,
        });
        if old.is_dir() {
            let differ = differ(&old, &store.path(&out)).map_err(|e| fail(e.to_string()))?;
            message.push_str(&format!(
                "\npaths that differ from the recorded tree ({} in all):",
                differ.len()
            ));
            for path in differ.iter().take(SHOWN) {
                message.push_str(&format!("\n  {path}"));
            }
            if differ.len() > SHOWN {
                message.push_str("\n  …");
            }
        }
        return Err(fail(message));
    }
    let mut files = Vec::new();
    walk(&store.path(&out), &mut files).map_err(|e| fail(e.to_string()))?;
    files.sort();
    let artifacts = files
        .iter()
        .map(|f| {
            let object = store.put_file(f).map_err(StepError::store(NAME))?;
            Ok(Artifact {
                kind: ArtifactKind::Binary,
                object: object.into(),
            })
        })
        .collect::<Result<_, StepError>>()?;
    Ok((
        Tree {
            object: out.into(),
            entries: Vec::new(),
        },
        artifacts,
    ))
}

/// The paths under `a` and `b` that are not the same in both: missing from
/// one, another kind, mode, target or content. Sorted.
/// The `Env` of the OCI image config at `path`, in its order: `NAME=value`
/// each. A config with none gives none.
fn image_env(path: &Path) -> Result<Vec<(String, String)>, String> {
    let text = std::fs::read(path).map_err(|e| format!("the image's config: {e}"))?;
    let config: serde_json::Value =
        serde_json::from_slice(&text).map_err(|e| format!("the image's config: {e}"))?;
    let Some(env) = config["config"]["Env"].as_array() else {
        return Ok(Vec::new());
    };
    env.iter()
        .map(|item| {
            item.as_str()
                .and_then(|text| text.split_once('='))
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .ok_or_else(|| format!("the image's config: `{item}` in Env is not NAME=value"))
        })
        .collect()
}

fn differ(a: &Path, b: &Path) -> std::io::Result<Vec<String>> {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    fn list(root: &Path, under: &Path, out: &mut BTreeMap<String, String>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(root.join(under))? {
            let entry = entry?;
            let path = under.join(entry.file_name());
            let full = root.join(&path);
            let meta = std::fs::symlink_metadata(&full)?;
            let what = if meta.file_type().is_symlink() {
                format!("link {}", std::fs::read_link(&full)?.display())
            } else if meta.is_dir() {
                list(root, &path, out)?;
                format!("dir {:o}", meta.permissions().mode() & 0o7777)
            } else {
                format!(
                    "file {:o} {}",
                    meta.permissions().mode() & 0o7777,
                    gaia_store::file_digest(&full).map_err(std::io::Error::other)?
                )
            };
            out.insert(path.display().to_string(), what);
        }
        Ok(())
    }
    let (mut left, mut right) = (BTreeMap::new(), BTreeMap::new());
    list(a, Path::new(""), &mut left)?;
    list(b, Path::new(""), &mut right)?;
    let mut paths: Vec<String> = left
        .keys()
        .chain(right.keys())
        .filter(|path| left.get(*path) != right.get(*path))
        .cloned()
        .collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Every regular file under `dir`.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(&entry.path(), out)?;
        } else if kind.is_file() {
            out.push(entry.path());
        }
    }
    Ok(())
}

/// The node, for a registry.
pub const NODES: [&NodeRecord; 1] = [&BUILD_MAKE_NODE];
