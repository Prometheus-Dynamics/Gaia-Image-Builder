//! Node `gaia.source.dockerfile`: a container image built from a
//! Dockerfile, as its root filesystem and its config, the outputs
//! `gaia.source.oci` gives.
//!
//! Inputs: the store, the `podman` program (pinned by path), the
//! Dockerfile, the build context, the build args (a JSON object of names to
//! values) and the digest of the build inputs the lock records (see
//! `gaia_describe::Source::Dockerfile`).
//!
//! - **Built once:** the step's key is the inputs' digest and the machine's
//!   architecture. A build kept under it is used as it is: podman does not
//!   run, and nothing is asked of a registry.
//! - **A store of its own:** podman runs with `--root` and `--runroot` in
//!   the step's work directory and its temporary files there too, never the
//!   user's image store; the build's image is saved as an OCI layout and
//!   the store is removed through `podman unshare` (its files belong to the
//!   user namespace), whether the build succeeded or not.
//! - **Layers in order**, lowest first, with whiteouts, as a pulled image's.

use crate::layer;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store, Tool, Work};
use gaia_store::Digest;
use gaia_types::{Artifact, Tree};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// The node's id, and the step name in its errors and logs.
pub const DOCKERFILE_NAME: &str = "gaia.source.dockerfile";
const NAME: &str = DOCKERFILE_NAME;

/// The tag the build's image has in the step's own store.
const TAG: &str = "localhost/gaia-dockerfile-build:latest";

/// Builds `dockerfile` in `context` with `args`, kept under `digest`.
#[node(
    id = "gaia.source.dockerfile",
    inputs(store, podman, dockerfile, context, args, digest),
    outputs(rootfs, config)
)]
pub fn build(
    store: &str,
    podman: &str,
    dockerfile: &str,
    context: &str,
    args: &str,
    digest: &str,
    cx: &Ctx,
) -> Result<(Tree, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let want = Digest::parse(digest.trim()).ok_or_else(|| {
        StepError::body(
            NAME,
            format!("{dockerfile}: `{digest}` is not a sha256 digest"),
        )
    })?;
    let args: BTreeMap<String, String> = if args.trim().is_empty() {
        BTreeMap::new()
    } else {
        serde_json::from_str(args)
            .map_err(|e| StepError::body(NAME, format!("the build args: {e}")))?
    };
    let key = KeyBuilder::new(NAME, 1)
        .config("arch", std::env::consts::ARCH)
        .input("inputs", want)
        .libs(crate::LIBS)
        .libs(&crate::runtime_libs())
        .finish();
    let outputs = [
        ("rootfs", Path::new("rootfs")),
        ("config", Path::new("config.json")),
        ("owners", Path::new("owners.json")),
    ];
    let made = Step::new(&store, cx, NAME, key).look_up_or_make(&outputs, |work| {
        let dir = work.dir().to_path_buf();
        let own = OwnStore::new(podman, &dir);
        let built = make(work, &own, Path::new(dockerfile), Path::new(context), &args);
        let removed = own.remove();
        built?;
        removed
    })?;
    crate::image_outputs(&store, &made, NAME)
}

/// Podman with an image store under the step's work directory.
struct OwnStore {
    program: PathBuf,
    root: PathBuf,
    runroot: PathBuf,
    tmp: PathBuf,
    removed: std::cell::Cell<bool>,
}

impl OwnStore {
    fn new(program: &str, dir: &Path) -> Self {
        Self {
            program: PathBuf::from(program),
            root: dir.join("podman-root"),
            runroot: dir.join("podman-run"),
            tmp: dir.join("podman-tmp"),
            removed: std::cell::Cell::new(false),
        }
    }

    /// `podman --root … --runroot … <args>`, with what rootless podman
    /// needs of the environment and its temporary files in the work
    /// directory.
    fn tool<I: IntoIterator<Item = A>, A: Into<std::ffi::OsString>>(&self, args: I) -> Tool {
        let mut tool = Tool::new(&self.program)
            .own_root()
            .arg("--root")
            .arg(&self.root)
            .arg("--runroot")
            .arg(&self.runroot)
            .arg("--tmpdir")
            .arg(&self.tmp)
            .args(args)
            .env("TMPDIR", &self.tmp);
        for name in ["PATH", "HOME", "USER", "LOGNAME", "XDG_RUNTIME_DIR"] {
            if let Some(value) = std::env::var_os(name) {
                tool = tool.env(name, value);
            }
        }
        tool
    }

    /// Removes the store: its files belong to podman's user namespace, so
    /// through `podman unshare`.
    fn remove(&self) -> Result<(), StepError> {
        if self.removed.replace(true) {
            return Ok(());
        }
        let mut command = std::process::Command::new(&self.program);
        command
            .arg("unshare")
            .arg("rm")
            .arg("-rf")
            .arg(&self.root)
            .arg(&self.runroot)
            .arg(&self.tmp);
        let out = command
            .output()
            .map_err(|e| StepError::body(NAME, format!("podman unshare: {e}")))?;
        if out.status.success() && !self.root.exists() {
            Ok(())
        } else {
            Err(StepError::body(
                NAME,
                format!(
                    "podman unshare rm -rf {} failed: {}",
                    self.root.display(),
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            ))
        }
    }
}

/// Whatever ends the step, the store does not stay behind.
impl Drop for OwnStore {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

fn make(
    work: &mut Work<'_>,
    own: &OwnStore,
    dockerfile: &Path,
    context: &Path,
    args: &BTreeMap<String, String>,
) -> Result<(), StepError> {
    let dir = work.dir().to_path_buf();
    fs::create_dir_all(&own.tmp).map_err(|e| StepError::body(NAME, e))?;
    let mut build = vec![
        "build".into(),
        "--file".into(),
        dockerfile.display().to_string(),
        "--tag".into(),
        TAG.to_string(),
        "--format".into(),
        "oci".into(),
        "--layers=false".into(),
        "--pull=missing".into(),
    ];
    for (name, value) in args {
        build.push("--build-arg".into());
        build.push(format!("{name}={value}"));
    }
    build.push(context.display().to_string());
    work.run(&own.tool(build))?;
    let layout = dir.join("oci");
    work.run(&own.tool([
        "save".to_string(),
        "--format".into(),
        "oci-dir".into(),
        "--output".into(),
        layout.display().to_string(),
        TAG.to_string(),
    ]))?;
    unpack(work, &layout, &dir)?;
    fs::remove_dir_all(&layout).map_err(|e| StepError::body(NAME, e))
}

/// The image in the OCI layout at `layout` as `dir/rootfs`, its config as
/// `dir/config.json` and its owners as `dir/owners.json`.
fn unpack(work: &Work<'_>, layout: &Path, dir: &Path) -> Result<(), StepError> {
    let blob = |digest: &str| -> Result<PathBuf, StepError> {
        let parsed = Digest::parse(digest)
            .ok_or_else(|| StepError::body(NAME, format!("`{digest}` is not a sha256 digest")))?;
        let path = layout.join("blobs/sha256").join(parsed.hex());
        let got = gaia_store::file_digest(&path).map_err(|e| StepError::body(NAME, e))?;
        if got == parsed {
            Ok(path)
        } else {
            Err(StepError::body(
                NAME,
                format!("the saved image's blob {digest} hashes to {got}"),
            ))
        }
    };
    let json = |path: &Path| -> Result<Value, StepError> {
        serde_json::from_slice(&fs::read(path).map_err(|e| StepError::body(NAME, e))?)
            .map_err(|e| StepError::body(NAME, format!("{}: {e}", path.display())))
    };
    let index = json(&layout.join("index.json"))?;
    let manifest = index["manifests"][0]["digest"]
        .as_str()
        .ok_or_else(|| StepError::body(NAME, "the saved image's index names no manifest"))?;
    let manifest = json(&blob(manifest)?)?;
    let config = manifest["config"]["digest"]
        .as_str()
        .ok_or_else(|| StepError::body(NAME, "the saved image's manifest has no config"))?;
    gaia_store::copy_file(blob(config)?, dir.join("config.json"))
        .map_err(|e| StepError::body(NAME, e))?;
    let root = dir.join("rootfs");
    fs::create_dir(&root).map_err(|e| StepError::body(NAME, e))?;
    let mut rootfs = layer::Rootfs::default();
    let layers = manifest["layers"].as_array().cloned().unwrap_or_default();
    for (index, layer) in layers.iter().enumerate() {
        let digest = layer["digest"]
            .as_str()
            .ok_or_else(|| StepError::body(NAME, format!("layer {index} has no digest")))?;
        let cancelled = || work.cancelled();
        rootfs
            .apply(&root, &blob(digest)?, &cancelled)
            .map_err(|e| StepError::body(NAME, format!("layer {index} ({digest}): {e}")))?;
    }
    crate::finish(&mut rootfs, dir, NAME)
}
