//! `gaia lock` recording a prefetch: the lock so far is written beside the
//! lock, and the prefetch step alone is built with what it takes: its
//! sources and root image, none of the product's images, so no `--setting`
//! is needed (`gaia_graph::Setup::record`). Its network is on, its result
//! is taken as it is, and the digest of the tree it made is what the lock
//! records.

use crate::{args, build};
use gaia_lock_cmd::Record;

/// The node every prefetch is.
const MAKE: &str = "gaia.build.make";

pub fn record(record: &Record<'_>) -> Result<String, String> {
    let dir = record
        .product
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let component = record.name.strip_suffix(".prefetch").ok_or_else(|| {
        format!(
            "{}: a prefetch's lock name ends in `.prefetch`",
            record.name
        )
    })?;
    let partial = dir.join(format!(".gaia.lock.record-{}", std::process::id()));
    record
        .lock
        .write(&partial)
        .map_err(|e| format!("{}: {e}", partial.display()))?;
    let options = args::Project {
        product: record.product.to_path_buf(),
        store: record.store.map(std::path::Path::to_path_buf),
        lock: Some(partial.clone()),
        tools: record.tools.clone(),
        until: Some(record.name.to_string()),
        record: Some(component.to_string()),
        git_local: record
            .git_local
            .iter()
            .map(|(url, path)| (url.clone(), path.into()))
            .collect(),
        ..Default::default()
    };
    let run = build::build_one(&options);
    let _ = std::fs::remove_file(&partial);
    let run =
        run.map_err(|stop| format!("running {} to record it: {}", record.name, stop.message))?;
    let made: Vec<_> = run.steps.iter().filter(|step| step.step == MAKE).collect();
    match made.as_slice() {
        [step] => step
            .outputs
            .get("out")
            .map(|out| out.digest.to_string())
            .ok_or_else(|| format!("{}: the step recorded no `out`", record.name)),
        _ => Err(format!(
            "{}: the build as far as it ran {} make steps, not the one prefetch",
            record.name,
            made.len()
        )),
    }
}
